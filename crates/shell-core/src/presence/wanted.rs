//! What the dock wants: the one writer of which surface should be open, what holds the peek and
//! which surface is live. Each native window's owner confirms what it shows as events carrying
//! the opening or generation it was asked for, so nothing here claims anything is on screen. It
//! owns no handle and does no I/O; `step` works only on inline state.

use std::time::{Duration, Instant};

use super::geometry::peek::Visibility;

const LEAVE_GRACE: Duration = Duration::from_millis(260);
const BAR_TAP_LINGER: Duration = Duration::from_secs(6);
const SPOKEN_LINGER: Duration = Duration::from_millis(1500);
const FAILED_LINGER: Duration = Duration::from_secs(6);
/// A tray click this soon after a departure closed the panel is that same gesture.
const TRAY_JOIN: Duration = Duration::from_millis(250);

/// What can hold the peek open. None makes a request to type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeekEvent {
    /// The pointer entered the dock's owned rows (the corridor counts while open).
    HoverEntered,
    HoverLeft,
    /// A touch or pen tap on the bar shows the peek as a hover would, with a deadline.
    BarTapped,
    /// A newly observed failure, including a failed link with no voice turn.
    Failed(Instant),
    /// A voice turn began with its hold.
    TurnBegan,
    /// The voice turn ended: after Kumo's speech, on a failure, or with nothing to read.
    TurnEnded(Ending),
}

/// How a voice turn ended, which decides how long its words stay readable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Spoken,
    Failed,
    /// Cancelled or refused before anything was said.
    Dropped,
}

/// What holds the peek open. This is intent, not a native visibility receipt. Every holder only
/// extends the one deadline, so no deadline ever shortens another.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PeekHolders {
    hovered: bool,
    turn: bool,
    keep_open_until: Option<Instant>,
}

impl PeekHolders {
    /// Applies one holder event at `now`. Repeating a level (a turn begun or dropped) changes
    /// nothing.
    fn update(&mut self, event: PeekEvent, now: Instant) {
        let mut linger = |at: Instant, duration| {
            self.keep_open_until = self.keep_open_until.max(at.checked_add(duration));
        };
        match event {
            PeekEvent::HoverEntered => self.hovered = true,
            PeekEvent::HoverLeft if self.hovered => {
                self.hovered = false;
                linger(now, LEAVE_GRACE);
            }
            PeekEvent::BarTapped => linger(now, BAR_TAP_LINGER),
            PeekEvent::Failed(at) => linger(at, FAILED_LINGER),
            PeekEvent::TurnBegan => self.turn = true,
            PeekEvent::TurnEnded(ending) if self.turn => {
                self.turn = false;
                match ending {
                    Ending::Spoken => linger(now, SPOKEN_LINGER),
                    Ending::Failed => linger(now, FAILED_LINGER),
                    Ending::Dropped => {}
                }
            }
            PeekEvent::HoverLeft | PeekEvent::TurnEnded(_) => {}
        }
    }

    /// The next instant when the peek can close without an input event.
    fn deadline(&self, now: Instant) -> Option<Instant> {
        if self.hovered || self.turn {
            None
        } else {
            self.keep_open_until.filter(|&end| end > now)
        }
    }

    fn visibility(&self, now: Instant) -> Visibility {
        if self.hovered || self.turn || self.deadline(now).is_some() {
            Visibility::Open
        } else {
            Visibility::Rest
        }
    }

    /// The dock stopped owning pixels: the pointer and every deadline go, a voice turn stays.
    fn release_pointer(&mut self) {
        *self = Self {
            turn: self.turn,
            ..Self::default()
        };
    }
}

/// One opening of the panel's native window; only `Surfaces` issues them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opening(u64);

impl Opening {
    /// The ticket carried back unchanged by the native field.
    pub fn id(self) -> u64 {
        self.0
    }
}

/// One generation of the window; only `Surfaces` issues them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Generation(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Chat,
    Tasks,
    Settings,
}

/// Who made a request to type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asker {
    Peek,
    DoubleTap,
    /// The tray's icon or its Open command.
    Tray,
    /// The window's "Back to the dock".
    BackToDock,
}

