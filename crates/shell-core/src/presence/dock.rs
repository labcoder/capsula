//! The dock's placements as requests and receipts, beside its surface's binding: the presence
//! owner wants a position, one request is out at a time, and only the answer to that request says
//! where the dock is: a `Place`'s before its deadline, a `Hide`'s whenever it comes. It owns no
//! handle and does no I/O.

use std::time::{Duration, Instant};

use super::geometry::Position;
use super::surface::{Binding, Failure, Op, Outcome, Receipt, Request};

/// What holds the bare peek open. This is intent, not a native visibility receipt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeekVisibility {
    hovered: bool,
    held: bool,
}

impl PeekVisibility {
    /// The pointer is inside the current hit region, including the corridor while open.
    pub fn set_hovered(&mut self, hovered: bool) {
        self.hovered = hovered;
    }

    pub fn set_held(&mut self, held: bool) {
        self.held = held;
    }

    pub fn is_open(self) -> bool {
        self.hovered || self.held
    }
}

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
    /// The one request out, and when it's due: a `Hide`, an undo, is never due.
    out: Option<(Request, Option<Instant>)>,
    shown: Shown,
    /// The surface refused or went, or the shell quits: nothing more is asked.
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

    /// Takes `receipt` at `now`, after failing a `Place` due by then. Only the answer to the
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

    /// At or after its deadline the `Place` out has failed, for good, and the dock may be where
    /// it asked: a hide goes out behind it unless something newer is wanted. A `Hide` out waits
    /// for its answer or the surface's end.
    pub fn overdue(&mut self, binding: &mut Binding, now: Instant) -> Option<Request> {
        let due = self.due()?;
        if now < due {
            return None;
        }
        self.out = None;
        self.shown = Shown::Uncertain;
        self.want.get_or_insert(Op::Hide);
        self.send(binding, now)
    }

    /// The surface is gone, or the shell quits and retires it: nothing is out or wanted, and
    /// nothing is asked again.
    pub fn stop(&mut self) {
        self.stopped = true;
        self.want = None;
        self.out = None;
    }

    /// When the `Place` out is due.
    pub fn due(&self) -> Option<Instant> {
        self.out.and_then(|(_, due)| due)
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
        let due = match op {
            Op::Hide => None,
            _ => Some(now.checked_add(self.answer)?),
        };
        let request = binding.ask(op)?;
        self.out = Some((request, due));
        self.want = None;
        Some(request)
    }
}

#[cfg(test)]
#[path = "dock_tests.rs"]
mod tests;

#[cfg(test)]
mod peek_tests {
    use super::PeekVisibility;

    #[test]
    fn hover_and_hold_each_keep_the_peek_open() {
        let set_hover: fn(&mut PeekVisibility, bool) = PeekVisibility::set_hovered;
        let set_hold: fn(&mut PeekVisibility, bool) = PeekVisibility::set_held;
        for (start, end) in [(set_hover, set_hold), (set_hold, set_hover)] {
            let mut peek = PeekVisibility::default();
            assert!(!peek.is_open());
            start(&mut peek, true);
            assert!(peek.is_open());
            end(&mut peek, true);
            assert!(peek.is_open());
            start(&mut peek, false);
            assert!(peek.is_open());
            end(&mut peek, false);
            assert!(!peek.is_open());
        }
    }
}
