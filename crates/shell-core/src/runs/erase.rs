use kumochi_protocol::message::{ControlToBrain, EraseState, Remaining, RunId};

use super::{Refused, Runs};
use crate::key_paste::KeyPaste;

/// One Delete everything per connection, and whether one sent is still owed its outcome.
#[derive(Default)]
pub(super) struct Erase {
    generation: Option<u64>,
    request: u32,
    /// Sent on this connection and not answered yet.
    pending: Option<u32>,
    /// This connection may send one: none was sent on it, or maintenance reported Incomplete.
    ready: bool,
    /// Sent and not refused: until a `Complete`, on this connection or a later one, the old
    /// profile may already be gone, so writes wait.
    owed: bool,
}

/// What an erase's answer changes in the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EraseUpdate {
    /// Work owns the profile and nothing was done. Another erase needs another connection.
    Busy,
    /// Nothing was erased; the brain may stop serving.
    Failed,
    /// The erase is recorded and the brain restarts to do it; the link reconnects on its own.
    Restarting,
    /// A start is erasing; nothing else runs until it ends.
    Erasing,
    /// The erase stopped with these left. Try again sends it once more on this connection.
    Incomplete(Remaining),
    /// The erase this shell sent is done and the profile is new: Welcome is owed again
    /// (`ThisRun::Owed`), and the old runs, target and drawing are gone.
    Reset { remote_confirmed: bool },
}

impl Erase {
    pub(super) fn connected(&mut self, generation: u64) {
        if self.generation != Some(generation) {
            *self = Self {
                generation: Some(generation),
                ready: !self.owed,
                owed: self.owed,
                ..Self::default()
            };
        }
    }

    pub(super) fn disconnected(&mut self) {
        *self = Self {
            owed: self.owed,
            ..Self::default()
        };
    }
}

impl Runs {
    /// Sends Delete everything once the user confirms it, or Try again after Incomplete.
    ///
    /// # Errors
    /// Busy while a pasted key's write holds its permit, or once this connection has sent one
    /// and maintenance hasn't reported Incomplete since; Offline with no connection or when the
    /// link won't send it.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the wire carries the models choice as one bit"
    )]
    pub fn confirm_erase(
        &mut self,
        remove_models: bool,
        paste: &KeyPaste,
        send: impl FnOnce(ControlToBrain) -> bool,
    ) -> Result<(), Refused> {
        if self.connection.is_none() {
            return Err(Refused::Offline);
        }
        if paste.writing() || !self.erase.ready {
            return Err(Refused::Busy);
        }
        let request = self.erase.request.checked_add(1).ok_or(Refused::Busy)?;
        if !send(ControlToBrain::EraseProfile {
            request,
            remove_models,
        }) {
            return Err(Refused::Offline);
        }
        let erase = &mut self.erase;
        (erase.request, erase.pending) = (request, Some(request));
        (erase.ready, erase.owed) = (false, true);
        Ok(())
    }

    /// Turns, holds and retries wait while an erase is owed, or while Clear is unanswered on the
    /// main chat.
    pub(super) fn write_blocked(&self) -> bool {
        self.erase.owed || self.main_chat_write_blocked()
    }

    /// Applies a `ProfileErase` from connection `generation`: an answer to this connection's
    /// pending request, or, with no request, a start's own report. A `Complete` resets only an
    /// erase this shell sent.
    pub fn profile_erased(
        &mut self,
        generation: u64,
        request: Option<u32>,
        state: EraseState,
    ) -> Option<EraseUpdate> {
        let erase = &mut self.erase;
        if erase.generation != Some(generation)
            || request.is_some_and(|request| erase.pending != Some(request))
            || request.is_none()
                && matches!(
                    state,
                    EraseState::Busy | EraseState::Failed | EraseState::Restarting
                )
        {
            return None;
        }
        let update = match state {
            EraseState::Erasing => {
                erase.ready = false;
                return Some(EraseUpdate::Erasing);
            }
            EraseState::Busy => EraseUpdate::Busy,
            EraseState::Failed => EraseUpdate::Failed,
            EraseState::Restarting => EraseUpdate::Restarting,
            EraseState::Incomplete { remaining } => {
                erase.ready = true;
                EraseUpdate::Incomplete(remaining)
            }
            EraseState::Complete { remote_confirmed } => {
                if !std::mem::take(&mut erase.owed) {
                    return None;
                }
                (erase.pending, erase.ready) = (None, false);
                self.forget_profile();
                return Some(EraseUpdate::Reset { remote_confirmed });
            }
        };
        erase.pending = None;
        erase.owed &= !matches!(update, EraseUpdate::Busy | EraseUpdate::Failed);
        Some(update)
    }

    fn forget_profile(&mut self) {
        self.back_to_kumo();
        self.answered = RunId(0);
        self.fence = RunId(0);
        self.clear.last_run = None;
        self.pending_stops.clear();
        self.shown = None;
        self.detached_shown_thread = None;
        self.deleting.clear();
        self.gone.clear();
        self.drawing.forget_profile();
    }
}

#[cfg(test)]
mod tests;
