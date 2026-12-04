//! The typing panel: a `Panel` window the root opens at the shell's request, against the placed
//! dock, and reuses for every opening, and on the UI thread, never inside a dock turn, its frame,
//! its one activation per opening and the foreground's return.

use std::cell::{Cell, RefCell};
use std::pin::pin;
use std::rc::Rc;
use std::time::Instant;

use async_channel::Sender;
use kumochi_shell_core::platform::presence::focus::{self, Foreground};
use kumochi_shell_core::platform::presence::{self, WindowError};
use kumochi_shell_core::presence::geometry::Position;
use kumochi_shell_core::presence::line::machine::slot;
use kumochi_shell_core::presence::wanted::Front;
use nsh_core::JsonValue;
use nsh_core::desktop::WindowFrameStyle;
use nsh_core::desktop::{WindowAttributes, WindowFrame, WindowKind, WindowPosition};
use nsh_core::element::desktop::{WindowRef, current_window, open_window, window};
use nsh_core::element::{
    ElementRef, IntoElement, Owner, ParentElement, Styled, effect, element_ref, native, point, px,
    size, stored, view,
};
use windows::Win32::Foundation::HWND;

use super::{binding, dock, typing_view};
use crate::platform::shell::{ANSWER, NativeEvent, TypingAsk, TypingEvent, before};

/// The panel's content size, in points.
const SIZE: [f32; 2] = [360.0, 48.0];

#[derive(Clone)]
struct Arrival {
    opening: u64,
    due: Instant,
    stop: Sender<()>,
}

impl Arrival {
    fn live(&self, now: Instant) -> bool {
        !self.stop.is_closed() && now < self.due
    }
}

/// The panel as the root holds it, on the engine thread.
pub(super) struct Panel {
    /// The pump, told what the panel reports.
    natives: Sender<NativeEvent>,
    /// The root, which owns the panel's tasks.
    root: Owner,
    /// Its window, kept across failed reopens that don't own its lifetime.
    window: RefCell<Option<WindowRef>>,
    /// The opening it serves, until it is asked to hide.
    opening: Cell<Option<u64>>,
    arriving: RefCell<Option<Arrival>>,
    window_life: Cell<Option<u64>>,
    /// Its field, once its content rendered.
    field: Cell<Option<ElementRef>>,
}

impl Panel {
    /// A panel with no window yet, reporting to `natives` from tasks `root` owns.
    pub(super) fn new(natives: Sender<NativeEvent>, root: Owner) -> Rc<Self> {
        let (window, opening, field) = Default::default();
        Rc::new(Self {
            natives,
            root,
            window,
            opening,
            arriving: RefCell::default(),
            window_life: Cell::default(),
            field,
        })
    }

    /// Carries out `ask`. A hide forgets the opening at once, so an open or show still on its way
    /// for it does nothing, and the window hides only if no later open took it meanwhile.
    pub(super) fn ask(self: &Rc<Self>, ask: TypingAsk) {
        let panel = Rc::clone(self);
        match ask {
            TypingAsk::Open { opening, position } => {
                let (arrival, stopped) = self.begin(opening, Instant::now());
                let due = arrival.due;
                let waiting = Rc::clone(self);
                self.root.run(|| {
                    super::spawn(async move {
                        waiting
                            .await_arrival(opening, stopped, super::timer_until(due))
                            .await;
                    });
                });
                let task = move || {
                    if arrival.live(Instant::now()) {
                        frame(opening, position).map(Result::ok)
                    } else {
                        Some(None)
                    }
                };
                super::ask(task, Some(due), self.root, move |frame| {
                    panel.open(opening, frame.flatten().flatten());
                });
            }
            TypingAsk::Hide { opening, .. } if self.end_opening(opening) => {
                let task = move || hide(ask);
                super::ask(task, None, self.root, move |hid| {
                    if hid.flatten().is_some()
                        && panel.opening.get().is_none()
                        && let Some(window) = &*panel.window.borrow()
                    {
                        window.hide();
                    }
                });
            }
            TypingAsk::Hide { .. } => {}
        }
    }

    fn end_opening(&self, opening: u64) -> bool {
        if self.opening.get() != Some(opening) {
            return false;
        }
        self.opening.set(None);
        if self.stop_arrival() {
            self.discard_unfinished(opening);
        }
        true
    }

