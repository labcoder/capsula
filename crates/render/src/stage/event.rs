//! What crosses between the owner thread and the stage thread: ids, what the stage reports, what
//! the owner sends, the leases the buffers travel in, and the stage's end of the queues
//! (docs/development/render.md).

use std::{
    fmt,
    ops::{Deref, DerefMut},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, TryRecvError, sync_channel},
    },
    time::{Duration, Instant},
};

use kumochi_protocol::{
    geometry::WindowRef,
    message::{LeaseGeneration, SceneId},
};

use super::{BuildInput, FrameBuf, Outcome, Swap};
use crate::limits::{CONTROL_SLOTS, FRAME_BUFFERS, PICTURES};

/// The one count every id in the process is drawn from, so no two renderers share one.
static NEXT: AtomicU64 = AtomicU64::new(0);

/// A number no id in the process has had: a renderer's, a host's, a request's or a submission's.
pub(crate) fn fresh() -> u64 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// One host window, named by the handle that opened it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HostId(u64);

impl HostId {
    pub(crate) fn next() -> Self {
        Self(fresh())
    }
}

/// One control request, named by the handle that sent it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestId(u64);

impl RequestId {
    pub(crate) fn next() -> Self {
        Self(fresh())
    }
}

/// One submitted frame; a later submission has a larger id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SubmissionId(u64);

impl SubmissionId {
    pub(crate) fn next() -> Self {
        Self(fresh())
    }
}

/// A refresh the owner asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tick {
    /// When the refresh was due.
    pub at: Instant,
    /// The refresh period, when the compositor's clock could be read.
    pub interval: Option<Duration>,
}

/// The host shell's route for events. It is called on the stage thread, must not block, must not
/// allocate once warm and must keep the order it is given, and it must hold twelve events at once
/// ([`SINK_EVENTS`](crate::limits::SINK_EVENTS)): three frames, one each of barrier, open, retire,
/// restack and tick, an `Ended`, a `Stopped`, and two kept for the capture cover's receipts.
pub trait EventSink: Send + 'static {
    /// Delivers one event.
    ///
    /// # Errors
    /// The event, when the route is gone; the stage thread never retries it.
    fn post(&self, event: Event) -> Result<(), Event>;
}

/// Why a host could not open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostFailure {
    /// The window or its compositor target could not be made.
    Window,
    /// The thread's DPI context is not per-monitor-v2.
    Dpi,
    /// The GPU device or the surface could not be made.
    Device,
    /// The window could not be placed in the order asked, or a read-back disagreed.
    Stack,
    /// The window could not be kept out of capture under the lease, or a read-back disagreed.
    Exclusion,
}

/// Where a host opens. The presence owner fills it in.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Open {
    /// The window the host sits directly behind; none puts it topmost.
    pub behind: Option<WindowRef>,
    /// The lease the host is kept out of capture under before it shows; none shows it uncovered.
    pub lease: Option<LeaseGeneration>,
}

/// Whether an anchor was given, never the window's value.
impl fmt::Debug for Open {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Open")
            .field("anchored", &self.behind.is_some())
            .field("lease", &self.lease)
            .finish()
    }
}

/// The host's place in the order, as read back against what was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stack {
    /// Topmost and directly behind the anchor.
    Behind,
    /// Topmost, with no anchor asked.
    Unanchored,
    /// Not where it was asked to be, or not the held host.
    Wrong,
}

/// A failed open, and whether any window is left of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenFailure {
    /// What failed.
    pub kind: HostFailure,
    /// True when no window is left: none was made, or it was destroyed and checked.
    pub gone: bool,
}

/// What a host opened as.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Opened {
    /// The display's scale.
    pub scale: f32,
    /// The display's size in physical pixels.
    pub size: [u32; 2],
    /// The lease the host was kept out of capture under before it showed.
    pub excluded: Option<LeaseGeneration>,
}

/// Why a host ended without being asked to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostEnd {
    /// The GPU device was lost.
    Device,
    /// The display or its scale changed.
    Display,
    /// A compositor commit failed.
    Compositor,
    /// The window went away.
    Window,
}

