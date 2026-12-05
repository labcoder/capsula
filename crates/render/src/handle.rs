//! The owner side's handle on a stage thread: three frame buffers and one batch on loan, two
//! bounded queues sent to without waiting, and the counts that keep what is owed bounded
//! (docs/development/render.md).

use std::{
    fmt, io,
    sync::{
        Arc,
        mpsc::{SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
};

use kumochi_protocol::{
    constants::OBJECT_PREFIX,
    geometry::WindowRef,
    message::{LeaseGeneration, SceneId},
};

use crate::{
    limits::{FRAME_BUFFERS, PICTURES},
    stage::{
        BatchLease, Control, Event, EventSink, FrameLease, HostId, Inbox, Open, Report, RequestId,
        Signal, Submission, SubmissionId, Swap, fresh, queues, run,
    },
};

#[cfg(test)]
thread_local! {
    /// Set by a test to make this thread's next start fail as a refused spawn would.
    pub(crate) static REFUSE_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Why a submission was refused: the first of these that applies, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The stage thread's queues are closed for good.
    Closed,
    /// The frame buffer or the batch belongs to another renderer.
    Foreign,
    /// A barrier is out or waiting.
    Barrier,
    /// The host isn't the open one.
    Host,
}

/// A refused submission, with the frame buffer and the batch handed back.
pub struct Refused {
    /// Why.
    pub why: Refusal,
    /// The frame buffer.
    pub buf: FrameLease,
    /// The batch, if one was submitted.
    pub input: Option<BatchLease>,
}

/// What [`Renderer::settle`] made of an event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Answer {
    /// What the stage thread reported.
    pub report: Report,
    /// The waiting barrier this event let go, now sent.
    pub sent: Option<RequestId>,
    /// The waiting restack this event let go, now sent.
    pub restacked: Option<RequestId>,
}

struct Queues {
    frames: SyncSender<Submission>,
    controls: SyncSender<Control>,
}

/// What the first open moves into the stage thread.
struct Start {
    inbox: Inbox,
    sink: Box<dyn EventSink>,
    signal: Arc<Signal>,
    family: String,
}

/// A barrier that waits behind the one that is out.
#[derive(Clone, Copy)]
struct Cut {
    keep: [Option<SceneId>; PICTURES],
    swap: Option<Swap>,
}

/// The owner thread's handle on one stage thread. No call waits.
pub struct Renderer {
    id: u64,
    frames: Vec<FrameLease>,
    input: Option<BatchLease>,
    queues: Option<Queues>,
    wake: Box<dyn Fn() + Send + Sync>,
    current: Option<HostId>,
    unproved: Option<HostId>,
    stuck: bool,
    opening: Option<(RequestId, HostId)>,
    retiring: Option<(RequestId, HostId)>,
    barrier: Option<RequestId>,
    waiting: Option<Cut>,
    restacking: Option<RequestId>,
    restack: Option<(HostId, WindowRef)>,
    excluding: Option<RequestId>,
    restoring: Option<RequestId>,
    tick: bool,
    start: Option<Start>,
    thread: Option<JoinHandle<()>>,
}

/// A renderer's stage thread after [`Renderer::shutdown`], to see it end.
#[derive(Debug)]
pub struct Shutdown {
    pub(crate) exit: Option<JoinHandle<()>>,
}

/// How the stage thread ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// It returned, after its guard when it had made a stage.
    Ended,
    /// It panicked. Only debug and test builds unwind: a release build aborts the process.
    Panicked,
}

impl Shutdown {
    /// Whether the thread has ended, so [`Shutdown::wait`] returns at once; true with no thread.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.exit.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Waits for the thread to end, as long as its guard's release takes. Never call it from the
    /// UI thread, which never blocks, or from the sink, which runs on the stage thread itself.
    #[must_use]
    pub fn wait(self) -> Exit {
        match self.exit.map(JoinHandle::join) {
            // The payload is dropped unread: it may hold content.
            Some(Err(_)) => Exit::Panicked,
            _ => Exit::Ended,
        }
    }
}

impl Renderer {
    /// A handle whose stage thread posts every event to `sink` and shapes labels in `family`,
    /// the measure's. It starts nothing: the first [`Renderer::open`] starts the thread. Without
    /// a wake it comes back closed.
    #[must_use]
    pub fn new(sink: Box<dyn EventSink>, family: &str) -> Self {
        let Some(signal) = Signal::new().map(Arc::new) else {
            let (mut renderer, _) = Self::linked(|| {});
            renderer.queues = None;
            return renderer;
        };
        let raised = Arc::clone(&signal);
        let (mut renderer, inbox) = Self::linked(move || raised.raise());
        renderer.start = Some(Start {
            inbox,
            sink,
            signal,
            family: family.to_owned(),
        });
        renderer
    }