    fn begin(&self, opening: u64, now: Instant) -> (Arrival, async_channel::Receiver<()>) {
        self.stop_arrival();
        let (stop, stopped) = async_channel::bounded(1);
        let arrival = Arrival {
            opening,
            due: now + ANSWER,
            stop,
        };
        self.arriving.replace(Some(arrival.clone()));
        self.opening.set(Some(opening));
        (arrival, stopped)
    }

    async fn await_arrival(
        &self,
        opening: u64,
        stopped: async_channel::Receiver<()>,
        deadline: impl Future<Output = ()>,
    ) {
        if before(pin!(stopped.recv()), deadline).await.is_none() {
            self.finish(opening, TypingEvent::Refused(opening), Instant::now());
        }
    }

    fn stop_arrival(&self) -> bool {
        let Some(arrival) = self.arriving.take() else {
            return false;
        };
        arrival.stop.close();
        true
    }

    fn discard_unfinished(&self, opening: u64) {
        if self.window_life.get() == Some(opening) {
            self.window_life.set(None);
            self.field.set(None);
            self.window.take().iter().for_each(WindowRef::close);
        }
    }

    fn finish(&self, opening: u64, event: TypingEvent, now: Instant) {
        let Some(arrival) = self.arriving.borrow_mut().take_if(|a| a.opening == opening) else {
            return;
        };
        let activated = event == TypingEvent::Activated(opening) && arrival.live(now);
        arrival.stop.close();
        if activated {
            self.field.get().iter().for_each(ElementRef::focus);
            self.tell(event);
        } else {
            self.discard_unfinished(opening);
            self.tell(TypingEvent::Refused(opening));
        }
    }

    /// Shows the panel at `frame`, in points, for `opening` unless a hide came first: its window
    /// opens the first time, already there and not activated, and moves and shows after. Escape,
    /// losing the focus and the quit close it, so it has no close of its own. No frame refuses the
    /// opening.
    fn open(self: &Rc<Self>, opening: u64, frame: Option<[f32; 4]>) {
        if !self
            .arriving
            .borrow()
            .as_ref()
            .is_some_and(|a| a.opening == opening && a.live(Instant::now()))
        {
            self.finish(opening, TypingEvent::Refused(opening), Instant::now());
            return;
        }
        let Some([x, y, width, height]) = frame else {
            self.finish(opening, TypingEvent::Refused(opening), Instant::now());
            return;
        };
        let reused = self.window.borrow().clone();
        if let Some(window) = reused {
            let mut moved = WindowFrame::default();
            (moved.x, moved.y) = (Some(px(x)), Some(px(y)));
            window.set_bounds(moved);
            window.show();
            if window.state().is_some_and(|state| state.visible) {
                self.activate(opening);
            }
            return;
        }
        let mut attributes = WindowAttributes::default();
        (attributes.frame, attributes.closable) = (Some(WindowFrameStyle::None), Some(false));
        (attributes.resizable, attributes.movable) = (Some(false), Some(false));
        let panel = Rc::clone(self);
        self.window_life.set(Some(opening));
        let opened = open_window(
            window()
                .id("typing")
                .parent("main")
                .kind(WindowKind::Panel)
                .attributes(attributes)
                .default_size(size(px(width), px(height)))
                .default_position(WindowPosition::At(point(px(x), px(y))))
                .content(move || panel.content(opening)),
        );
        match opened {
            Some(window) if self.window_life.get() == Some(opening) => {
                self.window.replace(Some(window));
            }
            Some(stale) => stale.close(),
            None => self.finish(opening, TypingEvent::Refused(opening), Instant::now()),
        }
    }

