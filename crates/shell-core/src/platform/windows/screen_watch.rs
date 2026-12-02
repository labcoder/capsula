//! The screen watch's Windows sources: what may have changed the screen since a hold's
//! release. Each sets the watch's one bit and wakes the UI for it: at most once from this
//! thread's half while the watch listens, and at most once from the mouse thread for each
//! arm. Which key it was, where the pointer was and which window came forward stay in this
//! module.
//!
//! Keys, the window in front, the session and the display are heard on the UI thread: by the
//! proxy's keyboard and message arms, which call in here, and by one foreground hook. The mouse
//! is heard on a thread of its own (`sources.rs`), so a mouse that reports thousands of
//! times a second puts nothing on the UI's queue. Only the bit and a wake with nothing in it
//! cross between the two.

use std::cell::RefCell;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use super::presence::focus::process_of;
use crate::input::{Edge, Event, PhysicalKey, TalkHeld};
use crate::platform::screen_watch::{Changed, Wake};

mod sources;

pub use sources::ScreenSources;

thread_local! {
    /// The UI thread's half of the running watch. The proxy's arms and the foreground hook
    /// have no context of their own.
    static UI: RefCell<Ui> = RefCell::new(Ui::default());
}

#[derive(Default)]
struct Ui {
    /// The running watch's bit and its wake; none while stopped.
    armed: Option<(Changed, Wake)>,
    /// The talk keys still down from the hold that was released.
    held: TalkHeld,
}

impl Ui {
    /// Something may have changed the screen. Setting the bit queues a wake, which happens
    /// once while a watch listens: the presenter's read of a set bit stops the watch.
    fn change(&self) {
        if let Some((changed, wake)) = &self.armed
            && changed.set()
        {
            wake();
        }
    }

    /// One keyboard or lifecycle event, as the adapter reduced it: a talk key or another key,
    /// down or up, or a reset. `foreign` says whether the window in front is another
    /// process's. A key going down there counts, unless it is a repeat of a talk key the
    /// released hold still had down.
    fn key(&mut self, event: Event, modifier: Option<PhysicalKey>, foreign: impl FnOnce() -> bool) {
        match event {
            // Before anything is asked about the window in front, so a talk key that comes up
            // over Kumochi leaves no stale bit.
            Event::Key { edge: Edge::Up, .. } => {
                if let Some(id) = modifier {
                    for key in &mut self.held.0 {
                        if *key == Some(id) {
                            *key = None;
                        }
                    }
                }
            }
            Event::Key {
                edge: Edge::Down, ..
            } => {
                let repeat = modifier.is_some() && self.held.0.contains(&modifier);
                if !repeat && self.armed.is_some() && foreign() {
                    self.change();
                }
            }
            // Keys were lost, or the session, the desktop or the power state changed.
            Event::Reset | Event::Escape => {
                self.held = TalkHeld::default();
                self.change();
            }
            _ => {}
        }
    }
}

/// A keyboard or lifecycle event the proxy heard, already reduced by the keyboard adapter. It
/// reaches only the watch armed on the calling thread; on any other thread it does nothing.
pub fn heard(event: Event, modifier: Option<PhysicalKey>) {
    // A proxy disarmed as the thread's locals are torn down may find this one gone: nothing hears.
    UI.try_with(|ui| {
        ui.borrow_mut().key(event, modifier, || {
            // SAFETY: a plain query with no arguments.
            let front = unsafe { GetForegroundWindow() };
            foreign(front)
        });
    })
    .ok();
}

/// The display or its scaling changed, or an input record couldn't be read: an answer a
/// source can't get counts as a change. Like [`heard`], it acts on the calling thread's watch.
pub fn changed() {
    UI.with_borrow(Ui::change);
}

/// Whether `window` is another process's. One that can't be named counts as another's.
fn foreign(window: HWND) -> bool {
    // SAFETY: a plain query with no arguments.
    window.is_invalid() || process_of(window) != unsafe { GetCurrentProcessId() }
}