/// What the stage thread reports, as plain data. Each control it takes gets exactly one report,
/// one that changes nothing included. A barrier, an open or a retire is answered by its receipt;
/// a tick by a `Tick` report or by one riding a `Frame`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Report {
    /// A frame was answered, drawn or not.
    Frame {
        /// The host the frame was submitted for.
        host: HostId,
        /// The submission it answers.
        submission: SubmissionId,
        /// When the stage thread answered it.
        at: Instant,
        /// What each listed picture earned, by its place in the frame.
        outcomes: [Option<Outcome>; PICTURES],
        /// How many parts of the batch were built; none exactly when no batch rode.
        taken: Option<u32>,
        /// A tick that was due with it.
        tick: Option<Tick>,
    },
    /// A barrier was taken.
    Barrier {
        /// The barrier's request.
        request: RequestId,
        /// True only when the cut list was presented: the present returned with nothing caught
        /// and no loss seen after it. False means the cut may not be on screen, as after a cut
        /// that a loss followed, and with no host to draw to, when nothing was presented.
        cleared: bool,
    },
    /// An open was taken.
    Opened {
        /// The open's request.
        request: RequestId,
        /// The host it was for.
        host: HostId,
        /// What it opened as, or why not.
        result: Result<Opened, OpenFailure>,
    },
    /// A restack was taken.
    Restacked {
        /// The restack's request.
        request: RequestId,
        /// The host it was for.
        host: HostId,
        /// Where the host reads as now.
        stack: Stack,
    },
    /// An exclude was taken.
    Excluded {
        /// The exclude's request.
        request: RequestId,
        /// The host it was for.
        host: HostId,
        /// The lease it was for.
        lease: LeaseGeneration,
        /// Whether the host reads as kept out of capture under the lease.
        ok: bool,
    },
    /// A restore was taken.
    Restored {
        /// The restore's request.
        request: RequestId,
        /// The host it was for.
        host: HostId,
        /// The lease it was for.
        lease: LeaseGeneration,
        /// Whether nothing of the lease's cover is left on the window.
        ok: bool,
    },
    /// A retire was taken.
    Retired {
        /// The retire's request.
        request: RequestId,
        /// The host it was for.
        host: HostId,
        /// Whether no window is left of the host.
        gone: bool,
    },
    /// A host ended unasked, once.
    Ended {
        /// The host.
        host: HostId,
        /// Why.
        why: HostEnd,
    },
    /// The stage thread is ending, and nothing follows it.
    Stopped {
        /// The host whose window it destroyed on the way out.
        host: Option<HostId>,
        /// Whether that window is gone.
        gone: bool,
    },
    /// A refresh the owner asked for.
    Tick(Tick),
}

/// A frame buffer on loan from its renderer. It can't be made or cloned outside the crate, and a
/// dropped one is lost: its renderer never gets it back.
#[must_use = "a lease that is dropped is lost to its renderer"]
pub struct FrameLease {
    buf: Box<FrameBuf>,
    owner: u64,
}

/// The one build-input batch on loan from its renderer. Dropping it overwrites what it copied.
#[must_use = "a lease that is dropped is lost to its renderer"]
pub struct BatchLease {
    buf: Box<BuildInput>,
    owner: u64,
}

impl FrameLease {
    pub(crate) fn new(owner: u64) -> Self {
        Self {
            buf: Box::new(FrameBuf::new()),
            owner,
        }
    }

    pub(crate) fn owner(&self) -> u64 {
        self.owner
    }
}

impl BatchLease {
    pub(crate) fn new(owner: u64) -> Self {
        Self {
            buf: Box::new(BuildInput::new()),
            owner,
        }
    }

    pub(crate) fn owner(&self) -> u64 {
        self.owner
    }
}

impl Deref for FrameLease {
    type Target = FrameBuf;

    fn deref(&self) -> &FrameBuf {
        &self.buf
    }
}

impl DerefMut for FrameLease {
    fn deref_mut(&mut self) -> &mut FrameBuf {
        &mut self.buf
    }
}

impl Deref for BatchLease {
    type Target = BuildInput;

    fn deref(&self) -> &BuildInput {
        &self.buf
    }
}

impl DerefMut for BatchLease {
    fn deref_mut(&mut self) -> &mut BuildInput {
        &mut self.buf
    }
}

impl Drop for BatchLease {
    fn drop(&mut self) {
        self.buf.wipe();
    }
}