impl Asker {
    /// Only an explicit field opener can give the keyboard back on Esc.
    fn restores(self) -> bool {
        matches!(self, Self::Peek | Self::DoubleTap)
    }
}

/// A request to type: where the panel lands and who asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ask {
    pub tab: Tab,
    pub from: Asker,
}

/// Which surface should be open. The peek is drawn on `Dock` and on a minimized `Window`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Dock,
    Panel(Ask),
    Window { minimized: bool },
}

/// The one surface that may paint Kumo and accept draft edits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Live {
    #[default]
    Dock,
    Window,
}

/// What the dock wants after the last step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wanted {
    pub surface: Surface,
    /// `None`: the dock owns no pixel and draws no bar.
    pub peek: Option<Visibility>,
    pub live: Live,
}

/// The panel window's report on one opening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelReport {
    Shown,
    /// Windows reads it back in front.
    Activated,
    /// It couldn't be shown or activated: the step answers with its hide.
    Refused,
    /// Esc in its field, after `escape::decide` chose to dismiss.
    Dismissed,
    /// The foreground moved, once the activation change settled.
    Left(Front),
}

/// Who has the foreground after the panel lost it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Front {
    /// Kumochi's own menu, dialog or window: not a departure.
    Ours,
    Other,
}

/// The window's report on one generation, in the order its owner saw them: a restore's
/// `Shown` follows its `Minimized`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowReport {
    /// Shown, or restored, and in front.
    Shown,
    Minimized,
    Closed,
}

/// The primary display's fullscreen state. `Unknown` counts as `Clear`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Primary {
    Fullscreen,
    Clear,
    Unknown,
}

/// Whether the native dock can currently draw the wanted peek.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DockState {
    Gone,
    Dragging,
    #[default]
    Placed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Dock(DockState),
    Peek(PeekEvent),
    /// A click inside the open peek: a request to type.
    PeekClicked,
    /// The shortcut's double tap: a request to type.
    DoubleTap,
    /// The tray's icon: a request to type, or the panel's toggle.
    TrayClicked,
    /// The tray menu's Open command: a request to type, never a toggle.
    TrayOpen,
    OpenWindow(Tab),
    /// The window's "Back to the dock": a request to type into the docked panel.
    BackToDock(Tab),
    Panel(Opening, PanelReport),
    Window(Generation, WindowReport),
    Fullscreen(Primary),
    /// A deadline the host scheduled came, or any later instant.
    Tick,
}

/// What a step asks of the host. A hide names the opening it is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    AskPanel {
        opening: Opening,
        ask: Ask,
    },
    HidePanel {
        opening: Opening,
        restore: bool,
    },
    /// Show, restore or raise the window on `tab`.
    ShowWindow {
        generation: Generation,
        tab: Tab,
    },
    HideWindow(Generation),
    /// When to send the next `Tick`.
    Wake(Instant),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Asked,
    Shown,
    Activated,
}

#[derive(Clone, Copy, Debug)]
struct Panel {
    opening: Opening,
    ask: Ask,
    stage: Stage,
}

/// A request is not evidence that a window exists for capture exclusion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelStatus {
    /// The one ticket whose reports can change this panel.
    pub opening: Opening,
    /// A native show has been confirmed, whether or not activation finished.
    pub shown: bool,
}

#[derive(Clone, Copy, Debug)]
struct Window {
    generation: Generation,
    shown: bool,
    minimized: bool,
}

/// Which surfaces exist and which way a handover runs; the live one follows from it.
#[derive(Clone, Copy, Debug, Default)]
enum Open {
    #[default]
    Dock,
    /// The docked panel, asked from the dock or live.
    Panel(Panel),
    /// The window, asked from the dock or shown.
    Window(Window),
    /// The live panel while the window that replaces it arrives.
    PopOut(Panel, Window),
    /// The live window while the docked panel that replaces it arrives.
    BackToDock(Window, Panel),
}

