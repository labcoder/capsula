//! The owner side's handle on a stage thread: three frame buffers and one batch on loan, two
//! bounded queues sent to without waiting, and the counts that keep what is owed bounded
//! (docs/development/render.md).

use std::{
    fmt,
    sync::mpsc::{SyncSender, TrySendError},
};

use kumochi_protocol::message::SceneId;

use crate::{
    limits::{FRAME_BUFFERS, PICTURES},
    stage::{
        BatchLease, Control, Event, FrameLease, HostId, Inbox, Report, RequestId, Submission,
        SubmissionId, Swap, fresh, queues,
    },
};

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
}

struct Queues {
    frames: SyncSender<Submission>,
    controls: SyncSender<Control>,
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
    tick: bool,
}

impl Renderer {
    /// A handle and the stage thread's end of its queues; every send calls `wake` after it.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the stage thread, not yet built, is linked here")
    )]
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
            tick: false,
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

    /// Opens the one host, once the last is proved gone and no retire is outstanding.
    pub fn open(&mut self) -> Option<(HostId, RequestId)> {
        if self.unproved.is_some() || self.stuck || self.retiring.is_some() {
            return None;
        }
        let (host, request) = (HostId::next(), RequestId::next());
        self.send(|queues| &queues.controls, Control::Open { request, host })
            .ok()?;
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

    /// Takes an event's leases home, cleared, and counts back what it answers. Settle events in
    /// the order the route delivered them. An event from another renderer changes nothing and
    /// answers none. Its leases are dropped, so an event settled on the wrong live renderer is
    /// lost to its own: the caller routes each event by renderer. A receipt counts only for the
    /// exact request and host outstanding.
    pub fn settle(&mut self, event: Event) -> Option<Answer> {
        let ours = event.renderer() == self.id;
        let (report, frame, input) = event.into_parts();
        let mut answer = Answer { report, sent: None };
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
