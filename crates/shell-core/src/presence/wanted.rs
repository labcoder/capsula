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
pub struct PeekHolders {
    hovered: bool,
    turn: bool,
    keep_open_until: Option<Instant>,
}

impl PeekHolders {
    /// Applies one holder event at `now`. Repeating a level (a turn begun or dropped) changes
    /// nothing.
    pub fn update(&mut self, event: PeekEvent, now: Instant) {
        let mut linger = |duration| {
            self.keep_open_until = self.keep_open_until.max(now.checked_add(duration));
        };
        match event {
            PeekEvent::HoverEntered => self.hovered = true,
            PeekEvent::HoverLeft if self.hovered => {
                self.hovered = false;
                linger(LEAVE_GRACE);
            }
            PeekEvent::BarTapped => linger(BAR_TAP_LINGER),
            PeekEvent::TurnBegan => self.turn = true,
            PeekEvent::TurnEnded(ending) if self.turn => {
                self.turn = false;
                match ending {
                    Ending::Spoken => linger(SPOKEN_LINGER),
                    Ending::Failed => linger(FAILED_LINGER),
                    Ending::Dropped => {}
                }
            }
            PeekEvent::HoverLeft | PeekEvent::TurnEnded(_) => {}
        }
    }

    /// The next instant when the peek can close without an input event.
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        if self.hovered || self.turn {
            None
        } else {
            self.keep_open_until.filter(|&end| end > now)
        }
    }

    pub fn visibility(&self, now: Instant) -> Visibility {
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
    /// The tray's icon.
    Tray,
    /// The window's "Back to the dock".
    BackToDock,
}

impl Asker {
    /// Esc gives the keyboard back only to the app a peek click or double tap came from.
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
    /// It couldn't be shown or activated, and hid itself.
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

/// The window's report on one generation.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Peek(PeekEvent),
    /// A click inside the open peek: a request to type.
    PeekClicked,
    /// The shortcut's double tap: a request to type.
    DoubleTap,
    /// The tray's icon: a request to type, or the panel's toggle.
    TrayClicked,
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

#[derive(Clone, Copy, Debug)]
struct Window {
    generation: Generation,
    shown: bool,
    minimized: bool,
}

/// The dock's wanted state, held by the pump. While the panel and the window both exist, the
/// one arriving is wanted and the other stays live until the handover.
#[derive(Debug, Default)]
pub struct Surfaces {
    peek: PeekHolders,
    /// The holders' visibility at the last step.
    open: bool,
    panel: Option<Panel>,
    window: Option<Window>,
    live: Live,
    fullscreen: bool,
    openings: u64,
    generations: u64,
    /// When a departure last closed the panel, for the tray click of the same gesture.
    departed: Option<Instant>,
    /// The deadline the host was last told to wake at.
    wake: Option<Instant>,
}

impl Surfaces {
    /// Applies one event at `now`: at most one request to a native window's owner, then at most
    /// one wake, in a fixed array of `Copy` values, so a step allocates nothing.
    pub fn step(&mut self, now: Instant, event: Event) -> [Option<Effect>; 2] {
        let native = match event {
            Event::Peek(PeekEvent::HoverEntered | PeekEvent::BarTapped) if self.covered() => None,
            Event::Peek(event) => {
                self.peek.update(event, now);
                None
            }
            Event::PeekClicked
                if !self.covered() && self.peek.visibility(now) == Visibility::Open =>
            {
                self.ask(Tab::Chat, Asker::Peek)
            }
            Event::DoubleTap if !self.fullscreen => self.ask(Tab::Chat, Asker::DoubleTap),
            Event::PeekClicked | Event::DoubleTap | Event::Tick => None,
            Event::TrayClicked => self.tray(now),
            Event::OpenWindow(tab) => Some(self.show_window(tab)),
            Event::BackToDock(tab) => match (self.panel, self.window) {
                (None, Some(window)) if window.shown && !window.minimized => {
                    Some(self.open_panel(tab, Asker::BackToDock))
                }
                _ => None,
            },
            Event::Panel(opening, report) => self.panel_report(opening, report, now),
            Event::Window(generation, report) => self.window_report(generation, report),
            Event::Fullscreen(primary) => {
                self.fullscreen = primary == Primary::Fullscreen;
                if self.fullscreen {
                    self.peek.release_pointer();
                    self.close_panel()
                } else {
                    None
                }
            }
        };
        self.open = self.peek.visibility(now) == Visibility::Open;
        let due = self.peek.deadline(now);
        let wake = due.filter(|_| due != self.wake).map(Effect::Wake);
        self.wake = due;
        [native, wake]
    }

