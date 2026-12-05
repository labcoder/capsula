//! The drawing owner for this shell: shell-core's sequences over the link, its session and
//! settings as the reducer holds them, the presenter and the renderer's painter beside them, and
//! what the pump owes them after each event. Dormant: only tests build it until drawings are
//! switched on, so production still refuses every drawing (docs/development/shell-nsh.md).

use std::convert::Infallible;
use std::fmt;
use std::io;
use std::time::{Duration, Instant};

use std::sync::Arc;
use std::task::{Context, Poll};

use async_channel::{RecvError, Sender, TryRecvError};
use atomic_waker::AtomicWaker;
use concurrent_queue::{ConcurrentQueue, PopError, PushError};
use kumochi_protocol::geometry::WindowRef;
use kumochi_protocol::message::{
    ControlToBrain, DataToShell, LeaseGeneration, MAX_VISIBLE_SCENES, MaxFrameRate,
    SceneDescriptorV1,
};
use kumochi_render::limits::{PICTURES, SINK_EVENTS};
use kumochi_render::{Event, EventSink, HostId, Open, Painter, Report, RequestId, Stack, Stager};
use kumochi_scene::deferred::Deferred;
use kumochi_scene::display::TextMeasure;
#[cfg(test)]
use kumochi_scene::geom::Rect;
use kumochi_scene::layout::{DEFAULT_CANVAS, SurfaceGeometry};
use kumochi_scene::text::Bounded;
use kumochi_scene::theme::Theme;
use kumochi_shell_core::link::policy::Sent;
use kumochi_shell_core::link::{LinkHandle, Session};
use kumochi_shell_core::presence::drawing_host::machine::{
    DrawingHost, HostError, HostPort, Opened, Terms,
};
use kumochi_shell_core::presence::frame_rate::FrameLoop;
use kumochi_shell_core::presence::geometry::Layout;
use kumochi_shell_core::presence::stage::machine::{Placed, settle};
use kumochi_shell_core::presenter::owner::{self, Port};
use kumochi_shell_core::presenter::{Completion, Presenter, Sample};
use kumochi_shell_core::settings::Settings;

use crate::platform::shell::{Act, DockGeometry};

mod prepare;

/// A preparation to run off the engine thread with a text measure.
pub(crate) type Work = Box<dyn FnOnce(&mut dyn TextMeasure) -> Completion + Send>;

/// Runs a preparation off the engine thread; its completion comes back to the pump.
pub(crate) type Spawn = Box<dyn FnMut(Work)>;

/// The scene watchdog's deadline and the session it was armed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Watchdog {
    pub(crate) deadline: Instant,
    pub(crate) generation: Option<u64>,
}

/// How long the drawings wait for the dock and the host to agree on a new scale before they're
/// refused.
// shortcut: a margin over a display change's dock pass and host reopen, neither measured; measure
// both before drawings are switched on (OSC-1359).
const SCALE_WAIT: Duration = Duration::from_secs(2);

/// The stage thread's route to the pump: a lock-free queue as deep as [`SINK_EVENTS`], which the
/// stage never has more unsettled than, and the pump's waker. The queue never waits, locks or
/// allocates, and an event it can't take comes back; closing it ends posts, and the pump hears the
/// end once it has taken what was queued.
// shortcut: waking a waiting pump runs NativeShell's task waker, which takes its own locks; measure
// the stage's post through that wake before drawings are switched on (OSC-1359).
struct Route {
    queue: ConcurrentQueue<Event>,
    waker: AtomicWaker,
}

/// The stage thread's end of the route.
pub(crate) struct Sink(Arc<Route>);

impl EventSink for Sink {
    fn post(&self, event: Event) -> Result<(), Event> {
        self.0.queue.push(event).map_err(PushError::into_inner)?;
        self.0.waker.wake();
        Ok(())
    }
}

/// The stage is gone.
impl Drop for Sink {
    fn drop(&mut self) {
        self.0.queue.close();
        self.0.waker.wake();
    }
}

#[cfg(test)]
impl Sink {
    /// The events posted and not yet taken.
    pub(crate) fn len(&self) -> usize {
        self.0.queue.len()
    }
}

/// The pump's end of the route.
pub(crate) struct Events(Arc<Route>);

impl Events {
    /// The next event, without waiting.
    pub(crate) fn try_recv(&self) -> Result<Event, TryRecvError> {
        self.0.queue.pop().map_err(|error| match error {
            PopError::Empty => TryRecvError::Empty,
            PopError::Closed => TryRecvError::Closed,
        })
    }

