//! The owner's end of one renderer: it lists the presenter's frames for the stage thread, keeps
//! the host, the barrier and the deadlines, and hands each answer back to the presenter only
//! while it still stands (docs/development/render.md).

use std::time::Instant;

use kumochi_protocol::message::SceneId;
use kumochi_shell_core::presenter::{Drawn, Frames, PaintTicket, Replacement};

use crate::{
    Answer, Event, EventSink, Failure, FrameLease, HostId, Outcome, Refusal, Refused, Renderer,
    Report, RequestId, Shutdown, SubmissionId, Swap,
    limits::{
        BARRIER_DEADLINE, FRAME_BUFFERS, OPEN_DEADLINE, PICTURES, PRESENT_DEADLINE, RETIRE_DEADLINE,
    },
    record,
};

/// What the owner keeps of a submission until its answer comes, and reads the answer by.
#[derive(Debug, Clone, Copy)]
struct Flight {
    id: SubmissionId,
    connection: u64,
    host: HostId,
    seq: u64,
    at: Instant,
    placed: u64,
    tickets: [Option<PaintTicket>; PICTURES],
}

/// What one [`Painter::paint`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pass {
    /// A frame went to the stage thread.
    pub submitted: bool,
    /// A picture couldn't be recorded: call `Presenter::paint_failed` once the borrow ends.
    pub failed: bool,
}

/// What [`Painter::take`] leaves for the owner.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Taken {
    /// What the stage thread reported; none for an event of another renderer.
    pub report: Option<Report>,
    /// A picture was marked failed: call `Presenter::paint_failed` once the borrow ends.
    pub failed: bool,
    /// A picture's paint counted: run `take_shown` and `begin_painted`.
    pub counted: bool,
}

/// The owner's end of one renderer. It submits nothing before a confirmed show, while a barrier
/// is out or on an uncertain host, and passes an answer on only for the current connection and
/// host, at or after the fence.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent facts: the show, the host's doubt, a lost lease and the debt"
)]
pub struct Painter {
    renderer: Renderer,
    connection: u64,
    host: Option<HostId>,
    shown: bool,
    uncertain: bool,
    lost: bool,
    opening: Option<(HostId, Instant)>,
    retiring: Option<(HostId, Instant)>,
    barrier: Option<(RequestId, Instant, Option<HostId>)>,
    seq: u64,
    fence: u64,
    owed: bool,
    flights: [Option<Flight>; FRAME_BUFFERS],
    listed: [Option<SceneId>; PICTURES],
}

impl Painter {
    /// A painter whose stage thread posts every event to `sink`, which only this painter reads.
    #[must_use]
    pub fn new(sink: Box<dyn EventSink>) -> Self {
        Self::with(Renderer::new(sink))
    }

    #[cfg(test)]
    pub(crate) fn renderer(&mut self) -> &mut Renderer {
        &mut self.renderer
    }

    pub(crate) fn with(renderer: Renderer) -> Self {
        Self {
            renderer,
            connection: 0,
            host: None,
            shown: false,
            uncertain: false,
            lost: false,
            opening: None,
            retiring: None,
            barrier: None,
            seq: 0,
            fence: 0,
            owed: false,
            flights: [None; FRAME_BUFFERS],
            listed: [None; PICTURES],
        }
    }

    /// Opens the one host; its show is confirmed apart, by [`Painter::shown`].
    pub fn open(&mut self, now: Instant) -> Option<(HostId, RequestId)> {
        let (host, request) = self.renderer.open()?;
        self.lose();
        self.host = Some(host);
        self.uncertain = false;
        self.opening = Some((host, now + OPEN_DEADLINE));
        Some((host, request))
    }

    /// Retires `host`; no frame is submitted for it from here on.
    pub fn retire(&mut self, host: HostId, now: Instant) -> Option<RequestId> {
        let request = self.renderer.retire(host)?;
        self.retiring = Some((host, now + RETIRE_DEADLINE));
        if self.host == Some(host) {
            self.lose();
        }
        Some(request)
    }

    /// `host`'s show is confirmed: a frame is owed. Nothing is submitted before it, and an
    /// uncertain host is never shown again.
    pub fn shown(&mut self, host: HostId) {
        if self.host == Some(host) && !self.uncertain {
            self.shown = true;
            self.owed = true;
        }
    }

