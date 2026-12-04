//! The capture exclusion's owner on the engine thread: shell-core's lease, whose asks the UI
//! thread answers one surface at a time. Never published: no hold here is admitted as a screen
//! hold, so the one request this shell makes is refused before any lease begins.

use std::fmt;
use std::time::Instant;

use kumochi_protocol::message::{CaptureFor, LeaseGeneration};
pub(crate) use kumochi_shell_core::presence::exclusion::machine::{Ask, Op, Stand};
use kumochi_shell_core::presence::exclusion::machine::{Error, Exclusion, Key};

/// A receipt as the engine holds it: the serial the UI thread keeps the window's affinity under,
/// which isn't `Send` and never leaves that thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Held {
    pub(crate) life: u64,
}

/// What the UI thread did with one ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    /// A snapshot's receipt, or `None` for a slot with no window here.
    Read(Option<Held>),
    /// The exclude or restore is applied.
    Done,
    /// The window couldn't be read or changed, or the receipt isn't its slot's any more.
    Failed,
    /// The receipt's window is destroyed.
    Gone,
    /// The UI thread dropped the ask without answering it.
    Lost,
}

/// One ask, the receipt it carried and the UI thread's reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Answer {
    pub(crate) ask: Ask,
    pub(crate) held: Option<Held>,
    pub(crate) reply: Reply,
}

/// Why a capture's lease didn't begin: fixed and content-free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The hold wasn't admitted as a screen hold.
    NoAdmission,
    /// The screen watch or its display evidence is unavailable.
    NoWatch,
    /// The panel is arriving or a retiring window has not confirmed its hide.
    TypingChanging,
    /// The UI thread stopped answering: final.
    RouteLost,
    /// No open connection.
    NoSession,
    /// The shell is quitting: final.
    Quitting,
    /// A lease or its restoration debt is still held, or the generations ran out.
    Busy,
}

/// The one lease, and the published one the brain hears of if it lapses.
#[derive(Default)]
pub(crate) struct Capture {
    exclusion: Exclusion<Held>,
    /// The lease begun last, whose lifetime the pump's tick ends.
    key: Option<Key>,
    /// The lease a written `ScreenRelease` named, until its capture ends or it lapses.
    published: Option<LeaseGeneration>,
    /// The instant the pump was last asked to tick at.
    woken: Option<Instant>,
    /// The UI thread stopped answering: final.
    lost: bool,
}

impl fmt::Debug for Capture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Capture")
            .field("stand", &self.stand())
            .field("published", &self.published)
            .field("lost", &self.lost)
            .finish_non_exhaustive()
    }
}

impl Capture {
    /// Begins `input`'s lease on `session` at `now`, refused after a lost route, with no
    /// connection, or while a lease or its debt is still held.
    pub(crate) fn request(
        &mut self,
        session: Option<u64>,
        input: CaptureFor,
        now: Instant,
    ) -> Result<LeaseGeneration, Refusal> {
        if self.lost {
            return Err(Refusal::RouteLost);
        }
        let session = session.ok_or(Refusal::NoSession)?;
        let key = self
            .exclusion
            .begin(session, input, now)
            .map_err(|_| Refusal::Busy)?;
        self.key = Some(key);
        Ok(key.generation())
    }

    pub(crate) fn live(
        &self,
        session: u64,
        input: CaptureFor,
        generation: LeaseGeneration,
        now: Instant,
    ) -> bool {
        self.exclusion.matches(session, input)
            && self.exclusion.live(generation)
            && self.exclusion.deadline().is_some_and(|until| now < until)
    }

    /// The next ask for the UI thread, with the receipt its slot holds as it goes.
    pub(crate) fn next(&mut self) -> Option<(Ask, Option<Held>)> {
        let ask = self.exclusion.next_ask()?;
        Some((ask, self.exclusion.receipt(ask.slot).copied()))
    }

    /// The UI thread's `answer` at `now`. A failure revokes the lease and a failed restore stays
    /// as debt; a destruction counts only for the receipt its slot holds now. A lost route is
    /// final and revokes any lease, granted or not.
    pub(crate) fn answered(&mut self, answer: Answer, now: Instant) {
        let Answer { ask, held, reply } = answer;
        let done = if reply == Reply::Done {
            Ok(())
        } else {
            Err(Error::Surface)
        };
        match (ask.op, reply) {
            (_, Reply::Gone) => {
                self.exclusion
                    .gone(ask.slot, |receipt| Some(*receipt) == held, now);
            }
            (Op::Snapshot, Reply::Read(read)) => self.exclusion.snapshot(ask.id, Ok(read), now),
            (Op::Snapshot, _) => self.exclusion.snapshot(ask.id, Err(Error::Surface), now),
            (Op::Exclude, _) => self.exclusion.excluded(ask.id, done, now),
            (Op::Restore, _) => self.exclusion.restored(ask.id, done),
        }
        // Once: a stale ask's loss ends a granted lease too, and a restore asked again can't loop.
        if reply == Reply::Lost && !std::mem::replace(&mut self.lost, true) {
            self.exclusion.revoke();
        }
    }

    /// The acquire's bound and the lease's lifetime at `now`: what is still out at the bound has
    /// failed, and a lease at its deadline is revoked, its failed restores asked again. A tick
    /// before the instant it was woken for leaves that instant to be asked for again.
    pub(crate) fn tick(&mut self, now: Instant) {
        self.exclusion.overdue(now);
        if let Some(key) = self.key {
            self.exclusion.lapse(key, now);
        }
        self.woken = self.woken.filter(|at| *at <= now);
    }

    /// When the pump must next tick, once for each instant: the acquire's bound while it is out,
    /// else the lease's end.
    pub(crate) fn wake(&mut self) -> Option<Instant> {
        let due = self.exclusion.bound().or_else(|| self.exclusion.deadline());
        (due != std::mem::replace(&mut self.woken, due))
            .then_some(due)
            .flatten()
    }

    /// `input`'s capture on `session` ended: its lease goes back, and that is no lapse.
    pub(crate) fn finished(&mut self, session: u64, input: CaptureFor) {
        if self.exclusion.matches(session, input) {
            self.published = None;
            self.exclusion.revoke();
        }
    }

    /// Ends the lease: its restores are asked, or asked again.
    pub(crate) fn revoke(&mut self) {
        self.exclusion.revoke();
    }

    /// The published lease that stopped protecting capture before its capture ended, once.
    pub(crate) fn lapsed(&mut self) -> Option<LeaseGeneration> {
        self.published.take_if(|lease| !self.exclusion.live(*lease))
    }

    /// Notes that a written `ScreenRelease` named `lease`.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "this shell writes no `ScreenRelease` yet; the release that does publishes its lease"
        )
    )]
    pub(crate) fn publish(&mut self, lease: LeaseGeneration) {
        self.published = Some(lease);
    }

    pub(crate) fn stand(&self) -> Stand {
        self.exclusion.stand()
    }
}
