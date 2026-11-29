//! The dock's placements as requests and receipts, beside its surface's binding: the presence
//! owner wants a position, one request is out at a time, and only the answer to that request,
//! before its deadline, says where the dock is. It owns no handle and does no I/O.

use std::time::{Duration, Instant};

use super::geometry::Position;
use super::surface::{Binding, Failure, Op, Outcome, Receipt, Request};

/// Where the dock is, as the answers so far confirm it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shown {
    #[default]
    Hidden,
    At(Position),
    /// A request failed or went unanswered, so the dock may be wherever one asked.
    Uncertain,
}

/// The dock's placements, owned by the presence owner beside its binding.
#[derive(Debug)]
pub struct Dock {
    /// How long each request waits for its answer.
    answer: Duration,
    /// The newest `Place` or `Hide` wanted and not yet asked.
    want: Option<Op>,
    /// The one request out, and when it's due.
    out: Option<(Request, Instant)>,
    shown: Shown,
    /// The surface refused or went, or the shell quit: nothing more is asked.
    stopped: bool,
}

impl Dock {
    pub fn new(answer: Duration) -> Self {
        Self {
            answer,
            want: None,
            out: None,
            shown: Shown::Hidden,
            stopped: false,
        }
    }

    /// Wants the dock at `position`: asked now unless a request is out, else on its answer.
    pub fn want(
        &mut self,
        position: Position,
        binding: &mut Binding,
        now: Instant,
    ) -> Option<Request> {
        self.want = Some(Op::Place(position));
        self.send(binding, now)
    }

    /// Takes `receipt` at `now`, after failing a request due by then. Only the answer to the
    /// request out counts, once; a refusal or a gone window stops the dock. Then the newest want
    /// goes out, a bind's answer included.
    pub fn receipt(
        &mut self,
        receipt: Receipt,
        binding: &mut Binding,
        now: Instant,
    ) -> Option<Request> {
        if let Some(hide) = self.overdue(binding, now) {
            return Some(hide);
        }
        if let Some((request, _)) = self.out
            && request.id == receipt.id
            && request.surface == receipt.surface
        {
            self.out = None;
            self.shown = match (receipt.outcome, request.op) {
                (Outcome::Done, Op::Place(position)) => Shown::At(position),
                (Outcome::Done, _) => Shown::Hidden,
                (Outcome::Failed(Failure::Refused | Failure::Gone), _) => {
                    self.stop();
                    Shown::Uncertain
                }
                (Outcome::Failed(_), _) => Shown::Uncertain,
            };
        }
        self.send(binding, now)
    }

    /// At or after its deadline the request out has failed, for good, and the dock may be where
    /// it asked: a hide goes out behind it unless something newer is wanted.
    pub fn overdue(&mut self, binding: &mut Binding, now: Instant) -> Option<Request> {
        let (_, due) = self.out?;
        if now < due {
            return None;
        }
        self.out = None;
        self.shown = Shown::Uncertain;
        self.want.get_or_insert(Op::Hide);
        self.send(binding, now)
    }

    /// The quit: what is out or wanted ends, and a dock that may show is hidden. Nothing is asked
    /// after.
    pub fn quit(&mut self, binding: &mut Binding, now: Instant) -> Option<Request> {
        let showing = self.out.is_some() || self.shown != Shown::Hidden;
        self.stop();
        if !showing {
            return None;
        }
        self.ask(Op::Hide, binding, now)
    }

    /// The surface is gone: nothing is out or wanted, and nothing is asked again.
    pub fn stop(&mut self) {
        self.stopped = true;
        self.want = None;
        self.out = None;
    }

    /// When the request out is due.
    pub fn due(&self) -> Option<Instant> {
        self.out.map(|(_, due)| due)
    }

    pub fn shown(&self) -> Shown {
        self.shown
    }

    /// The newest want, unless a request is out or the dock is already there; one the binding
    /// can't ask yet waits for the bind's answer.
    fn send(&mut self, binding: &mut Binding, now: Instant) -> Option<Request> {
        if self.stopped || self.out.is_some() {
            return None;
        }
        let op = self.want?;
        let there = match (op, self.shown) {
            (Op::Place(wanted), Shown::At(shown)) => wanted == shown,
            (Op::Hide, Shown::Hidden) => true,
            _ => false,
        };
        if there {
            self.want = None;
            return None;
        }
        let request = self.ask(op, binding, now)?;
        self.want = None;
        Some(request)
    }

    fn ask(&mut self, op: Op, binding: &mut Binding, now: Instant) -> Option<Request> {
        let due = now.checked_add(self.answer)?;
        let request = binding.ask(op)?;
        self.out = Some((request, due));
        Some(request)
    }
}

#[cfg(test)]
#[path = "dock_tests.rs"]
mod tests;
