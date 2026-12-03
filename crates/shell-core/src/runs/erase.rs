use kumochi_protocol::message::{ControlToBrain, EraseState, Remaining, RunId};

use super::{Refused, Runs};
use crate::key_paste::KeyPaste;

/// One Delete everything per connection, and whether the profile it reaches is a new one.
#[derive(Default)]
pub(super) struct Erase {
    generation: Option<u64>,
    request: u32,
    /// Sent on this connection and not answered yet.
    pending: Option<u32>,
    /// This connection's erase was answered, or its brain is erasing; only Incomplete reopens it.
    spent: bool,
    /// Writes are refused on this connection: an erase is sent, recorded or under way.
    fenced: bool,
    /// What the newest settings view said of onboarding, kept across connections.
    onboarded: Option<bool>,
    /// A settings view arrived on this connection.
    viewed: bool,
}

/// What an erase's answer, or a new connection's first view, changes in the shell.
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
    /// The erase stopped with these left. Try again sends it again on this connection.
    Incomplete(Remaining),
    /// The profile is new: Welcome is owed again (`ThisRun::Owed`), and the old runs, target and
    /// drawing are gone. None when a reconnect's first view showed it, not the erase's receipt.
    Reset { remote_confirmed: Option<bool> },
}

impl Erase {
    pub(super) fn connected(&mut self, generation: u64) {
        if self.generation != Some(generation) {
            *self = Self {
                generation: Some(generation),
                onboarded: self.onboarded,
                ..Self::default()
            };
        }
    }

    pub(super) fn disconnected(&mut self) {
        *self = Self {
            onboarded: self.onboarded,
            ..Self::default()
        };
    }
}

impl Runs {
    /// Sends Delete everything once the user confirms it, or Try again after Incomplete.
    ///
    /// # Errors
    /// Busy while a pasted key's write holds its permit, or while this connection's erase is
    /// unanswered, answered or under way; Offline with no connection or when the link won't
    /// send it.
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
        if paste.writing() || self.erase.spent || self.erase.pending.is_some() {
            return Err(Refused::Busy);
        }
        let request = self.erase.request.checked_add(1).ok_or(Refused::Busy)?;
        if !send(ControlToBrain::EraseProfile {
            request,
            remove_models,
        }) {
            return Err(Refused::Offline);
        }
        self.erase.request = request;
        self.erase.pending = Some(request);
        self.erase.fenced = true;
        Ok(())
    }

    /// Turns, holds and retries wait while an erase owns this connection, or while Clear is
    /// unanswered on the main chat.
    pub(super) fn write_blocked(&self) -> bool {
        self.erase.fenced || self.main_chat_write_blocked()
    }

    /// Applies a `ProfileErase` from connection `generation`: an answer to this connection's
    /// pending request, or, with no request, a maintenance start's own report.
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
            EraseState::Busy => EraseUpdate::Busy,
            EraseState::Failed => EraseUpdate::Failed,
            EraseState::Restarting => EraseUpdate::Restarting,
            EraseState::Erasing => {
                (erase.spent, erase.fenced) = (true, true);
                return Some(EraseUpdate::Erasing);
            }
            EraseState::Incomplete { remaining } => {
                (erase.pending, erase.spent, erase.fenced) = (None, false, true);
                return Some(EraseUpdate::Incomplete(remaining));
            }
            EraseState::Complete { remote_confirmed } => {
                erase.onboarded = None;
                self.forget_profile();
                EraseUpdate::Reset {
                    remote_confirmed: Some(remote_confirmed),
                }
            }
        };
        let erase = &mut self.erase;
        erase.pending = None;
        erase.spent = true;
        erase.fenced = !matches!(update, EraseUpdate::Busy | EraseUpdate::Failed);
        Some(update)
    }

    /// A settings view from connection `generation`. A connection whose first view says
    /// onboarding isn't done, after an earlier one said it was, reaches a new profile: an erase
    /// whose receipt was lost.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the settings view reports onboarding as one bit"
    )]
    pub fn profile_viewed(&mut self, generation: u64, onboarded: bool) -> Option<EraseUpdate> {
        let erase = &mut self.erase;
        if erase.generation != Some(generation) {
            return None;
        }
        let first = !std::mem::replace(&mut erase.viewed, true);
        let was = erase.onboarded.replace(onboarded);
        if !first || onboarded || was != Some(true) {
            return None;
        }
        self.forget_profile();
        Some(EraseUpdate::Reset {
            remote_confirmed: None,
        })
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