    /// Whether the queues are closed for good, so nothing more is answered.
    #[must_use]
    pub fn closed(&self) -> bool {
        self.queues.is_none()
    }

    /// Closes the queues for good, as a drop does: the stage thread wakes, finds them closed,
    /// retires what it holds and posts `Stopped`.
    pub fn close(&mut self) {
        self.queues = None;
        (self.wake)();
    }

    /// The stage thread, once started.
    #[cfg(all(test, windows))]
    pub(crate) fn thread(&self) -> Option<&JoinHandle<()>> {
        self.thread.as_ref()
    }

    /// Closes the queues and wakes the thread, which ends after the controls already sent.
    #[must_use]
    pub fn shutdown(mut self) -> Shutdown {
        Shutdown {
            exit: self.thread.take(),
        }
    }

    /// Starts the stage thread on the first call; false when it couldn't, and then the queues
    /// are closed.
    fn started(&mut self) -> bool {
        let Some(Start {
            inbox,
            sink,
            signal,
            family,
        }) = self.start.take()
        else {
            return true;
        };
        self.thread = spawn(inbox, sink, signal, family).ok();
        if self.thread.is_none() {
            self.queues = None;
        }
        self.thread.is_some()
    }

    /// A handle and the stage thread's end of its queues; every send calls `wake` after it.
    pub(crate) fn linked(wake: impl Fn() + Send + Sync + 'static) -> (Self, Inbox) {
        let id = fresh();
        let (frames, controls, inbox) = queues(id);
        let mut leases = Vec::with_capacity(FRAME_BUFFERS);
        leases.extend((0..FRAME_BUFFERS).map(|_| FrameLease::new(id)));
        let renderer = Self {
            id,
            frames: leases,
            input: Some(BatchLease::new(id)),
            queues: Some(Queues { frames, controls }),
            wake: Box::new(wake),
            current: None,
            unproved: None,
            stuck: false,
            opening: None,
            retiring: None,
            barrier: None,
            waiting: None,
            restacking: None,
            restack: None,
            excluding: None,
            restoring: None,
            tick: false,
            start: None,
            thread: None,
        };
        (renderer, inbox)
    }

    /// An empty frame buffer, if one is home. A dropped one never comes back.
    pub fn buffer(&mut self) -> Option<FrameLease> {
        self.frames.pop()
    }

    /// The wiped batch, if it is home. A dropped one never comes back.
    pub fn input(&mut self) -> Option<BatchLease> {
        self.input.take()
    }

    /// Takes back, cleared, a frame buffer the caller won't submit.
    ///
    /// # Errors
    /// The lease, when it belongs to another renderer or every buffer is already home.
    pub fn restore_buffer(&mut self, lease: FrameLease) -> Result<(), FrameLease> {
        if lease.owner() != self.id || self.frames.len() >= FRAME_BUFFERS {
            return Err(lease);
        }
        self.pool(lease);
        Ok(())
    }

    /// Takes back, wiped, the batch the caller won't submit.
    ///
    /// # Errors
    /// The lease, when it belongs to another renderer or the batch is already home.
    pub fn restore_input(&mut self, lease: BatchLease) -> Result<(), BatchLease> {
        if lease.owner() != self.id || self.input.is_some() {
            return Err(lease);
        }
        self.pool_input(lease);
        Ok(())
    }

    fn pool(&mut self, mut lease: FrameLease) {
        lease.clear();
        self.frames.push(lease);
    }

    fn pool_input(&mut self, mut lease: BatchLease) {
        lease.wipe();
        self.input = Some(lease);
    }

    /// Queues one item and wakes the stage thread. A queue found full or gone closes both for good.
    fn send<T>(&mut self, pick: fn(&Queues) -> &SyncSender<T>, item: T) -> Result<(), T> {
        let Some(queues) = &self.queues else {
            return Err(item);
        };
        match pick(queues).try_send(item) {
            Ok(()) => {
                (self.wake)();
                Ok(())
            }
            Err(TrySendError::Full(item) | TrySendError::Disconnected(item)) => {
                self.queues = None;
                Err(item)
            }
        }
    }

