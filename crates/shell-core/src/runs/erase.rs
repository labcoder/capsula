use kumochi_protocol::message::{ControlToBrain, EraseState, Remaining};

use super::{Refused, Runs};
use crate::key_paste::KeyPaste;

/// One Delete everything per connection.
#[derive(Default)]
pub(super) struct Erase {
    generation: Option<u64>,
    request: u32,
    /// Sent on this connection and not answered yet, or answered Restarting.
    pending: Option<u32>,
    /// This connection may send one: none was sent on it, or maintenance reported Incomplete.
    ready: bool,
}

/// What an erase's answer changes in the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EraseUpdate {
    /// Work owns the profile and nothing was done. Another erase needs another connection.
    Busy,
    /// Nothing was erased; the brain may stop serving.
    Failed,
    /// The erase may be recorded: this shell ends and the brain starts a fresh one.
    Restarting,
    /// A start is erasing; nothing else runs until it ends.
    Erasing,
    /// The erase stopped with these left. Try again sends it once more on this connection.
    Incomplete(Remaining),
    /// An erase finished: a notice only, since a fresh shell already shows the new profile.
    /// `others` other profiles' credentials are still in the store, untouched; their words are
    /// [`crate::strings::Strings::erase_others_left`].
    Complete { remote_confirmed: bool, others: u32 },
    /// Nothing was erased: an older build made this profile, so it can't be. Its words are
    /// [`crate::strings::Text::EraseTooOld`]. Another erase needs another connection.
    TooOld,
}

impl Erase {
    pub(super) fn connected(&mut self, generation: u64) {
        if self.generation != Some(generation) {
            *self = Self {
                generation: Some(generation),
                ready: true,
                ..Self::default()
            };
        }
    }

    pub(super) fn disconnected(&mut self) {
        *self = Self::default();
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
        (erase.request, erase.pending, erase.ready) = (request, Some(request), false);
        Ok(())
    }

    /// Turns, holds and retries wait while an erase is pending, or while Clear is unanswered on
    /// the main chat.
    pub(super) fn write_blocked(&self) -> bool {
        self.erase.pending.is_some() || self.main_chat_write_blocked()
    }

    /// Applies a `ProfileErase` from connection `generation`: an answer to this connection's
    /// pending request, or, with no request, a start's own report.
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
                    EraseState::Busy
                        | EraseState::Failed
                        | EraseState::Restarting
                        | EraseState::TooOld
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
            EraseState::TooOld => EraseUpdate::TooOld,
            EraseState::Restarting => return Some(EraseUpdate::Restarting),
            EraseState::Incomplete { remaining } => {
                erase.ready = true;
                EraseUpdate::Incomplete(remaining)
            }
            EraseState::Complete {
                remote_confirmed,
                others,
            } => EraseUpdate::Complete {
                remote_confirmed,
                others,
            },
        };
        erase.pending = None;
        Some(update)
    }
}

#[cfg(test)]
mod tests;