    /// The panel's content: its marker and its field. Each time Windows shows it, the UI thread
    /// activates it for the opening it serves, and each loss of the focus is told.
    fn content(self: &Rc<Self>, life: u64) -> impl IntoElement + use<> {
        let window = current_window();
        let seen = stored(false);
        let (panel, watched) = (Rc::clone(self), window.clone());
        effect(move || {
            let visible = watched.state().is_some_and(|state| state.visible);
            if !seen.replace(visible)
                && visible
                && panel.window_life.get() == Some(life)
                && let Some(opening) = panel.opening.get()
            {
                panel.activate(opening);
            }
        });
        let panel = Rc::clone(self);
        let told = move |event: fn(u64) -> TypingEvent| {
            if panel.window_life.get() == Some(life)
                && let Some(opening) = panel.opening.get()
            {
                panel.tell(event(opening));
            }
        };
        let panel = Rc::clone(self);
        window.on_focus_change(move |focused| {
            if !focused
                && panel.window_life.get() == Some(life)
                && let Some(opening) = panel.opening.get()
            {
                let panel = Rc::clone(&panel);
                super::ask(
                    move || Some(departure(opening, focus::foreground(), false)),
                    None,
                    panel.root,
                    move |answer| {
                        if let Some(event) = answer.flatten().flatten() {
                            panel.tell(event);
                        }
                    },
                );
            }
        });
        let field = element_ref();
        if self.window_life.get() == Some(life) {
            self.field.set(Some(field));
        }
        // The pin makes the marker under the dock and moves it under the panel on the panel's first
        // frame, which it paints before it reports the first state.
        let adopted = move || JsonValue::Bool(window.state().is_some());
        view()
            .size_full()
            .child(
                native(binding::PANEL_MARKER)
                    .prop(binding::ADOPTED, adopted)
                    .absolute()
                    .w(px(0.0))
                    .h(px(0.0)),
            )
            .child(typing_view::field(field, move || {
                told(TypingEvent::Dismissed);
            }))
    }

    /// Reports the visible window state and asks the UI thread to activate it for `opening`.
    /// The field takes the focus only once the panel is confirmed in
    /// front. A refusal closes the opening, keeping any window mounted by an earlier one.
    fn activate(self: &Rc<Self>, opening: u64) {
        let Some(arrival) = self
            .arriving
            .borrow()
            .as_ref()
            .filter(|a| a.opening == opening)
            .cloned()
        else {
            return;
        };
        if !arrival.live(Instant::now()) {
            self.finish(opening, TypingEvent::Refused(opening), Instant::now());
            return;
        }
        self.tell(TypingEvent::Shown(opening));
        let panel = Rc::clone(self);
        let due = arrival.due;
        let task = move || {
            if arrival.live(Instant::now()) {
                show(opening, focus::activate, focus::foreground)
            } else {
                Some(TypingEvent::Refused(opening))
            }
        };
        super::ask(task, Some(due), self.root, move |answer| {
            let event = answer.flatten().unwrap_or(TypingEvent::Refused(opening));
            if matches!(event, TypingEvent::Activated(_) | TypingEvent::Refused(_)) {
                panel.finish(opening, event, Instant::now());
            }
        });
    }

    /// Tells the pump `event`; a pump that has ended needs nothing.
    fn tell(&self, event: TypingEvent) {
        self.natives.try_send(NativeEvent::Typing(event)).ok();
    }
}

/// The opening the UI thread serves.
#[derive(Clone, Copy, Default)]
struct Serving {
    opening: u64,
    /// Its one activation was tried.
    activated: bool,
    active_window: Option<HWND>,
    /// The window in front before it.
    previous: Option<Foreground>,
}

thread_local! {
    static SERVING: Cell<Option<Serving>> = const { Cell::new(None) };
}

/// Serves `opening` from now, and gives its frame in points against the dock placed at
/// `position` in the primary work area, at the dock's scale; `NotWin32` without the dock to
/// measure, and `None` inside a dock turn, to ask again.
fn frame(opening: u64, position: Position) -> Option<Result<[f32; 4], WindowError>> {
    if dock::busy() {
        return None;
    }
    SERVING.set(Some(Serving {
        opening,
        ..Serving::default()
    }));
    let scale = binding::dock().map_or(Err(WindowError::NotWin32), presence::scale);
    let area = presence::primary_work_area().map_err(WindowError::from);
    let measured = scale.and_then(|scale| Ok((scale, area?)));
    Some(measured.map(|(scale, area)| {
        let layout = position.layout(
            area,
            slot(scale),
            SIZE.map(|side| pixels(side, scale)),
            0,
            scale,
        );
        let points = |pixel: i32| f32::from(i16::try_from(pixel).unwrap_or_default()) / scale;
        layout.panel.map(points)
    }))
}