    /// `host`'s show is revoked: nothing more is submitted for it or counted from it, nothing is
    /// owed, and the fence moves, so no answer to a frame from before counts after a later show.
    pub fn hidden(&mut self, host: HostId) {
        if self.host == Some(host) {
            self.shown = false;
            self.owed = false;
            self.fence = self.seq;
        }
    }

    /// A new connection: every answer to a submission of the old one is dropped.
    pub fn reconnect(&mut self) {
        self.connection += 1;
        self.owed = false;
    }

    /// Whether a frame is owed: call [`Painter::paint`] at the next turn.
    #[must_use]
    pub fn owed(&self) -> bool {
        self.owed
    }

    /// Asks for one tick at the next refresh.
    pub fn want_tick(&mut self) {
        self.renderer.want_tick();
    }

    /// Whether nothing more can be drawn: the queues are closed, or a lease was lost.
    #[must_use]
    pub fn closed(&self) -> bool {
        self.lost || self.renderer.closed()
    }

    /// Asks the stage thread to end, for a caller off the UI thread to wait on.
    #[must_use]
    pub fn shutdown(self) -> Shutdown {
        self.renderer.shutdown()
    }

    /// The cut, after the presenter has made it: the fence moves at once, and a barrier keeps
    /// what the frames show now and what the waiting swap names.
    pub fn cut(&mut self, frames: &Frames, now: Instant) {
        let keep = frames.on_screen();
        self.fence = self.seq;
        self.listed = keep;
        if let Some(request) = self.renderer.barrier(keep, frames.swap().map(swap_of)) {
            self.barrier = Some((request, now + BARRIER_DEADLINE, self.host));
        }
    }

    /// Records the frames and submits them, with the waiting swap. With no buffer free it owes a
    /// frame, and cuts if a picture left with no swap to carry it.
    pub fn paint(&mut self, frames: &Frames, now: Instant) -> Pass {
        let Some(host) = self
            .host
            .filter(|_| self.shown && !self.uncertain && !self.closed())
        else {
            return Pass::default();
        };
        if self.barrier.is_some() {
            self.owed = true;
            return Pass::default();
        }
        let Some(mut buf) = self.renderer.buffer() else {
            self.lost |= self.flights.iter().all(Option::is_none);
            debug_assert!(!self.lost, "every frame buffer is home or in flight");
            self.owed = true;
            if self.left(frames) {
                self.cut(frames, now);
            }
            return Pass::default();
        };
        buf.set_swap(frames.swap().map(swap_of));
        let mut tickets = [None; PICTURES];
        let failed = frames.paint_with(|ticket, frame, cache| {
            if !record(&mut buf, ticket.scene, ticket.hold_until, frame, cache)? {
                return Ok(Drawn::Now);
            }
            if let Some(place) = tickets.iter_mut().find(|place| place.is_none()) {
                *place = Some(ticket);
            }
            Ok::<_, Failure>(Drawn::Later)
        });
        match self.renderer.submit(host, buf, None) {
            Ok(id) => {
                let free = self.flights.iter_mut().find(|slot| slot.is_none());
                self.lost |= free.is_none();
                debug_assert!(free.is_some(), "a frame buffer at home means a free flight");
                if let Some(free) = free {
                    *free = Some(Flight {
                        id,
                        connection: self.connection,
                        host,
                        seq: self.seq,
                        at: now,
                        placed: frames.placements(),
                        tickets,
                    });
                }
                self.seq += 1;
                self.owed = false;
                self.listed = tickets.map(|ticket| ticket.map(|ticket| ticket.scene));
                Pass {
                    submitted: true,
                    failed,
                }
            }
            Err(Refused { why, buf, .. }) => {
                self.owed = why != Refusal::Closed;
                self.restore(buf);
                Pass {
                    submitted: false,
                    failed,
                }
            }
        }
    }

