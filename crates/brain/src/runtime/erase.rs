//! Delete everything's live phase (OSC-917): the fence, the store's check, the marker, then the
//! answer. Once the marker is made the brain stops serving and exits through Quit; the remote
//! sign-outs it started run beside that shutdown, bounded by their own cap, and only both
//! confirmed are recorded for the next start to report.

use std::time::Duration;

use kumochi_protocol::message::{AccountView, ControlToShell, EraseState};
use tokio::time::Instant;

use super::{Brain, close_wait};
use crate::connections::account::Input as AccountInput;
use crate::coordinator::{Effect, EraseKey, StoreOp};
use crate::erase::Models;

/// How long the exit waits for the remote sign-outs once the erase is recorded (design v3, 6).
const REMOTE_CAP: Duration = Duration::from_secs(15);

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
    /// erase must find, Busy while work owns the profile, otherwise fenced and sent to the store.
    pub(super) fn erase_profile(&mut self, request: u32, models: Models) -> Vec<Effect> {
        if !crate::platform::credential::LISTS_NAMES {
            return answer(request, EraseState::Failed);
        }
        let key = EraseKey {
            epoch: self.epoch,
            request,
            models,
        };
        if self.filing.pending()
            || self.account.connections.pasting()
            || !self.coordinator.fence_erase(key)
        {
            return answer(request, EraseState::Busy);
        }
        vec![Effect::Store(StoreOp::EraseAdmits { key })]
    }

    /// The store's check. Only an admitted one records the erase; anything else lets the fence
    /// go. The fence goes with its connection too, so a check that outlived it is stale.
    pub(super) fn erase_checked(
        &mut self,
        key: EraseKey,
        admitted: Option<bool>,
    ) -> Option<Vec<Effect>> {
        if self.coordinator.erasing() != Some(key) || self.erasing.is_some() {
            return None;
        }
        let state = match admitted {
            Some(true) => return Some(self.record_erase(key)),
            Some(false) => EraseState::Busy,
            None => EraseState::Failed,
        };
        self.coordinator.release_erase();
        Some(answer(key.request, state))
    }

    /// A connection ended: an erase it fenced and didn't record is dropped, never replayed.
    pub(super) fn drop_unrecorded_erase(&mut self) {
        if self.erasing.is_none() {
            self.coordinator.release_erase();
        }
    }

    /// Makes the marker before anything answers. Either way the fence stays and serving ends:
    /// a marker that failed may still have been made, so the next start decides.
    fn record_erase(&mut self, key: EraseKey) -> Vec<Effect> {
        let deadline = Instant::now() + close_wait();
        if let Err(error) = crate::erase::mark(self.profile.data_dir(), key.models) {
            tracing::error!(
                ?error,
                "the erase couldn't be recorded; this brain stops serving"
            );
            self.erasing = Some(Ending {
                deadline,
                remote: None,
            });
            return answer(key.request, EraseState::Failed);
        }
        tracing::info!("the erase is recorded; this brain exits");
        let applied = self.account_input(AccountInput::Erase, None);
        debug_assert!(applied.is_ok(), "applying without a shell can't fail");
        let claude = self.claude.disconnect_for_erase();
        self.claude_generation_moved();
        let reported = self.claude_reported(None);
        debug_assert!(reported.is_ok(), "applying without a shell can't fail");
        self.erasing = Some(Ending {
            deadline,
            remote: Some(Remote {
                until: Instant::now() + REMOTE_CAP,
                claude,
            }),
        });
        answer(key.request, EraseState::Restarting)
    }

    /// The erase ended serving: the Quit's deadline.
    pub(super) fn erase_ended(&self) -> Option<Instant> {
        self.erasing.map(|ending| ending.deadline)
    }

    /// Whether a recorded erase's sign-outs are still owed, so nothing may stop Claude Code's lane.
    pub(super) fn signing_out(&self) -> bool {
        self.erasing.is_some_and(|ending| ending.remote.is_some())
    }

    /// Waits within the cap for the sign-outs a recorded erase started, then records them
    /// confirmed only when both were; a timeout or a crash leaves them unconfirmed.
    pub(super) async fn finish_sign_outs(&mut self) {
        let Some(Remote { until, claude }) = self.erasing.and_then(|ending| ending.remote) else {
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
