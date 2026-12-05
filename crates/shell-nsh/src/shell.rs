//! What the shell knows of the link and its own windows, and decides from them. No `NativeShell`
//! name appears here, so it is tested without the framework; `platform` runs it on the engine
//! thread.

use std::cell::Cell;
use std::fmt;
use std::future::{Future, Pending, poll_fn};
use std::pin::{Pin, pin};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime};

use async_channel::{Receiver, RecvError, Sender, TryRecvError};
use kumochi_protocol::message::{
    AudioSession, CaptureFor, ControlToBrain, DockPosition, GestureId, LeaseGeneration, Narration,
};
use kumochi_render::Event as StageEvent;
use kumochi_scene::text::Bounded;
use kumochi_shell_core::chat_notice::Source;
use kumochi_shell_core::input::TalkHeld;
use kumochi_shell_core::link::{
    self, DrawingText, LinkEvent, LinkHandle, LinkState, Session, batch, scene_naming,
};
use kumochi_shell_core::platform::screen_watch::Changed;
use kumochi_shell_core::presence::dock::{Dock, Shown};
use kumochi_shell_core::presence::exclusion::machine::Slot;
use kumochi_shell_core::presence::geometry::Position;
#[cfg(test)]
use kumochi_shell_core::presence::geometry::peek::Visibility;
use kumochi_shell_core::presence::kumo::task::Attention;
use kumochi_shell_core::presence::kumo::{Facts, Run, Voice};
use kumochi_shell_core::presence::role::{Capability, Report, Role};
use kumochi_shell_core::presence::surface::{
    Binding, Failure, Op, Outcome, Receipt, Request, SurfaceId,
};
use kumochi_shell_core::presence::wanted::{
    Ending, Event as SurfaceEvent, Front, PeekEvent, Primary,
};
use kumochi_shell_core::presenter::{Completion, Naming, Refuser};
use kumochi_shell_core::runs::Runs;
use kumochi_shell_core::settings::{Save, Settings, Update};
use kumochi_shell_core::strings::Text;

use super::backstop::{Backstop, Order};
use super::capture::{Answer, Ask, Capture, Held, Refusal, Reply, Stand};
use crate::drawing::{Anchor, Drawings, Driver, Events};
use crate::platform::erase::{Page, Press, Screen};
use crate::ui::theme::Backdrop;

/// How long a request that asks the UI thread for something new, a bind or a place, waits for its
/// answer, and how long a quit waits for the binding's retire; an undo, a hide or a retire, has no
/// deadline. Sized from the backstop's grace, which keeps about 1.8 s spare past the link's quit
/// and `NativeShell`'s quit hooks: a quit's one retire fits in it.
// shortcut: a budget, not a measured bound: no UI-thread round trip has been measured; the native
// session measures the bind's before anything relies on this number.
pub(crate) const ANSWER: Duration = Duration::from_secs(1);

/// Kumo's facts as the pump tells the root.
pub(crate) use kumochi_shell_core::presence::kumo::Told;

/// The turns the pump takes in one poll before it returns once, already woken, so the engine polls
/// its other tasks (an answer's waiter, a close press, the quit) before more of a backlog: one for
/// each route, so with two routes a poll takes at most two of the link's 256-event batches, or one
/// and a native event; the drawing's stage route makes it three.
const TURNS: usize = 2;

/// What the root does after an event.
#[derive(Debug)]
pub(crate) enum Act {
    /// A connection is open, so the start or attempt limit is off.
    Opened,
    /// The connection was lost and the link is trying again: with no flag, re-arm the limit.
    Reconnecting,
    /// The link won't come back, or never started: quit.
    Quit,
    /// An erase this shell asked for may be recorded: end for the fresh shell the brain starts,
    /// without Quit.
    Restart,
    /// The mailbox refused a scene refusal, so the connection is sealed here: end it off the
    /// engine thread, and the link reconnects.
    End(LinkHandle, Session),
    /// The tray shows Retry for the failed link, so the attempt limit waits for the user.
    Waiting,
    /// The user picked Retry: ask the link off the engine thread, since a retry already pending
    /// logs.
    Retry(LinkHandle),
}

/// What the user picked from the tray.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    Position(DockPosition),
    Retry(u64),
    Settings,
    Quit,
}

#[path = "shell/copy.rs"]
mod copy;
pub(crate) use copy::PeekCopy;
#[path = "shell/announce.rs"]
mod announce;
pub(crate) use announce::Announcement;
#[path = "shell/erase.rs"]
mod erase;
#[path = "shell/peek.rs"]
mod peek;
pub(crate) use peek::{DockGeometry, DockPicture, Presentation};

/// What reaches the pump beside the link: the UI thread's answers, their deadlines, the bound
/// window's end, and the quit.
pub(crate) enum NativeEvent {
    /// Physical placement read back by the UI thread, or no confirmed line.
    DockPlaced(Option<DockGeometry>),
    /// A confirmed placement pass of the dock, whose window the drawing host sits behind.
    Anchored(Anchor),
    BarReleased {
        stamp: u64,
        from: Position,
        position: DockPosition,
    },
    Pointer(PeekEvent),
    PeekClicked,
    Fullscreen(Primary),
    /// The UI thread answered a request.
    Receipt(Receipt),
    /// A request's answer was due: whatever is still out by now has failed.
    Due,
    /// The UI thread saw the bound marker's window or the dock's proxy destroyed: that surface is
    /// gone for good.
    Destroyed(SurfaceId),
    /// The one quit was admitted: the drawing host retires for the last time, and the pump drops
    /// this once its retire is answered.
    QuitBegun(Sender<()>),
    /// The one quit began: the binding retires, and the pump drops this once nothing is owed.
    Quitting(Sender<()>),
    /// The user picked from the tray.
    Picked(Pick),
    /// The tray answered the offer `id`: whether its menu can show Retry.
    Offered {
        id: u64,
        shown: bool,
    },
    /// The tray's icon was refused or couldn't come back: its fixed line to log.
    TrayLost(&'static str),
    /// The tray's menu failed: its fixed line to log.
    Noted(&'static str),
    /// The one explicit request to type: the typing panel opens, if it can.
    OpenTyping,
    /// A press in the app window.
    Erase(Press),
    TrayClicked,
    TrayOpen,
    /// The typing panel reported on one of its openings.
    Typing(TypingEvent),
    /// The dock's keys, from the `stamp`th keys made on the UI thread.
    Keys {
        stamp: u64,
        effect: KeyEffect,
    },
    /// The dock's keys couldn't be armed.
    KeysLost,
    /// The UI thread's answer to one of the capture exclusion's asks.
    Exclusion(Answer),
    Display(Changed),
    WatchStarted {
        lease: LeaseGeneration,
        started: bool,
    },
    ScreenWoke,
    /// The capture exclusion's bound or deadline came.
    Tick,
    /// The richest backdrop the system can draw now: Blurred on Windows 11 with transparency
    /// effects on.
    Drawable(Backdrop),
    /// A drawing's preparation finished off the engine thread.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "nothing builds the drawing owner until the switch"
        )
    )]
    Prepared(Box<Completion>),
}

impl fmt::Debug for NativeEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::DockPlaced(_) => "DockPlaced",
            Self::Anchored(_) => "Anchored",
            Self::BarReleased { .. } => "BarReleased",
            Self::Pointer(_) => "Pointer",
            Self::PeekClicked => "PeekClicked",
            Self::Fullscreen(_) => "Fullscreen",
            Self::Receipt(_) => "Receipt",
            Self::Due => "Due",
            Self::Destroyed(_) => "Destroyed",
            Self::QuitBegun(_) => "QuitBegun",
            Self::Quitting(_) => "Quitting",
            Self::Picked(_) => "Picked",
            Self::Offered { .. } => "Offered",
            Self::TrayLost(_) => "TrayLost",
            Self::Noted(_) => "Noted",
            Self::OpenTyping => "OpenTyping",
            Self::Erase(_) => "Erase",
            Self::TrayClicked => "TrayClicked",
            Self::TrayOpen => "TrayOpen",
            Self::Typing(_) => "Typing",
            Self::Keys { .. } => "Keys",
            Self::KeysLost => "KeysLost",
            Self::Exclusion(_) => "Exclusion",
            Self::Display(_) => "Display",
            Self::WatchStarted { .. } => "WatchStarted",
            Self::ScreenWoke => "ScreenWoke",
            Self::Tick => "Tick",
            Self::Drawable(_) => "Drawable",
            Self::Prepared(_) => "Prepared",
        })
    }
}

