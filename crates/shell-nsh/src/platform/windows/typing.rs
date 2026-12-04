//! The typing panel: a `Panel` window the root opens at the shell's request, against the placed
//! dock, and reuses for every opening, and on the UI thread, never inside a dock turn, its frame,
//! its one activation per opening and the foreground's return.

use std::cell::{Cell, RefCell};
use std::pin::pin;
use std::rc::Rc;
use std::time::{Duration, Instant};

use async_channel::Sender;
use kumochi_shell_core::platform::presence::focus::{self, Foreground};
use kumochi_shell_core::platform::presence::{self, WindowError};
use kumochi_shell_core::presence::geometry::Position;
use kumochi_shell_core::presence::geometry::peek::RoundedRect;
use kumochi_shell_core::presence::wanted::Front;
use nsh_core::JsonValue;
use nsh_core::desktop::WindowFrameStyle;
use nsh_core::desktop::{WindowAttributes, WindowFrame, WindowKind, WindowPointerEvents, WindowPosition};
use nsh_core::element::desktop::{WindowRef, current_window, open_window, window};
use nsh_core::element::{
    ElementRef, IntoElement, Owner, ParentElement, Styled, effect, element_ref, native, point, px,
    size, stored, view,
};
use windows::Win32::Foundation::HWND;

use super::{binding, dock, typing_view};
use crate::platform::shell::{ANSWER, DockGeometry, NativeEvent, TypingAsk, TypingEvent, before};
use crate::ui::motion::Reveal;

#[expect(unsafe_code, reason = "installs and reads back the identified panel's Win32 region")]
mod shape;
#[expect(unsafe_code, reason = "classifies the foreground's owner and text-service identity")]
mod transient;

#[derive(Clone, Copy, PartialEq)]
struct Placement {
    shape: RoundedRect,
    scale: f32,
}

impl From<DockGeometry> for Placement {
    fn from(g: DockGeometry) -> Self {
        Self { shape: g.shapes.panel(), scale: g.scale }
    }
}

impl Placement {
    #[expect(clippy::cast_precision_loss, clippy::as_conversions,
        reason = "NSH takes f32 desktop points; the adapter checks the exact physical result")]
    fn points(self) -> [f32; 4] {
        self.shape.rect.map(|v| v as f32 / self.scale)
    }

    fn place(self, window: &WindowRef) {
        let [x, y, width, height] = self.points();
        window.set_bounds(WindowFrame {
            x: Some(px(x)), y: Some(px(y)), width: Some(px(width)), height: Some(px(height)),
            ..Default::default()
        });
    }
}

fn input_attributes(takes_input: bool) -> WindowAttributes {
    let mut attrs = WindowAttributes::default();
    attrs.focusable = Some(takes_input);
    attrs.pointer_events = Some(if takes_input { WindowPointerEvents::Auto } else { WindowPointerEvents::None });
    attrs
}

