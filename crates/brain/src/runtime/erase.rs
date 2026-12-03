//! Delete everything's live phase (OSC-917): the fence, the store's check, the marker, then the
//! answer. Once the marker is made the brain stops serving and exits through Quit; the remote
//! sign-outs it started run beside that shutdown, bounded by their own cap, and only both
//! confirmed are recorded for the next start to report.

use std::fs::File;
use std::path::Path;
use std::time::Duration;

use kumochi_protocol::message::{AccountView, ControlToShell, EraseState};
use tokio::time::Instant;

use super::{Brain, close_wait};
use crate::connections::account::Input as AccountInput;
use crate::coordinator::{Effect, EraseKey, StoreOp};
use crate::erase::Models;
use crate::platform;

/// How long the exit waits for the remote sign-outs once the erase is recorded (design v3, 6).
const REMOTE_CAP: Duration = Duration::from_secs(15);

/// Where a finished erase's report waits for the first shell after it; the name says whether its
/// remote sign-outs were confirmed.
const RECEIPTS: [&str; 2] = ["erase-complete.unconfirmed", "erase-complete.confirmed"];

/// The brain's side of Delete everything.
#[derive(Debug, Default)]
pub(super) struct Live {
    /// An erase that ended serving.
    ending: Option<Ending>,
    /// The connection whose one request was used, refused or not.
    pub(super) asked: Option<u64>,
    /// The profile's folders are the ones a maintenance start erases, so a recorded erase can end.
    pub(super) roots_fit: bool,
    /// A finished erase's report, owed to the first shell that connects.
    receipt: Option<Receipt>,
}

impl Live {
    pub(super) fn new(local: &Path) -> Self {
        Self {
            roots_fit: crate::startup::erase_roots(local).is_ok(),
            ..Self::default()
        }
    }
}

/// A finished erase's report for the first shell after it, with the marker that keeps it across an
/// exit until then.
#[derive(Debug)]
pub(crate) struct Receipt {
    remote_confirmed: bool,
    record: Option<File>,
}

impl Receipt {
    /// The `Complete` a maintenance start just reached in `local`. Kept in memory alone when its
    /// marker can't be made, so this process still reports it.
    pub(crate) fn completed(local: &Path, state: EraseState) -> Self {
        let remote_confirmed = matches!(
            state,
            EraseState::Complete {
                remote_confirmed: true
            }
        );
        let path = local.join(RECEIPTS[usize::from(remote_confirmed)]);
        let record = platform::hold_chain(local)
            .ok()
            .filter(|_| platform::mark(&path).is_ok())
            .and_then(|_held| platform::marker(&path).ok().flatten());
        Self {
            remote_confirmed,
            record,
        }
    }

    /// The report an earlier process completed and couldn't deliver.
    pub(crate) fn left(local: &Path) -> Option<Self> {
        let _held = platform::hold_chain(local).ok()?;
        [false, true].into_iter().find_map(|remote_confirmed| {
            let record = platform::marker(&local.join(RECEIPTS[usize::from(remote_confirmed)]))
                .ok()
                .flatten()?;
            Some(Self {
                remote_confirmed,
                record: Some(record),
            })
        })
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
    /// erase must find or the folders aren't the ones a start erases, Busy while work owns the
    /// profile, otherwise fenced and sent to the store. Each connection gets one request, so a
    /// refused one isn't retried on it.
    pub(super) fn erase_profile(&mut self, request: u32, models: Models) -> Vec<Effect> {
        if self.erase.asked.replace(self.epoch) == Some(self.epoch) {
            return answer(request, EraseState::Busy);
        }
        if !crate::platform::credential::LISTS_NAMES || !self.erase.roots_fit {
            return answer(request, EraseState::Failed);
        }
        let key = EraseKey {
            epoch: self.epoch,
            request,
            models,
        };
        if self.filing.pending()
            || self.account.connections.pasting()
            || self.config_write.is_some()
            || !self.settings_ops.is_empty()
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
        if self.coordinator.erasing() != Some(key) || self.erase.ending.is_some() {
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
        if self.erase.ending.is_none() {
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
            self.erase.ending = Some(Ending {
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
        self.erase.ending = Some(Ending {
            deadline,
            remote: Some(Remote {
                until: Instant::now() + REMOTE_CAP,
                claude,
            }),
        });
        answer(key.request, EraseState::Restarting)
    }

    /// The report a finished erase owes the shell that just connected, once: none when its marker
    /// couldn't be removed, since a later start would report it again.
    pub(super) fn erase_receipt(&mut self) -> Option<ControlToShell> {
        let Receipt {
            remote_confirmed,
            record,
        } = self.erase.receipt.take()?;
        if let Some(record) = record
            && platform::unmark(record).is_err()
        {
            tracing::warn!("a finished erase's report couldn't be removed; it isn't sent");
            return None;
        }
        Some(ControlToShell::ProfileErase {
            request: None,
            state: EraseState::Complete { remote_confirmed },
        })
    }

    /// Owes `receipt` to the first shell that connects.
    pub(crate) fn owe_erase_receipt(&mut self, receipt: Receipt) {
        self.erase.receipt = Some(receipt);
    }

    /// An erase is fenced or recorded, so nothing else writes the profile.
    pub(super) fn erase_fenced(&self) -> bool {
        self.coordinator.erasing().is_some()
    }

    /// The erase ended serving: the Quit's deadline.
    pub(super) fn erase_ended(&self) -> Option<Instant> {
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