/// What the dock's keys tell the pump: no key, layout or content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyEffect {
    /// A double tap: the typing panel opens.
    OpenInput,
    /// A hold took its chord Esc; with no microphone here, it collects nothing.
    Recognized(GestureId),
    /// A hold ended, released or cancelled.
    Ended(GestureId),
}

/// The dock's keys as the pump follows them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct KeysRole {
    /// The newest keys heard from; an older one's effects are stale.
    stamp: u64,
    /// Its hold whose keys are down.
    current: Option<GestureId>,
    /// Not wired, or couldn't be armed: final.
    failed: bool,
}

/// What the typing panel reports, each for the opening it served, so one for an older opening
/// changes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TypingEvent {
    /// It is visible.
    Shown(u64),
    /// It took the foreground, and Windows reads it back in front.
    Activated(u64),
    /// It couldn't be identified, shown or activated, so it closed.
    Refused(u64),
    /// It lost the foreground.
    Deactivated(u64, Front),
    /// Escape in its field.
    Dismissed(u64),
    /// The retiring window no longer owns pixels, including during its closing fade.
    Hidden(u64),
}

/// Whether the hold a capture is for was admitted as a screen hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Admission {
    /// Nothing here admits one yet: there is no voice owner.
    NoVoiceOwner,
    /// Only the tests admit one until this shell has a voice owner.
    #[cfg_attr(
        all(windows, not(test)),
        expect(dead_code, reason = "no voice owner admits a screen hold yet")
    )]
    Screen(TalkHeld),
}

#[derive(Debug)]
enum WatchPhase {
    Covering(TalkHeld),
    Starting,
    Listening,
}

#[derive(Debug)]
struct ReleaseWatch {
    lease: LeaseGeneration,
    input: CaptureFor,
    display: Changed,
    changed: Changed,
    phase: WatchPhase,
}

#[derive(Debug)]
pub(crate) enum WatchAsk {
    Start {
        lease: LeaseGeneration,
        held: TalkHeld,
        changed: Changed,
    },
    Stop,
}

/// What the shell asks of the typing panel, each for one opening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TypingAsk {
    /// Open against the dock placed at `position`, then take the foreground once.
    Open { opening: u64, position: Position },
    /// Hide, giving the foreground back first only for `restore`.
    Hide { opening: u64, restore: bool },
}

/// A request for the UI thread, with its deadline when it asks for something new.
#[derive(Debug)]
pub(crate) struct Post {
    pub(crate) request: Request,
    pub(crate) due: Option<Instant>,
}

/// What the pump hands the root beside its acts.
#[derive(Debug)]
pub(crate) enum Next {
    DockPlaced(Option<DockGeometry>),
    Present(Presentation),
    PeekCopy(PeekCopy),
    /// Replay did not need a placement; return any released preview to its saved place.
    SettleBar(u64),
    /// A request for the UI thread.
    Post(Post),
    /// The bind's first final outcome, for its log line.
    Bound(Verdict),
    /// The binding ended with its marker's window or its proxy while no bind was out, for its log
    /// line.
    Destroyed,
    /// Offer the tray's Retry, with the id its answer carries, or withdraw it (`None`).
    Offer(Option<u64>),
    /// A request for the typing panel.
    Typing(TypingAsk),
    /// A fixed line to log off the engine thread.
    Note(&'static str),
    /// One of the capture exclusion's asks, with the receipt it carries.
    Exclusion(Ask, Option<Held>),
    Watch(WatchAsk),
    /// Tell the pump `Tick` at this instant.
    Wake(Instant),
    /// What Kumo shows changed.
    Kumo(Told),
    /// Have a screen reader say this, from the dock's window.
    Announce(Announcement),
    /// The richest backdrop the system can draw changed.
    Drawable(Backdrop),
    /// What the app window shows changed.
    Screen(Screen),
}

/// What an event owes the root beyond its one answer, in order.
#[derive(Debug)]
enum Owed {
    Act(Act),
    Next(Next),
}

/// The tray's Retry while the link has failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Offer {
    None,
    /// Asked of the tray, which answers by `ANSWER`.
    Asked(u64),
    /// The tray shows it, so the shell waits for the user.
    Shown(u64),
    /// Picked: the link tries again, and another pick does nothing.
    Retrying,
}

/// How the bind ended, as the reducer decided it, once: its log line's fixed `kind`, and `ms`, the
/// whole milliseconds from the ask to the decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Verdict {
    pub(crate) kind: &'static str,
    pub(crate) ms: u64,
}

/// What the shell does with scene traffic.
enum Scenes {
    /// No drawing surface: each frame's credit, and a refusal of the scene a call draws on.
    Refused(Refuser),
    /// The drawing owner, which only tests build until drawings are switched on.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "nothing builds the drawing owner until the switch"
        )
    )]
    Drawn(Box<Drawings>),
}

/// The refuser's state, or only that the drawing owner is in place.
impl std::fmt::Debug for Scenes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(refuser) => f.debug_tuple("Refused").field(refuser).finish(),
            Self::Drawn(_) => f.write_str("Drawn"),
        }
    }
}

/// The link and the shell's windows as this shell follows them, owned by the root's pump alone.
#[derive(Debug)]
pub(crate) struct Shell {
    link: LinkHandle,
    /// The open connection; every grant and refusal goes through it.
    session: Option<Session>,
    scenes: Scenes,
    /// Asked to quit: final.
    quit: bool,
    /// The hidden main window, bound as the dock's surface.
    dock: Binding,
    /// Where the dock goes, asked of the bound window.
    placing: Dock,
    peek: Option<peek::Peek>,
    /// The begun quit's wait, which ends when this drops: once the binding is settled.
    quitting: Option<Sender<()>>,
    /// When the bind was asked.
    asked: Option<Instant>,
    /// The bind's outcome, until the pump hands it on.
    decided: Option<Verdict>,
    /// The binding ended with its window while no bind was out, until the pump hands it on.
    ended: bool,
    /// The brain's settings as the shell last heard them, and the position saves it sent.
    prefs: Settings,
    attention: Attention,
    copy: copy::Key<'static>,
    /// Whether the view's peek is open, so each opening is announced once.
    voice: announce::PeekVoice,
    /// The link's state as its events last told it.
    linked: LinkState,
    /// Kumo's facts as the root last heard them.
    kumo: Told,
    offer: Offer,
    /// The last offer's id.
    offers: u64,
    keys: KeysRole,
    /// The capture exclusion's lease; this shell's one request for it is refused.
    capture: Capture,
    watch: Option<ReleaseWatch>,
    display: Option<Changed>,
    watch_failed: bool,
    /// The richest backdrop the system can draw, as the root was last told; it starts at Solid.
    drawable: Backdrop,
    owed: Vec<Owed>,
    /// Delete everything's admission and status, as shell-core keeps them.
    runs: Runs,
    /// The app window's page.
    page: Page,
    /// What the root was last told the app window shows.
    screen: Screen,
    /// Whether this build takes a confirmation: [`erase::OFFERED`].
    consent: erase::Consent,
    /// The opening a confirmation is taken for now, and the last one issued.
    opening: Option<u64>,
    openings: u64,
    /// The app window the page is shown in: [`Screen::window`].
    window: u64,
}