/// The dock's wanted state, held by the pump. One change is in flight at a time: the window asked
/// for while a panel arrives waits for its activation, and any other request during a change
/// is dropped. Each native owner ends every new arrival with a terminal report from its own
/// deadline: `Activated` or `Refused` for a panel; `Shown` or `Closed` for a window, or
/// `Minimized` for one asked from the dock.
#[derive(Debug, Default)]
pub struct Surfaces {
    dock: DockState,
    peek: PeekHolders,
    /// The holders' visibility at the last step.
    open_peek: bool,
    open: Open,
    fullscreen: bool,
    openings: u64,
    generations: u64,
    /// When a departure last closed the panel, for the tray click of the same gesture.
    departed: Option<Instant>,
    /// The deadline the host was last told to wake at.
    wake: Option<Instant>,
    /// The window asked for while a panel arrives: it waits for that panel's activation.
    pending_window: Option<Tab>,
}

/// A hide that gives the foreground back to no one; only Esc restores.
fn hide(opening: Opening) -> Effect {
    Effect::HidePanel {
        opening,
        restore: false,
    }
}

impl Surfaces {
    /// A host awaiting its first native dock placement.
    pub fn unplaced() -> Self {
        Self {
            dock: DockState::Gone,
            ..Self::default()
        }
    }

    /// The native field whose opening still belongs to this host.
    pub fn panel(&self) -> Option<PanelStatus> {
        let panel = match self.open {
            Open::Panel(panel) | Open::PopOut(panel, _) | Open::BackToDock(_, panel) => panel,
            Open::Dock | Open::Window(_) => return None,
        };
        Some(PanelStatus {
            opening: panel.opening,
            shown: panel.stage != Stage::Asked,
        })
    }

    /// Applies one event at `now`: at most one request to a native window's owner, the window
    /// that waited for a panel's activation, and one wake, in a fixed array of `Copy` values, so
    /// a step allocates nothing.
    pub fn step(&mut self, now: Instant, event: Event) -> [Option<Effect>; 3] {
        let native = match event {
            Event::Dock(dock) => {
                match dock {
                    DockState::Dragging => self.peek.hovered = false,
                    DockState::Gone if self.dock != DockState::Gone => self.peek.release_pointer(),
                    DockState::Gone | DockState::Placed => {}
                }
                self.dock = dock;
                None
            }
            Event::Peek(PeekEvent::HoverEntered | PeekEvent::BarTapped)
                if self.covered() || self.dock != DockState::Placed =>
            {
                None
            }
            Event::Peek(event) => {
                self.peek.update(event, now);
                None
            }
            Event::PeekClicked
                if !self.covered()
                    && self.dock == DockState::Placed
                    && self.peek.visibility(now) == Visibility::Open =>
            {
                self.ask(Tab::Chat, Asker::Peek)
            }
            Event::DoubleTap if !self.fullscreen && self.dock != DockState::Dragging => {
                self.ask(Tab::Chat, Asker::DoubleTap)
            }
            Event::PeekClicked | Event::DoubleTap | Event::Tick => None,
            Event::TrayClicked => self.tray(now),
            Event::TrayOpen => {
                self.departed = None;
                self.ask(Tab::Chat, Asker::Tray)
            }
            Event::OpenWindow(tab) => self.open_window(tab),
            Event::BackToDock(tab) => match self.open {
                Open::Window(window) if window.shown && !window.minimized => {
                    let (panel, ask) = self.new_panel(tab, Asker::BackToDock);
                    self.open = Open::BackToDock(window, panel);
                    Some(ask)
                }
                _ => None,
            },
            Event::Panel(opening, report) => self.panel_report(opening, report, now),
            Event::Window(generation, report) => self.window_report(generation, report),
            Event::Fullscreen(primary) => {
                let fullscreen = primary == Primary::Fullscreen;
                // Entering or leaving, the bar starts at rest; only a turn still running holds it.
                if fullscreen != self.fullscreen {
                    self.peek.release_pointer();
                }
                self.fullscreen = fullscreen;
                if fullscreen {
                    self.take_panel().map(hide)
                } else {
                    None
                }
            }
        };
        let waited = match self.open {
            Open::Panel(panel) if panel.stage == Stage::Activated => self
                .pending_window
                .take()
                .and_then(|tab| self.open_window(tab)),
            Open::Panel(_) | Open::BackToDock(..) => None,
            Open::Dock | Open::Window(_) | Open::PopOut(..) => {
                self.pending_window = None;
                None
            }
        };
        self.open_peek = self.peek.visibility(now) == Visibility::Open;
        let due = self
            .peek
            .deadline(now)
            .filter(|_| self.dock != DockState::Gone);
        let wake = due.filter(|_| due != self.wake).map(Effect::Wake);
        self.wake = due;
        [native, waited, wake]
    }

