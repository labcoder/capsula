use kumochi_protocol::message::{ControlToBrain, EraseState, Remaining};

use super::{Refused, Runs};
use crate::key_paste::KeyPaste;

/// Delete everything as this shell knows it: one request per connection, a maintenance start's
/// state across its reconnects, and the one notice of an erase that finished.
#[derive(Default)]
pub(super) struct Erase {
    connection: Connection,
    /// The profile is in maintenance. It outlives a reconnect: only an ordinary settings snapshot
    /// opens the profile again.
    maintenance: Option<Maintenance>,
    notice: Option<Notice>,
    /// The last retry offer's id: each Incomplete's offer is new, so a press made for an older
    /// one spends nothing.
    offers: u64,
}

/// One connection's erase.
#[derive(Default)]
struct Connection {
    generation: Option<u64>,
    request: u32,
    /// Sent on this connection and not answered yet, or answered Restarting.
    pending: Option<u32>,
    offer: Offer,
    /// An ordinary settings snapshot came on this connection, which opened its one consent.
    opened: bool,
    /// The link said this connection is maintenance's.
    maintenance: bool,
    not_sent: Option<NotSent>,
    refused: Option<Refusal>,
}

/// What this connection may send.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Offer {
    #[default]
    None,
    /// The user's one confirmation on an ordinary connection.
    Consent,
    /// Try again after this maintenance connection's current Incomplete, under its id.
    Retry(u64),
}

/// Where Delete everything stands for the views: the Privacy row, the maintenance page and
/// whatever stays inert meanwhile. Only the brain's answers and the link move it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EraseStatus {
    /// No ordinary profile is open on a connection: Delete… is disabled.
    Offline,
    /// A pasted key's write holds its permit, so nothing can be sent: Delete… is disabled.
    InUse,
    /// Delete… may open the confirmation.
    Available,
    /// The last confirmation never reached the brain; another needs fresh consent.
    NotSent(NotSent),
    /// Sent and not answered, or answered Restarting: the profile is inert.
    Requesting,
    /// The brain refused it and changed nothing. Another needs another connection.
    Refused(Refusal),
    /// The profile is in maintenance: nothing but this page until the erase finishes.
    Maintenance(Maintenance),
}

/// Why a confirmation wasn't sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotSent {
    /// Local work held it back.
    Busy,
    /// The link wouldn't take it.
    Unsent,
}

/// The brain's refusal of an ordinary request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Busy,
    Failed,
    TooOld,
}

/// A maintenance start's state, as its connections told it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Maintenance {
    /// The connection was lost, or a new one hasn't said yet.
    Starting,
    Erasing,
    /// These are left. `retry` is the id of this connection's one Try again after this
    /// Incomplete, while it stands.
    Incomplete {
        remaining: Remaining,
        retry: Option<u64>,
    },
    /// Try again was sent and isn't answered.
    Retrying,
    /// The brain refused a Try again; the erase is still owed.
    Busy,
    /// The erase finished: the same brain opens the new profile next.
    Opening,
}

/// An erase that finished before this ordinary profile opened: told once, on Welcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Notice {
    pub remote_confirmed: bool,
    /// Other profiles' credentials left untouched in the store.
    pub others: u32,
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
    /// An erase finished: a handover on maintenance's connection, else a notice. `others` other
    /// profiles' credentials are still in the store, untouched; their words are
    /// [`crate::strings::Strings::erase_others_left`].
    Complete { remote_confirmed: bool, others: u32 },
    /// Nothing was erased: an older build made this profile, so it can't be. Its words are
    /// [`crate::strings::Text::EraseTooOld`]. Another erase needs another connection.
    TooOld,
}