impl Shell {
    pub(crate) fn new(link: LinkHandle) -> Self {
        Self {
            link,
            session: None,
            scenes: Scenes::Refused(Refuser::default()),
            quit: false,
            dock: Binding::new(Slot::Dock),
            placing: Dock::new(ANSWER),
            peek: Some(peek::Peek::default()),
            quitting: None,
            asked: None,
            decided: None,
            ended: false,
            prefs: Settings::default(),
            attention: Attention::default(),
            copy: copy::Key::default(),
            voice: announce::PeekVoice::default(),
            linked: Told::UNLINKED.facts.link,
            kumo: Told::UNLINKED,
            offer: Offer::None,
            offers: 0,
            keys: KeysRole::default(),
            capture: Capture::default(),
            watch: None,
            display: None,
            watch_failed: false,
            drawable: Backdrop::Solid,
            owed: Vec::new(),
            runs: Runs::default(),
            page: Page::Hidden,
            screen: Screen::default(),
            consent: erase::Consent::SHIPPED,
            opening: None,
            openings: 0,
            window: 0,
        }
    }

    /// The same shell with the drawing owner in place of the refuser.
    #[cfg(test)]
    pub(crate) fn drawing(link: LinkHandle, drawings: Drawings) -> Self {
        Self {
            scenes: Scenes::Drawn(Box::new(drawings)),
            ..Self::new(link)
        }
    }