    /// The next event, or the route's end once nothing is queued; `cx` is woken by the next post.
    pub(crate) fn poll_recv(&self, cx: &mut Context<'_>) -> Poll<Result<Event, RecvError>> {
        let heard = |tried| match tried {
            Ok(event) => Poll::Ready(Ok(event)),
            Err(TryRecvError::Closed) => Poll::Ready(Err(RecvError)),
            Err(TryRecvError::Empty) => Poll::Pending,
        };
        if let Poll::Ready(event) = heard(self.try_recv()) {
            return Poll::Ready(event);
        }
        self.0.waker.register(cx.waker());
        heard(self.try_recv())
    }

    /// Ends posts; what was queued can still be taken.
    pub(crate) fn close(&self) {
        self.0.queue.close();
    }
}

/// The pump is gone: later posts come back to the stage.
impl Drop for Events {
    fn drop(&mut self) {
        self.close();
    }
}

/// A painter's sink and the pump's end of its route.
pub(crate) fn route() -> (Sink, Events) {
    let route = Arc::new(Route {
        queue: ConcurrentQueue::bounded(SINK_EVENTS),
        waker: AtomicWaker::new(),
    });
    (Sink(Arc::clone(&route)), Events(route))
}

/// The window the drawing host sits directly behind: the dock's, as its last confirmed placement
/// pass read it. Only whether there is one prints.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Anchor(pub(crate) WindowRef);

impl fmt::Debug for Anchor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Anchor").field("anchored", &true).finish()
    }
}

/// The restack for the current anchor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Restack {
    None,
    /// Sent: its receipt answers for the anchor.
    Sent(RequestId),
    /// Waiting behind the one out; its id comes when the painter sends it.
    Waiting,
}

/// The drawing owner's state beside the shell's link: the presenter, the painter, and what the
/// pump owes them.
pub(crate) struct Drawings {
    presenter: Presenter,
    frames: FrameLoop,
    watchdog: Option<Watchdog>,
    painter: Painter,
    spawn: Spawn,
    /// The last sample the owner synced, for the host.
    sample: Option<Sample>,
    /// A sample changed since the painter last had one.
    dirty: bool,
    /// The painter's due `overdue` was asked at and that still stands, so it isn't woken for again.
    asked: Option<Instant>,
    /// The renderer's host, driven by its receipts; paints count only while it counts them.
    host: DrawingHost<HostId>,
    /// The window the host sits behind, from the dock's last confirmed placement pass.
    anchor: Option<WindowRef>,
    /// The restack for the current anchor, whose receipt can retire the host.
    restack: Restack,
    /// A receipt left the host unable to show the drawing: refused at the next settle, in place of
    /// its first sync.
    refuse: bool,
    /// The quit's wait for the host's proof: dropped once no retire is out.
    proved: Option<Sender<()>>,
    /// A cut is owed to the painter. Owing one twice owes one.
    cut: bool,
    /// The dock's last settled placement, which drawings keep clear of.
    dock: Option<DockGeometry>,
    /// The stage drawings were last given, kept through a panel closing while they show.
    placed: Option<Placed>,
    /// The host and the scale it opened at, from its open's receipt.
    host_scale: Option<(HostId, f32)>,
    /// While the scales disagree, when the drawings are refused if they still do; none while they
    /// agree.
    mismatch: Option<Instant>,
    /// What the root must do: a sealed session's end.
    acts: Vec<Act>,
}

impl Drawings {
    /// `painter` posts to the route the pump reads; `spawn`'s completions come back to it too.
    pub(crate) fn new(presenter: Presenter, painter: Painter, spawn: Spawn) -> Self {
        Self {
            presenter,
            frames: FrameLoop::default(),
            watchdog: None,
            painter,
            spawn,
            sample: None,
            dirty: false,
            asked: None,
            host: DrawingHost::default(),
            anchor: None,
            restack: Restack::None,
            refuse: false,
            proved: None,
            cut: false,
            dock: None,
            placed: None,
            host_scale: None,
            mismatch: None,
            acts: Vec::new(),
        }
    }