    /// Hands a frame, and the batch if one rides, to the stage thread for `host`.
    ///
    /// # Errors
    /// [`Refused`] with both leases, for the first [`Refusal`] that applies.
    pub fn submit(
        &mut self,
        host: HostId,
        buf: FrameLease,
        input: Option<BatchLease>,
    ) -> Result<SubmissionId, Refused> {
        let foreign =
            buf.owner() != self.id || input.as_ref().is_some_and(|b| b.owner() != self.id);
        let why = if self.queues.is_none() {
            Some(Refusal::Closed)
        } else if foreign {
            Some(Refusal::Foreign)
        } else if self.barrier.is_some() {
            Some(Refusal::Barrier)
        } else if self.current != Some(host) {
            Some(Refusal::Host)
        } else {
            None
        };
        if let Some(why) = why {
            return Err(Refused { why, buf, input });
        }
        let id = SubmissionId::next();
        let item = Submission {
            host,
            id,
            buf,
            input,
        };
        self.send(|queues| &queues.frames, item)
            .map(|()| id)
            .map_err(|item| Refused {
                why: Refusal::Closed,
                buf: item.buf,
                input: item.input,
            })
    }

    /// Asks for one tick at the next refresh; one is outstanding until a report carries it.
    pub fn want_tick(&mut self) {
        if !self.tick && self.send(|queues| &queues.controls, Control::Tick).is_ok() {
            self.tick = true;
        }
    }

    /// A barrier that keeps `keep` and what `swap` names. Some when it was sent; none when it
    /// waits behind the one that is out, in place of any other waiting, or when the queues are
    /// closed.
    pub fn barrier(
        &mut self,
        keep: [Option<SceneId>; PICTURES],
        swap: Option<Swap>,
    ) -> Option<RequestId> {
        let cut = Cut { keep, swap };
        if self.barrier.is_some() {
            self.waiting = Some(cut);
            return None;
        }
        self.send_barrier(cut)
    }

    fn send_barrier(&mut self, cut: Cut) -> Option<RequestId> {
        let request = RequestId::next();
        let control = Control::Barrier {
            request,
            keep: cut.keep,
            swap: cut.swap,
        };
        self.send(|queues| &queues.controls, control).ok()?;
        self.barrier = Some(request);
        Some(request)
    }

    /// Opens the one host topmost, as [`Renderer::open_with`] does with no anchor.
    pub fn open(&mut self) -> Option<(HostId, RequestId)> {
        self.open_with(Open::default())
    }

    /// Opens the one host where `open` asks, and shows it, once the last is proved gone and no
    /// retire is outstanding. The first call starts the stage thread.
    pub fn open_with(&mut self, open: Open) -> Option<(HostId, RequestId)> {
        if self.unproved.is_some() || self.stuck || self.retiring.is_some() || !self.started() {
            return None;
        }
        let (host, request) = (HostId::next(), RequestId::next());
        let control = Control::Open {
            request,
            host,
            open,
        };
        self.send(|queues| &queues.controls, control).ok()?;
        self.current = Some(host);
        self.unproved = Some(host);
        self.opening = Some((request, host));
        Some((host, request))
    }

    /// Retires the host not yet proved gone; no frame is admitted for it from here on.
    pub fn retire(&mut self, host: HostId) -> Option<RequestId> {
        if self.unproved != Some(host) || self.stuck || self.retiring.is_some() {
            return None;
        }
        let request = RequestId::next();
        self.send(|queues| &queues.controls, Control::Retire { request, host })
            .ok()?;
        self.retiring = Some((request, host));
        self.current = None;
        Some(request)
    }

    /// Places the open host directly behind `behind`. Some when it was sent; none when it waits
    /// behind the one that is out, in place of any other waiting, or for any other host.
    pub fn restack(&mut self, host: HostId, behind: WindowRef) -> Option<RequestId> {
        if self.current != Some(host) {
            return None;
        }
        if self.restacking.is_some() {
            self.restack = Some((host, behind));
            return None;
        }
        self.send_restack(host, behind)
    }

    fn send_restack(&mut self, host: HostId, behind: WindowRef) -> Option<RequestId> {
        let request = RequestId::next();
        let to = Open {
            behind: Some(behind),
            lease: None,
        };
        let control = Control::Restack { request, host, to };
        self.send(|queues| &queues.controls, control).ok()?;
        self.restacking = Some(request);
        Some(request)
    }

    /// The host not yet proved gone, from the moment its open is sent: the one a snapshot of the
    /// drawing surface answers for, even before `Opened` arrives.
    pub fn unproved(&self) -> Option<HostId> {
        self.unproved
    }

    /// Keeps `host` out of capture under `lease`. Some when it was sent; none while another
    /// exclude is out or for a host not unproved.
    pub fn exclude(&mut self, host: HostId, lease: LeaseGeneration) -> Option<RequestId> {
        if self.unproved != Some(host) || self.excluding.is_some() {
            return None;
        }
        let request = RequestId::next();
        let control = Control::Exclude {
            request,
            host,
            lease,
        };
        self.send(|queues| &queues.controls, control).ok()?;
        self.excluding = Some(request);
        Some(request)
    }