    /// Runs `then` on the drawing owner's port, if this shell has one, and hands the root what it
    /// asked; a sealed session's end forgets attention, as the refuser's seal does.
    fn drive<R>(&mut self, then: impl FnOnce(&mut Driver<'_>) -> R) -> Option<R> {
        let Scenes::Drawn(drawings) = &mut self.scenes else {
            return None;
        };
        let out = then(&mut Driver {
            link: &self.link,
            session: &mut self.session,
            prefs: &self.prefs,
            drawings,
        });
        for act in drawings.take_acts() {
            if matches!(act, Act::End(..)) {
                self.attention.disconnected();
            }
            self.owed.push(Owed::Act(act));
        }
        Some(out)
    }

    /// The session is gone: nothing more is credited, refused or drawn for it.
    fn forget_scenes(&mut self) {
        if let Scenes::Refused(refuser) = &mut self.scenes {
            refuser.disconnected();
        }
        #[expect(
            clippy::redundant_closure_for_method_calls,
            reason = "the method's path fixes the driver's lifetime before the borrow names it"
        )]
        self.drive(|driver| driver.ended());
    }

    /// One of the drawing stage's events.
    pub(crate) fn stage(&mut self, event: StageEvent) {
        self.drive(|driver| driver.stage(event));
    }

    /// The drawing stage's route ended.
    pub(crate) fn stage_ended(&mut self) {
        #[expect(
            clippy::redundant_closure_for_method_calls,
            reason = "the method's path fixes the driver's lifetime before the borrow names it"
        )]
        self.drive(|driver| driver.stage_ended());
    }

    /// The drawing's deadline came.
    pub(crate) fn due(&mut self, now: Instant) {
        self.drive(|driver| driver.due(now));
    }

    /// What the drawing is owed after an event; the deadline to wake it at.
    pub(crate) fn drawn(&mut self) -> Option<Instant> {
        #[expect(
            clippy::redundant_closure_for_method_calls,
            reason = "the method's path fixes the driver's lifetime before the borrow names it"
        )]
        let at = self.drive(|driver| driver.settle());
        at.flatten()
    }

    /// Settles the stage's events the pump took but won't apply.
    fn drain(&mut self, events: &Events) {
        if let Scenes::Drawn(drawings) = &mut self.scenes {
            drawings.drain(events);
        }
    }

    /// Asks the UI thread to bind the hidden main window as the dock's surface, if `report` has
    /// a backend for its role; otherwise nothing is asked, ever. Keys `report` has no backend for
    /// are failed.
    pub(crate) fn start(&mut self, report: Report, now: Instant) -> Option<Post> {
        self.keys.failed |= report.get(Role::Keys) != Capability::Available;
        self.watch_failed |= report.get(Role::Pointer) != Capability::Available;
        let request = self.dock.bind(report, now.checked_add(ANSWER)?).ok()?;
        self.asked = Some(now);
        Some(self.post(request))
    }

    /// The connection's settings came with the dock's saved position: the dock goes there once
    /// its window is bound, and shows nothing before.
    pub(crate) fn settings(&mut self, position: Position, now: Instant) -> Option<Post> {
        let request = self.placing.want(position, &mut self.dock, now)?;
        Some(self.post(request))
    }

    /// Applies one native event at `now`, and says what to ask the UI thread next. A quit stops
    /// the placing, so a placement out ends and nothing more is asked, and retires the binding at
    /// once, behind whatever is already posted; the retire hides the dock and drops its proxy. Its
    /// wait ends once nothing is bound, out or owed. The event that ends the bind still out decides
    /// its outcome: `done` only as it binds, `late` once it is due, else the failure it answered or
    /// `gone` for its window's destruction; a bind the quit retires first decides none.
    #[expect(clippy::too_many_lines, reason = "one arm per native event")]
    pub(crate) fn native(&mut self, event: NativeEvent, now: Instant) -> Option<Post> {
        let out = self.dock.due();
        let decides = !matches!(
            event,
            NativeEvent::Quitting(_) | NativeEvent::QuitBegun(_) | NativeEvent::Anchored(_)
        );
        let mut answered = None;
        let mut opened = false;
        if self.inert()
            && matches!(
                event,
                NativeEvent::OpenTyping
                    | NativeEvent::TrayClicked
                    | NativeEvent::TrayOpen
                    | NativeEvent::PeekClicked
                    | NativeEvent::Pointer(PeekEvent::HoverEntered | PeekEvent::BarTapped)
                    | NativeEvent::Keys {
                        effect: KeyEffect::OpenInput | KeyEffect::Recognized(_),
                        ..
                    }
            )
        {
            return None;
        }
        let next = match event {
            NativeEvent::Erase(press) => {
                self.erase_pressed(press, now);
                None
            }
            NativeEvent::DockPlaced(geometry) => {
                if geometry.is_none_or(|g| g.preview.is_none()) {
                    self.placing
                        .refreshed(geometry.map_or(Shown::Uncertain, |g| Shown::At(g.position)));
                }
                let paintable = geometry.is_none_or(|g| {
                    g.panel
                        .is_none_or(|id| self.panel().is_some_and(|panel| panel.opening.id() == id))
                });
                if geometry.is_none() || (paintable && !self.quit && !self.dock.settled()) {
                    self.owed.push(Owed::Next(Next::DockPlaced(geometry)));
                    self.voice.placed(geometry.as_ref());
                }
                if let Some(peek) = &mut self.peek {
                    let event = peek.placed(geometry);
                    self.surface(event, now);
                }
                match geometry {
                    Some(g) => self.drive(|driver| driver.docked(g)),
                    None => self.drive(|driver| driver.anchored(None)),
                };
                None
            }
            NativeEvent::Anchored(anchor) => {
                self.drive(|driver| driver.anchored(Some(anchor)));
                None
            }
            NativeEvent::QuitBegun(proved) => {
                self.voice.quit();
                self.drive(|driver| driver.quit(proved));
                None
            }
            NativeEvent::Receipt(receipt) => {
                answered = Some(receipt.outcome);
                if matches!(
                    receipt.outcome,
                    Outcome::Failed(Failure::Refused | Failure::Gone)
                ) {
                    self.lose_offer();
                }
                let bound = self.dock.receipt(receipt, now);
                bound.or_else(|| self.placing.receipt(receipt, &mut self.dock, now))
            }
            NativeEvent::Due => self
                .dock
                .overdue(now)
                .or_else(|| self.placing.overdue(&mut self.dock, now)),
            NativeEvent::Destroyed(surface) => {
                self.capture.revoke();
                answered = Some(Outcome::Failed(Failure::Gone));
                let settled = self.dock.destroyed(surface);
                if settled {
                    self.placing.stop();
                    self.voice.placed(None);
                }
                self.ended |= settled && out.is_none();
                self.lose_offer();
                None
            }
            NativeEvent::Quitting(told) => {
                self.quitting = Some(told);
                self.voice.quit();
                self.offer = Offer::None;
                self.placing.stop();
                self.capture.revoke();
                // Its hide goes right behind the retire, both ahead of the quit's barrier.
                let hide = self.close_panel();
                self.owed.extend(hide.map(Owed::Next));
                self.dock.retire()
            }
            NativeEvent::Picked(pick) => self.picked(pick, now),
            NativeEvent::BarReleased {
                from,
                position,
                stamp,
            } => {
                let current = self.peek.is_some()
                    && self.panel().is_none()
                    && !self.dock.settled()
                    && self.placing.accepts_release(from);
                let place = current
                    .then(|| self.picked(Pick::Position(position), now))
                    .flatten();
                if place.is_none() {
                    self.owed.push(Owed::Next(Next::SettleBar(stamp)));
                }
                place
            }
            NativeEvent::Offered { id, shown } => {
                if self.offer == Offer::Asked(id) {
                    if shown {
                        self.offer = Offer::Shown(id);
                        self.owed.push(Owed::Act(Act::Waiting));
                    } else {
                        self.lose_offer();
                    }
                }
                None
            }
            NativeEvent::TrayLost(note) => {
                self.owed.push(Owed::Next(Next::Note(note)));
                self.lose_offer();
                None
            }
            NativeEvent::Noted(note) => {
                self.owed.push(Owed::Next(Next::Note(note)));
                None
            }
            NativeEvent::Pointer(event) => {
                self.surface(SurfaceEvent::Peek(event), now);
                None
            }
            NativeEvent::PeekClicked => {
                self.surface(SurfaceEvent::PeekClicked, now);
                None
            }
            NativeEvent::Fullscreen(primary) => {
                self.surface(SurfaceEvent::Fullscreen(primary), now);
                None
            }
            NativeEvent::OpenTyping => {
                self.surface(SurfaceEvent::DoubleTap, now);
                None
            }
            NativeEvent::TrayClicked | NativeEvent::TrayOpen => {
                self.surface(
                    if matches!(event, NativeEvent::TrayOpen) {
                        SurfaceEvent::TrayOpen
                    } else {
                        SurfaceEvent::TrayClicked
                    },
                    now,
                );
                None
            }
            NativeEvent::Typing(event) => {
                self.typed(event, now);
                None
            }
            NativeEvent::Keys { stamp, effect } => {
                self.keyed(stamp, effect, now);
                None
            }
            NativeEvent::KeysLost => {
                self.keys.failed = true;
                if self.keys.current.take().is_some() {
                    self.surface(
                        SurfaceEvent::Peek(PeekEvent::TurnEnded(Ending::Dropped)),
                        now,
                    );
                }
                self.capture.revoke();
                None
            }
            NativeEvent::Display(display) => {
                self.capture.revoke();
                self.display = Some(display);
                None
            }
            NativeEvent::WatchStarted { lease, started } => {
                if let Some(watch) = &mut self.watch
                    && watch.lease == lease
                    && matches!(watch.phase, WatchPhase::Starting)
                {
                    watch.phase = WatchPhase::Listening;
                    self.watch_failed |= !started;
                    if !self.ready_to_release(lease, now) {
                        self.capture.revoke();
                    }
                }
                None
            }
            NativeEvent::ScreenWoke => None,
            NativeEvent::Drawable(drawable) => {
                // From the first accepted quit the dock draws nothing new; its watch can still be heard.
                let quit = self.quit || self.link.is_quitting() || self.quitting.is_some();
                if !quit && !self.dock.settled() && self.drawable != drawable {
                    self.drawable = drawable;
                    self.owed.push(Owed::Next(Next::Drawable(drawable)));
                }
                None
            }
            NativeEvent::Exclusion(mut answer) => {
                // A shown panel the UI thread can't find would stay uncovered: the lease fails.
                if self.panel().is_some_and(|panel| panel.shown)
                    && answer.ask.slot == Slot::Text
                    && answer.reply == Reply::Read(None)
                {
                    answer.reply = Reply::Failed;
                }
                self.capture.answered(answer, now);
                None
            }
            NativeEvent::Tick => {
                self.capture.tick(now);
                self.surface(SurfaceEvent::Tick, now);
                None
            }
            NativeEvent::Prepared(done) => {
                self.drive(|driver| driver.prepared(*done));
                None
            }
        };
        if decides
            && let (Some(due), Some(asked)) = (out, self.asked)
            && self.dock.due().is_none()
        {
            let kind = match answered {
                Some(outcome) if now < due => answer_kind(outcome),
                _ => "late",
            };
            let ms = now.saturating_duration_since(asked).as_millis();
            self.decided = Some(Verdict {
                kind,
                ms: u64::try_from(ms).unwrap_or(u64::MAX),
            });
        }
        if self.dock.settled() {
            self.quitting = None;
        }
        let post = next.map(|request| self.post(request));
        self.excluding(now);
        self.tell_kumo(now);
        post
    }

    /// Tells the root Kumo's facts when what it holds changes. A completion's hop ends with no
    /// event, so its facts go with what follows them and when: the view's presenter keeps that
    /// deadline with the pose's own, and the pump arms nothing for Kumo.
    fn tell_kumo(&mut self, now: Instant) {
        let glance = copy::Glance::read(self.session.as_ref(), &self.prefs);
        let live = match self.linked {
            LinkState::Failed | LinkState::StoreFull => Facts {
                run: match self.kumo.at(now).run {
                    failed @ Run::Failed(_) => failed,
                    _ => Run::Failed(now),
                },
                ..Facts::READY
            },
            link => Facts {
                link,
                voice: if glance.voice_off() {
                    Voice::Off
                } else {
                    Voice::On
                },
                ..Facts::READY
            },
        };
        let wall = SystemTime::now();
        let view = self.attention.project(live, now, wall);
        let after = |end| (end, self.attention.project(live, end, wall).facts);
        let told = Told {
            facts: view.facts,
            then: view.hop_ends.map(after),
        };
        if self.kumo.settled(now) != told {
            self.kumo = told;
            self.owed.push(Owed::Next(Next::Kumo(told)));
        }
        let key = copy::Key::project(
            view.facts.mood(now),
            view.notice.map(|row| row.title.as_str()),
            view.failure.and_then(|(_, cause)| cause),
            glance,
            self.linked,
            self.keys,
            self.offer,
        );
        let event = match (key.status_word(), view.facts.run) {
            (Text::KumoDone, Run::Done(_)) => self
                .session
                .as_ref()
                .zip(view.notice.and_then(|row| row.task?.latest_run))
                .map(|(session, completed)| {
                    announce::StatusEvent::Completion(session.generation(), completed.id)
                }),
            (Text::PeekShortcutFailed, _) => Some(announce::StatusEvent::ShortcutFailed),
            (word @ (Text::Failed | Text::PeekStoreFull), _) => {
                Some(announce::StatusEvent::LinkFailure(word))
            }
            (_, Run::Failed(_)) if key.is_failure() => {
                self.session
                    .as_ref()
                    .zip(view.failure)
                    .map(|(session, (run, _))| {
                        announce::StatusEvent::Failure(session.generation(), run)
                    })
            }
            _ => None,
        };
        let spoken = self.voice.observe(&key, event);
        if let Some(lines) = key.changed(&mut self.copy) {
            self.owed.push(Owed::Next(Next::PeekCopy(lines)));
        }
        if let Some(spoken) = spoken {
            self.owed.push(Owed::Next(Next::Announce(spoken)));
        }
    }

    /// A tray pick: a position is saved and wanted, a Retry counts only while the tray shows it,
    /// once, and nothing counts after the quit.
    fn picked(&mut self, pick: Pick, now: Instant) -> Option<Request> {
        if self.quit {
            return None;
        }
        match pick {
            Pick::Position(_) if self.inert() => None,
            Pick::Settings => {
                self.open_settings();
                None
            }
            Pick::Position(position) => {
                let pair = self.session.as_ref().map(|session| (&self.link, session));
                self.prefs.apply_save(Save::DockPosition(position), pair);
                let choice = self.prefs.dock_position_choice()?;
                self.placing.want(choice.into(), &mut self.dock, now)
            }
            Pick::Retry(id) if self.offer == Offer::Shown(id) => {
                self.offer = Offer::Retrying;
                self.owed.extend([
                    Owed::Act(Act::Retry(self.link.clone())),
                    Owed::Act(Act::Reconnecting),
                    Owed::Next(Next::Offer(None)),
                ]);
                None
            }
            Pick::Retry(_) => None,
            Pick::Quit => {
                let quit = self.ask_quit();
                self.owed.extend(quit.map(Owed::Act));
                None
            }
        }
    }

    /// An effect from the `stamp`th keys made: newer keys start over, and an older one's
    /// is dropped. Nothing reaches the brain: a recognized hold collects nothing here, and its
    /// end's capture is refused.
    fn keyed(&mut self, stamp: u64, effect: KeyEffect, now: Instant) {
        if self.keys.failed || stamp < self.keys.stamp {
            return;
        }
        let held = self.keys.current.is_some();
        if stamp > self.keys.stamp {
            self.keys = KeysRole {
                stamp,
                ..KeysRole::default()
            };
        }
        match effect {
            KeyEffect::OpenInput => self.surface(SurfaceEvent::DoubleTap, now),
            KeyEffect::Recognized(gesture) => self.keys.current = Some(gesture),
            KeyEffect::Ended(gesture) if self.keys.current == Some(gesture) => {
                self.keys.current = None;
                // shortcut: no voice owner admits a screen hold here, so every hold's end is
                // refused; the owner that collects a hold passes its admission, and only a release.
                let refused = Admission::NoVoiceOwner;
                self.request_capture(CaptureFor::Gesture(gesture), refused, now)
                    .ok();
            }
            KeyEffect::Ended(_) => {}
        }
        if held != self.keys.current.is_some() {
            let event = if held {
                PeekEvent::TurnEnded(Ending::Dropped)
            } else {
                PeekEvent::TurnBegan
            };
            self.surface(SurfaceEvent::Peek(event), now);
        }
    }

    /// The tray can't take the Retry offered or shown any more, so the shell quits.
    fn lose_offer(&mut self) {
        if matches!(self.offer, Offer::Asked(_) | Offer::Shown(_)) {
            let quit = self.ask_quit();
            self.owed.extend(quit.map(Owed::Act));
        }
    }

    /// Wants the dock at the saved `position`, if any.
    fn want_saved(&mut self, position: Option<DockPosition>) {
        if let Some(post) =
            position.and_then(|position| self.settings(position.into(), Instant::now()))
        {
            self.owed.push(Owed::Next(Next::Post(post)));
        }
    }

    /// The binding's retire, for a pump that ends.
    fn retire(&mut self) -> Option<Post> {
        let request = self.dock.retire()?;
        Some(self.post(request))
    }

    /// Begins the capture exclusion's lease for `input`, refused first unless its hold was
    /// `admitted` as a screen hold, and asks the UI thread for its snapshots. The quit refuses it,
    /// and so does a typing panel only asked to open; a shown one is covered with the rest.
    fn request_capture(
        &mut self,
        input: CaptureFor,
        admitted: Admission,
        now: Instant,
    ) -> Result<(), Refusal> {
        let Admission::Screen(held) = admitted else {
            return Err(Refusal::NoAdmission);
        };
        if self.quit || self.peek.is_none() {
            return Err(Refusal::Quitting);
        }
        // shortcut: the app window isn't one of the exclusion's slots yet, so nothing is captured
        // while it shows; cover it before screen holds are admitted.
        if self.page != Page::Hidden {
            return Err(Refusal::Busy);
        }
        if self.panel_hiding() || self.panel().is_some_and(|panel| !panel.shown) {
            return Err(Refusal::TypingChanging);
        }
        let Some(display) = self.display.as_ref().filter(|d| !d.is_set()) else {
            return Err(Refusal::NoWatch);
        };
        if self.watch_failed || self.keys.failed {
            return Err(Refusal::NoWatch);
        }
        let session = self
            .session
            .as_ref()
            .filter(|s| s.open())
            .map(Session::generation);
        let lease = self.capture.request(session, input, now)?;
        self.watch = Some(ReleaseWatch {
            lease,
            input,
            display: display.clone(),
            changed: Changed::default(),
            phase: WatchPhase::Covering(held),
        });
        self.excluding(now);
        Ok(())
    }

    fn watch_current(&self, watch: &ReleaseWatch, now: Instant) -> bool {
        !self.quit
            && !self.watch_failed
            && !self.keys.failed
            && !watch.display.is_set()
            && !watch.changed.is_set()
            && self.session.as_ref().is_some_and(|s| {
                s.open()
                    && self
                        .capture
                        .live(s.generation(), watch.input, watch.lease, now)
            })
    }

    fn ready_to_release(&self, lease: LeaseGeneration, now: Instant) -> bool {
        self.watch.as_ref().is_some_and(|watch| {
            watch.lease == lease
                && matches!(watch.phase, WatchPhase::Listening)
                && self.watch_current(watch, now)
        })
    }

    fn advance_watch(&mut self, now: Instant) {
        let Some(mut watch) = self.watch.take() else {
            return;
        };
        if matches!(watch.phase, WatchPhase::Covering(_))
            && self.capture.stand() == Stand::Acquiring
        {
            self.watch = Some(watch);
        } else if self.watch_current(&watch, now) {
            if let WatchPhase::Covering(held) = watch.phase {
                let start = WatchAsk::Start {
                    lease: watch.lease,
                    held,
                    changed: watch.changed.clone(),
                };
                self.owed.push(Owed::Next(Next::Watch(start)));
                watch.phase = WatchPhase::Starting;
            }
            self.watch = Some(watch);
        } else {
            if !matches!(watch.phase, WatchPhase::Covering(_)) {
                watch.changed.set();
                self.owed.push(Owed::Next(Next::Watch(WatchAsk::Stop)));
            }
            if self.capture.stand() == Stand::Granted {
                self.capture.revoke();
            }
        }
    }

    /// Hands the root the capture exclusion's asks and its next wake, and tells the brain, once,
    /// of a published lease that stopped protecting capture before its capture ended.
    fn excluding(&mut self, now: Instant) {
        self.advance_watch(now);
        while let Some((ask, held)) = self.capture.next() {
            self.owed.push(Owed::Next(Next::Exclusion(ask, held)));
        }
        if let Some(at) = self.capture.wake() {
            self.owed.push(Owed::Next(Next::Wake(at)));
        }
        // shortcut: a link event that ends the connection revokes after the session is gone, so
        // its lapse is never sent; bind the lapse to that session once a release can publish.
        let (Some(lease), Some(session)) = (self.capture.lapsed(), &self.session) else {
            return;
        };
        if self
            .link
            .send_control(session, ControlToBrain::ExclusionLapsed { lease })
        {
            return;
        }
        // As a scene's refusal: a lapse the brain can't hear ends its connection.
        if let Some(session) = self.session.take() {
            session.close();
            self.forget_scenes();
            self.attention.disconnected();
            self.owed
                .push(Owed::Act(Act::End(self.link.clone(), session)));
        }
    }

    /// The request for the UI thread, with its deadline; a placement, which can make the dock's
    /// proxy, revokes a capture exclusion's lease first.
    fn post(&mut self, request: Request) -> Post {
        if matches!(request.op, Op::Place(_)) {
            self.capture.revoke();
        }
        let due = match request.op {
            Op::Bind => self.dock.due(),
            Op::Place(_) | Op::Hide => self.placing.due(),
            Op::Retire => None,
        };
        Post { request, due }
    }

    /// Applies one event, in the order the link sent it, and says what the root must do.
    #[expect(
        clippy::too_many_lines,
        reason = "the final match names every link event, so a new one needs its disposition"
    )]
    pub(crate) fn apply(&mut self, event: LinkEvent) -> Option<Act> {
        // Capture bookkeeping runs before the event is handled: ask whether a new event needs it.
        match &event {
            LinkEvent::State(_) => self.capture.revoke(),
            LinkEvent::CaptureDone {
                generation,
                capture_for,
            }
            | LinkEvent::CaptureFailed {
                generation,
                capture_for,
                ..
            } => self.capture.finished(*generation, *capture_for),
            _ => {}
        }
        self.erase_heard(&event);
        if self.quit {
            self.excluding(Instant::now());
            return None;
        }
        self.attention
            .apply(&event, || (Instant::now(), SystemTime::now()));
        let stopped_link = matches!(
            event,
            LinkEvent::State(LinkState::Failed | LinkState::StoreFull)
        ) && !matches!(self.linked, LinkState::Failed | LinkState::StoreFull);
        match &event {
            LinkEvent::Connected(session) if session.open() => self.linked = LinkState::Connected,
            LinkEvent::State(state) => self.linked = *state,
            _ => {}
        }
        let act = match event {
            LinkEvent::Connected(session) => {
                if let Scenes::Refused(refuser) = &mut self.scenes {
                    refuser.connected(session.generation());
                }
                let open = session.open();
                self.session = Some(session);
                #[expect(
                    clippy::redundant_closure_for_method_calls,
                    reason = "the method's path fixes the driver's lifetime before the borrow names it"
                )]
                self.drive(|driver| driver.connected());
                open.then_some(Act::Opened)
            }
            LinkEvent::State(state) => {
                self.session = None;
                self.forget_scenes();
                self.prefs.disconnected();
                match state {
                    // A placed dock's tray may offer Retry; the shell waits only once it shows.
                    LinkState::Failed | LinkState::StoreFull if self.offer_on_page() => None,
                    LinkState::Failed | LinkState::StoreFull
                        if matches!(self.placing.shown(), Shown::At(_)) && !self.dock.settled() =>
                    {
                        self.offers += 1;
                        self.offer = Offer::Asked(self.offers);
                        self.owed.push(Owed::Next(Next::Offer(Some(self.offers))));
                        None
                    }
                    LinkState::Failed | LinkState::StoreFull | LinkState::OutputUnavailable => {
                        self.ask_quit()
                    }
                    LinkState::Restarting => self.restart(),
                    LinkState::Reconnecting => Some(Act::Reconnecting),
                    LinkState::Connecting | LinkState::Connected => None,
                }
            }
            LinkEvent::Data {
                generation,
                message,
                bytes,
            } => match self.drive(|driver| driver.data(generation, bytes)) {
                Some(()) => None,
                None => self.frame(generation, scene_naming(&message), bytes),
            },
            LinkEvent::SceneData {
                generation,
                frame,
                bytes,
            } => {
                if matches!(self.scenes, Scenes::Drawn(_)) {
                    self.drive(|driver| driver.scene(generation, frame, bytes));
                    None
                } else {
                    self.frame(generation, scene_naming(&frame), bytes)
                }
            }
            // Control lists owe no credit; the drawing owner learns the connection's scenes.
            LinkEvent::ScenesV1 { generation, scenes } => {
                self.drive(|driver| driver.described(generation, &scenes));
                None
            }
            LinkEvent::Scenes(_) => {
                if let Some(generation) = self.session.as_ref().map(Session::generation) {
                    self.drive(|driver| driver.described(generation, &Bounded::default()));
                }
                None
            }
            // A maintenance connection's settings open nothing, not even the dock.
            LinkEvent::Settings { .. } if self.runs.maintenance_connection() => None,
            LinkEvent::Settings {
                generation,
                view,
                answer,
            } => {
                let update = if answer {
                    Update::Answer
                } else {
                    Update::Unsolicited
                };
                let pair = self.session.as_ref().map(|session| (&self.link, session));
                if self
                    .prefs
                    .receive_and_replay_dock(pair, generation, view, update)
                {
                    self.want_saved(self.prefs.dock_position_choice());
                }
                self.profile_opened(generation);
                None
            }
            // A refused save on this connection puts the dock back where the brain holds it.
            LinkEvent::Error { generation, error }
                if self
                    .session
                    .as_ref()
                    .is_some_and(|session| session.generation() == generation) =>
            {
                let (_, restore) = self.prefs.link_error(&error, Source::Account);
                self.want_saved(restore);
                None
            }
            LinkEvent::Voice { generation, view } => {
                self.prefs.receive_voice(
                    self.session.as_ref().filter(|s| s.open()).map(Session::generation),
                    generation,
                    view,
                );
                None
            }
            // The capture pass above settled these.
            LinkEvent::CaptureDone { .. }
            | LinkEvent::CaptureFailed { .. }
            // Stale: an error from another connection, or with none open, has no save to undo.
            | LinkEvent::Error { .. }
            // State the brain pushes unasked, on connect or on change, owes no reply.
            | LinkEvent::Account { .. }
            | LinkEvent::Connections { .. }
            | LinkEvent::GitHub { .. }
            | LinkEvent::ScreenHolds { .. }
            | LinkEvent::ThreadsChanged
            | LinkEvent::TaskAttention { .. }
            // The rest answer flows this shell never starts: turns, holds, queued audio, requests.
            | LinkEvent::TurnRefused { .. }
            | LinkEvent::RunState { .. }
            | LinkEvent::Focus { .. }
            | LinkEvent::DrawingNotice { .. }
            | LinkEvent::NarrationReady(_)
            | LinkEvent::VoiceHold { .. }
            | LinkEvent::HoldScreen { .. }
            | LinkEvent::TextReady { .. }
            | LinkEvent::SpokenRepliesDefaulted { .. }
            | LinkEvent::ModelChoice { .. }
            | LinkEvent::KeyStage { .. }
            | LinkEvent::GitHubError { .. }
            | LinkEvent::ActionState { .. }
            | LinkEvent::IssueRefused { .. }
            | LinkEvent::IssueUnavailable { .. }
            // This shell has no Clear command until its Privacy surface is wired.
            | LinkEvent::MainChatCleared { .. }
            | LinkEvent::HistoryCleanupPending { .. }
            // `erase_heard` took it.
            | LinkEvent::ProfileErase { .. }
            | LinkEvent::ThreadDeleted { .. } => None,
            // A debug brain's fixture-engine notice comes unasked on connect and owes no reply.
            #[cfg(debug_assertions)]
            LinkEvent::FixtureEngineActive { .. } => None,
        };
        let now = Instant::now();
        self.excluding(now);
        let before = self.kumo.at(now).run;
        self.tell_kumo(now);
        if let Run::Failed(at) = self.kumo.facts.run
            && (stopped_link || before != Run::Failed(at))
        {
            self.surface(
                SurfaceEvent::Peek(PeekEvent::Failed(if stopped_link { now } else { at })),
                now,
            );
        }
        act
    }

    /// The event channel ended, so the link is gone: quit, unless a failure already asked.
    pub(crate) fn closed(&mut self) -> Option<Act> {
        self.ask_quit()
    }

    fn ask_quit(&mut self) -> Option<Act> {
        self.end(Act::Quit)
    }

    /// The link ended for an erase: the shell ends for a fresh one, once, and nothing quits after.
    /// The window's row is owed first and the restart after it, so the root hears them in order.
    fn restart(&mut self) -> Option<Act> {
        self.erase_screen();
        if let Some(act) = self.end(Act::Restart) {
            self.owed.push(Owed::Act(act));
        }
        None
    }

    fn end(&mut self, act: Act) -> Option<Act> {
        self.voice.quit();
        self.offer = Offer::None;
        self.attention.disconnected();
        (!std::mem::replace(&mut self.quit, true)).then_some(act)
    }

    /// One delivered frame: its credit on its own connection, then a refusal of the scene a call
    /// draws on. A refusal the mailbox won't take seals the connection, as in the GPUI shell.
    fn frame(&mut self, generation: u64, naming: Option<Naming<'_>>, bytes: u32) -> Option<Act> {
        let Scenes::Refused(refuser) = &mut self.scenes else {
            return None;
        };
        let disposal = refuser.data(generation, naming.unwrap_or(Naming::Other), bytes)?;
        let session = self.session.as_ref()?;
        session.grant(disposal.credit);
        let scene = disposal.refuse?;
        if self
            .link
            .send_control(session, ControlToBrain::SceneFailed { scene })
        {
            return None;
        }
        let session = self.session.take()?;
        session.close();
        self.forget_scenes();
        self.attention.disconnected();
        Some(Act::End(self.link.clone(), session))
    }
}