    pub fn wanted(&self) -> Wanted {
        let surface = match (self.panel, self.window) {
            (Some(panel), Some(window)) if window.shown => Surface::Panel(panel.ask),
            (_, Some(window)) => Surface::Window {
                minimized: window.minimized,
            },
            (Some(panel), None) => Surface::Panel(panel.ask),
            (None, None) => Surface::Dock,
        };
        let peek = (!self.covered()).then_some(if self.open {
            Visibility::Open
        } else {
            Visibility::Rest
        });
        Wanted {
            surface,
            peek,
            live: self.live,
        }
    }

    /// A shown panel, a shown window or a fullscreen app leaves the dock no pixel.
    fn covered(&self) -> bool {
        self.fullscreen
            || self.panel.is_some_and(|panel| panel.stage != Stage::Asked)
            || self
                .window
                .is_some_and(|window| window.shown && !window.minimized)
    }

    /// A request to type: a window that exists takes it instead, and one panel opening at a time.
    fn ask(&mut self, tab: Tab, from: Asker) -> Option<Effect> {
        if let Some(window) = self.window {
            return Some(Effect::ShowWindow {
                generation: window.generation,
                tab,
            });
        }
        self.panel.is_none().then(|| self.open_panel(tab, from))
    }

    fn open_panel(&mut self, tab: Tab, from: Asker) -> Effect {
        self.openings = self.openings.wrapping_add(1);
        let (opening, ask) = (Opening(self.openings), Ask { tab, from });
        self.panel = Some(Panel {
            opening,
            ask,
            stage: Stage::Asked,
        });
        Effect::AskPanel { opening, ask }
    }

    /// Hides the panel without giving the foreground back; only Esc restores.
    fn close_panel(&mut self) -> Option<Effect> {
        let panel = self.panel.take()?;
        Some(Effect::HidePanel {
            opening: panel.opening,
            restore: false,
        })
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
            return self.close_panel();
        }
        self.ask(Tab::Chat, Asker::Tray)
    }

    fn show_window(&mut self, tab: Tab) -> Effect {
        if let Some(window) = self.window {
            return Effect::ShowWindow {
                generation: window.generation,
                tab,
            };
        }
        self.generations = self.generations.wrapping_add(1);
        let generation = Generation(self.generations);
        self.window = Some(Window {
            generation,
            shown: false,
            minimized: false,
        });
        Effect::ShowWindow { generation, tab }
    }

    /// Only the current opening's reports count, each in its stage.
    fn panel_report(
        &mut self,
        opening: Opening,
        report: PanelReport,
        now: Instant,
    ) -> Option<Effect> {
        let panel = self
            .panel
            .as_mut()
            .filter(|panel| panel.opening == opening)?;
        match (report, panel.stage) {
            (PanelReport::Shown, Stage::Asked) => {
                panel.stage = Stage::Shown;
                self.peek.release_pointer();
                None
            }
            (PanelReport::Activated, Stage::Shown) => {
                panel.stage = Stage::Activated;
                if self.live != Live::Window {
                    return None;
                }
                self.live = Live::Dock;
                self.window
                    .take()
                    .map(|window| Effect::HideWindow(window.generation))
            }
            (PanelReport::Refused, _) => {
                self.panel = None;
                None
            }
            (PanelReport::Dismissed, Stage::Shown | Stage::Activated) => {
                let restore = panel.ask.from.restores();
                self.panel = None;
                Some(Effect::HidePanel { opening, restore })
            }
            (PanelReport::Left(Front::Other), Stage::Activated) => {
                self.departed = Some(now);
                self.close_panel()
            }
            _ => None,
        }
    }

    /// Only the current generation's reports count. A shown window takes live from the dock and
    /// hides the panel it replaces; a minimized one gives live back.
    fn window_report(&mut self, generation: Generation, report: WindowReport) -> Option<Effect> {
        let window = self
            .window
            .as_mut()
            .filter(|window| window.generation == generation)?;
        match report {
            WindowReport::Shown => {
                window.shown = true;
                window.minimized = false;
                self.peek.release_pointer();
                if self.live == Live::Window {
                    return None;
                }
                self.live = Live::Window;
                self.close_panel()
            }
            WindowReport::Minimized => {
                window.minimized = true;
                self.live = Live::Dock;
                self.close_panel()
            }
            WindowReport::Closed => {
                self.window = None;
                self.live = Live::Dock;
                None
            }
        }
    }
}

#[cfg(test)]
#[path = "wanted_tests.rs"]
mod tests;
