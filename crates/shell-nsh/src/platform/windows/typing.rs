//! The typing panel: a `Panel` window the root opens at the shell's request, against the placed
//! dock, and reuses for every opening, and on the UI thread, never inside a dock turn, its frame,
//! its one activation per opening and the foreground's return.

use std::cell::{Cell, RefCell};
use std::pin::pin;
use std::rc::Rc;
use std::time::{Duration, Instant};

use async_channel::Sender;
use kumochi_shell_core::platform::presence::focus::{self, Foreground};
use kumochi_shell_core::platform::presence::{self, TrayIcon, TrayMenu, TrayPick, WindowError};
use kumochi_shell_core::presence::geometry::Position;
use kumochi_shell_core::presence::geometry::peek::RoundedRect;
use kumochi_shell_core::presence::wanted::Front;
use nsh_core::JsonValue;
use nsh_core::desktop::{
    WindowAttributes, WindowFrame, WindowKind, WindowPointerEvents, WindowPosition,
};
use nsh_core::element::desktop::{WindowRef, current_window, open_window, window};
use nsh_core::element::{
    ElementRef, IntoElement, Owner, ParentElement, Signal, Styled, effect, element_ref, native,
    point, px, signal, size, stored, view,
};
use windows::Win32::Foundation::HWND;

use super::{binding, dock, typing_view};
use crate::platform::shell::{ANSWER, DockGeometry, NativeEvent, TypingAsk, TypingEvent, before};
use crate::ui::motion::Reveal;

#[expect(
    unsafe_code,
    reason = "installs and reads back the identified panel's Win32 region"
)]
mod shape;
#[expect(
    unsafe_code,
    reason = "classifies the foreground's owner and text-service identity"
)]
mod transient;

#[derive(Clone, Copy, PartialEq)]
struct Placement {
    shape: RoundedRect,
    scale: f32,
}

impl From<DockGeometry> for Placement {
    fn from(g: DockGeometry) -> Self {
        Self {
            shape: g.shapes.panel(),
            scale: g.scale,
        }
    }
}

impl Placement {
    #[expect(
        clippy::cast_precision_loss,
        clippy::as_conversions,
        reason = "NSH takes f32 desktop points; the adapter checks the exact physical result"
    )]
    fn points(self) -> [f32; 4] {
        self.shape.rect.map(|v| v as f32 / self.scale)
    }

    fn place(self, window: &WindowRef) {
        let [x, y, width, height] = self.points();
        window.set_bounds(WindowFrame {
            x: Some(px(x)),
            y: Some(px(y)),
            width: Some(px(width)),
            height: Some(px(height)),
            ..Default::default()
        });
    }
}