/// `points` in whole device pixels at `scale`, rounded up.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "a panel's side is a few hundred points"
)]
fn pixels(points: f32, scale: f32) -> i32 {
    (points * scale).ceil() as i32
}

/// Takes the foreground for the visible panel, once for the opening it serves: `Activated` once
/// `front` reads it back in front, else `Refused`, as when its window isn't identified or shown.
/// `Shown`, nothing new, for another opening or one already tried, and `None` inside a dock turn.
fn show(
    opening: u64,
    activate: impl FnOnce(HWND) -> Result<Option<Foreground>, WindowError>,
    front: impl FnOnce() -> HWND,
) -> Option<TypingEvent> {
    if dock::busy() {
        return None;
    }
    let Some(mut serving) = SERVING
        .get()
        .filter(|s| s.opening == opening && !s.activated)
    else {
        return Some(TypingEvent::Shown(opening));
    };
    serving.activated = true;
    SERVING.set(Some(serving));
    let window = binding::panel().filter(|&window| presence::shown(window));
    let activated = window.map(|window| (window, activate(window)));
    let active_window = activated
        .as_ref()
        .and_then(|(window, result)| (result.is_ok() && front() == *window).then_some(*window));
    if SERVING.get().is_some_and(|s| s.opening == opening) {
        serving.previous = activated
            .as_ref()
            .and_then(|(_, activation)| activation.as_ref().ok().copied().flatten());
        serving.active_window = active_window;
        SERVING.set(Some(serving));
    }
    Some(if active_window.is_some() {
        TypingEvent::Activated(opening)
    } else {
        TypingEvent::Refused(opening)
    })
}

#[expect(
    clippy::fn_params_excessive_bools,
    reason = "whether the tray's nested menu loop has returned"
)]
fn departure(opening: u64, front: HWND, menu_closed: bool) -> Option<TypingEvent> {
    let window = SERVING
        .get()
        .filter(|s| s.opening == opening)?
        .active_window?;
    let visible = binding::panel() == Some(window) && presence::shown(window);
    if visible && front == window {
        return None;
    }
    let who = if visible && !menu_closed && focus::process_of(front) == std::process::id() {
        Front::Ours
    } else {
        Front::Other
    };
    Some(TypingEvent::Deactivated(opening, who))
}

pub(super) fn tray_closed() {
    if let Some(serving) = SERVING.get()
        && let Some(event) = departure(serving.opening, focus::foreground(), true)
    {
        binding::tell(NativeEvent::Typing(event));
    }
}