/// Counts only: the buffer holds the drawing's poses.
impl fmt::Debug for FrameLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameLease")
            .field("buf", &self.buf)
            .finish_non_exhaustive()
    }
}

/// Counts only: the batch holds label text.
impl fmt::Debug for BatchLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BatchLease")
            .field("buf", &self.buf)
            .finish_non_exhaustive()
    }
}

/// A report and the leases it brings home, stamped with the renderer whose stage made it. Its
/// `Debug` prints the leases' counts only.
#[must_use = "settle the event, or its leases are lost"]
#[derive(Debug)]
pub struct Event {
    renderer: u64,
    report: Report,
    frame: Option<FrameLease>,
    input: Option<BatchLease>,
}

impl Event {
    /// What the stage thread reported.
    pub fn as_report(&self) -> &Report {
        &self.report
    }
}

impl Event {
    /// An event from the stage that reads `from`, with no lease.
    pub(crate) fn report(from: &Inbox, report: Report) -> Self {
        Self {
            renderer: from.renderer,
            report,
            frame: None,
            input: None,
        }
    }

    /// An event from the stage that reads `from`, bringing a frame and its batch home.
    pub(crate) fn frame(
        from: &Inbox,
        report: Report,
        frame: FrameLease,
        input: Option<BatchLease>,
    ) -> Self {
        Self {
            renderer: from.renderer,
            report,
            frame: Some(frame),
            input,
        }
    }
}

impl Event {
    /// The renderer whose stage made it.
    pub(crate) fn renderer(&self) -> u64 {
        self.renderer
    }

    pub(crate) fn into_parts(self) -> (Report, Option<FrameLease>, Option<BatchLease>) {
        (self.report, self.frame, self.input)
    }
}

/// A frame the owner submitted, and the batch that rides with it. Its `Debug` prints the leases'
/// counts only.
#[derive(Debug)]
pub(crate) struct Submission {
    pub(crate) host: HostId,
    pub(crate) id: SubmissionId,
    pub(crate) buf: FrameLease,
    pub(crate) input: Option<BatchLease>,
}

/// A request the owner sent; the stage thread answers each with one report.
#[derive(Debug)]
pub(crate) enum Control {
    /// Drop every queued frame, keep what the list and the swap name, and present.
    Barrier {
        request: RequestId,
        keep: [Option<SceneId>; PICTURES],
        swap: Option<Swap>,
    },
    /// Open the one host, placed as `open` asks, and show it.
    Open {
        request: RequestId,
        host: HostId,
        open: Open,
    },
    /// Place the held host again, as `to` asks.
    Restack {
        request: RequestId,
        host: HostId,
        to: Open,
    },
    /// Keep the held host out of capture under `lease`.
    Exclude {
        request: RequestId,
        host: HostId,
        lease: LeaseGeneration,
    },
    /// Put back what the held host's cover under `lease` replaced.
    Restore {
        request: RequestId,
        host: HostId,
        lease: LeaseGeneration,
    },
    /// Blank, hide, destroy and check the host's window.
    Retire { request: RequestId, host: HostId },
    /// Send one tick at the next refresh.
    Tick,
}

/// The stage thread's end of the owner's two queues, frames and control requests, and the id of
/// the renderer that sends on them, which every event it makes carries.
#[derive(Debug)]
pub(crate) struct Inbox {
    renderer: u64,
    frames: Receiver<Submission>,
    controls: Receiver<Control>,
}

/// Both queues at their bounds, [`FRAME_BUFFERS`] frames and [`CONTROL_SLOTS`] requests, and the
/// stage thread's end of them for `renderer`.
pub(crate) fn queues(renderer: u64) -> (SyncSender<Submission>, SyncSender<Control>, Inbox) {
    let (frames, frames_in) = sync_channel(FRAME_BUFFERS);
    let (controls, controls_in) = sync_channel(CONTROL_SLOTS);
    let inbox = Inbox {
        renderer,
        frames: frames_in,
        controls: controls_in,
    };
    (frames, controls, inbox)
}

impl Inbox {
    /// The oldest queued frame, without waiting.
    pub(crate) fn frame(&self) -> Result<Submission, TryRecvError> {
        self.frames.try_recv()
    }

    /// The oldest queued request, without waiting.
    pub(crate) fn control(&self) -> Result<Control, TryRecvError> {
        self.controls.try_recv()
    }
}