/// An answer in time as the fixed kind the bind's log line names.
pub(crate) fn answer_kind(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Done => "done",
        Outcome::Failed(Failure::Refused) => "refused",
        Outcome::Failed(Failure::Gone) => "gone",
        Outcome::Failed(Failure::Lost) => "lost",
        Outcome::Failed(Failure::Os) => "os",
    }
}

/// [`serve`] with no native route and no role wired: the link alone, as it ran before the shell
/// had windows of its own.
#[cfg(test)]
pub(crate) async fn pump(
    link: Option<LinkHandle>,
    events: Receiver<LinkEvent>,
    act: impl FnMut(Act),
) {
    let (_, natives) = async_channel::unbounded();
    serve(link, events, natives, Report::wired(&[]), act, |_| {}).await;
}

/// The drawing's own route into the pump: the stage thread's events, and the one timer the
/// pump keeps for the drawing's earliest deadline, made by `timer` and dropped when replaced.
pub(crate) struct Stage<T> {
    pub(crate) events: Events,
    pub(crate) timer: T,
}

/// The production pump has no stage route, and so no drawing timer.
type NoStage = Stage<fn(Instant) -> Pending<()>>;

/// Drains the link's events in order for as long as it sends them, telling `act` what each asks,
/// and the native events beside them, telling `post` what to ask the UI thread and how the bind
/// ended; when both routes have one, each takes its turn, and after `TURNS` it lets the engine run
/// its other tasks. When the link's channel ends the binding retires and the pump asks for quit,
/// whatever the native route holds; the native route's end only stops its reads. `link` is
/// `None` when it never started.
pub(crate) async fn serve(
    link: Option<LinkHandle>,
    links: Receiver<LinkEvent>,
    natives: Receiver<NativeEvent>,
    report: Report,
    mut act: impl FnMut(Act),
    post: impl FnMut(Next),
) {
    let Some(link) = link else {
        act(Act::Quit);
        return;
    };
    run(
        Shell::new(link),
        links,
        natives,
        None::<NoStage>,
        report,
        act,
        post,
    )
    .await;
}