/// Stops serving the hide's opening, giving the foreground back first for its `restore` while the
/// panel still holds it: `Some(true)` then, `Some(false)` for another opening or ask, `None`
/// inside a dock turn.
fn hide(ask: TypingAsk) -> Option<bool> {
    if dock::busy() {
        return None;
    }
    let TypingAsk::Hide { opening, restore } = ask else {
        return Some(false);
    };
    let Some(serving) = SERVING.get().filter(|s| s.opening == opening) else {
        return Some(false);
    };
    SERVING.set(None);
    if restore && let (Some(previous), Some(window)) = (serving.previous, binding::panel()) {
        focus::restore(window, previous);
    }
    Some(true)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::future::{pending, ready};
    use std::task::{Context, Poll, Waker};

    use kumochi_shell_core::presence::exclusion::machine::Slot;
    use kumochi_shell_core::presence::surface::{Outcome, SurfaceId};

    use super::super::binding::tests::{Window, panel_under};
    use super::super::dock::tests::inside;
    use super::*;

    /// A top-level window of the test's thread, 0x0 and shown without activation, as the pin
    /// shows the panel.
    fn shown() -> Window {
        let window = Window::top_level();
        presence::place(window.0, [0, 0, 0, 0]).expect("shown");
        window
    }

    /// An activation that counts its calls and takes nothing.
    fn counted(tries: &Cell<u32>) -> impl Fn(HWND) -> Result<Option<Foreground>, WindowError> {
        move |_| {
            tries.set(tries.get() + 1);
            Ok(None)
        }
    }

    /// Serves `opening`; the tests have no dock to measure.
    fn serve(opening: u64) {
        let frame = frame(opening, Position::Center);
        assert!(matches!(frame, Some(Err(WindowError::NotWin32))), "no dock");
    }

    fn hidden<const RESTORE: bool>(opening: u64) -> Option<bool> {
        hide(TypingAsk::Hide {
            opening,
            restore: RESTORE,
        })
    }

    #[test]
    fn a_window_ref_without_a_show_refuses_once_and_does_not_revive() {
        let (send, reports) = async_channel::unbounded();
        let panel = Panel::new(send, Owner::detached());
        let now = Instant::now();
        let (arrival, stopped) = panel.begin(1, now);
        panel.window_life.set(Some(1));
        // The framework's app-root ref has no platform window and ignores close requests.
        panel
            .window
            .replace(Some(nsh_core::element::desktop::main_window()));
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(
            pin!(panel.await_arrival(1, stopped, ready(()))).poll(&mut cx),
            Poll::Ready(())
        );
        assert!(matches!(
            reports.try_recv(),
            Ok(NativeEvent::Typing(TypingEvent::Refused(1)))
        ));
        assert!(panel.window.borrow().is_none() && panel.window_life.get().is_none());
        assert!(
            !arrival.live(now),
            "even a native call already queued is fenced"
        );
        let (next, cancelled) = panel.begin(2, now);
        panel.open(1, Some([0.; 4]));
        panel.finish(1, TypingEvent::Activated(1), now);
        assert!(reports.is_empty() && next.live(now));
        panel.finish(2, TypingEvent::Activated(2), now);
        assert!(matches!(
            reports.try_recv(),
            Ok(NativeEvent::Typing(TypingEvent::Activated(2)))
        ));
        assert_eq!(
            pin!(panel.await_arrival(2, cancelled, pending())).poll(&mut cx),
            Poll::Ready(())
        );
        assert!(reports.is_empty(), "activation cancelled the timeout");
        let (late, _stopped) = panel.begin(3, now);
        panel.finish(3, TypingEvent::Activated(3), late.due);
        assert!(matches!(
            reports.try_recv(),
            Ok(NativeEvent::Typing(TypingEvent::Refused(3)))
        ));
    }

    #[test]
    fn hiding_or_refusing_a_reopen_keeps_the_mounted_field_and_fences_late_focus() {
        for refused_first in [false, true] {
            let (send, reports) = async_channel::unbounded();
            let panel = Panel::new(send, Owner::detached());
            let now = Instant::now();
            panel.window_life.set(Some(1));
            panel
                .window
                .replace(Some(nsh_core::element::desktop::main_window()));

            let (opening, _stopped) = panel.begin(2, now);
            assert!(opening.live(now));
            if refused_first {
                panel.finish(2, TypingEvent::Refused(2), now);
                assert!(matches!(
                    reports.try_recv(),
                    Ok(NativeEvent::Typing(TypingEvent::Refused(2)))
                ));
            }
            assert!(panel.end_opening(2));
            assert!(
                !opening.live(now),
                "the pending native activation is fenced"
            );

            let (reopened, _reopened_stopped) = panel.begin(3, now);
            panel.finish(2, TypingEvent::Activated(2), now);
            assert!(
                reports.is_empty(),
                "the old activation never focuses the field"
            );
            assert!(reopened.live(now));
            assert_eq!(
                panel.window_life.get(),
                Some(1),
                "draft survives; refused_first={refused_first}"
            );
            assert!(panel.window.borrow().is_some());
        }
    }

    #[test]
    fn tray_departure_rechecks_the_confirmed_panel_not_just_the_process() {
        let (window, proxy) = (shown(), shown());
        let _marker = panel_under(window.0);
        serve(1);
        assert_eq!(
            show(1, |_| Ok(None), || window.0),
            Some(TypingEvent::Activated(1))
        );
        assert_eq!(
            departure(1, proxy.0, false),
            Some(TypingEvent::Deactivated(1, Front::Ours))
        );
        assert_eq!(departure(1, window.0, true), None, "focus restored");
        let left = Some(TypingEvent::Deactivated(1, Front::Other));
        assert_eq!(departure(1, proxy.0, true), left, "the menu is gone");
        assert_eq!(
            departure(1, HWND::default(), true),
            left,
            "null cannot wedge the field"
        );
        presence::hide(window.0).expect("hidden");
        assert_eq!(
            departure(1, window.0, true),
            left,
            "an invisible field is not active"
        );
        assert_eq!(departure(2, proxy.0, true), None, "another opening");
        assert_eq!(hidden::<false>(1), Some(true));
        assert_eq!(departure(1, proxy.0, true), None, "no active field left");
    }

    #[test]
    fn an_opening_activates_once() {
        let window = shown();
        let _marker = panel_under(window.0);
        let tries = Cell::new(0);
        serve(1);
        let activated = Some(TypingEvent::Activated(1));
        assert_eq!(show(1, counted(&tries), || window.0), activated);
        let again = show(1, counted(&tries), || window.0);
        assert_eq!(again, Some(TypingEvent::Shown(1)), "once");
        assert_eq!(tries.get(), 1);
    }

    #[test]
    fn an_activation_that_asks_again_inside_it_is_not_repeated() {
        let window = shown();
        let _marker = panel_under(window.0);
        let tries = Cell::new(0);
        let inner = Cell::new(None);
        serve(1);
        let reentered = |hwnd| {
            inner.set(show(1, counted(&tries), || window.0));
            counted(&tries)(hwnd)
        };
        let activated = Some(TypingEvent::Activated(1));
        assert_eq!(show(1, reentered, || window.0), activated);
        assert_eq!(inner.get(), Some(TypingEvent::Shown(1)), "latched before");
        assert_eq!(tries.get(), 1);
    }

    #[test]
    fn the_field_is_offered_only_once_the_panel_is_read_back_in_front() {
        let window = shown();
        let _marker = panel_under(window.0);
        serve(1);
        let refused = show(1, |_| Ok(None), HWND::default);
        assert_eq!(refused, Some(TypingEvent::Refused(1)), "not in front");
        serve(2);
        let refused = show(2, |_| Err(WindowError::Activate), || window.0);
        assert_eq!(refused, Some(TypingEvent::Refused(2)), "kept out");
        serve(3);
        let activated = show(3, |_| Ok(None), || window.0);
        assert_eq!(activated, Some(TypingEvent::Activated(3)));
    }

    #[test]
    fn an_unidentified_or_hidden_panel_is_refused() {
        let window = Window::top_level();
        let tries = Cell::new(0);
        serve(1);
        let refused = show(1, counted(&tries), || window.0);
        assert_eq!(refused, Some(TypingEvent::Refused(1)), "no marker");
        let _marker = panel_under(window.0);
        serve(2);
        let refused = show(2, counted(&tries), || window.0);
        assert_eq!(refused, Some(TypingEvent::Refused(2)), "not shown");
        assert_eq!(tries.get(), 0, "never activated");
    }

    #[test]
    fn an_older_openings_asks_do_nothing() {
        let window = shown();
        let _marker = panel_under(window.0);
        let tries = Cell::new(0);
        serve(1);
        serve(2);
        let stale = show(1, counted(&tries), || window.0);
        assert_eq!(stale, Some(TypingEvent::Shown(1)));
        assert_eq!(hidden::<true>(1), Some(false));
        assert_eq!(tries.get(), 0, "never activated for the older one");
        let activated = Some(TypingEvent::Activated(2));
        assert_eq!(show(2, counted(&tries), || window.0), activated);
        assert_eq!(hidden::<false>(2), Some(true));
        assert_eq!(hidden::<false>(2), Some(false), "served once");
    }

    #[test]
    fn a_typing_ask_inside_a_dock_turn_waits_for_it() {
        let window = shown();
        let _marker = panel_under(window.0);
        let dock = Window::top_level();
        let surface = SurfaceId {
            slot: Slot::Dock,
            life: 1,
        };
        let turn = inside(surface, dock.0, Outcome::Done, || {
            assert!(frame(1, Position::Center).is_none());
            assert_eq!(show(1, |_| Ok(None), || window.0), None);
            assert_eq!(hidden::<false>(1), None);
        });
        assert_eq!(turn, Outcome::Done);
        serve(1);
        let activated = show(1, |_| Ok(None), || window.0);
        assert_eq!(activated, Some(TypingEvent::Activated(1)));
        assert_eq!(hidden::<false>(1), Some(true));
    }
}
