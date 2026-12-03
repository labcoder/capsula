//! Erasing every credential this profile wrote, for Delete everything (OSC-917).
//!
//! The authority alone says which names are this profile's, and a name counts as gone only when a
//! later open than its delete still finds it absent, so an erase runs two passes in two authority
//! lifetimes. None of an ordinary open's sweeps run: another profile's orphans aren't this erase's.

use std::path::Path;
use std::sync::Arc;

use kumochi_protocol::constants::{
    CREDENTIAL_GENERATION_SEGMENT, account_targets, anthropic_staging_target,
};

use super::{Vault, VaultError, generation};
use crate::connections::authority::{self, Authority, Kind, Observed};
use crate::platform::SessionLock;
use crate::platform::credential::{CredentialStore, Owner};

/// Every kind the authority keeps a head for.
const KINDS: [Kind; 5] = [
    Kind::Host,
    Kind::Account,
    Kind::Revocations,
    Kind::AnthropicKey,
    Kind::GitHub,
];

/// What an erase left in Credential Manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Erased {
    /// Nothing of this profile's is left. \`unattributed\` counts unstamped names no authority
    /// has, which may be anyone's of this service and are never touched.
    Clean { unattributed: usize },
    /// A name of this profile's, or its authority's record of one, is still there.
    Remains,
}

impl<S: CredentialStore> Vault<S> {
    /// Erases every name this profile's authority knows or its stamp claims, in two authority
    /// lifetimes. \`Clean\` is the proof the caller needs before it deletes the authority.
    pub(crate) fn erase(store: S, service: &str, session: Arc<SessionLock>) -> Erased {
        if !session.authority_path().exists() {
            return erase_stamped(&store, service, session.authority_path());
        }
        let own = session.authority_path().to_path_buf();
        let held = Arc::clone(&session);
        let Ok(mut vault) = Self::for_erase(store, service, session) else {
            return Erased::Remains;
        };
        if vault.erase_pass(&own).is_err() {
            return Erased::Remains;
        }
        let reopened = Authority::open(&held, authority::Missing::Refuse);
        let Ok(reopened) = reopened else {
            return Erased::Remains;
        };
        vault.authority = reopened;
        vault.erase_pass(&own).unwrap_or(Erased::Remains)
    }

    fn for_erase(store: S, service: &str, session: Arc<SessionLock>) -> Result<Self, VaultError> {
        let authority = Authority::open(&session, authority::Missing::Refuse)?;
        Ok(Self {
            authority,
            store,
            staging: None,
            service: service.to_owned(),
            paste: None,
            owner: Owner::new(session.authority_path()),
            _session: session,
        })
    }

    /// Retires every kind, deletes every retired generation's names and the names earlier builds
    /// wrote, and lists what's left under the service.
    fn erase_pass(&mut self, own: &Path) -> Result<Erased, VaultError> {
        self.authority.remove(&KINDS, None, None)?;
        let mut clean = true;
        for kind in KINDS {
            for row in self.authority.retired_kind(kind)? {
                let observed = generation::sweep(self.store_for(row.store()), &self.service, &row);
                clean &= observed == Observed::Absent;
                self.authority.observed(&row, observed)?;
            }
        }
        for name in account_targets(&self.service)
            .chain(std::iter::once(anthropic_staging_target(&self.service)))
        {
            clean &= self.store.delete(&name).is_ok();
        }
        let listed = self.store.owned(&format!(
            "{}/{CREDENTIAL_GENERATION_SEGMENT}/",
            self.service
        ))?;
        let mut unattributed = 0;
        for stamped in listed {
            let Some(found) = generation::generation_of(&self.service, &stamped.target) else {
                continue;
            };
            if self.authority.knows(found)? || stamped.owner.as_deref() == Some(own) {
                clean = false;
                self.store.delete(&stamped.target).ok();
            } else if stamped.owner.is_none() {
                unattributed += 1;
            }
        }
        Ok(if clean && self.authority.all_swept()? {
            Erased::Clean { unattributed }
        } else {
            Erased::Remains
        })
    }
}

/// With no authority left to ask, only a name stamped with its path is this profile's.
fn erase_stamped(store: &dyn CredentialStore, service: &str, own: &Path) -> Erased {
    let Ok(listed) = store.owned(&format!("{service}/{CREDENTIAL_GENERATION_SEGMENT}/")) else {
        return Erased::Remains;
    };
    let mut clean = true;
    let mut unattributed = 0;
    for stamped in listed {
        if generation::generation_of(service, &stamped.target).is_none() {
            continue;
        }
        match stamped.owner.as_deref() {
            Some(owner) if owner == own => {
                clean = false;
                store.delete(&stamped.target).ok();
            }
            Some(_) => {}
            None => unattributed += 1,
        }
    }
    if clean {
        Erased::Clean { unattributed }
    } else {
        Erased::Remains
    }
}