impl From<EraseState> for EraseUpdate {
    fn from(state: EraseState) -> Self {
        match state {
            EraseState::Busy => Self::Busy,
            EraseState::Failed => Self::Failed,
            EraseState::Restarting => Self::Restarting,
            EraseState::Erasing => Self::Erasing,
            EraseState::Incomplete { remaining } => Self::Incomplete(remaining),
            EraseState::Complete {
                remote_confirmed,
                others,
            } => Self::Complete {
                remote_confirmed,
                others,
            },
            EraseState::TooOld => Self::TooOld,
        }
    }
}

impl Erase {
    pub(super) fn connected(&mut self, generation: u64) {
        if self.connection.generation != Some(generation) {
            self.connection = Connection {
                generation: Some(generation),
                ..Connection::default()
            };
        }
    }

    /// A lost connection drops its offer and its list; a handover keeps saying it's opening.
    pub(super) fn disconnected(&mut self) {
        self.connection = Connection::default();
        if let Some(maintenance) = &mut self.maintenance
            && *maintenance != Maintenance::Opening
        {
            *maintenance = Maintenance::Starting;
        }
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the wire carries the models choice as one bit"
    )]
    fn send(
        &mut self,
        remove_models: bool,
        send: impl FnOnce(ControlToBrain) -> bool,
    ) -> Result<(), Refused> {
        let connection = &mut self.connection;
        let request = connection.request.checked_add(1).ok_or(Refused::Busy)?;
        if !send(ControlToBrain::EraseProfile {
            request,
            remove_models,
        }) {
            return Err(Refused::Offline);
        }
        (connection.request, connection.pending) = (request, Some(request));
        Ok(())
    }
}

impl Runs {
    /// The link said this connection is maintenance's: nothing it sends opens the profile.
    #[must_use]
    pub fn maintenance_connection(&self) -> bool {
        self.erase.connection.maintenance
    }

    /// An accepted ordinary settings snapshot from connection `generation`: the profile is open,
    /// so maintenance is over and this connection's one confirmation may go.
    pub fn profile_opened(&mut self, generation: u64) {
        let erase = &mut self.erase;
        let connection = &mut erase.connection;
        if connection.generation != Some(generation) || connection.maintenance {
            return;
        }
        erase.maintenance = None;
        if !std::mem::replace(&mut connection.opened, true) {
            connection.offer = Offer::Consent;
        }
    }

