//! One presence surface's binding to its native window, as requests and receipts: the presence
//! owner asks, the window's adapter answers once on its own thread, and only the answer to the
//! request still waiting, before its deadline, counts. It owns no handle and does no I/O.

use std::time::Instant;

use super::exclusion::machine::Slot;
use super::geometry::Position;
use super::role::{Capability, Report, Role};

/// One opened native surface: its slot and a life its owner never reuses, so nothing addressed
/// to a retired binding touches its successor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceId {
    pub slot: Slot,
    pub life: u64,
}

/// Minted by the owner, never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestId(u64);

/// One question for one surface's adapter. Its answer quotes `id` and `surface`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub id: RequestId,
    pub surface: SurfaceId,
    pub op: Op,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Find the surface's window and keep it as this surface's, changing nothing about it.
    Bind,
    /// Forget the binding: the undo of `Bind`, with no deadline.
    Retire,
    /// Move the bound window and its hit proxy to the position in the work area, and show both.
    Place(Position),
    /// Hide the bound window and its hit proxy in place.
    Hide,
}

/// An adapter's one answer to a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub id: RequestId,
    pub surface: SurfaceId,
    pub outcome: Outcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Failed(Failure),
}

/// Fixed kinds; an adapter maps its native error to one and logs nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The role isn't available, the binding is used up, or the window failed a check.
    Refused,
    /// The surface's window isn't there.
    Gone,
    /// The answer never came back: its route ended first.
    Lost,
    /// Windows refused a step of the change, so the surface may hold part of it.
    Os,
}

impl Request {
    /// The receipt that answers this request with `outcome`.
    pub fn answer(self, outcome: Outcome) -> Receipt {
        Receipt {
            id: self.id,
            surface: self.surface,
            outcome,
        }
    }
}

/// One slot's binding, owned by the presence owner: bound once, then retired. A refusal, a failure
/// or a missed deadline is final.
#[derive(Debug)]
pub struct Binding {
    slot: Slot,
    minted: u64,
    state: State,
}

#[derive(Debug)]
enum State {
    /// Never asked.
    Fresh,
    /// The bind is out, due at `due`.
    Binding {
        surface: SurfaceId,
        id: RequestId,
        due: Instant,
    },
    /// The adapter confirmed the binding.
    Bound(SurfaceId),
    /// The retire is out (`Some`), or failed and is still owed (`None`).
    Retiring {
        surface: SurfaceId,
        id: Option<RequestId>,
    },
    /// Nothing is bound, out or owed, and nothing will be.
    Retired,
}

impl Binding {
    pub fn new(slot: Slot) -> Self {
        Self {
            slot,
            minted: 0,
            state: State::Fresh,
        }
    }

    /// Asks to bind the slot's window, its answer due by `due`. While `report`'s surfaces role
    /// isn't available it refuses before anything is asked, and any refusal uses the binding up.
    ///
    /// # Errors
    ///
    /// `Refused` for a role that isn't available, or a binding already asked.
    pub fn bind(&mut self, report: Report, due: Instant) -> Result<Request, Failure> {
        if !matches!(self.state, State::Fresh) {
            return Err(Failure::Refused);
        }
        if report.get(Role::Surfaces) != Capability::Available {
            self.state = State::Retired;
            return Err(Failure::Refused);
        }
        let surface = SurfaceId {
            slot: self.slot,
            life: self.mint(),
        };
        let id = RequestId(self.mint());
        self.state = State::Binding { surface, id, due };
        Ok(Request {
            id,
            surface,
            op: Op::Bind,
        })
    }

    /// When the bind still out is due.
    pub fn due(&self) -> Option<Instant> {
        match self.state {
            State::Binding { due, .. } => Some(due),
            _ => None,
        }
    }

    /// Takes `receipt` at `now`, after failing a bind due by then. Only the answer to the request
    /// still out counts, once; a wrong life, an unknown id or a duplicate changes nothing. A failed
    /// bind's retire goes out behind it.
    pub fn receipt(&mut self, receipt: Receipt, now: Instant) -> Option<Request> {
        if let Some(retire) = self.overdue(now) {
            return Some(retire);
        }
        match self.state {
            State::Binding { surface, id, .. }
                if receipt.id == id && receipt.surface == surface =>
            {
                if receipt.outcome == Outcome::Done {
                    self.state = State::Bound(surface);
                    return None;
                }
                Some(self.retiring(surface))
            }
            State::Retiring {
                surface,
                id: Some(id),
            } if receipt.id == id && receipt.surface == surface => {
                self.state = if receipt.outcome == Outcome::Done {
                    State::Retired
                } else {
                    // shortcut: a lost retire settles only on its window's destruction, since the
                    // adapter's retire always answers `Done`; ask it again if a retire can ever fail.
                    State::Retiring { surface, id: None }
                };
                None
            }
            _ => None,
        }
    }

    /// At or after its deadline the bind still out has failed, for good: its retire goes out
    /// behind it, since the adapter may yet apply it.
    pub fn overdue(&mut self, now: Instant) -> Option<Request> {
        match self.state {
            State::Binding { surface, due, .. } if now >= due => Some(self.retiring(surface)),
            _ => None,
        }
    }

    /// Retires the binding: a bind out or confirmed gets its retire, queued behind it, and a
    /// binding never asked is used up.
    pub fn retire(&mut self) -> Option<Request> {
        match self.state {
            State::Fresh => {
                self.state = State::Retired;
                None
            }
            State::Binding { surface, .. } | State::Bound(surface) => Some(self.retiring(surface)),
            State::Retiring { .. } | State::Retired => None,
        }
    }

    /// The adapter saw `surface`'s window destroyed, so nothing of it is bound, out or owed: a
    /// bind out, a binding, or a retire out or owed settles for good. Another life, a binding never
    /// asked or one already settled changes nothing. Says whether it settled.
    pub fn destroyed(&mut self, surface: SurfaceId) -> bool {
        let held = match self.state {
            State::Binding { surface: held, .. }
            | State::Bound(held)
            | State::Retiring { surface: held, .. } => held,
            State::Fresh | State::Retired => return false,
        };
        if held != surface {
            return false;
        }
        self.state = State::Retired;
        true
    }

    /// Asks `op` of the bound window, under a fresh id: `None` unless the bind was confirmed and
    /// nothing retires it.
    pub fn ask(&mut self, op: Op) -> Option<Request> {
        let State::Bound(surface) = self.state else {
            return None;
        };
        Some(Request {
            id: RequestId(self.mint()),
            surface,
            op,
        })
    }

    /// Nothing is bound, out or owed, and nothing will be.
    pub fn settled(&self) -> bool {
        matches!(self.state, State::Retired)
    }

    fn retiring(&mut self, surface: SurfaceId) -> Request {
        let id = RequestId(self.mint());
        self.state = State::Retiring {
            surface,
            id: Some(id),
        };
        Request {
            id,
            surface,
            op: Op::Retire,
        }
    }

    /// The next of the lives and ids this binding mints, never reused.
    fn mint(&mut self) -> u64 {
        self.minted += 1;
        self.minted
    }
}

#[cfg(test)]
#[path = "surface_tests.rs"]
mod tests;