    /// Puts back what `host`'s cover under `lease` replaced. Some when it was sent; none while
    /// another restore is out or for a host not unproved, so it still reaches a host whose retire
    /// left a window.
    pub fn restore(&mut self, host: HostId, lease: LeaseGeneration) -> Option<RequestId> {
        if self.unproved != Some(host) || self.restoring.is_some() {
            return None;
        }
        let request = RequestId::next();
        let control = Control::Restore {
            request,
            host,
            lease,
        };
        self.send(|queues| &queues.controls, control).ok()?;
        self.restoring = Some(request);
        Some(request)
    }

    /// Takes an event's leases home, cleared, and counts back what it answers. Settle events in
    /// the order the route delivered them. An event from another renderer changes nothing and
    /// answers none. Its leases are dropped, so an event settled on the wrong live renderer is
    /// lost to its own: the caller routes each event by renderer. A receipt counts only for the
    /// exact request and host outstanding.
    pub fn settle(&mut self, event: Event) -> Option<Answer> {
        let ours = event.renderer() == self.id;
        let (report, frame, input) = event.into_parts();
        let mut answer = Answer {
            report,
            sent: None,
            restacked: None,
        };
        if !ours {
            return None;
        }
        if let Some(lease) = frame.filter(|lease| lease.owner() == self.id)
            && self.frames.len() < FRAME_BUFFERS
        {
            self.pool(lease);
        }
        if let Some(lease) = input.filter(|lease| lease.owner() == self.id)
            && self.input.is_none()
        {
            self.pool_input(lease);
        }
        let mut lost = None;
        match report {
            Report::Frame { tick, .. } => self.tick &= tick.is_none(),
            Report::Tick(_) => self.tick = false,
            Report::Barrier { request, .. } if self.barrier == Some(request) => {
                self.barrier = None;
                answer.sent = self.waiting.take().and_then(|cut| self.send_barrier(cut));
            }
            Report::Restacked { request, .. } if self.restacking == Some(request) => {
                self.restacking = None;
                answer.restacked = self
                    .restack
                    .take()
                    .and_then(|(host, behind)| self.restack(host, behind));
            }
            Report::Excluded { request, .. } if self.excluding == Some(request) => {
                self.excluding = None;
            }
            Report::Restored { request, .. } if self.restoring == Some(request) => {
                self.restoring = None;
            }
            Report::Opened {
                request,
                host,
                result,
            } if self.opening == Some((request, host)) => {
                self.opening = None;
                lost = result.err().map(|failure| (host, failure.gone));
            }
            Report::Retired {
                request,
                host,
                gone,
            } if self.retiring == Some((request, host)) => {
                self.retiring = None;
                lost = Some((host, gone));
            }
            Report::Ended { host, .. } if self.current == Some(host) => self.current = None,
            Report::Stopped { .. } => self.queues = None,
            _ => {}
        }
        if let Some((host, gone)) = lost {
            if self.current == Some(host) {
                self.current = None;
            }
            self.stuck |= !gone;
            if gone && self.unproved == Some(host) {
                self.unproved = None;
            }
        }
        Some(answer)
    }
}

/// The stage thread, named for the product, running the stage until its owner is gone.
fn spawn(
    inbox: Inbox,
    sink: Box<dyn EventSink>,
    signal: Arc<Signal>,
    family: String,
) -> io::Result<JoinHandle<()>> {
    #[cfg(test)]
    if REFUSE_SPAWN.get() {
        return Err(io::ErrorKind::OutOfMemory.into());
    }
    thread::Builder::new()
        .name(format!("{OBJECT_PREFIX}-stage"))
        .spawn(move || run(inbox, sink, signal, family))
}

/// The queues close before the last wake, so the stage thread finds them closed.
impl Drop for Renderer {
    fn drop(&mut self) {
        self.queues = None;
        (self.wake)();
    }
}

/// Counts only: the leases hold the drawing and label text.
impl fmt::Debug for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Refused")
            .field("why", &self.why)
            .field("buf", &self.buf)
            .field("input", &self.input)
            .finish()
    }
}

/// Counts, ids and flags only.
impl fmt::Debug for Renderer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Renderer")
            .field("id", &self.id)
            .field("frames_home", &self.frames.len())
            .field("input_home", &self.input.is_some())
            .field("closed", &self.queues.is_none())
            .field("host", &self.current)
            .field("unproved", &self.unproved)
            .field("stuck", &self.stuck)
            .field("barrier", &self.barrier)
            .field("waiting", &self.waiting.is_some())
            .field("tick", &self.tick)
            .finish_non_exhaustive()
    }
}
