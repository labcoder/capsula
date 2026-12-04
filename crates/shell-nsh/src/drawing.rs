//! The drawing owner for this shell: shell-core's sequences over the link, its session and
//! settings as the reducer holds them, the presenter and the renderer's painter beside them, and
//! what the pump owes them after each event. Dormant: only tests build it until drawings are
//! switched on, so production still refuses every drawing (docs/development/shell-nsh.md).

use std::convert::Infallible;
use std::time::{Duration, Instant};

use std::sync::Arc;
use std::task::{Context, Poll};

use async_channel::{RecvError, TryRecvError};
use atomic_waker::AtomicWaker;
use concurrent_queue::{ConcurrentQueue, PopError, PushError};
use kumochi_protocol::message::{
    ControlToBrain, DataToShell, MAX_VISIBLE_SCENES, MaxFrameRate, SceneDescriptorV1,
};
use kumochi_render::limits::{PICTURES, SINK_EVENTS};
use kumochi_render::{Event, EventSink, Painter, Report};
use kumochi_scene::deferred::Deferred;
use kumochi_scene::display::TextMeasure;
use kumochi_scene::text::Bounded;
use kumochi_shell_core::link::policy::Sent;
use kumochi_shell_core::link::{LinkHandle, Session};
use kumochi_shell_core::presence::frame_rate::FrameLoop;
use kumochi_shell_core::presenter::owner::{self, Port};
use kumochi_shell_core::presenter::{Completion, Presenter, Sample};
use kumochi_shell_core::settings::Settings;

use crate::platform::shell::Act;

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
    /// The host is confirmed shown by its receipts; paints count only then.
    shown: bool,
    /// A cut is owed to the painter. Owing one twice owes one.
    cut: bool,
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
            shown: false,
            cut: false,
            acts: Vec::new(),
        }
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

    /// Whether the host's receipts say it is shown.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "whether the host is shown, as its receipts report it"
    )]
    pub(crate) fn host_shown(&mut self, shown: bool) {
        self.shown = shown;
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

    /// Opens the host and confirms its show, as the host's receipts will: the open's ids.
    #[cfg(test)]
    pub(crate) fn show(&mut self) -> (kumochi_render::HostId, kumochi_render::RequestId) {
        let (host, request) = self.painter.open(Instant::now()).expect("an open is sent");
        self.painter.shown(host);
        self.presenter.frames().borrow_mut().shown = true;
        self.shown = true;
        (host, request)
    }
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
    /// The reducer holds a new session: the presenter starts on it, and no answer to a frame of
    /// the last one reaches it.
    pub(crate) fn connected(&mut self) {
        self.drawings.painter.reconnect();
        if let Some(generation) = self.generation() {
            self.drawings.presenter.connected(generation);
        }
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
    pub(crate) fn scene(&mut self, generation: u64, frame: Deferred<DataToShell>, bytes: u32) {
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
    }

    /// One of the stage thread's events: the painter settles it, a failed or counted paint is
    /// acknowledged, a tick draws a frame, and a barrier's report asks after an overdue host.
    pub(crate) fn stage(&mut self, event: Event) {
        let now = Instant::now();
        let frames = self.drawings.presenter.frames();
        let taken = self.drawings.painter.take(event, &frames.borrow(), now);
        drop(frames);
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
    /// deadline is past, and a painter due that is past asks after an overdue host.
    pub(crate) fn due(&mut self, now: Instant) {
        if let Some(watchdog) = self.drawings.watchdog.filter(|w| w.deadline <= now) {
            let Ok(()) = owner::watchdog_fired(self, watchdog.deadline, watchdog.generation);
        }
        if let Some(due) = self.drawings.painter.next_due().filter(|due| *due <= now) {
            self.drawings.asked = Some(due);
            owner::overdue(self, now);
        }
    }

    /// What the pump owes the drawing after each event, in order: the owed cut, so it fences
    /// every later submission; one paint of the committed sample when it changed or the painter
    /// owes one, again after each picture that failed to record, whose refusal can cut; then the
    /// earliest deadline to wake for, the watchdog's or the painter's, none at rest.
    pub(crate) fn settle(&mut self) -> Option<Instant> {
        let mut failures = 0;
        loop {
            let now = Instant::now();
            let frames = self.drawings.presenter.frames();
            if self.drawings.take_cut() {
                self.drawings.painter.cut(&frames.borrow(), now);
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
        self.deadline()
    }

    /// The watchdog's deadline or the painter's next due, whichever is first. A due already asked
    /// and still standing is left out, so the pump never wakes for it again; a closed painter has
    /// none.
    fn deadline(&self) -> Option<Instant> {
        let painter = &self.drawings.painter;
        let due = (!painter.closed())
            .then(|| painter.next_due())
            .flatten()
            .filter(|due| Some(*due) != self.drawings.asked);
        let watchdog = self.drawings.watchdog.map(|watchdog| watchdog.deadline);
        watchdog.into_iter().chain(due).min()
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
        self.prefs
            .view()
            .map(|view| view.max_frame_rate)
            .unwrap_or_default()
    }

    fn generation(&self) -> Option<u64> {
        self.session.as_ref().map(Session::generation)
    }

    fn counted(&self) -> bool {
        self.drawings.shown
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

    /// Nothing to place until the dock's geometry reaches the engine. When it does, `scene` must
    /// place before a current frame and `connected` must clear the stage, as the GPUI shell does.
    fn place(&mut self) {}

    fn publish_plain_escape(&mut self) {}

    /// This shell asks for plain narration, so there is none to update.
    fn narration_refused(&mut self, _now: Instant) -> bool {
        false
    }

    fn retry_narration(&mut self) {}

    fn follow_drawn(&mut self) {}

    /// Records the sample for the pump's next settle, which paints it: never inside an owner
    /// sequence. A drawing no host can show is refused through `host_overdue` instead, which
    /// keeps the trait's default until the host lands.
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
}

#[cfg(test)]
#[path = "drawing_tests.rs"]
pub(crate) mod tests;