fn input_attributes(pointer: WindowPointerEvents) -> WindowAttributes {
    let mut attrs = WindowAttributes::default();
    attrs.focusable = Some(matches!(pointer, WindowPointerEvents::Auto));
    attrs.pointer_events = Some(pointer);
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
    Acquiring,
    Focusing,
    Confirming,
    Refused,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Close {
    Restoring(u64),
    Fading(u64),
    Hiding(u64),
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
    presentation: Option<(Reveal, Signal<Option<u64>>)>,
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

    pub(super) fn new_with_reveal(
        natives: Sender<NativeEvent>,
        root: Owner,
        reveal: Reveal,
    ) -> Rc<Self> {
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
            presentation: reveal.map(|r| (r, signal(None))),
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
            TypingAsk::Hide { opening, .. } => {
                let Some(ask) = self.end_opening(ask) else {
                    return;
                };
                self.closing.set(Some(Close::Restoring(opening)));
                let window = self.window.borrow().clone();
                if let Some(window) = window {
                    let mut passive = WindowAttributes::default();
                    passive.pointer_events = Some(WindowPointerEvents::None);
                    window.set(passive);
                }
                let task = move || hide(ask);
                super::ask(task, None, self.root, move |_| {
                    if panel.closing.get() == Some(Close::Restoring(opening)) {
                        if let Some(field) = panel.field.get() {
                            field.blur();
                        }
                        if panel.admission.get() == Admission::Refused {
                            panel.discard_unfinished(opening);
                        }
                        panel.closing.set(Some(Close::Fading(opening)));
                        panel.hide_if_due();
                    }
                });
            }
        }
    }

    fn end_opening(&self, ask: TypingAsk) -> Option<TypingAsk> {
        let TypingAsk::Hide { opening, restore } = ask else {
            return None;
        };
        if self.opening.get() != Some(opening) {
            return None;
        }
        self.opening.set(None);
        if self.stop_arrival() {
            self.refuse_arrival(opening);
        }
        let restore = restore || self.admission.get() == Admission::Refused;
        Some(TypingAsk::Hide { opening, restore })
    }

    fn begin(&self, opening: u64, now: Instant) -> (Arrival, async_channel::Receiver<()>) {
        self.stop_arrival();
        self.closing.set(None);
        self.placement.set(None);
        self.admission.set(Admission::Placing);
        if let Some((_, shown)) = self.presentation {
            shown.set(None);
        }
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

    fn hide_if_due(self: &Rc<Self>) {
        let Some(Close::Fading(opening)) = self.closing.get() else {
            return;
        };
        let window = self.window.borrow().clone();
        if let Some(window) = window {
            if !self.ended.get()
                && self.admission.get() != Admission::Refused
                && self
                    .presentation
                    .is_some_and(|(r, _)| r.panel_requested() || r.panel_content() > 0.0)
            {
                return;
            }
            window.hide();
        }
        self.closing.set(Some(Close::Hiding(opening)));
        self.confirm_hidden(opening);
    }

    fn confirm_hidden(self: &Rc<Self>, opening: u64) {
        let panel = Rc::clone(self);
        super::ask(
            || Some(binding::panel().map(presence::shown)),
            None,
            self.root,
            move |reply| {
                if panel.closing.get() != Some(Close::Hiding(opening)) {
                    return;
                }
                if reply == Some(Some(Some(false)))
                    || (reply == Some(Some(None)) && panel.window.borrow().is_none())
                {
                    panel.closing.set(None);
                    panel.tell(TypingEvent::Hidden(opening));
                } else if panel.window.borrow().is_some() {
                    panel.discard();
                    panel.confirm_hidden(opening);
                }
            },
        );
    }

    /// Quit skips any decorative withdrawal, including a withdrawal already underway.
    pub(super) fn end(self: &Rc<Self>) {
        self.ended.set(true);
        if let Some(opening) = self.opening.get() {
            self.ask(TypingAsk::Hide {
                opening,
                restore: false,
            });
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
            self.refuse_arrival(opening);
            self.tell(TypingEvent::Refused(opening));
        }
    }

    fn refuse_arrival(&self, opening: u64) {
        // The UI thread may already hold the foreground before the engine receives its reply.
        let stage = self.admission.replace(Admission::Refused);
        if !matches!(
            stage,
            Admission::Acquiring | Admission::Focusing | Admission::Confirming
        ) {
            self.discard_unfinished(opening);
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
            window.set(input_attributes(WindowPointerEvents::None));
            frame.place(&window);
            window.show();
            if window.state().is_some_and(|state| state.visible) {
                self.activate(opening);
            }
            return;
        }
        let mut attributes = typing_view::panel_window_attributes();
        attributes.merge(&input_attributes(WindowPointerEvents::None));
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
        let admitted = Rc::clone(self);
        let presentation = self.presentation;
        view()
            .size_full()
            .child(
                native(binding::PANEL_MARKER)
                    .prop(binding::ADOPTED, adopted)
                    .absolute()
                    .w(px(0.0))
                    .h(px(0.0)),
            )
            .child(
                view()
                    .size_full()
                    .style_with(move |s| {
                        if presentation.is_some_and(|(_, shown)| {
                            shown.get().is_some_and(|id| {
                                admitted.window_life.get() == Some(life)
                                    && (admitted.opening.get() == Some(id)
                                        || admitted.closing.get().is_some())
                            })
                        }) {
                            s.transition_opacity()
                                .duration(crate::ui::motion::LIGHT_MS)
                                .ease_out()
                                .opacity(1.0)
                        } else {
                            s.opacity(0.0)
                        }
                    })
                    .child(
                        view()
                            .size_full()
                            .opacity(move || presentation.map_or(0.0, |(r, _)| r.panel_content()))
                            .child(typing_view::field(
                                field,
                                self.draft.borrow().clone(),
                                move |text| changed.edited(life, text),
                                move || focused.field_focused(life),
                                move || told(TypingEvent::Dismissed),
                            )),
                    ),
            )
    }

    fn edited(&self, life: u64, text: &str) {
        // A composition completed by blur can report its committed text after hide.
        if self.window_life.get() == Some(life) {
            text.clone_into(&mut self.draft.borrow_mut());
        }
    }

    fn field_focused(self: &Rc<Self>, life: u64) {
        if self.window_life.get() != Some(life) || self.admission.get() != Admission::Focusing {
            return;
        }
        let Some(arrival) = self.arriving.borrow().clone() else {
            return;
        };
        self.admission.set(Admission::Confirming);
        let opening = arrival.opening;
        let due = arrival.due;
        let panel = Rc::clone(self);
        super::ask(
            move || Some(arrival.live(Instant::now()) && confirm_field(opening)),
            Some(due),
            self.root,
            move |answer| {
                let event = if answer == Some(Some(true)) {
                    TypingEvent::Activated(opening)
                } else {
                    TypingEvent::Refused(opening)
                };
                panel.finish(opening, event, Instant::now());
            },
        );
    }

    /// A display change moves the already active field once; it never takes foreground again.
    pub(super) fn placed(self: &Rc<Self>, geometry: Option<DockGeometry>) {
        let (Some(opening), Some(old)) = (self.opening.get(), self.placement.get()) else {
            return;
        };
        let placement = geometry
            .filter(|g| g.panel == Some(opening) && g.preview.is_none())
            .map(Placement::from);
        if placement == Some(old) {
            return;
        }
        let Some(place) = placement else {
            self.lost_placement(opening);
            return;
        };
        if self.arriving.borrow().is_some() {
            self.lost_placement(opening);
            return;
        }
        let Some(window) = self.window.borrow().clone() else {
            return;
        };
        self.placement.set(Some(place));
        let mut passive = WindowAttributes::default();
        passive.pointer_events = Some(WindowPointerEvents::None);
        window.set(passive);
        place.place(&window);
        let panel = Rc::clone(self);
        let due = Instant::now() + ANSWER;
        super::ask(
            move || ensure_shape(opening, place, due),
            Some(due),
            self.root,
            move |answer| {
                if panel.opening.get() == Some(opening) && panel.placement.get() == Some(place) {
                    if answer == Some(Some(true)) {
                        window.set(input_attributes(WindowPointerEvents::Auto));
                    } else {
                        panel.lost_placement(opening);
                    }
                }
            },
        );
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
        if self.admission.get() != Admission::Placing {
            return;
        }
        self.admission.set(Admission::Shaping);
        let Some(place) = self.placement.get() else {
            self.finish(opening, TypingEvent::Refused(opening), Instant::now());
            return;
        };
        let panel = Rc::clone(self);
        let due = arrival.due;
        let gate = arrival.clone();
        let node = self.field.get().and_then(|f| f.node());
        super::ask(
            move || {
                if !gate.live(Instant::now()) {
                    return Some(false);
                }
                let shown_in = node.and_then(nsh_platform_windows::element_bounds)?;
                if binding::panel() != Some(shown_in.window) {
                    return None;
                }
                ensure_shape(opening, place, due)
            },
            Some(due),
            self.root,
            move |answer| {
                if !arrival.live(Instant::now()) || answer != Some(Some(true)) {
                    panel.finish(opening, TypingEvent::Refused(opening), Instant::now());
                    return;
                }
                if panel.window.borrow().is_none() {
                    panel.finish(opening, TypingEvent::Refused(opening), Instant::now());
                    return;
                }
                if let Some((_, shown)) = panel.presentation {
                    shown.set(Some(opening));
                }
                panel.tell(TypingEvent::Shown(opening));
                panel.admission.set(Admission::Acquiring);
                panel.take_foreground(arrival);
            },
        );
    }

    fn take_foreground(self: &Rc<Self>, arrival: Arrival) {
        let opening = arrival.opening;
        let due = arrival.due;
        let panel = Rc::clone(self);
        let gate = arrival.clone();
        let task = move || {
            if gate.live(Instant::now()) {
                show(opening, focus::activate, focus::foreground)
            } else {
                Some(TypingEvent::Refused(opening))
            }
        };
        super::ask(task, Some(due), self.root, move |answer| {
            let event = answer.flatten().unwrap_or(TypingEvent::Refused(opening));
            if event == TypingEvent::Activated(opening)
                && arrival.live(Instant::now())
                && panel.opening.get() == Some(opening)
                && let Some(window) = panel.window.borrow().clone()
                && let Some(field) = panel.field.get().filter(|f| f.node().is_some())
            {
                window.set(input_attributes(WindowPointerEvents::Auto));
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
        if self.checking.replace(Some(opening)) == Some(opening) {
            return;
        }
        let panel = Rc::clone(self);
        self.root.run(|| {
            super::spawn(async move {
                let mut previous = None;
                loop {
                    super::timer(Duration::from_millis(80)).await;
                    if panel.opening.get() != Some(opening) || panel.window_life.get().is_none() {
                        break;
                    }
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
                if panel.checking.get() == Some(opening) {
                    panel.checking.set(None);
                }
            });
        });
    }

    /// Tells the pump `event`; a pump that has ended needs nothing.
    fn tell(&self, event: TypingEvent) {
        self.natives.try_send(NativeEvent::Typing(event)).ok();
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Menu {
    #[default]
    Closed,
    Pressed(Instant),
    Open,
}

impl Menu {
    fn keeps_taskbar(self, now: Instant, held_on_icon: impl FnOnce() -> bool) -> bool {
        self == Self::Open || matches!(self, Self::Pressed(until) if now < until) || held_on_icon()
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Claim {
    #[default]
    Ready,
    ChangingForeground,
    Tried,
    FieldConfirmed,
}

/// The opening the UI thread serves.
#[derive(Clone, Copy, Default)]
struct Serving {
    opening: u64,
    claim: Claim,
    active_window: Option<HWND>,
    menu: Menu,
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
    if dock::busy()
        || SERVING
            .get()
            .is_some_and(|s| s.claim == Claim::ChangingForeground || s.active_window.is_some())
    {
        return None;
    }
    SERVING.set(Some(Serving {
        opening,
        ..Serving::default()
    }));
    Some(
        dock::panel_geometry(opening, position)
            .map(Placement::from)
            .ok_or(WindowError::NotWin32),
    )
}

fn ensure_shape(opening: u64, place: Placement, due: Instant) -> Option<bool> {
    if Instant::now() >= due || SERVING.get().is_none_or(|s| s.opening != opening) {
        return Some(false);
    }
    if dock::busy() {
        return None;
    }
    let window = binding::panel()?;
    if !presence::shown(window) || !shape::fits(window, place.shape) || !shape::passive(window) {
        return None;
    }
    Some(shape::install(window, place.shape))
}

fn confirm_field(opening: u64) -> bool {
    let Some(mut s) = SERVING.get().filter(|s| s.opening == opening) else {
        return false;
    };
    if s.return_owner(binding::panel(), focus::foreground())
        .is_none_or(|w| !presence::shown(w))
    {
        return false;
    }
    s.claim = Claim::FieldConfirmed;
    SERVING.set(Some(s));
    true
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
        .filter(|s| s.opening == opening && s.claim == Claim::Ready)
    else {
        return Some(TypingEvent::Shown(opening));
    };
    serving.claim = Claim::ChangingForeground;
    SERVING.set(Some(serving));
    let window =
        binding::panel().filter(|&window| presence::shown(window) && shape::passive(window));
    let activated = window.map(|window| (window, activate(window)));
    let active_window = activated
        .as_ref()
        .and_then(|(window, result)| (result.is_ok() && front() == *window).then_some(*window));
    if let Some(mut serving) = SERVING.get().filter(|s| s.opening == opening) {
        serving.claim = Claim::Tried;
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

fn location(window: HWND, front: HWND, proxy: Option<HWND>, menu: Menu) -> Location {
    if binding::panel() != Some(window) || !presence::shown(window) {
        return Location::Elsewhere(0);
    }
    if front == window {
        return if menu == Menu::Open {
            Location::Transient
        } else {
            Location::Panel
        };
    }
    if front.is_invalid() || focus::process_of(front) == 0 {
        return Location::Unknown;
    }
    if Some(front) == proxy {
        return if menu == Menu::Open {
            Location::Transient
        } else {
            Location::Elsewhere(front.0.addr())
        };
    }
    if transient::taskbar(front) && menu.keeps_taskbar(Instant::now(), super::tray::secondary_held)
    {
        return Location::Transient;
    }
    match transient::owns(window, front) {
        Some(true) => Location::Transient,
        Some(false) => Location::Elsewhere(front.0.addr()),
        None => Location::Unknown,
    }
}

fn departure(opening: u64) -> Option<Location> {
    let serving = SERVING.get().filter(|s| s.opening == opening)?;
    Some(location(
        serving.active_window?,
        focus::foreground(),
        dock::proxy_window(),
        serving.menu,
    ))
}

pub(super) fn tray_pressed() {
    if let Some(mut serving) = SERVING
        .get()
        .filter(|s| s.claim == Claim::FieldConfirmed && s.menu != Menu::Open)
    {
        // Cover release until Explorer delivers WM_CONTEXTMENU; a long hold needs the real button and icon.
        serving.menu = Menu::Pressed(Instant::now() + Duration::from_millis(250));
        SERVING.set(Some(serving));
    }
}

pub(super) fn tray_menu(
    tray: &TrayIcon,
    labels: &TrayMenu<'_>,
    point: [i32; 2],
    proxy_gone: &Cell<bool>,
) -> Result<Option<TrayPick>, WindowError> {
    let Some(mut serving) = SERVING.get() else {
        return tray.menu(labels, point, proxy_gone);
    };
    if serving.menu == Menu::Open || proxy_gone.get() {
        return Ok(None);
    }
    let from = focus::foreground();
    let Some((panel, gone)) = binding::witnessed(binding::Kind::Panel)
        .filter(|(w, _)| serving.owns_menu(*w, from, transient::taskbar) && presence::shown(*w))
    else {
        return tray.menu(labels, point, proxy_gone);
    };
    let opening = serving.opening;
    serving.menu = Menu::Open;
    SERVING.set(Some(serving));
    let answer = tray.panel_menu(labels, point, panel, from, &gone);
    if let Some(mut serving) = SERVING.get().filter(|s| s.opening == opening) {
        serving.menu = Menu::Closed;
        SERVING.set(Some(serving));
    }
    answer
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
    if serving.claim == Claim::ChangingForeground {
        return None;
    }
    if restore
        && let Some(previous) = serving.previous
        && let Some(window) = serving.return_owner(binding::panel(), focus::foreground())
    {
        SERVING.set(Some(Serving {
            claim: Claim::ChangingForeground,
            ..serving
        }));
        focus::restore(window, previous);
    }
    SERVING.set(None);
    Some(true)
}

impl Serving {
    fn owns_menu(self, panel: HWND, from: HWND, taskbar: impl FnOnce(HWND) -> bool) -> bool {
        self.claim == Claim::FieldConfirmed
            && self.active_window == Some(panel)
            && (from == panel || taskbar(from))
    }

    fn return_owner(self, panel: Option<HWND>, front: HWND) -> Option<HWND> {
        self.active_window
            .filter(|window| Some(*window) == panel && *window == front)
    }
}

#[cfg(test)]
mod tests;
