//! The dock's keys on the UI thread: core's keyboard dispatcher on the dock's proxy and the hold it
//! feeds. A hold recognized on a ready link takes Ctrl+Alt+Esc while its keys are down, and its
//! collection generation is retired before the pump hears of it, since this shell has no
//! microphone yet: nothing reaches the wire. The pump hears each effect stamped with the dispatcher
//! that made it, over a route of its own; once that route fails, the hold gives its Esc back and
//! delivers nothing more.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Instant;

use async_channel::Sender;
use kumochi_shell_core::escape::TalkEscape;
use kumochi_shell_core::input::hold::{Fence, HoldPresses, Intent};
use kumochi_shell_core::input::{Effect, Event, Gesture};
use kumochi_shell_core::link::LinkHandle;
use kumochi_shell_core::platform::delivery::EventTime;
use kumochi_shell_core::platform::keys::dispatch::{self, EscapeHotkey, Keys};
use kumochi_shell_core::platform::presence::focus;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};

use super::binding;
use crate::platform::shell::{KeyEffect, NativeEvent};

/// The hold the dock's keys feed, one per UI thread for the process's life, so a rebuilt dock's
/// holds stay newer than any its link's gate has seen.
struct Hold {
    link: LinkHandle,
    route: Sender<NativeEvent>,
    fence: RefCell<Fence>,
    gesture: Cell<Gesture>,
    presses: Cell<HoldPresses>,
    talk: RefCell<TalkEscape<EscapeHotkey>>,
    /// The newest dispatcher's stamp.
    stamp: Cell<u64>,
    /// The route to the pump failed: final.
    lost: Cell<bool>,
}

thread_local! {
    static HOLD: OnceCell<Rc<Hold>> = const { OnceCell::new() };
}

/// Keeps the link and the route to the pump; the root's one call is queued before its bind.
pub(super) fn watch(link: LinkHandle, route: Sender<NativeEvent>) {
    let hold = Hold {
        fence: RefCell::new(Fence::new(link.microphone_gate())),
        link,
        route,
        gesture: Cell::default(),
        presses: Cell::default(),
        talk: RefCell::default(),
        stamp: Cell::new(0),
        lost: Cell::new(false),
    };
    HOLD.with(|cell| cell.set(Rc::new(hold))).ok();
}

impl Hold {
    /// Reduces `event`, tells the pump what it means and returns the gesture's next deadline. A
    /// recognized hold tries once for the talk Esc on `proxy`, and its generation is retired then,
    /// taken or refused: only a taken one is told.
    fn deliver(
        &self,
        stamp: u64,
        proxy: HWND,
        keys: &Weak<Keys>,
        event: Event,
        at: EventTime,
    ) -> Option<Instant> {
        if self.lost.get() {
            return None;
        }
        let mut presses = self.presses.get();
        presses.record(event, &at);
        let mut state = self.gesture.get();
        let session = self.link.link_generation();
        let delivery = self.fence.borrow_mut().reduce_with_keyboard_read(
            &mut state,
            event,
            at.instant,
            at.queued_press.filter(|_| !at.repeated_modifier),
            || {
                (self.link.can_start_voice_gesture(session)
                    && presses.ready(|press| self.link.voice_ready_before(press)))
                .then_some(session)
            },
            || at.recovery_time().ok(),
        );
        presses.release(event);
        self.presses.set(presses);
        self.gesture.set(state);
        for intent in delivery.intents.into_iter().flatten() {
            let effect = match intent {
                Intent::Recognized {
                    gesture,
                    generation: Ok(generation),
                } => {
                    let taken = !self.lost.get()
                        && keys.upgrade().is_some_and(|keys| {
                            let mut talk = self.talk.borrow_mut();
                            let register = || EscapeHotkey::register_with_talk_keys(proxy, &keys);
                            talk.acquire(register).is_ok()
                        });
                    // shortcut: no microphone here, so every hold ends unavailable; hand the
                    // generation to the voice owner once this shell has one.
                    if generation.discard_unstarted().is_err() || !taken {
                        continue;
                    }
                    KeyEffect::Recognized(gesture)
                }
                Intent::End { gesture, .. } => {
                    self.talk.borrow_mut().release();
                    KeyEffect::Ended(gesture)
                }
                Intent::Recognized { .. } | Intent::Warm(_) | Intent::Unavailable => continue,
            };
            self.send(NativeEvent::Keys { stamp, effect });
        }
        if delivery.effects.contains(&Some(Effect::OpenInput)) {
            let effect = KeyEffect::OpenInput;
            self.send(NativeEvent::Keys { stamp, effect });
        }
        state.deadline()
    }