    /// Sends Delete everything once the user confirms it on an ordinary profile.
    ///
    /// # Errors
    /// Busy while a pasted key's write holds its permit, or once this connection's confirmation
    /// is spent or was never opened; Offline with no connection or when the link won't send it.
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
        let erase = &mut self.erase;
        if erase.connection.offer != Offer::Consent {
            return Err(Refused::Busy);
        }
        let outcome = if paste.writing() {
            Err(Refused::Busy)
        } else {
            erase.send(remove_models, send)
        };
        let connection = &mut erase.connection;
        match outcome {
            Ok(()) => (connection.offer, connection.not_sent) = (Offer::None, None),
            Err(Refused::Offline) => connection.not_sent = Some(NotSent::Unsent),
            Err(_) => connection.not_sent = Some(NotSent::Busy),
        }
        outcome
    }

    /// Try again: the one retry offer `offer`, while it is this maintenance connection's current
    /// one. The press spends it, sent or not; the brain keeps the models choice it recorded.
    ///
    /// # Errors
    /// Busy unless that offer stands; Offline with no connection or when the link won't send it.
    pub fn try_again(
        &mut self,
        offer: u64,
        send: impl FnOnce(ControlToBrain) -> bool,
    ) -> Result<(), Refused> {
        if self.connection.is_none() {
            return Err(Refused::Offline);
        }
        let erase = &mut self.erase;
        if !erase.connection.maintenance || erase.connection.offer != Offer::Retry(offer) {
            return Err(Refused::Busy);
        }
        erase.connection.offer = Offer::None;
        erase.send(false, send)?;
        erase.maintenance = Some(Maintenance::Retrying);
        Ok(())
    }

    /// Turns, holds and retries wait while an erase is pending, or while Clear is unanswered on
    /// the main chat.
    pub(super) fn write_blocked(&self) -> bool {
        self.erase.connection.pending.is_some() || self.main_chat_write_blocked()
    }

    /// Applies a `ProfileErase` from connection `generation`: an answer to this connection's
    /// pending request, or, with no request, a start's own report. `maintenance` is the link's
    /// word that the connection is maintenance's; nothing else on an ordinary one offers a retry.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the link's classification of the connection is one bit"
    )]
    pub fn profile_erased(
        &mut self,
        generation: u64,
        request: Option<u32>,
        state: EraseState,
        maintenance: bool,
    ) -> Option<EraseUpdate> {
        let erase = &mut self.erase;
        let connection = &mut erase.connection;
        // An answer is to the request this connection owes, and while one is owed an unasked
        // frame changes nothing.
        if connection.generation != Some(generation)
            || (request.is_some() || connection.pending.is_some()) && request != connection.pending
        {
            return None;
        }
        if maintenance {
            let (now, offer) = match state {
                EraseState::Erasing => (Maintenance::Erasing, Offer::None),
                EraseState::Incomplete { remaining } => {
                    erase.offers += 1;
                    (
                        Maintenance::Incomplete {
                            remaining,
                            retry: None,
                        },
                        Offer::Retry(erase.offers),
                    )
                }
                EraseState::Complete { .. } => (Maintenance::Opening, Offer::None),
                EraseState::Busy | EraseState::Failed | EraseState::TooOld if request.is_some() => {
                    (Maintenance::Busy, Offer::None)
                }
                _ => return None,
            };
            if now != Maintenance::Erasing {
                connection.pending = None;
            }
            (connection.maintenance, connection.offer) = (true, offer);
            erase.maintenance = Some(now);
            return Some(state.into());
        }
        let refusal = match (request, state) {
            (
                None,
                EraseState::Complete {
                    remote_confirmed,
                    others,
                },
            ) => {
                erase.notice = Some(Notice {
                    remote_confirmed,
                    others,
                });
                return Some(state.into());
            }
            (Some(_), EraseState::Restarting) => return Some(EraseUpdate::Restarting),
            (Some(_), EraseState::Busy) => Refusal::Busy,
            (Some(_), EraseState::Failed) => Refusal::Failed,
            (Some(_), EraseState::TooOld) => Refusal::TooOld,
            _ => return None,
        };
        (connection.pending, connection.refused) = (None, Some(refusal));
        Some(state.into())
    }

    /// Where Delete everything stands, for every view of it.
    pub fn erase_status(&self, paste: &KeyPaste) -> EraseStatus {
        let erase = &self.erase;
        let connection = &erase.connection;
        if let Some(maintenance) = erase.maintenance {
            return EraseStatus::Maintenance(match maintenance {
                Maintenance::Incomplete { remaining, .. } => Maintenance::Incomplete {
                    remaining,
                    retry: match connection.offer {
                        Offer::Retry(id) => Some(id),
                        Offer::None | Offer::Consent => None,
                    },
                },
                other => other,
            });
        }
        if connection.pending.is_some() {
            EraseStatus::Requesting
        } else if let Some(refusal) = connection.refused {
            EraseStatus::Refused(refusal)
        } else if connection.offer != Offer::Consent {
            EraseStatus::Offline
        } else if paste.writing() {
            EraseStatus::InUse
        } else {
            connection
                .not_sent
                .map_or(EraseStatus::Available, EraseStatus::NotSent)
        }
    }

    /// The erase that finished before this profile opened, until the user leaves Welcome's
    /// first step.
    pub fn erase_notice(&self) -> Option<Notice> {
        self.erase.notice
    }

    /// The user left Welcome's first step: the notice is never shown again.
    pub fn left_welcome(&mut self) {
        self.erase.notice = None;
    }
}

#[cfg(test)]
mod tests;