    /// What the switch builds: a presenter on the overlay surface staged by the renderer's
    /// `Stager`, a painter that shapes labels in the measure's family and posts to the returned
    /// route, and the preparation threads, whose completions go to `done`.
    ///
    /// # Errors
    /// The OS refused a preparation thread.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "nothing builds the drawing owner until the switch"
        )
    )]
    pub(crate) fn start(
        done: impl Fn(Completion) + Clone + Send + 'static,
    ) -> io::Result<(Self, Events)> {
        let spawn = prepare::workers(done)?;
        let (sink, events) = route();
        let surface = SurfaceGeometry::Overlay {
            default_canvas: DEFAULT_CANVAS,
        };
        let presenter =
            Presenter::new(surface, Arc::new(Theme::default()), Box::new(Stager::new()));
        let painter = Painter::new(Box::new(sink), prepare::FAMILY);
        Ok((Self::new(presenter, painter, spawn), events))
    }

    /// The stage drawings were last given.
    #[cfg(test)]
    pub(crate) fn stage(&self) -> Option<Rect> {
        self.placed.map(|placed| placed.stage())
    }

    /// Whether a frame drawn now lands in the units it was placed in: false while the host whose
    /// paints count shows at another scale than the dock settled at. A host that can't paint
    /// (opening, uncounted, retiring or lost) disagrees with nothing, so it keeps no scale wait.
    fn scales_agree(&self) -> bool {
        let counted = self.host.tracked().filter(|_| self.host.counted());
        let host = self.host_scale.filter(|(host, _)| Some(*host) == counted);
        let dock = self.dock.map(|g| g.scale);
        host.zip(dock)
            .is_none_or(|((_, host), dock)| host.to_bits() == dock.to_bits())
    }

    /// The owed cut, once: true when a cut came since the last take.
    fn take_cut(&mut self) -> bool {
        std::mem::take(&mut self.cut)
    }

    /// What the root must do, in order.
    pub(crate) fn take_acts(&mut self) -> std::vec::Drain<'_, Act> {
        self.acts.drain(..)
    }

    pub(crate) fn watchdog(&self) -> Option<Watchdog> {
        self.watchdog
    }

    /// Closes the route, so a later post comes back to the stage, then settles the events it
    /// still holds without applying them, so their leases are home.
    pub(crate) fn drain(&mut self, events: &Events) {
        events.close();
        let frames = self.presenter.frames();
        while let Ok(event) = events.try_recv() {
            let _settled = self.painter.take(event, &frames.borrow(), Instant::now());
        }
    }

    /// Opens the host for a visible sample, as a settle would, and keeps that sample until the
    /// owner syncs another; the open's receipt shows it.
    #[cfg(test)]
    pub(crate) fn open(&mut self) {
        let sample = Sample {
            visible: true,
            changed: false,
        };
        self.sample = Some(sample);
        let terms = self.terms(Instant::now());
        let frames = self.presenter.frames();
        let opened = self
            .host
            .sync(&mut HostDriver(&mut self.painter), &frames, sample, terms);
        assert_eq!(opened, Ok(()), "the open is sent");
    }

    /// What the host machine is called with now: no lease, until the drawing slot is bound to the
    /// host (OSC-1378).
    fn terms(&self, now: Instant) -> Terms {
        Terms {
            now,
            behind: self.anchor,
            lease: None,
        }
    }
}

/// The dock as the shared placement keeps drawings clear of it: the pill's corridor with the
/// peek's card, Kumo's square above the card, and the overlay they're drawn in.
fn footprint(g: &DockGeometry) -> Layout {
    Layout {
        dock: g.shapes.bounds(),
        panel: g.shapes.kumo(),
        overlay: g.envelope,
    }
}

/// The host machine's port onto the renderer's painter.
struct HostDriver<'a>(&'a mut Painter);

impl HostPort for HostDriver<'_> {
    type Host = HostId;

    fn open(
        &mut self,
        now: Instant,
        behind: Option<WindowRef>,
        lease: Option<LeaseGeneration>,
    ) -> Option<HostId> {
        self.0
            .open_with(now, Open { behind, lease })
            .map(|(host, _)| host)
    }

    fn retire(&mut self, now: Instant, host: HostId) -> bool {
        self.0.retire(host, now).is_some()
    }

    fn shown(&mut self, host: HostId) {
        self.0.shown(host);
    }

    fn hidden(&mut self, host: HostId) {
        self.0.hidden(host);
    }

    // shortcut: no lease is passed, so bind and revoke never run, and gone has no slot to free;
    // binding the drawing slot to the host under a lease is OSC-1378, before drawings switch on.
    fn bind(&mut self, _host: HostId, _lease: LeaseGeneration) {}

    fn revoke(&mut self, _lease: LeaseGeneration) {}

    fn gone(&mut self, _now: Instant, _host: HostId) {}
}