#[derive(Clone)]
struct Arrival {
    opening: u64,
    due: Instant,
    stop: Sender<()>,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Admission {
    #[default]
    Placing,
    Shaping,
    Focusing,
    Confirming,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Close {
    Restoring(u64),
    Fading(u64),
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
    reveal: Option<Reveal>,
    draft: RefCell<String>,
    placement: Cell<Option<Placement>>,
    admission: Cell<Admission>,
    closing: Cell<Option<Close>>,
    checking: Cell<Option<u64>>,
    ended: Cell<bool>,
}

impl Panel {
    /// A panel with no window yet, reporting to `natives` from tasks `root` owns.
    #[cfg(test)]
    fn new(natives: Sender<NativeEvent>, root: Owner) -> Rc<Self> {
        Self::make(natives, root, None)
    }

    pub(super) fn new_with_reveal(natives: Sender<NativeEvent>, root: Owner, reveal: Reveal) -> Rc<Self> {
        let panel = Self::make(natives, root, Some(reveal));
        let watched = Rc::clone(&panel);
        effect(move || {
            if !reveal.panel_requested() && reveal.panel_content() <= 0.0 {
                watched.hide_if_due();
            }
        });
        panel
    }

    fn make(natives: Sender<NativeEvent>, root: Owner, reveal: Option<Reveal>) -> Rc<Self> {
        let (window, opening, field) = Default::default();
        Rc::new(Self {
            natives,
            root,
            window,
            opening,
            arriving: RefCell::default(),
            window_life: Cell::default(),
            field,
            reveal,
            draft: RefCell::default(),
            placement: Cell::default(),
            admission: Cell::default(),
            closing: Cell::default(),
            checking: Cell::default(),
            ended: Cell::default(),
        })
    }

    /// Carries out `ask`. A hide forgets the opening at once, so an open or show still on its way
    /// for it does nothing, and the window hides only if no later open took it meanwhile.
    pub(super) fn ask(self: &Rc<Self>, ask: TypingAsk) {
        let panel = Rc::clone(self);
        match ask {
            TypingAsk::Open { opening, position } => {
                if self.ended.get() {
                    return;
                }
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
                self.closing.set(Some(Close::Restoring(opening)));
                let window = self.window.borrow().clone();
                if let Some(window) = window {
                    window.set(input_attributes(false));
                }
                if let Some(field) = self.field.get() {
                    field.blur();
                }
                let task = move || hide(ask);
                super::ask(task, None, self.root, move |_| {
                    if panel.closing.get() == Some(Close::Restoring(opening)) {
                        panel.closing.set(Some(Close::Fading(opening)));
                        panel.hide_if_due();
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
        self.closing.set(None);
        self.placement.set(None);
        self.admission.set(Admission::Placing);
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
            self.discard();
        }
    }

    fn discard(&self) {
        self.window_life.set(None);
        self.field.set(None);
        self.window.take().iter().for_each(WindowRef::close);
    }

    fn hide_if_due(&self) {
        let Some(Close::Fading(opening)) = self.closing.get() else { return };
        let window = self.window.borrow().clone();
        if let Some(window) = window {
            if !self.ended.get() && self.reveal.is_some_and(|r| r.panel_requested() || r.panel_content() > 0.0) {
                return;
            }
            window.hide();
            if window.state().is_none_or(|s| s.visible) { return; }
        }
        self.hidden(opening);
    }

    fn hidden(&self, opening: u64) {
        if self.closing.get() == Some(Close::Fading(opening)) {
            self.closing.set(None);
            self.tell(TypingEvent::Hidden(opening));
        }
    }

    /// Quit skips any decorative withdrawal, including a withdrawal already underway.
    pub(super) fn end(self: &Rc<Self>) {
        self.ended.set(true);
        if let Some(opening) = self.opening.get() {
            self.ask(TypingAsk::Hide { opening, restore: false });
        } else {
            self.hide_if_due();
        }
    }

    fn finish(&self, opening: u64, event: TypingEvent, now: Instant) {
        let Some(arrival) = self.arriving.borrow_mut().take_if(|a| a.opening == opening) else {
            return;
        };
        let activated = event == TypingEvent::Activated(opening) && arrival.live(now);
        arrival.stop.close();
        if activated {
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
    fn open(self: &Rc<Self>, opening: u64, frame: Option<Placement>) {
        if !self
            .arriving
            .borrow()
            .as_ref()
            .is_some_and(|a| a.opening == opening && a.live(Instant::now()))
        {
            self.finish(opening, TypingEvent::Refused(opening), Instant::now());
            return;
        }
        let Some(frame) = frame else {
            self.finish(opening, TypingEvent::Refused(opening), Instant::now());
            return;
        };
        self.placement.set(Some(frame));
        let [x, y, width, height] = frame.points();
        let reused = self.window.borrow().clone();
        if let Some(window) = reused {
            window.set(input_attributes(false));
            frame.place(&window);
            window.show();
            if window.state().is_some_and(|state| state.visible) {
                self.activate(opening);
            }
            return;
        }
        let mut attributes = input_attributes(false);
        attributes.transparent = Some(true);
        attributes.shadow = Some(false);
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
            let was_visible = seen.replace(visible);
            if was_visible && !visible && panel.window_life.get() == Some(life)
                && let Some(Close::Fading(opening)) = panel.closing.get() {
                panel.hidden(opening);
            }
            if !was_visible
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
                panel.check_departure(opening);
            }
        });
        let field = element_ref();
        if self.window_life.get() == Some(life) {
            self.field.set(Some(field));
        }
        // The pin makes the marker under the dock and moves it under the panel on the panel's first
        // frame, which it paints before it reports the first state.
        let adopted = move || JsonValue::Bool(window.state().is_some());
        let changed = Rc::clone(self);
        let focused = Rc::clone(self);
        let reveal = self.reveal;
        view()
            .size_full()
            .child(
                native(binding::PANEL_MARKER)
                    .prop(binding::ADOPTED, adopted)
                    .absolute()
                    .w(px(0.0))
                    .h(px(0.0)),
            )
            .child(view().size_full().opacity(move || reveal.map_or(1.0, |r| r.panel_content())).child(
                typing_view::field(field, self.draft.borrow().clone(),
                    move |text| changed.edited(life, text),
                    move || focused.field_focused(life),
                    move || told(TypingEvent::Dismissed)),
            ))
    }

    fn edited(&self, life: u64, text: &str) {
        if self.window_life.get() == Some(life) && (self.opening.get().is_some() || self.closing.get().is_some()) {
            text.clone_into(&mut self.draft.borrow_mut());
        }
    }

    fn field_focused(self: &Rc<Self>, life: u64) {
        if self.window_life.get() != Some(life) || self.admission.get() != Admission::Focusing { return; }
        let Some(arrival) = self.arriving.borrow().clone() else { return };
        self.admission.set(Admission::Confirming);
        let opening = arrival.opening;
        let due = arrival.due;
        let panel = Rc::clone(self);
        super::ask(move || Some(arrival.live(Instant::now()) && is_active(opening)), Some(due), self.root, move |answer| {
            let event = if answer == Some(Some(true)) {
                TypingEvent::Activated(opening)
            } else {
                TypingEvent::Refused(opening)
            };
            panel.finish(opening, event, Instant::now());
        });
    }

    /// A display change moves the already active field once; it never takes foreground again.
    pub(super) fn placed(self: &Rc<Self>, geometry: Option<DockGeometry>) {
        let (Some(opening), Some(old)) = (self.opening.get(), self.placement.get()) else { return };
        let placement = geometry.filter(|g| g.panel == Some(opening) && g.preview.is_none()).map(Placement::from);
        if placement == Some(old) { return; }
        let Some(place) = placement else { self.lost_placement(opening); return };
        if self.arriving.borrow().is_some() { self.lost_placement(opening); return; }
        let Some(window) = self.window.borrow().clone() else { return };
        self.placement.set(Some(place));
        let mut passive = WindowAttributes::default();
        passive.pointer_events = Some(WindowPointerEvents::None);
        window.set(passive);
        place.place(&window);
        let panel = Rc::clone(self);
        let due = Instant::now() + ANSWER;
        super::ask(move || ensure_shape(opening, place, due), Some(due), self.root, move |answer| {
            if panel.opening.get() == Some(opening) && panel.placement.get() == Some(place) {
                if answer == Some(Some(true)) {
                    window.set(input_attributes(true));
                } else {
                    panel.lost_placement(opening);
                }
            }
        });
    }

    fn lost_placement(&self, opening: u64) {
        if self.arriving.borrow().is_some() {
            self.finish(opening, TypingEvent::Refused(opening), Instant::now());
        } else {
            self.discard();
            self.tell(TypingEvent::Deactivated(opening, Front::Other));
        }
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
        if self.admission.get() != Admission::Placing { return; }
        self.admission.set(Admission::Shaping);
        let Some(place) = self.placement.get() else {
            self.finish(opening, TypingEvent::Refused(opening), Instant::now());
            return;
        };
        let panel = Rc::clone(self);
        let due = arrival.due;
        let gate = arrival.clone();
        let node = self.field.get().and_then(|f| f.node());
        super::ask(move || {
            if !gate.live(Instant::now()) { return Some(false); }
            let shown_in = node.and_then(nsh_platform_windows::element_bounds)?;
            if binding::panel() != Some(shown_in.window) { return None; }
            ensure_shape(opening, place, due)
        }, Some(due), self.root, move |answer| {
            if !arrival.live(Instant::now()) || answer != Some(Some(true)) {
                panel.finish(opening, TypingEvent::Refused(opening), Instant::now());
                return;
            }
            let Some(window) = panel.window.borrow().clone() else {
                panel.finish(opening, TypingEvent::Refused(opening), Instant::now());
                return;
            };
            panel.tell(TypingEvent::Shown(opening));
            window.set(input_attributes(true));
            panel.take_foreground(arrival);
        });
    }

    fn take_foreground(self: &Rc<Self>, arrival: Arrival) {
        let opening = arrival.opening;
        let due = arrival.due;
        let panel = Rc::clone(self);
        let task = move || {
            if arrival.live(Instant::now()) {
                show(opening, focus::activate, focus::foreground)
            } else {
                Some(TypingEvent::Refused(opening))
            }
        };
        super::ask(task, Some(due), self.root, move |answer| {
            let event = answer.flatten().unwrap_or(TypingEvent::Refused(opening));
            if event == TypingEvent::Activated(opening) && panel.opening.get() == Some(opening)
                && let Some(field) = panel.field.get().filter(|f| f.node().is_some()) {
                panel.admission.set(Admission::Focusing);
                field.blur();
                field.focus();
            } else if event != TypingEvent::Shown(opening) {
                panel.finish(opening, TypingEvent::Refused(opening), Instant::now());
            }
        });
    }

    /// Watch only a lost opening, until it returns or the same external window stays in front.
    fn check_departure(self: &Rc<Self>, opening: u64) {
        if self.checking.replace(Some(opening)) == Some(opening) { return; }
        let panel = Rc::clone(self);
        self.root.run(|| {
            super::spawn(async move {
                let mut previous = None;
                loop {
                    super::timer(Duration::from_millis(80)).await;
                    if panel.opening.get() != Some(opening) || panel.window_life.get().is_none() { break; }
                    let found = super::run_on_main_thread(move || departure(opening)).await;
                    match found {
                        Ok(Some(Location::Elsewhere(hwnd))) if previous == Some(hwnd) => {
                            if panel.opening.get() == Some(opening) {
                                panel.tell(TypingEvent::Deactivated(opening, Front::Other));
                            }
                            break;
                        }
                        Ok(Some(Location::Elsewhere(hwnd))) => previous = Some(hwnd),
                        Ok(Some(Location::Transient | Location::Unknown)) => previous = None,
                        _ => break,
                    }
                }
                if panel.checking.get() == Some(opening) { panel.checking.set(None); }
            });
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
    menu_closed: bool,
    /// The window in front before it.
    previous: Option<Foreground>,
}

thread_local! {
    static SERVING: Cell<Option<Serving>> = const { Cell::new(None) };
}

/// Serves `opening` from now, and gives its frame in points against the dock placed at
/// `position` in the primary work area, at the dock's scale; `NotWin32` without the dock to
/// measure, and `None` inside a dock turn, to ask again.
fn frame(opening: u64, position: Position) -> Option<Result<Placement, WindowError>> {
    if dock::busy() { return None; }
    SERVING.set(Some(Serving { opening, ..Serving::default() }));
    Some(dock::panel_geometry(opening, position).map(Placement::from).ok_or(WindowError::NotWin32))
}

fn ensure_shape(opening: u64, place: Placement, due: Instant) -> Option<bool> {
    if Instant::now() >= due || !SERVING.get().is_some_and(|s| s.opening == opening) { return Some(false); }
    if dock::busy() { return None; }
    let window = binding::panel()?;
    if !presence::shown(window) || !shape::fits(window, place.shape) || !shape::passive(window) { return None; }
    Some(shape::install(window, place.shape))
}

fn is_active(opening: u64) -> bool {
    SERVING.get().filter(|s| s.opening == opening)
        .and_then(|s| s.active_window).is_some_and(|window|
            binding::panel() == Some(window) && presence::shown(window) && window == focus::foreground())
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Location {
    Panel,
    Transient,
    Unknown,
    Elsewhere(usize),
}

fn location(window: HWND, front: HWND, proxy: Option<HWND>, menu_closed: bool) -> Location {
    if binding::panel() != Some(window) || !presence::shown(window) {
        return Location::Elsewhere(0);
    }
    if front == window { return Location::Panel; }
    if front.is_invalid() || focus::process_of(front) == 0 { return Location::Unknown; }
    if transient::owns(window, front) || (!menu_closed && Some(front) == proxy) {
        return Location::Transient;
    }
    Location::Elsewhere(front.0.addr())
}

fn departure(opening: u64) -> Option<Location> {
    let serving = SERVING.get().filter(|s| s.opening == opening)?;
    Some(location(serving.active_window?, focus::foreground(), dock::proxy_window(), serving.menu_closed))
}

pub(super) fn tray_closed() {
    if let Some(mut serving) = SERVING.get() {
        serving.menu_closed = true;
        SERVING.set(Some(serving));
    }
}

pub(super) fn tray_opened() {
    if let Some(mut serving) = SERVING.get() {
        serving.menu_closed = false;
        SERVING.set(Some(serving));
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
        panel.open(1, None);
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
        let (window, proxy, unrelated) = (shown(), shown(), shown());
        let _marker = panel_under(window.0);
        let at = |front, closed| location(window.0, front, Some(proxy.0), closed);
        assert_eq!(at(window.0, true), Location::Panel, "focus restored");
        assert_eq!(at(proxy.0, false), Location::Transient, "tray menu");
        assert_eq!(at(proxy.0, true), Location::Elsewhere(proxy.0.0.addr()), "menu gone");
        assert_eq!(at(unrelated.0, false), Location::Elsewhere(unrelated.0.0.addr()), "same PID alone isn't ownership");
        assert_eq!(at(HWND::default(), true), Location::Unknown, "null is not a departure");
        presence::hide(window.0).expect("hidden");
        assert_eq!(at(window.0, true), Location::Elsewhere(0), "an invisible field isn't active");
        serve(1);
        assert_eq!(departure(2), None, "another opening");
        assert_eq!(hidden::<false>(1), Some(true));
        assert_eq!(departure(1), None, "retired");
    }

    #[test]
    fn a_discarded_fields_late_edit_cannot_overwrite_the_root_draft() {
        let (send, _) = async_channel::unbounded();
        let panel = Panel::new(send, Owner::detached());
        panel.opening.set(Some(1));
        panel.window_life.set(Some(1));
        panel.edited(1, "draft");
        panel.discard();
        panel.edited(1, "retired");
        panel.window_life.set(Some(2));
        panel.edited(1, "stale");
        assert_eq!(*panel.draft.borrow(), "draft");
        panel.edited(2, "");
        assert!(panel.draft.borrow().is_empty(), "clearing the draft is also an edit");
    }

    #[test]
    fn the_window_must_match_its_whole_physical_shape() {
        let window = Window::top_level();
        let shape = RoundedRect { rect: [100, 100, 100, 60], radius: 16.0 };
        presence::place(window.0, shape.rect).expect("shown");
        assert!(shape::install(window.0, shape));
        let wider = RoundedRect { rect: [100, 100, 101, 60], ..shape };
        assert!(!shape::fits(window.0, wider));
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