    /// Settles the event, so its buffers are home, then applies what it says if it still stands.
    /// It never submits: the owner calls [`Painter::paint`] when a frame is owed.
    pub fn take(&mut self, event: Event, frames: &Frames, now: Instant) -> Taken {
        let Some(Answer { report, sent }) = self.renderer.settle(event) else {
            return Taken::default();
        };
        let mut taken = Taken {
            report: Some(report),
            ..Taken::default()
        };
        match report {
            Report::Frame {
                submission,
                outcomes,
                ..
            } => self.answer(frames, submission, outcomes, &mut taken),
            Report::Barrier { request, cleared } => {
                if let Some((_, _, stamped)) = self.barrier.filter(|&(out, ..)| out == request) {
                    self.barrier = sent.map(|next| (next, now + BARRIER_DEADLINE, self.host));
                    self.uncertain |= !cleared && stamped.is_some() && stamped == self.host;
                    self.owed |= self.shown && !self.uncertain;
                }
            }
            Report::Opened { host, result, .. } => {
                if self.opening.is_some_and(|(opening, _)| opening == host) {
                    self.opening = None;
                    if result.is_err() {
                        self.lose();
                    }
                }
            }
            Report::Retired { host, .. } => {
                if self.retiring.is_some_and(|(retiring, _)| retiring == host) {
                    self.retiring = None;
                }
            }
            Report::Ended { host, .. }
            | Report::Stopped {
                host: Some(host), ..
            } => {
                if self.host == Some(host) {
                    self.lose();
                }
            }
            Report::Stopped { .. } | Report::Tick(_) => {}
        }
        taken
    }

    /// The host the owner must retire, refusing what it showed: a receipt of it is past its
    /// deadline, or a barrier sent while it was current left its cut uncleared. Asked again, it
    /// answers again.
    pub fn overdue(&mut self, now: Instant) -> Option<HostId> {
        let late = |due: Instant| now >= due;
        let barrier = self
            .barrier
            .filter(|&(_, due, stamped)| late(due) && stamped.is_some() && stamped == self.host)
            .and(self.host);
        let flight = self
            .flights
            .iter()
            .flatten()
            .find(|flight| Some(flight.host) == self.host && late(flight.at + PRESENT_DEADLINE))
            .map(|flight| flight.host);
        let host = [self.opening, self.retiring]
            .into_iter()
            .flatten()
            .find(|&(_, due)| late(due))
            .map(|(host, _)| host)
            .or(barrier)
            .or(flight)
            .or(self.host.filter(|_| self.uncertain))?;
        if self.host == Some(host) {
            self.uncertain = true;
        }
        Some(host)
    }

    /// Hands a frame's outcomes to the presenter: failures first, then what was presented. A
    /// pose failure from before the latest re-placement is dropped, and owes a frame.
    fn answer(
        &mut self,
        frames: &Frames,
        submission: SubmissionId,
        outcomes: [Option<Outcome>; PICTURES],
        taken: &mut Taken,
    ) {
        let flight = self
            .flights
            .iter_mut()
            .find_map(|slot| slot.take_if(|flight| flight.id == submission));
        let Some(flight) = flight.filter(|flight| {
            flight.connection == self.connection
                && self.host == Some(flight.host)
                && self.shown
                && !self.uncertain
                && flight.seq >= self.fence
        }) else {
            return;
        };
        let stale = flight.placed < frames.placements();
        let answered = || flight.tickets.iter().zip(outcomes);
        for (ticket, outcome) in answered() {
            match (ticket, outcome) {
                (Some(_), Some(Outcome::Failed(Failure::Budget))) if stale => self.owed = true,
                (Some(ticket), Some(Outcome::Failed(_))) => {
                    taken.failed |= frames.mark_failed(*ticket);
                }
                (Some(_), Some(Outcome::Dropped)) => self.owed = true,
                _ => {}
            }
        }
        for (ticket, outcome) in answered() {
            if let (Some(ticket), Some(Outcome::Presented)) = (ticket, outcome) {
                taken.counted |= frames.presented(*ticket);
            }
        }
    }

    /// Whether a picture the stage lists left the frames with no swap to carry it.
    fn left(&self, frames: &Frames) -> bool {
        let (on_screen, swap) = (frames.on_screen(), frames.swap());
        self.listed.iter().flatten().any(|scene| {
            !on_screen.contains(&Some(*scene))
                && !swap.is_some_and(|swap| swap.replaced.contains(&Some(*scene)))
        })
    }

    /// Takes back a refused buffer. A lease of this renderer always has its place at home, so a
    /// refusal here means one was lost, and nothing more is drawn.
    fn restore(&mut self, buf: FrameLease) {
        let restored = self.renderer.restore_buffer(buf).is_ok();
        self.lost |= !restored;
        debug_assert!(
            restored,
            "a refused buffer is this renderer's and has its place"
        );
    }

    /// The host is gone or ended: nothing of it stands.
    fn lose(&mut self) {
        self.host = None;
        self.shown = false;
        self.owed = false;
        self.opening = None;
        self.listed = [None; PICTURES];
    }
}

fn swap_of(replacement: Replacement) -> Swap {
    Swap {
        successor: replacement.successor,
        replaced: replacement.replaced,
        until: replacement.until,
    }
}