    pub fn wanted(&self) -> Wanted {
        let (surface, live) = match self.open {
            Open::Dock => (Surface::Dock, Live::Dock),
            Open::Panel(panel) => (Surface::Panel(panel.ask), Live::Dock),
            Open::PopOut(_, window) => (
                Surface::Window {
                    minimized: window.minimized,
                },
                Live::Dock,
            ),
            Open::BackToDock(_, panel) => (Surface::Panel(panel.ask), Live::Window),
            Open::Window(window) => (
                Surface::Window {
                    minimized: window.minimized,
                },
                if window.shown && !window.minimized {
                    Live::Window
                } else {
                    Live::Dock
                },
            ),
        };
        let visibility = if self.open_peek && self.dock == DockState::Placed {
            Visibility::Open
        } else {
            Visibility::Rest
        };
        let peek = (!self.covered() && self.dock != DockState::Gone).then_some(visibility);
        Wanted {
            surface,
            peek,
            live,
        }
    }

    /// A shown panel, a shown window or a fullscreen app leaves the dock no pixel.
    fn covered(&self) -> bool {
        let window = |window: Window| window.shown && !window.minimized;
        self.fullscreen
            || match self.open {
                Open::Dock => false,
                Open::Panel(panel) => panel.stage != Stage::Asked,
                Open::Window(shown) => window(shown),
                Open::PopOut(..) | Open::BackToDock(..) => true,
            }
    }

    /// A request to type: a window that exists takes it instead, and nothing starts while a
    /// panel is asked or a handover runs.
    fn ask(&mut self, tab: Tab, from: Asker) -> Option<Effect> {
        match self.open {
            Open::Dock if self.fullscreen => None,
            Open::Dock => {
                let (panel, ask) = self.new_panel(tab, from);
                self.open = Open::Panel(panel);
                Some(ask)
            }
            Open::Window(window) if window.shown => Some(Effect::ShowWindow {
                generation: window.generation,
                tab,
            }),
            Open::Window(_) | Open::Panel(_) | Open::PopOut(..) | Open::BackToDock(..) => None,
        }
    }

    fn new_panel(&mut self, tab: Tab, from: Asker) -> (Panel, Effect) {
        self.openings = self.openings.wrapping_add(1);
        let (opening, ask) = (Opening(self.openings), Ask { tab, from });
        let panel = Panel {
            opening,
            ask,
            stage: Stage::Asked,
        };
        (panel, Effect::AskPanel { opening, ask })
    }

    fn open_window(&mut self, tab: Tab) -> Option<Effect> {
        let window = |generation| Window {
            generation,
            shown: false,
            minimized: false,
        };
        let generation = match self.open {
            Open::Window(window) if window.shown => window.generation,
            Open::Window(_) | Open::PopOut(..) => return None,
            Open::BackToDock(..) => {
                self.pending_window = Some(tab);
                return None;
            }
            Open::Panel(panel) if panel.stage != Stage::Activated => {
                self.pending_window = Some(tab);
                return None;
            }
            Open::Dock | Open::Panel(_) => {
                self.generations = self.generations.wrapping_add(1);
                Generation(self.generations)
            }
        };
        match self.open {
            Open::Dock => self.open = Open::Window(window(generation)),
            Open::Panel(panel) => self.open = Open::PopOut(panel, window(generation)),
            _ => {}
        }
        Some(Effect::ShowWindow { generation, tab })
    }

