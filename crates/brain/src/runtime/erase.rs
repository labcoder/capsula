//! Delete everything's live phase (OSC-917): the fence, the store's check, the marker, then the
//! answer. Once the marker may be made the brain stops serving and exits through Quit, and its
//! last act starts a fresh shell; the remote sign-outs it started run beside that shutdown,
//! bounded by their own cap, and only both confirmed are recorded for the next start to report.

use std::path::Path;
use std::time::Duration;

use kumochi_protocol::message::{AccountView, ControlToShell, EraseState};
use tokio::time::Instant;

use super::{Brain, close_wait};
use crate::connections::account::Input as AccountInput;
use crate::coordinator::{Effect, EraseKey, StoreOp};
use crate::erase::Models;
use crate::voice::installer::Installer;

/// How long the exit waits for the remote sign-outs once the erase is recorded (design v3, 6).
const REMOTE_CAP: Duration = Duration::from_secs(15);

/// The brain's side of Delete everything.
#[derive(Debug, Default)]
pub(super) struct Live {
    /// An erase that ended serving.
    ending: Option<Ending>,
    /// The connection whose one request was used, refused or not.
    pub(super) asked: Option<u64>,
    /// The profile's folders are the ones a maintenance start erases, so a recorded erase can end.
    pub(super) roots_fit: bool,
    /// The `Complete` this process's maintenance start reached, owed to its first connection.
    receipt: Option<EraseState>,
}

impl Live {
    pub(super) fn new(local: &Path) -> Self {
        Self {
            roots_fit: crate::startup::erase_roots(local).is_ok(),
            ..Self::default()
        }
    }
}

/// An erase that ended serving: recorded, or maybe recorded when its marker failed.
#[derive(Clone, Copy, Debug)]
pub(super) struct Ending {
    /// The Quit's deadline.
    pub(super) deadline: Instant,
    /// The sign-outs a recorded erase started; none when the marker failed.
    remote: Option<Remote>,
}

#[derive(Clone, Copy, Debug)]
struct Remote {
    until: Instant,
    /// Claude Code's Disconnect started, or there was nothing to sign out.
    claude: bool,
}

fn answer(request: u32, state: EraseState) -> Vec<Effect> {
    vec![Effect::Control(ControlToShell::ProfileErase {
        request: Some(request),
        state,
    })]
}

/// Whether `ChatGPT`'s sign-out ended, and whether its revocation was confirmed.
fn chatgpt_signed_out(view: &AccountView) -> Option<bool> {
    match view {
        AccountView::Busy | AccountView::SigningOut { .. } => None,
        AccountView::SignedOut {
            revocation_unconfirmed,
        } => Some(!revocation_unconfirmed),
        _ => Some(false),
    }
}

impl Brain {
    /// The shell asked to delete everything: Failed where the credential store can't list what an
    /// erase must find or the folders aren't the ones a start erases, then the open vault's
    /// refusal: Failed with none open and `TooOld` for v5, whose credentials may be a copied
    /// profile's too (OSC-1345, OSC-1352), Busy while network work, credential-issuing work or a
    /// key paste is under way, otherwise fenced and sent to the store. Each connection gets one
    /// request, so a refused one isn't retried on it.
    pub(super) fn erase_profile(&mut self, request: u32, models: Models) -> Vec<Effect> {
        if self.erase.asked.replace(self.epoch) == Some(self.epoch) {
            return answer(request, EraseState::Busy);
        }
        // The platform first: without custody a fresh vault is v5, yet nothing is erasable there.
        if !crate::platform::credential::LISTS_NAMES || !self.erase.roots_fit {
            return answer(request, EraseState::Failed);
        }
        if let Some(refused) = self.account.opened().erase_refusal() {
            return answer(request, refused);
        }
        let key = EraseKey {
            epoch: self.epoch,
            request,
            models,
        };
        if self.filing.pending()
            || self.account.connections.pasting()
            || self.voice_fetching()
            || !self.coordinator.fence_erase(key)
        {
            return answer(request, EraseState::Busy);
        }
        // Credential-issuing work queued or out keeps it Busy; once fenced, none starts.
        if !self.account.fence_issuing() {
            self.coordinator.release_erase();
            return answer(request, EraseState::Busy);
        }
        let held = self.voice_op(Installer::hold_fetches, None);
        debug_assert!(held.is_ok(), "applying without a shell can't fail");
        vec![Effect::Store(StoreOp::EraseAdmits { key })]
    }

    /// An erase that wasn't recorded lets its fence go: turns, asks and network work start again.
    fn release_erase(&mut self) {
        self.coordinator.release_erase();
        drop(self.account.release_issuing());
        let released = self.voice_op(Installer::release_fetches, None);
        debug_assert!(released.is_ok(), "applying without a shell can't fail");
    }