/// Arms the UI thread's half for a new watch, with the talk keys its hold still had down.
#[cfg_attr(
    not(any(test, feature = "test-support")),
    expect(unreachable_pub, reason = "exported only for the shells' tests")
)]
pub fn arm(changed: Changed, wake: Wake, held: TalkHeld) {
    UI.with_borrow_mut(|ui| {
        ui.armed = Some((changed, wake));
        ui.held = held;
    });
}

/// Makes the key, foreground and message arms inert at once.
#[cfg_attr(
    not(any(test, feature = "test-support")),
    expect(unreachable_pub, reason = "exported only for the shells' tests")
)]
pub fn disarm() {
    UI.with_borrow_mut(|ui| ui.armed = None);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_channel::Receiver;

    use super::{UI, Wake, arm, changed, disarm};
    use crate::input::{Edge, Event, Key, PhysicalKey, TalkHeld};
    use crate::platform::screen_watch::Changed;

    /// `heard`, with another process's window in front.
    pub(super) fn heard_for_test(event: Event) {
        UI.with_borrow_mut(|ui| ui.key(event, fixture_modifier(event), || true));
    }

    pub(super) fn fixture_modifier(event: Event) -> Option<PhysicalKey> {
        match event {
            Event::Key {
                key: crate::input::Key::LeftControl,
                ..
            } => PhysicalKey::new(0x1D),
            Event::Key {
                key: crate::input::Key::LeftAlt,
                ..
            } => PhysicalKey::new(0x38),
            _ => None,
        }
    }

    const OTHER: Key = Key::Other(crate::input::PhysicalKey::new(0x1E).unwrap());

    /// A wake that queues one `()` for each call.
    pub(super) fn wake() -> (Wake, Receiver<()>) {
        let (events, wakes) = async_channel::unbounded();
        let wake = move || {
            events.try_send(()).ok();
        };
        (Arc::new(wake), wakes)
    }

    fn watch(held: TalkHeld) -> (Changed, Receiver<()>) {
        let (events, wakes) = wake();
        let bit = Changed::default();
        arm(bit.clone(), events, held);
        (bit, wakes)
    }

    /// Hears one key with another app's window in front.
    fn key(key: Key, edge: Edge) {
        heard_for_test(Event::Key { key, edge });
    }

    /// The wakes queued so far, and whether the bit is set. The bit is asked by setting it,
    /// so each bit is asked once.
    fn seen(bit: &Changed, wakes: &Receiver<()>) -> (usize, bool) {
        let mut count = 0;
        while wakes.try_recv().is_ok() {
            count += 1;
        }
        (count, !bit.set())
    }

    #[test]
    fn a_held_talk_key_s_repeats_are_the_hold_s_until_it_comes_up() {
        for (held, key_held, key_free) in [
            (
                TalkHeld([crate::input::PhysicalKey::new(0x1D), None]),
                Key::LeftControl,
                Key::LeftAlt,
            ),
            (
                TalkHeld([None, crate::input::PhysicalKey::new(0x38)]),
                Key::LeftAlt,
                Key::LeftControl,
            ),
        ] {
            let (bit, wakes) = watch(held);
            key(key_held, Edge::Down);
            key(key_held, Edge::Down);
            assert_eq!(wakes.len(), 0, "repeats of the hold's own key");
            key(key_held, Edge::Up);
            key(key_held, Edge::Down);
            assert_eq!(seen(&bit, &wakes), (1, true), "a fresh press of it counts");

            // The talk key that was already up counts from the start.
            let (bit, wakes) = watch(held);
            key(key_free, Edge::Down);
            assert_eq!(seen(&bit, &wakes), (1, true));
            disarm();
        }

        let (bit, wakes) = watch(TalkHeld([PhysicalKey::new(0x1D), PhysicalKey::new(0x38)]));
        // Kumochi is in front for both key-ups, which is never asked.
        UI.with_borrow_mut(|ui| {
            for key in [Key::LeftAlt, Key::LeftControl] {
                let event = Event::Key {
                    key,
                    edge: Edge::Up,
                };
                ui.key(event, fixture_modifier(event), || {
                    panic!("a key-up doesn't ask what is in front")
                });
            }
        });
        assert_eq!(seen(&bit, &wakes), (0, false));
        bit.clear();
        key(Key::LeftControl, Edge::Down);
        assert_eq!(seen(&bit, &wakes), (1, true));
        disarm();
    }

    #[test]
    fn a_key_counts_only_in_another_process_s_window_and_wakes_once_a_watch() {
        let (bit, wakes) = watch(TalkHeld::default());
        // Kumochi's own window is in front for this one.
        let typed = Event::Key {
            key: OTHER,
            edge: Edge::Down,
        };
        UI.with_borrow_mut(|ui| ui.key(typed, None, || false));
        key(OTHER, Edge::Up);
        assert_eq!(wakes.len(), 0, "typed into Kumochi, and a key-up elsewhere");
        key(OTHER, Edge::Down);
        key(OTHER, Edge::Down);
        changed();
        assert_eq!(seen(&bit, &wakes), (1, true), "one wake for a watch");
        disarm();
    }

    #[test]
    fn lifecycle_changes_wake_but_the_deadline_does_not() {
        let (bit, wakes) = watch(TalkHeld([crate::input::PhysicalKey::new(0x1D), None]));
        UI.with_borrow_mut(|ui| ui.key(Event::Reset, None, || panic!("a reset asks nothing")));
        assert_eq!(seen(&bit, &wakes), (1, true));

        // The reset also gave the held key back: its next press is a fresh one.
        let (events, wakes) = wake();
        let bit = Changed::default();
        UI.with_borrow_mut(|ui| ui.armed = Some((bit.clone(), events)));
        key(Key::LeftControl, Edge::Down);
        assert_eq!(seen(&bit, &wakes), (1, true));

        let lifecycle = |event| {
            UI.with_borrow_mut(|ui| {
                ui.key(event, None, || panic!("foreground is irrelevant"));
            });
        };
        let (bit, wakes) = watch(TalkHeld::default());
        changed();
        assert_eq!(seen(&bit, &wakes), (1, true));
        lifecycle(Event::Deadline);
        lifecycle(Event::Escape);
        assert_eq!(seen(&bit, &wakes), (0, true), "no second wake");

        for (event, expected) in [(Event::Escape, (1, true)), (Event::Deadline, (0, false))] {
            let (bit, wakes) = watch(TalkHeld::default());
            lifecycle(event);
            assert_eq!(seen(&bit, &wakes), expected, "{event:?}");
        }
        disarm();
    }

    #[test]
    fn a_stopped_watch_hears_nothing_and_the_next_takes_its_own_keys_and_bit() {
        let (first, first_wakes) = watch(TalkHeld([crate::input::PhysicalKey::new(0x1D), None]));
        disarm();
        UI.with_borrow_mut(|ui| {
            ui.key(
                Event::Key {
                    key: OTHER,
                    edge: Edge::Down,
                },
                None,
                || panic!("a stopped watch doesn't ask what is in front"),
            );
        });
        changed();
        UI.with_borrow_mut(|ui| ui.key(Event::Reset, None, || true));
        assert_eq!(first_wakes.len(), 0);

        // The new release had no key down, so the old watch's held key is a fresh press now.
        let (second, second_wakes) = watch(TalkHeld::default());
        key(Key::LeftControl, Edge::Down);
        assert_eq!(seen(&second, &second_wakes), (1, true));
        assert_eq!(seen(&first, &first_wakes), (0, false));
        disarm();
    }

    #[test]
    fn a_foreign_keyboard_and_an_unknown_key_cannot_borrow_the_held_modifier_exemption() {
        let own = PhysicalKey::new(0x1D);
        let held = TalkHeld([own, None]);
        let event = Event::Key {
            key: Key::LeftControl,
            edge: Edge::Down,
        };
        for other in [PhysicalKey::new(512 + 0x1D), None] {
            let (bit, wakes) = watch(held);
            UI.with_borrow_mut(|ui| {
                ui.key(event, own, || {
                    panic!("retained physical repeat asks nothing")
                });
                ui.key(event, other, || true);
            });
            assert_eq!(seen(&bit, &wakes), (1, true));
            disarm();
        }
    }
}