/// [`serve`] on `shell`, with the drawing's stage route as a third route when it has one:
/// then each of the three takes its turn, a turn more per poll, and after every event the pump
/// settles the drawing (its cut, its paint and its one deadline) before the next. When the link
/// ends, the stage's queued events are settled, so their leases are home, and not applied.
pub(crate) async fn run<F: Future<Output = ()>>(
    mut shell: Shell,
    links: Receiver<LinkEvent>,
    natives: Receiver<NativeEvent>,
    stage: Option<Stage<impl Fn(Instant) -> F>>,
    report: Report,
    mut act: impl FnMut(Act),
    mut post: impl FnMut(Next),
) {
    if let Some(next) = shell.start(report, Instant::now()) {
        post(Next::Post(next));
    }
    let turns = if stage.is_some() { TURNS + 1 } else { TURNS };
    let (mut events, timer) = stage.map_or((None, None), |stage| {
        (Some(stage.events), Some(stage.timer))
    });
    let mut wake = Wake {
        at: None,
        timer: timer.as_ref(),
    };
    let mut due = pin!(None::<F>);
    wake.settle(&mut shell, due.as_mut());
    settle(&mut shell, &mut act, &mut post);
    let mut natives = Some(natives);
    let mut turn = Route::Link;
    let mut ready = 0;
    loop {
        let heard = heard(
            &links,
            natives.as_ref(),
            events.as_ref(),
            due.as_mut(),
            turn,
            (&mut ready, turns),
        );
        match heard.await {
            Heard::Link(Ok(first)) => {
                let mut ready = batch(first, &links);
                for event in ready.drain(..) {
                    if let Some(next) = shell.apply(event) {
                        act(next);
                    }
                    wake.settle(&mut shell, due.as_mut());
                    settle(&mut shell, &mut act, &mut post);
                }
                ready.attribute(ready.capacity() * size_of::<LinkEvent>());
                turn = Route::Native;
            }
            Heard::Link(Err(RecvError)) => break,
            Heard::Native(Ok(event)) => {
                if let Some(next) = shell.native(event, Instant::now()) {
                    post(Next::Post(next));
                }
                if let Some(verdict) = shell.decided.take() {
                    post(Next::Bound(verdict));
                }
                if std::mem::take(&mut shell.ended) {
                    post(Next::Destroyed);
                }
                wake.settle(&mut shell, due.as_mut());
                settle(&mut shell, &mut act, &mut post);
                turn = Route::Stage;
            }
            Heard::Native(Err(RecvError)) => natives = None,
            Heard::Stage(Ok(event)) => {
                shell.stage(event);
                wake.settle(&mut shell, due.as_mut());
                settle(&mut shell, &mut act, &mut post);
                turn = Route::Link;
            }
            Heard::Stage(Err(RecvError)) => {
                events = None;
                shell.stage_ended();
                wake.settle(&mut shell, due.as_mut());
                settle(&mut shell, &mut act, &mut post);
            }
            Heard::Due => {
                wake.at = None;
                due.set(None);
                shell.due(Instant::now());
                wake.settle(&mut shell, due.as_mut());
                settle(&mut shell, &mut act, &mut post);
            }
        }
    }
    if let Some(events) = &events {
        shell.drain(events);
    }
    if let Some(hide) = shell.close_panel() {
        post(hide);
    }
    if let Some(watch) = shell.watch.take() {
        watch.changed.set();
        post(Next::Watch(WatchAsk::Stop));
    }
    if let Some(next) = shell.retire() {
        post(Next::Post(next));
    }
    if let Some(next) = shell.closed() {
        act(next);
    }
}