    /// Tells the pump `event`. A route that fails gives the talk Esc back, and the hold delivers
    /// nothing more.
    fn send(&self, event: NativeEvent) {
        if self.lost.get() || self.route.try_send(event).is_ok() {
            return;
        }
        self.lost.set(true);
        self.talk.borrow_mut().release();
    }
}

/// The dock's keys: core's dispatcher, made before the dock's proxy, whose messages it reads
/// first, and armed on that proxy once it is made.
pub(super) struct KeysUi {
    keys: Rc<Keys>,
    hold: Rc<Hold>,
    /// Told with every effect, so the pump drops an earlier dispatcher's.
    stamp: u64,
    armed: Cell<bool>,
}

impl KeysUi {
    /// `None` until the root has handed over the link and the route.
    pub(super) fn new() -> Option<Self> {
        let hold = HOLD.with(|cell| cell.get().cloned())?;
        let stamp = hold.stamp.get() + 1;
        hold.stamp.set(stamp);
        Some(Self {
            keys: Rc::new(Keys::new(panel_owns_escape, None)),
            hold,
            stamp,
            armed: Cell::new(false),
        })
    }

    /// Answers the proxy's key messages: `true` when one is consumed.
    pub(super) fn on_message(
        &self,
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> bool {
        self.keys.on_message(hwnd, message, wparam, lparam)
    }

    /// Arms Raw Input on `proxy`, the dock's live proxy; a refusal fails the role for good.
    pub(super) fn arm(&self, proxy: HWND) {
        let (hold, keys, stamp) = (Rc::clone(&self.hold), Rc::downgrade(&self.keys), self.stamp);
        let deliver =
            move |event: Event, at: EventTime| hold.deliver(stamp, proxy, &keys, event, at);
        if dispatch::arm(proxy, &self.keys, Box::new(deliver)).is_ok() {
            self.armed.set(true);
        } else {
            self.hold.send(NativeEvent::KeysLost);
        }
    }

    /// Ends the hold and gives its Esc back, then stops what `arm` started: while `proxy`, the
    /// window it armed, lives.
    pub(super) fn disarm(&self, proxy: HWND) {
        let (keys, reset) = (Rc::downgrade(&self.keys), EventTime::new(Instant::now()));
        self.hold
            .deliver(self.stamp, proxy, &keys, Event::Reset, reset);
        if self.armed.get() {
            dispatch::disarm(proxy, &self.keys);
        }
    }
}

/// A plain Esc is the typing panel's while it is in front, and nobody's otherwise.
fn panel_owns_escape() -> bool {
    binding::panel().is_some_and(|panel| panel == focus::foreground())
}

#[cfg(test)]
pub(super) mod tests {
    use std::time::Duration;

    use async_channel::Receiver;
    use kumochi_protocol::message::GestureId;
    use kumochi_shell_core::input::{Edge, Key};
    use windows::Win32::UI::WindowsAndMessaging::WM_INPUTLANGCHANGE;

    use super::super::binding::tests::{Window, panel_under};
    use super::*;
    use crate::platform::shell::KeyEffect::{Ended, Recognized};

    /// Far past any hold's deadline.
    const LATER: Duration = Duration::from_secs(5);

    /// This thread's hold on `link`, and what the pump hears from it.
    pub(in crate::platform::windows) fn wired(link: LinkHandle) -> Receiver<NativeEvent> {
        let (route, told) = async_channel::unbounded();
        watch(link, route);
        told
    }

    /// A link whose voice was ready before any key here.
    pub(in crate::platform::windows) fn ready() -> LinkHandle {
        LinkHandle::recording().0
    }

    /// What the pump heard, each with its stamp.
    pub(in crate::platform::windows) fn heard(
        told: &Receiver<NativeEvent>,
    ) -> Vec<(u64, KeyEffect)> {
        std::iter::from_fn(|| told.try_recv().ok())
            .map(|event| match event {
                NativeEvent::Keys { stamp, effect } => (stamp, effect),
                other => panic!("not a key effect: {other:?}"),
            })
            .collect()
    }

    pub(in crate::platform::windows) fn talk_held() -> bool {
        HOLD.with(|cell| cell.get().is_some_and(|hold| hold.talk.borrow().held()))
    }

    impl KeysUi {
        /// `event` as the armed dispatcher delivers it, for no window, so no Esc is registered.
        fn deliver(&self, event: Event, at: Instant) -> Option<Instant> {
            let keys = Rc::downgrade(&self.keys);
            // As `WM_INPUT` reads it: the chord can be read back after a reset.
            let at = EventTime::new(at)
                .with_queued_press(2)
                .with_keyboard_read(Ok);
            self.hold
                .deliver(self.stamp, HWND::default(), &keys, event, at)
        }
    }