/// shell-core's `owner::Port` over this shell: the link, its session and settings, and the drawing
/// state.
pub(crate) struct Driver<'a> {
    pub(crate) link: &'a LinkHandle,
    pub(crate) session: &'a mut Option<Session>,
    pub(crate) prefs: &'a Settings,
    pub(crate) drawings: &'a mut Drawings,
}

impl Driver<'_> {
    /// The reducer holds a new session: the presenter starts on it, no answer to a frame of the
    /// last one reaches it, and the host follows what is left to draw.
    pub(crate) fn connected(&mut self) {
        self.drawings.painter.reconnect();
        if let Some(generation) = self.generation() {
            self.drawings.presenter.connected(generation);
        }
        // Recovered drawings start on a cleared screen, so none keeps the last session's stage.
        self.drawings.placed = None;
        owner::draw_changed(self);
    }

    /// The connection's `ScenesV1`; a legacy `Scenes` passes an empty list.
    pub(crate) fn described(
        &mut self,
        generation: u64,
        scenes: &Bounded<SceneDescriptorV1, MAX_VISIBLE_SCENES>,
    ) {
        let effects = self
            .drawings
            .presenter
            .described(generation, scenes, Instant::now());
        owner::scene_effects(self, effects);
    }

    /// One scene frame, stale ones included, so the presenter drops them: it earns what the
    /// presenter credits. Every frame is a live run's until this shell records stopped runs
    /// and maps them through `scene_disposition`, so a stopped run's late commit is still prepared.
    /// A frame of the current session places the drawings first, so a new one takes the best stage.
    pub(crate) fn scene(&mut self, generation: u64, frame: Deferred<DataToShell>, bytes: u32) {
        if self.generation() == Some(generation) {
            self.place();
        }
        let effects = self
            .drawings
            .presenter
            .data(generation, frame, bytes, Instant::now());
        owner::scene_effects(self, effects);
    }

    /// Any other data frame: its bytes, on its own connection only.
    pub(crate) fn data(&mut self, generation: u64, bytes: u32) {
        if let Some(session) = self
            .session
            .as_ref()
            .filter(|session| session.generation() == generation && bytes > 0)
        {
            session.grant(bytes);
        }
    }

    /// The link left the connection: its session and drawings go at once, with a cut.
    pub(crate) fn ended(&mut self) {
        owner::forget_scene_connection(self);
        owner::draw_changed(self);
    }

    /// One of the stage thread's events: the painter settles it, a failed or counted paint is
    /// acknowledged, a tick draws a frame, and a barrier's report asks after an overdue host.
    pub(crate) fn stage(&mut self, event: Event) {
        let now = Instant::now();
        let frames = self.drawings.presenter.frames();
        let taken = self.drawings.painter.take(event, &frames.borrow(), now);
        drop(frames);
        if taken.counted {
            self.drawings.host.painted();
        }
        if let Some(sent) = taken.restacked
            && self.drawings.restack == Restack::Waiting
        {
            self.drawings.restack = Restack::Sent(sent);
        }
        if let Some(report) = taken.report {
            self.receipt(report, now);
        }
        if taken.failed || taken.counted {
            let Ok(()) = owner::ack_paint(self, taken.failed);
        }
        match taken.report {
            Some(
                Report::Tick(tick)
                | Report::Frame {
                    tick: Some(tick), ..
                },
            ) => self.frame(tick.interval),
            Some(Report::Barrier { .. }) => owner::overdue(self, now),
            _ => {}
        }
    }

    /// A worker's preparation is done.
    pub(crate) fn prepared(&mut self, done: Completion) {
        let Ok(()) = owner::completed(self, done);
    }

    /// The pump's timer for [`Driver::settle`]'s deadline fired: the watchdog fires if its
    /// deadline is past, a painter due that is past asks after an overdue host, and a scale wait
    /// that is past refuses the drawings, again each wait while the scales still disagree.
    pub(crate) fn due(&mut self, now: Instant) {
        if let Some(watchdog) = self.drawings.watchdog.filter(|w| w.deadline <= now) {
            let Ok(()) = owner::watchdog_fired(self, watchdog.deadline, watchdog.generation);
        }
        if let Some(due) = self.drawings.painter.next_due().filter(|due| *due <= now) {
            self.drawings.asked = Some(due);
            owner::overdue(self, now);
        }
        if self.drawings.mismatch.is_some_and(|at| at <= now) {
            self.drawings.mismatch = Some(now + SCALE_WAIT);
            owner::refuse(self, now);
        }
    }

    /// Follows the scales at each settle. Losing agreement fences every frame submitted before,
    /// so none counts in the old units, and starts the wait; regaining it ends the wait. Either
    /// way the drawing is painted again once they agree.
    fn follow_scales(&mut self, now: Instant) {
        let drawings = &mut *self.drawings;
        let agree = drawings.scales_agree();
        if agree == drawings.mismatch.is_none() {
            return;
        }
        drawings.mismatch = (!agree).then_some(now + SCALE_WAIT);
        drawings.cut |= !agree;
        drawings.dirty = true;
    }

    /// What the pump owes the drawing after each event, in order: the owed cut, so it fences
    /// every later submission; one paint of the committed sample when it changed or the painter
    /// owes one, again after each picture that failed to record, whose refusal can cut; then the
    /// earliest deadline to wake for, the watchdog's or the painter's, none at rest.
    pub(crate) fn settle(&mut self) -> Option<Instant> {
        self.host_turn();
        self.follow_scales(Instant::now());
        let mut failures = 0;
        loop {
            let now = Instant::now();
            let frames = self.drawings.presenter.frames();
            if self.drawings.take_cut() {
                self.drawings.painter.cut(&frames.borrow(), now);
            }
            // A frame in the other scale's units would land in the wrong place: it stays owed.
            if !self.drawings.scales_agree() {
                break;
            }
            let owed = std::mem::take(&mut self.drawings.dirty) || self.drawings.painter.owed();
            // Each failure drops a picture, so a fifth would mean the painter broke its word.
            if !owed || failures > PICTURES {
                break;
            }
            let pass = self.drawings.painter.paint(&frames.borrow(), now);
            drop(frames);
            if !pass.failed {
                break;
            }
            failures += 1;
            let Ok(()) = owner::ack_paint(self, true);
        }
        if !self.drawings.host.awaiting() {
            self.drawings.proved = None;
        }
        self.deadline()
    }

    /// The host's turn before the paint: a refusal a receipt owes, in place of the first sync, or
    /// a sync that refuses when the host can't show the sample; after a refusal, one sync of what
    /// it left. One refusal per settle: a sample still refused is owed to the next.
    fn host_turn(&mut self) {
        if self.link.is_quitting() {
            self.retire_last();
        }
        let refused = std::mem::take(&mut self.drawings.refuse) || self.sync_host().is_err();
        if refused {
            owner::refuse(self, Instant::now());
            self.drawings.refuse = self.sync_host().is_err();
        }
    }

    /// Opens the host for the latest sample if it has something to paint, and retires it if not.
    fn sync_host(&mut self) -> Result<(), HostError> {
        let Some(sample) = self.drawings.sample else {
            return Ok(());
        };
        let drawings = &mut *self.drawings;
        let terms = drawings.terms(Instant::now());
        let frames = drawings.presenter.frames();
        let port = &mut HostDriver(&mut drawings.painter);
        drawings.host.sync(port, &frames, sample, terms)
    }

    /// One of the stage's reports for the host: its receipts go to the host machine, and one that
    /// leaves the drawing unshowable owes a refusal.
    fn receipt(&mut self, report: Report, now: Instant) {
        let drawings = &mut *self.drawings;
        let terms = drawings.terms(now);
        let frames = drawings.presenter.frames();
        let host = &mut drawings.host;
        let port = &mut HostDriver(&mut drawings.painter);
        let done = match report {
            Report::Opened {
                host: opened,
                result,
                ..
            } => {
                let opened_as = result.map_or_else(
                    |failure| Opened::Failed { gone: failure.gone },
                    |opened| Opened::Shown(opened.excluded),
                );
                let done = host.opened(port, &frames, opened, opened_as, terms);
                if let (Ok(shown), Some(tracked)) = (result, host.tracked())
                    && tracked == opened
                {
                    drawings.host_scale = Some((opened, shown.scale));
                }
                done
            }
            Report::Retired {
                host: retired,
                gone,
                ..
            } => host.retired(port, retired, gone, terms),
            Report::Ended { host: ended, .. } => host.ended(port, &frames, ended, terms),
            Report::Restacked {
                request,
                host: placed,
                stack,
            } if drawings.restack == Restack::Sent(request) => {
                drawings.restack = Restack::None;
                if stack == Stack::Wrong {
                    host.ended(port, &frames, placed, terms)
                } else {
                    Ok(())
                }
            }
            Report::Stopped {
                host: stopped,
                gone,
            } => {
                host.stopped(port, &frames, stopped, gone, terms);
                Err(HostError::Lost)
            }
            _ => Ok(()),
        };
        drawings.refuse |= done.is_err();
    }

    /// The stage's route ended: the renderer opens no host again, and every drawing, a pending one
    /// included, is refused at the next settle. After a `Stopped` it finds nothing more to refuse.
    pub(crate) fn stage_ended(&mut self) {
        let drawings = &mut *self.drawings;
        let terms = drawings.terms(Instant::now());
        let frames = drawings.presenter.frames();
        let port = &mut HostDriver(&mut drawings.painter);
        drawings.host.stopped(port, &frames, None, false, terms);
        drawings.refuse = true;
    }

    /// The dock's last confirmed placement pass named `anchor`, or none is confirmed: a host opening
    /// or open is placed behind the new anchor, and an older restack's receipt no longer counts.
    pub(crate) fn anchored(&mut self, anchor: Option<Anchor>) {
        let drawings = &mut *self.drawings;
        drawings.anchor = anchor.map(|anchor| anchor.0);
        drawings.restack = Restack::None;
        if let (Some(behind), Some(host)) = (drawings.anchor, drawings.host.tracked()) {
            drawings.restack = drawings
                .painter
                .restack(host, behind)
                .map_or(Restack::Waiting, Restack::Sent);
        }
    }

    /// The dock settled at `g`: drawings take the free stage beside it, in its scale's units, and
    /// a changed stage is drawn again. A drag preview isn't a placement, so it moves nothing.
    pub(crate) fn docked(&mut self, g: DockGeometry) {
        if g.preview.is_some() {
            return;
        }
        self.drawings.dock = Some(g);
        if self.restage() {
            owner::draw_changed(self);
        }
    }

    /// Gives the presenter the free stage beside the dock's last settled placement, keeping the
    /// last one while it shows a drawing and still fits; whether the presenter's stage changed.
    fn restage(&mut self) -> bool {
        let drawings = &mut *self.drawings;
        let Some(g) = drawings.dock else {
            return false;
        };
        let shown = drawings
            .placed
            .filter(|_| drawings.presenter.holds_scenes());
        let panel = g.panel.map(|_| g.shapes.panel().rect);
        let placed = settle(shown, g.area, footprint(&g), g.scale, panel);
        drawings.placed = Some(placed);
        drawings.presenter.set_stage(placed.stage())
    }

    /// The quit began: the host is retired for the last time, and `proved` is held until its
    /// proof, so the quit can wait for it.
    pub(crate) fn quit(&mut self, proved: Sender<()>) {
        self.retire_last();
        self.drawings.proved = self.drawings.host.awaiting().then_some(proved);
    }

    /// Retires the host for the last time; again changes nothing.
    fn retire_last(&mut self) {
        let drawings = &mut *self.drawings;
        let terms = drawings.terms(Instant::now());
        let frames = drawings.presenter.frames();
        let port = &mut HostDriver(&mut drawings.painter);
        drawings.host.quit(port, &frames, terms);
    }

    /// The watchdog's deadline, the scale wait's or the painter's next due, whichever is first. A
    /// due already asked and still standing is left out, so the pump never wakes for it again; a
    /// closed painter has none.
    fn deadline(&self) -> Option<Instant> {
        let painter = &self.drawings.painter;
        let due = (!painter.closed())
            .then(|| painter.next_due())
            .flatten()
            .filter(|due| Some(*due) != self.drawings.asked);
        let watchdog = self.drawings.watchdog.map(|watchdog| watchdog.deadline);
        watchdog
            .into_iter()
            .chain(self.drawings.mismatch)
            .chain(due)
            .min()
    }

    /// One tick: a frame, and another tick while the drawing moves.
    fn frame(&mut self, refresh: Option<Duration>) {
        let wanted = owner::frame_at(self, Instant::now(), refresh);
        if !matches!(wanted, Ok(true)) || !self.arm_frame() {
            self.drawings.frames.idle();
        }
    }

    fn end(&mut self, session: Session) {
        self.drawings
            .acts
            .push(Act::End(self.link.clone(), session));
    }
}

