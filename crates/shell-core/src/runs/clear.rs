use kumochi_protocol::message::{ClearChatOutcome, ControlToBrain, RunId, ThreadId};

use super::{Refused, Runs, run_of};

#[derive(Default)]
pub(super) struct Clear {
    generation: Option<u64>,
    request: u32,
    pending: Option<Receipt>,
    cleanup: Option<Receipt>,
    history_cleanup_pending: Option<bool>,
    pub(super) last_run: Option<RunId>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Receipt {
    request: u32,
    thread: ThreadId,
}

/// What a reply to the current Clear request changes in the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClearChatUpdate {
    Busy,
    Failed,
    /// Clear this thread's host caches and grant the bytes released from the held frames.
    CleanupPending {
        thread: ThreadId,
        credit: u32,
    },
    /// The brain finished cleaning up. The host should not clear its caches again.
    Complete,
}

impl Clear {
    pub(super) fn connected(&mut self, generation: u64) {
        if self.generation.replace(generation) != Some(generation) {
            self.request = 0;
            self.pending = None;
            self.cleanup = None;
            self.history_cleanup_pending = None;
        }
    }

    pub(super) fn disconnected(&mut self) {
        self.generation = None;
        self.pending = None;
        self.cleanup = None;
        self.history_cleanup_pending = None;
    }
}

impl Runs {
    /// The current brain's purge debt for all history, or `None` before it reports.
    pub fn history_cleanup_pending(&self) -> Option<bool> {
        self.clear.history_cleanup_pending
    }

    /// Updates the global purge readout, not any particular Clear receipt. True if it changed.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the wire reports a single pending bit"
    )]
    pub fn receive_history_cleanup_pending(&mut self, generation: u64, pending: bool) -> bool {
        if self.clear.generation != Some(generation)
            || self.clear.history_cleanup_pending == Some(pending)
        {
            return false;
        }
        self.clear.history_cleanup_pending = Some(pending);
        true
    }

    /// Sends a one-shot Clear after the user confirms it. Nothing is removed on enqueue.
    ///
    /// # Errors
    /// Refuses a Clear while another awaits its logical outcome, or one the link won't send.
    pub fn confirm_clear_main_chat(
        &mut self,
        send: impl FnOnce(ControlToBrain) -> bool,
    ) -> Result<(), Refused> {
        let thread = self
            .main
            .filter(|_| self.connection.is_some())
            .ok_or(Refused::Offline)?;
        if self.clear.pending.is_some() {
            return Err(Refused::Busy);
        }
        let request = self.clear.request.checked_add(1).ok_or(Refused::Busy)?;
        if !send(ControlToBrain::ClearMainChat {
            request,
            after_turns: self.turns_sent,
        }) {
            return Err(Refused::Offline);
        }
        self.clear.request = request;
        self.clear.pending = Some(Receipt { request, thread });
        Ok(())
    }

    /// If this connection is lost now, the host must reread this history before trusting it.
    pub fn unconfirmed_main_chat_clear(&self) -> Option<ThreadId> {
        self.clear.pending.map(|pending| pending.thread)
    }

    pub(super) fn main_chat_write_blocked(&self) -> bool {
        self.unconfirmed_main_chat_clear()
            .is_some_and(|main| self.thread() == Some(main))
    }

    /// Applies each phase once, only to the request and connection that confirmed it.
    #[must_use = "a committed Clear may require cache invalidation and returned credit"]
    pub fn main_chat_cleared(
        &mut self,
        generation: u64,
        request: u32,
        thread: ThreadId,
        outcome: ClearChatOutcome,
    ) -> Option<ClearChatUpdate> {
        if self.clear.generation != Some(generation) {
            return None;
        }
        let receipt = Some(Receipt { request, thread });
        if outcome == ClearChatOutcome::Complete {
            if self.clear.cleanup != receipt {
                return None;
            }
            self.clear.cleanup = None;
            return Some(ClearChatUpdate::Complete);
        }
        if self.clear.pending != receipt {
            return None;
        }
        let update = match outcome {
            ClearChatOutcome::Busy => ClearChatUpdate::Busy,
            ClearChatOutcome::Failed => ClearChatUpdate::Failed,
            ClearChatOutcome::CleanupPending { last_run } => {
                self.clear.cleanup = receipt;
                let credit = self.invalidate_main_runs(thread, last_run);
                ClearChatUpdate::CleanupPending { thread, credit }
            }
            ClearChatOutcome::Complete => return None,
        };
        self.clear.pending = None;
        Some(update)
    }

    /// Whether a late main-run control event belongs to chat already cleared on this brain.
    pub fn main_run_cleared(&self, run: RunId, thread: ThreadId) -> bool {
        self.main == Some(thread) && self.clear.last_run.is_some_and(|last| run <= last)
    }

    pub(super) fn cleared_run_data(&self, run: RunId) -> bool {
        self.clear.last_run.is_some_and(|last| run <= last) && !self.task_owns_run(run)
    }

    fn task_owns_run(&self, run: RunId) -> bool {
        [self.live, self.replaced]
            .into_iter()
            .flatten()
            .any(|live| live.run == run && Some(live.thread) != self.main)
            || self.shown.as_ref().is_some_and(|shown| {
                shown.run == run
                    && shown
                        .thread
                        .or(self.detached_shown_thread)
                        .is_some_and(|thread| Some(thread) != self.main)
            })
            || self
                .pending_stops
                .get(&run)
                .and_then(|pending| pending.thread)
                .is_some_and(|thread| Some(thread) != self.main)
    }

    pub(super) fn discard_main_preview(&mut self, thread: ThreadId) -> Option<RunId> {
        let shown = self.shown.take_if(|shown| {
            shown
                .thread
                .or(self.detached_shown_thread)
                .is_none_or(|owner| owner == thread)
        })?;
        self.detached_shown_thread = None;
        Some(shown.run)
    }

    fn invalidate_main_runs(&mut self, thread: ThreadId, last_run: Option<RunId>) -> u32 {
        let owns = |owner| owner == Some(thread);
        self.forget_texts(owns);
        while let Some(at) = self
            .submitted
            .iter()
            .position(|submitted| owns(submitted.thread))
        {
            drop(self.submitted.remove(at));
            self.answered_one(at);
        }
        if self.hold.is_some_and(|hold| owns(hold.thread)) {
            self.hold = None;
        }
        let live = self.live.take_if(|live| owns(Some(live.thread)));
        let replaced = self.replaced.take_if(|live| owns(Some(live.thread)));
        let shown = self.discard_main_preview(thread);
        self.clear.last_run = [
            self.clear.last_run,
            last_run,
            live.map(|live| live.run),
            replaced.map(|live| live.run),
            shown,
        ]
        .into_iter()
        .flatten()
        .max();
        self.pending_stops
            .retain(|_, pending| !owns(pending.thread));

        let mut credit = 0_u32;
        if self.clear.last_run.is_some() {
            let mut held = std::mem::take(&mut self.held);
            held.retain(|(message, bytes)| {
                let cleared = run_of(message).is_some_and(|run| self.cleared_run_data(run));
                if cleared {
                    credit = credit.saturating_add(*bytes);
                }
                !cleared
            });
            self.held = held;
        }
        credit
    }
}

#[cfg(test)]
mod tests;