    fn key(key: Key, edge: Edge) -> Event {
        Event::Key { key, edge }
    }

    /// Left Ctrl and left Alt pressed at `from`, after the link's voice was ready, and held to
    /// their deadline, which this returns.
    pub(in crate::platform::windows) fn hold(keys: &KeysUi, from: Instant) -> Instant {
        keys.deliver(key(Key::LeftControl, Edge::Down), from);
        let due = keys.deliver(key(Key::LeftAlt, Edge::Down), from);
        let due = due.expect("a hold's deadline");
        keys.deliver(Event::Deadline, due);
        due
    }

    fn release(keys: &KeysUi, at: Instant) {
        keys.deliver(key(Key::LeftControl, Edge::Up), at);
        keys.deliver(key(Key::LeftAlt, Edge::Up), at);
    }

    #[test]
    fn a_recognized_hold_takes_the_chord_escape_and_retires_its_generation() {
        let told = wired(ready());
        let keys = KeysUi::new().expect("wired");
        let due = hold(&keys, Instant::now());
        assert!(talk_held(), "the chord Esc is the hold's");
        release(&keys, due);
        assert!(!talk_held(), "given back with its keys");
        let due = hold(&keys, due + LATER);
        release(&keys, due);
        assert_eq!(
            heard(&told),
            [
                (1, Recognized(GestureId(1))),
                (1, Ended(GestureId(1))),
                (1, Recognized(GestureId(2))),
                (1, Ended(GestureId(2)))
            ],
            "the first hold's gate was retired, so the second arms"
        );
    }

    #[test]
    fn a_refused_chord_escape_is_never_told_and_collects_nothing() {
        let told = wired(ready());
        let keys = KeysUi::new().expect("wired");
        keys.keys.refuse_talk_escape.set(true);
        let due = hold(&keys, Instant::now());
        assert!(!talk_held());
        release(&keys, due);
        keys.keys.refuse_talk_escape.set(false);
        hold(&keys, due + LATER);
        assert_eq!(
            heard(&told),
            [(1, Ended(GestureId(1))), (1, Recognized(GestureId(2)))],
            "its gate was retired, so the next hold arms"
        );
    }

    #[test]
    fn a_hold_on_a_link_not_ready_arms_nothing() {
        let link = LinkHandle::detached();
        let gate = link.microphone_gate();
        let told = wired(link);
        let keys = KeysUi::new().expect("wired");
        let due = hold(&keys, Instant::now());
        release(&keys, due);
        assert!(heard(&told).is_empty());
        assert_eq!(gate.latest(), 0, "never armed");
        assert!(!talk_held());
    }

    #[test]
    fn a_lost_route_gives_the_escape_back_and_delivers_nothing_more() {
        let link = ready();
        let gate = link.microphone_gate();
        drop(wired(link));
        let keys = KeysUi::new().expect("wired");
        let due = hold(&keys, Instant::now());
        assert!(!talk_held(), "given back as the route failed");
        release(&keys, due);
        let later = due + LATER;
        for event in [Key::LeftControl, Key::LeftAlt].map(|held| key(held, Edge::Down)) {
            assert_eq!(keys.deliver(event, later), None, "nothing more");
        }
        keys.deliver(Event::Deadline, later + LATER);
        assert_eq!(gate.latest(), 1, "no later hold arms");
        assert!(!talk_held());
    }

    #[test]
    fn an_uncertain_escape_release_refuses_every_later_hold() {
        let told = wired(ready());
        let keys = KeysUi::new().expect("wired");
        let due = hold(&keys, Instant::now());
        let window = Window::top_level();
        // Registered for no window, so giving it back to a real one fails: uncertain.
        assert!(!keys.on_message(window.0, WM_INPUTLANGCHANGE, WPARAM(0), LPARAM(0)));
        keys.deliver(Event::Reset, due);
        release(&keys, due);
        let due = hold(&keys, due + LATER);
        release(&keys, due);
        assert_eq!(
            heard(&told),
            [
                (1, Recognized(GestureId(1))),
                (1, Ended(GestureId(1))),
                (1, Ended(GestureId(2)))
            ]
        );
    }

    #[test]
    fn only_the_typing_panel_in_front_owns_a_plain_escape() {
        assert!(!panel_owns_escape(), "no panel");
        let panel = Window::top_level();
        let _marker = panel_under(panel.0);
        assert_eq!(binding::panel(), Some(panel.0));
        assert!(!panel_owns_escape(), "a panel that isn't in front");
    }
}