/// The drawing's one timer: the deadline it is set for, and how to make one.
struct Wake<'a, T> {
    at: Option<Instant>,
    timer: Option<&'a T>,
}

impl<T: Fn(Instant) -> F, F: Future<Output = ()>> Wake<'_, T> {
    /// Settles the drawing after an event, and sets the timer again only if its deadline moved,
    /// dropping the one it replaces.
    fn settle(&mut self, shell: &mut Shell, mut due: Pin<&mut Option<F>>) {
        let at = shell.drawn();
        let Some(timer) = self.timer.filter(|_| at != self.at) else {
            return;
        };
        self.at = at;
        due.set(at.map(timer));
    }
}

/// Hands the root what the last event owed, in order.
fn settle(shell: &mut Shell, act: &mut impl FnMut(Act), post: &mut impl FnMut(Next)) {
    shell.erase_screen();
    for owed in shell.owed.drain(..) {
        match owed {
            Owed::Act(next) => act(next),
            Owed::Next(next) => post(next),
        }
    }
}

/// A route's queued event or its end, as a waiter would hear them; none while it is empty.
fn taken<T>(tried: Result<T, TryRecvError>) -> Option<Result<T, RecvError>> {
    match tried {
        Ok(event) => Some(Ok(event)),
        Err(TryRecvError::Closed) => Some(Err(RecvError)),
        Err(TryRecvError::Empty) => None,
    }
}