impl Port for Driver<'_> {
    type Error = Infallible;

    fn presenter(&mut self) -> &mut Presenter {
        &mut self.drawings.presenter
    }

    fn frames(&mut self) -> &mut FrameLoop {
        &mut self.drawings.frames
    }

    fn max_frame_rate(&mut self) -> MaxFrameRate {
        self.prefs.view().map_or_default(|view| view.max_frame_rate)
    }

    fn generation(&self) -> Option<u64> {
        self.session.as_ref().map(Session::generation)
    }

    fn counted(&self) -> bool {
        self.drawings.host.counted()
    }

    fn armed(&self) -> Option<Instant> {
        self.drawings.watchdog.map(|watchdog| watchdog.deadline)
    }

    fn send_control(&mut self, control: ControlToBrain) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| self.link.send_control(session, control))
    }

    /// A control the brain must read; one refused on an open session seals it here and ends it
    /// once, off the engine thread. No speaker plays here, so a run's stop is only told.
    fn send_stop(&mut self, message: ControlToBrain) -> bool {
        let Some(session) = self.session.clone() else {
            return false;
        };
        let sent = Sent::send(
            message,
            |message| self.link.send_control(&session, message),
            || session.open(),
        );
        if let Sent::Seal(_) = sent {
            session.close();
            self.end(session);
        }
        sent.told()
    }

    /// A stop whose local effect already happened: one refused on an open session seals it, as
    /// `send_stop` does, since the brain kept what the shell dropped.
    fn tell(&mut self, message: ControlToBrain) {
        if !self.send_stop(message) {
            tracing::warn!("no connection took the stop");
        }
    }

    fn grant(&mut self, bytes: u32) {
        if let Some(session) = self.session.as_ref().filter(|_| bytes > 0) {
            session.grant(bytes);
        }
    }

    fn work(&mut self, run: impl FnOnce(&mut dyn TextMeasure) -> Completion + Send + 'static) {
        (self.drawings.spawn)(Box::new(run));
    }

    fn place(&mut self) {
        self.restage();
    }

    fn publish_plain_escape(&mut self) {}

    /// This shell asks for plain narration, so there is none to update.
    fn narration_refused(&mut self, _now: Instant) -> bool {
        false
    }

    fn retry_narration(&mut self) {}

    fn follow_drawn(&mut self) {}

    /// Records the sample for the pump's next settle, which syncs the host and paints it: never
    /// inside an owner sequence. A drawing no host can show is refused there.
    fn sync(&mut self, sample: Sample) -> Result<(), Infallible> {
        self.drawings.dirty |= sample.changed;
        self.drawings.sample = Some(sample);
        Ok(())
    }

    fn repaint_line(&mut self) -> bool {
        false
    }

    /// One tick at the stage's next refresh; false once the painter is closed.
    fn arm_frame(&mut self) -> bool {
        self.drawings.painter.want_tick();
        !self.drawings.painter.closed()
    }

    fn activity_changed(&mut self, _now: Instant) -> bool {
        false
    }

    fn end_connection(&mut self) {
        if let Some(session) = self.session.clone() {
            self.end(session);
        }
    }

    fn forget_connection(&mut self) {
        *self.session = None;
    }

    fn runs_changed(&mut self) -> Result<(), Infallible> {
        Ok(())
    }

    fn runs_changed_at(&mut self, _now: Instant) -> Result<(), Infallible> {
        Ok(())
    }

    fn arm(&mut self, deadline: Option<Instant>) {
        let generation = self.generation();
        self.drawings.watchdog = deadline.map(|deadline| Watchdog {
            deadline,
            generation,
        });
    }

    fn cut(&mut self) {
        self.drawings.cut = true;
    }

    /// The host the painter names past a deadline is retired, or a late retire named once; the
    /// owner then refuses its drawings.
    fn host_overdue(&mut self, now: Instant) -> bool {
        let drawings = &mut *self.drawings;
        let Some(late) = drawings.painter.overdue(now) else {
            return false;
        };
        let terms = drawings.terms(now);
        let frames = drawings.presenter.frames();
        let port = &mut HostDriver(&mut drawings.painter);
        drawings.host.overdue(port, &frames, late, terms)
    }
}

#[cfg(test)]
#[path = "drawing_tests.rs"]
pub(crate) mod tests;