    /// The store's check. Only an admitted one records the erase; anything else lets the fence
    /// go. The fence goes with its connection too, so a check that outlived it is stale.
    pub(super) fn erase_checked(
        &mut self,
        key: EraseKey,
        admitted: Option<bool>,
    ) -> Option<Vec<Effect>> {
        if self.coordinator.erasing() != Some(key) || self.erase.ending.is_some() {
            return None;
        }
        let state = match admitted {
            Some(true) => return Some(self.record_erase(key)),
            Some(false) => EraseState::Busy,
            None => EraseState::Failed,
        };
        self.release_erase();
        Some(answer(key.request, state))
    }

    /// A connection ended: an erase it fenced and didn't record is dropped, never replayed.
    pub(super) fn drop_unrecorded_erase(&mut self) {
        if self.erase.ending.is_none() && self.erase_fenced() {
            self.release_erase();
        }
    }

    /// Makes the marker before anything answers. A marker that failed and is read as absent lets
    /// the fence go with Failed; one that may still have been made keeps it and ends serving with
    /// Restarting, so the next start decides.
    fn record_erase(&mut self, key: EraseKey) -> Vec<Effect> {
        self.record_erase_by(key, crate::erase::mark)
    }

    /// [`Self::record_erase`] with the marker made by `mark`; tests pass failing ones.
    pub(super) fn record_erase_by(
        &mut self,
        key: EraseKey,
        mark: impl FnOnce(&Path, Models) -> Result<(), crate::platform::Untrusted>,
    ) -> Vec<Effect> {
        let deadline = Instant::now() + close_wait();
        let local = self.profile.data_dir();
        if let Err(error) = mark(local, key.models) {
            if matches!(crate::erase::owed(local), Ok(None)) {
                tracing::warn!(?error, "the erase couldn't be recorded");
                self.release_erase();
                return answer(key.request, EraseState::Failed);
            }
            tracing::error!(
                ?error,
                "the erase may be recorded; this brain stops serving"
            );
            self.erase.ending = Some(Ending {
                deadline,
                remote: None,
            });
            return answer(key.request, EraseState::Restarting);
        }
        tracing::info!("the erase is recorded; this brain exits");
        let applied = self.account_input(AccountInput::Erase, None);
        debug_assert!(applied.is_ok(), "applying without a shell can't fail");
        let claude = self.claude.disconnect_for_erase();
        self.claude_generation_moved();
        let reported = self.claude_reported(None);
        debug_assert!(reported.is_ok(), "applying without a shell can't fail");
        self.erase.ending = Some(Ending {
            deadline,
            remote: Some(Remote {
                until: Instant::now() + REMOTE_CAP,
                claude,
            }),
        });
        answer(key.request, EraseState::Restarting)
    }

    /// The `Complete` a maintenance start reached, for the first connection only.
    pub(super) fn erase_receipt(&mut self) -> Option<ControlToShell> {
        Some(ControlToShell::ProfileErase {
            request: None,
            state: self.erase.receipt.take()?,
        })
    }

    /// Owes `complete` to the first shell that connects.
    pub(crate) fn owe_erase_receipt(&mut self, complete: EraseState) {
        self.erase.receipt = Some(complete);
    }

    /// An erase is fenced or recorded, so nothing starts network work it can't take back.
    pub(super) fn erase_fenced(&self) -> bool {
        self.coordinator.erasing().is_some()
    }

    /// The erase ended serving: the Quit's deadline.
    pub(crate) fn erase_ended(&self) -> Option<Instant> {
        self.erase.ending.map(|ending| ending.deadline)
    }

    /// Whether a recorded erase's sign-outs are still owed, so nothing may stop Claude Code's lane.
    pub(super) fn signing_out(&self) -> bool {
        self.erase
            .ending
            .is_some_and(|ending| ending.remote.is_some())
    }

    /// Waits within the cap for the sign-outs a recorded erase started, then records them
    /// confirmed only when both were; a timeout or a crash leaves them unconfirmed.
    pub(super) async fn finish_sign_outs(&mut self) {
        let Some(Remote { until, claude }) = self.erase.ending.and_then(|ending| ending.remote)
        else {
            return;
        };
        let confirmed = tokio::time::timeout_at(until, async {
            loop {
                let chatgpt = chatgpt_signed_out(&self.account.view());
                if let (Some(chatgpt), Some(signed_out)) = (chatgpt, self.claude.erase_signed_out())
                {
                    return chatgpt && signed_out && claude;
                }
                tokio::select! {
                    input = self.account.next() => {
                        let applied = self.account_input(input, None);
                        debug_assert!(applied.is_ok(), "applying without a shell can't fail");
                    }
                    done = self.claude.next() => {
                        let applied = self.claude_done(done, None);
                        debug_assert!(applied.is_ok(), "applying without a shell can't fail");
                    }
                }
            }
        })
        .await
        .unwrap_or(false);
        if !confirmed {
            tracing::warn!("the erase's remote sign-out wasn't confirmed");
        } else if let Err(error) = crate::erase::confirm_remote(self.profile.data_dir()) {
            tracing::warn!(?error, "the erase's remote sign-out couldn't be recorded");
        }
    }
}