enum Heard {
    Link(Result<LinkEvent, RecvError>),
    Native(Result<NativeEvent, RecvError>),
    Stage(Result<StageEvent, RecvError>),
    /// The drawing's timer fired.
    Due,
}

/// Which route goes first when more than one has an event; the others follow in this order.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    Link,
    Native,
    Stage,
}

impl Route {
    /// This route, then the ones after it in turn.
    fn order(self) -> [Self; 3] {
        match self {
            Self::Link => [Self::Link, Self::Native, Self::Stage],
            Self::Native => [Self::Native, Self::Stage, Self::Link],
            Self::Stage => [Self::Stage, Self::Link, Self::Native],
        }
    }
}

/// The next event of any route, `first`'s polled first and the rest in turn, each once a wake, after
/// the drawing's timer; `natives` and `stage` are `None` once their route has ended or when there is
/// none. `ready` counts the turns taken since the pump last waited: at `turns` this returns once,
/// already woken, before it polls anything.
async fn heard<F: Future<Output = ()>>(
    links: &Receiver<LinkEvent>,
    natives: Option<&Receiver<NativeEvent>>,
    stage: Option<&Events>,
    mut due: Pin<&mut Option<F>>,
    first: Route,
    (ready, turns): (&mut usize, usize),
) -> Heard {
    let mut link = pin!(links.recv());
    let mut native = pin!(natives.map(Receiver::recv));
    let mut next = |cx: &mut Context<'_>| {
        if let Some(timer) = due.as_mut().as_pin_mut()
            && timer.poll(cx).is_ready()
        {
            return Poll::Ready(Heard::Due);
        }
        // A queued event is taken without a waiter, so a backlog on one route registers none on
        // the idle others.
        for route in first.order() {
            let queued = match route {
                Route::Link => taken(links.try_recv()).map(Heard::Link),
                Route::Native => natives
                    .and_then(|natives| taken(natives.try_recv()))
                    .map(Heard::Native),
                Route::Stage => stage
                    .and_then(|stage| taken(stage.try_recv()))
                    .map(Heard::Stage),
            };
            if let Some(heard) = queued {
                return Poll::Ready(heard);
            }
        }
        for route in first.order() {
            let heard = match route {
                Route::Link => link.as_mut().poll(cx).map(Heard::Link),
                Route::Native => match native.as_mut().as_pin_mut() {
                    Some(native) => native.poll(cx).map(Heard::Native),
                    None => Poll::Pending,
                },
                Route::Stage => match stage {
                    Some(stage) => stage.poll_recv(cx).map(Heard::Stage),
                    None => Poll::Pending,
                },
            };
            if heard.is_ready() {
                return heard;
            }
        }
        Poll::Pending
    };
    poll_fn(|cx| {
        if *ready == turns {
            *ready = 0;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        let heard = next(cx);
        match &heard {
            Poll::Pending => *ready = 0,
            Poll::Ready(
                Heard::Link(Ok(_)) | Heard::Native(Ok(_)) | Heard::Stage(Ok(_)) | Heard::Due,
            ) => *ready += 1,
            Poll::Ready(_) => {}
        }
        heard
    })
    .await
}

/// `answer`'s output if it ends before `due` does, else `None`, with `answer` left to finish:
/// how a wait on another thread sees its deadline. Dropped, it leaves `answer` as it was.
pub(crate) async fn before<T>(
    mut answer: Pin<&mut impl Future<Output = T>>,
    due: impl Future<Output = ()>,
) -> Option<T> {
    let mut due = pin!(due);
    poll_fn(|cx| {
        if let Poll::Ready(output) = answer.as_mut().poll(cx) {
            return Poll::Ready(Some(output));
        }
        due.as_mut().poll(cx).map(|()| None)
    })
    .await
}

/// The quit's wait for the binding's retire, all by one `deadline`: until `settled` ends, as the
/// pump drops its sender once nothing is owed, then until `barrier()` ends, a no-op it queues on
/// the UI thread behind the retire. `settled` is `None` when the pump had already ended. A
/// deadline that ends the first wait skips the second.
pub(crate) async fn retired<B: Future>(
    settled: Option<impl Future>,
    barrier: impl FnOnce() -> B,
    deadline: impl Future<Output = ()>,
) {
    let mut deadline = pin!(deadline);
    if let Some(settled) = settled {
        let settled = pin!(settled);
        if before(settled, deadline.as_mut()).await.is_none() {
            return;
        }
    }
    let _ran = before(pin!(barrier()), deadline.as_mut()).await;
}

/// Starts the scene dropper, then the link on `Legacy` with no audio output announced, so the
/// brain makes no speech for it. `None` when either can't start, and the pump asks for quit;
/// nothing then holds the sender, so no clone of it outlives the link.
pub(crate) fn started() -> (Option<LinkHandle>, Receiver<LinkEvent>) {
    // Unbounded and always drained: a Legacy admission can poll a full receiver forever.
    let (sender, events) = async_channel::unbounded();
    let link = kumochi_scene::deferred::start()
        .and_then(|()| link::prepare(sender, AudioSession::Legacy, Narration::Plain))
        .and_then(|(link, start)| start.spawn(|_| DrawingText::default()).map(|()| link))
        .ok();
    (link, events)
}

/// The one quit: every way out asks it, and only the first ask goes on.
#[derive(Debug)]
pub(crate) struct Quit {
    backstop: Backstop,
    link: Option<LinkHandle>,
    asked: Cell<bool>,
}

/// What a begun quit waits for before `NativeShell`'s `quit()`.
#[derive(Debug)]
pub(crate) enum Begun {
    /// `finish_quit` on this link, off the engine thread, since it can take 13 s.
    Finish(LinkHandle),
    /// Nothing: quit now.
    Now,
    /// An erase ended the link: no Quit is marked or sent, and the process ends with
    /// `SHELL_EXIT_RESTART` for the fresh shell the brain starts.
    Restart,
}

impl Quit {
    pub(crate) fn new(backstop: Backstop, link: Option<LinkHandle>) -> Self {
        Self {
            backstop,
            link,
            asked: Cell::new(false),
        }
    }

    /// The first ask arms the backstop's grace, then marks Quit on the link; later asks get
    /// `None`.
    pub(crate) fn begin(&self) -> Option<Begun> {
        if self.asked.replace(true) {
            return None;
        }
        // A restart the link already decided wins: no Quit is marked after it.
        if self.link.as_ref().is_some_and(LinkHandle::restarting) {
            self.backstop.restarting(Instant::now());
            return Some(Begun::Restart);
        }
        self.backstop.tell(Order::Quitting(Instant::now()));
        Some(match &self.link {
            Some(link) if link.begin_quit() => Begun::Finish(link.clone()),
            _ => Begun::Now,
        })
    }

    /// The restart takes the one ask, so no quit follows it, and arms the grace; it never marks
    /// Quit on the link, which already ended. `None` once anything asked.
    pub(crate) fn restart(&self) -> Option<Begun> {
        if self.asked.replace(true) {
            return None;
        }
        self.backstop.restarting(Instant::now());
        Some(Begun::Restart)
    }
}

#[cfg(test)]
#[path = "shell_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "capture_tests.rs"]
mod capture_tests;

#[cfg(test)]
#[path = "shell_native_tests.rs"]
mod native_tests;

#[cfg(test)]
#[path = "shell_drawing_tests.rs"]
mod drawing_tests;

#[cfg(test)]
#[path = "shell_erase_tests.rs"]
mod erase_tests;
