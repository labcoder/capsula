//! The dock's placements as requests and receipts, beside its surface's binding: the presence
//! owner wants a position, one request is out at a time, and only the answer to that request says
//! where the dock is: a `Place`'s before its deadline, a `Hide`'s whenever it comes. It owns no
//! handle and does no I/O.

use std::time::{Duration, Instant};

use super::geometry::{Position, peek::Visibility};
use super::surface::{Binding, Failure, Op, Outcome, Receipt, Request};

const LEAVE_GRACE: Duration = Duration::from_millis(260);
const BAR_TAP_LINGER: Duration = Duration::from_secs(6);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeekEvent {
    /// The pointer entered the current hit region (the corridor counts while open).
    HoverEntered,
    HoverLeft,
    HoldBegan,
    HoldEnded,
    /// A touch or pen tap on the bar opens the peek without opening the panel.
    BarTapped,
}

/// What holds the bare peek open. This is intent, not a native visibility receipt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeekHolders {
    hovered: bool,
    held: bool,
    keep_open_until: Option<Instant>,
}

impl PeekHolders {
    pub fn update(&mut self, event: PeekEvent, now: Instant) {
        let mut linger = |duration| {
            self.keep_open_until = self.keep_open_until.max(now.checked_add(duration));
        };
        match event {
            PeekEvent::HoverEntered => self.hovered = true,
            PeekEvent::HoverLeft if self.hovered => {
                self.hovered = false;
                linger(LEAVE_GRACE);
            }
            PeekEvent::HoverLeft => {}
            PeekEvent::HoldBegan => self.held = true,
            PeekEvent::HoldEnded => self.held = false,
            PeekEvent::BarTapped => linger(BAR_TAP_LINGER),
        }
    }

    /// The next instant when the peek can close without an input event.
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        if self.hovered || self.held {
            None
        } else {
            self.keep_open_until.filter(|&end| end > now)
        }
    }

    pub fn visibility(&self, now: Instant) -> Visibility {
        if self.hovered || self.held || self.deadline(now).is_some() {
            Visibility::Open
        } else {
            Visibility::Rest
        }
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

    /// A display refresh outside a requested move. A pending request still owns its answer.
    pub fn refreshed(&mut self, shown: Shown) {
        if !self.stopped && self.out.is_none() {
            self.shown = shown;
        }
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
    use super::{Duration, Instant, PeekEvent::*, PeekHolders, Visibility};

    #[test]
    fn hover_and_hold_each_keep_the_peek_open() {
        for sequence in [
            [HoverEntered, HoldBegan, HoverLeft, HoldEnded],
            [HoldBegan, HoverEntered, HoldEnded, HoverLeft],
            [HoverEntered, HoldBegan, HoldEnded, HoverLeft],
            [HoldBegan, HoverEntered, HoverLeft, HoldEnded],
        ] {
            let mut peek = PeekHolders::default();
            let mut now = Instant::now();
            assert_eq!(peek.visibility(now), Visibility::Rest);
            for (event, expected) in sequence.into_iter().zip([
                Visibility::Open,
                Visibility::Open,
                Visibility::Open,
                Visibility::Rest,
            ]) {
                peek.update(event, now);
                now += Duration::from_secs(1);
                assert_eq!(
                    peek.visibility(now),
                    expected,
                    "{sequence:?} after {event:?}"
                );
            }
        }
    }

    #[test]
    fn reentry_cancels_leave_and_a_duplicate_leave_does_not_restart_grace() {
        let mut peek = PeekHolders::default();
        let now = Instant::now();
        let ms = |n| now + Duration::from_millis(n);
        peek.update(HoverLeft, now);
        assert_eq!(peek.visibility(now), Visibility::Rest);
        peek.update(HoverEntered, now);
        peek.update(HoverLeft, now);
        assert_eq!(
            peek.visibility(now),
            Visibility::Open,
            "crossing the corner"
        );
        assert_eq!(peek.deadline(now), Some(ms(260)));
        peek.update(HoverEntered, ms(100));
        assert_eq!(peek.deadline(ms(100)), None);
        peek.update(HoverLeft, ms(200));
        peek.update(HoverLeft, ms(250));
        assert_eq!(peek.visibility(ms(260)), Visibility::Open);
        assert_eq!(peek.deadline(ms(260)), Some(ms(460)));
        assert_eq!(peek.visibility(ms(459)), Visibility::Open);
        assert_eq!(peek.visibility(ms(460)), Visibility::Rest);
        assert_eq!(peek.deadline(ms(460)), None);
    }

    #[test]
    fn a_tap_renews_six_seconds_independently_of_hover_and_hold() {
        let mut peek = PeekHolders::default();
        let now = Instant::now();
        let sec = |n| now + Duration::from_secs(n);
        peek.update(BarTapped, now);
        assert_eq!(peek.deadline(now), Some(sec(6)));
        peek.update(BarTapped, sec(2));
        peek.update(HoverEntered, sec(3));
        peek.update(HoverLeft, sec(4));
        assert_eq!(peek.visibility(sec(6)), Visibility::Open);
        assert_eq!(peek.deadline(sec(6)), Some(sec(8)));
        assert_eq!(peek.visibility(sec(8)), Visibility::Rest);
        peek.update(HoldBegan, sec(8));
        peek.update(BarTapped, sec(9));
        assert_eq!(peek.deadline(sec(9)), None);
        assert_eq!(peek.visibility(sec(15)), Visibility::Open);
        peek.update(HoldEnded, sec(15));
        assert_eq!(peek.visibility(sec(15)), Visibility::Rest);
    }
}