    /// Ends whichever panel exists, keeping the window it shares a handover with.
    fn take_panel(&mut self) -> Option<Opening> {
        let (rest, panel) = match self.open {
            Open::Panel(panel) => (Open::Dock, panel),
            Open::PopOut(panel, window) | Open::BackToDock(window, panel) => {
                (Open::Window(window), panel)
            }
            Open::Dock | Open::Window(_) => return None,
        };
        self.open = rest;
        Some(panel.opening)
    }

    /// The icon's toggle: the click that a departure just answered is consumed.
    fn tray(&mut self, now: Instant) -> Option<Effect> {
        if self
            .departed
            .take()
            .is_some_and(|at| now.saturating_duration_since(at) < TRAY_JOIN)
        {
            return None;
        }
        if matches!(self.wanted().surface, Surface::Panel(_)) {
            return self.take_panel().map(hide);
        }
        self.ask(Tab::Chat, Asker::Tray)
    }

    /// Only the current opening's reports count, each in its stage. The arriving panel's
    /// activation is the handover from a live window.
    fn panel_report(
        &mut self,
        opening: Opening,
        report: PanelReport,
        now: Instant,
    ) -> Option<Effect> {
        let panel = match &mut self.open {
            Open::Panel(panel) | Open::PopOut(panel, _) | Open::BackToDock(_, panel) => panel,
            Open::Dock | Open::Window(_) => return None,
        };
        if panel.opening != opening {
            return None;
        }
        match (report, panel.stage) {
            (PanelReport::Shown, Stage::Asked) => {
                panel.stage = Stage::Shown;
                self.peek.release_pointer();
                None
            }
            (PanelReport::Activated, Stage::Shown) => {
                panel.stage = Stage::Activated;
                let Open::BackToDock(window, panel) = self.open else {
                    return None;
                };
                self.open = Open::Panel(panel);
                Some(Effect::HideWindow(window.generation))
            }
            (PanelReport::Refused, _) => self.take_panel().map(hide),
            (PanelReport::Dismissed, Stage::Shown | Stage::Activated) => {
                let restore = panel.ask.from.restores();
                self.take_panel()
                    .map(|opening| Effect::HidePanel { opening, restore })
            }
            (PanelReport::Left(Front::Other), Stage::Activated) => {
                self.departed = Some(now);
                self.take_panel().map(hide)
            }
            _ => None,
        }
    }

    /// Only the current generation's reports count. The arriving window's `Shown` is the
    /// handover from a live panel; one minimized or closed before it never arrived.
    fn window_report(&mut self, generation: Generation, report: WindowReport) -> Option<Effect> {
        let window = match self.open {
            Open::Window(window) | Open::PopOut(_, window) | Open::BackToDock(window, _) => window,
            Open::Dock | Open::Panel(_) => return None,
        };
        if window.generation != generation {
            return None;
        }
        let shown = Window {
            shown: true,
            minimized: false,
            ..window
        };
        match (report, self.open) {
            (WindowReport::Shown, Open::Window(_)) if !window.shown || window.minimized => {
                self.peek.release_pointer();
                self.open = Open::Window(shown);
                None
            }
            (WindowReport::Shown, Open::PopOut(panel, _)) => {
                self.peek.release_pointer();
                self.open = Open::Window(shown);
                Some(hide(panel.opening))
            }
            (WindowReport::Minimized, Open::Window(_)) => {
                self.open = Open::Window(Window {
                    minimized: true,
                    ..shown
                });
                None
            }
            (WindowReport::Minimized, Open::PopOut(panel, _)) => {
                self.open = Open::Panel(panel);
                Some(Effect::HideWindow(generation))
            }
            (WindowReport::Minimized, Open::BackToDock(_, panel)) => {
                self.open = Open::Window(Window {
                    minimized: true,
                    ..window
                });
                Some(hide(panel.opening))
            }
            (WindowReport::Closed, Open::PopOut(panel, _)) => {
                self.open = Open::Panel(panel);
                None
            }
            (WindowReport::Closed, Open::BackToDock(_, panel)) => {
                self.open = Open::Dock;
                Some(hide(panel.opening))
            }
            (WindowReport::Closed, _) => {
                self.open = Open::Dock;
                None
            }
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "wanted_tests.rs"]
mod tests;
