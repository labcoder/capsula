//! Erasing every credential this profile wrote, for Delete everything (OSC-917).
//!
//! The authority alone says which names are this profile's, and a name counts as gone only when a
//! later lifetime than its delete finds it absent before deleting anything, so an erase runs two
//! passes in two authority lifetimes and the second one verifies. None of an ordinary open's
//! sweeps run: another profile's orphans aren't this erase's.

use std::path::Path;
use std::sync::Arc;

use kumochi_protocol::constants::{
    CREDENTIAL_GENERATION_SEGMENT, account_targets, anthropic_staging_target,
};

use super::{Vault, VaultError, generation};
use crate::connections::authority::{self, Authority, Kind, Observed};
use crate::platform::credential::{CredentialStore, Owner, Stamped};
use crate::platform::{self, SessionLock};

/// Every kind the authority keeps a head for.
const KINDS: [Kind; 5] = [
    Kind::Host,
    Kind::Account,
    Kind::Revocations,
    Kind::AnthropicKey,
    Kind::GitHub,
];

/// SQLite's files beside the authority, which must be plain files of their own too.
const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Which authority lifetime a pass runs in: the second verifies the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lifetime {
    First,
    Verifying,
}

/// What an erase left in Credential Manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Erased {
    /// Nothing of this profile's is left. `unattributed` counts unstamped names the authority
    /// doesn't know, which may be anyone's of this service and are never touched.
    Clean { unattributed: usize },
    /// A name of this profile's, or its authority's record of one, is still there, or whose a
    /// name is can't be told.
    Remains,
}

impl<S: CredentialStore> Vault<S> {
    /// Erases every name this profile's authority knows or its stamp claims, in two authority
    /// lifetimes. `Clean` is the proof the caller needs before it deletes the authority.
    pub(crate) fn erase(store: S, service: &str, session: Arc<SessionLock>) -> Erased {
        let own = session.authority_path().to_path_buf();
        // shortcut: SQLite reopens these by path after the check; hold them when the authority
        // opens through a held handle.
        let sidecar = |suffix: &str| {
            let mut name = own.clone().into_os_string();
            name.push(suffix);
            std::path::PathBuf::from(name)
        };
        if !SIDECARS
            .iter()
            .all(|suffix| platform::marker(&sidecar(suffix)).is_ok())
        {
            return Erased::Remains;
        }
        match platform::marker(&own) {
            Ok(Some(_)) => {}
            Ok(None) => return erase_stamped(&store, service, &own),
            Err(_) => return Erased::Remains,
        }
        let held = Arc::clone(&session);
        let Ok(mut vault) = Self::for_erase(store, service, session) else {
            return Erased::Remains;
        };
        if vault.erase_pass(&own, Lifetime::First).is_err() {
            return Erased::Remains;
        }
        let Ok(reopened) = Authority::open(&held, authority::Missing::Refuse) else {
            return Erased::Remains;
        };
        vault.authority = reopened;
        vault
            .erase_pass(&own, Lifetime::Verifying)
            .unwrap_or(Erased::Remains)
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

    /// Retires every kind, deletes every retired generation's names and, while the authority
    /// still owes them, the names earlier builds wrote, then lists what's left under the service.
    /// A verifying pass is clean only when nothing it deletes was there when it began.
    fn erase_pass(&mut self, own: &Path, lifetime: Lifetime) -> Result<Erased, VaultError> {
        self.authority.remove(&KINDS, None, None)?;
        let mut clean = true;
        for kind in KINDS {
            for row in self.authority.retired_kind(kind)? {
                let store = self.store_for(row.store());
                let found = lifetime == Lifetime::Verifying
                    && generation::any_present(store, &self.service, &row);
                let swept = generation::sweep(store, &self.service, &row);
                // A name deleted in this lifetime is proved gone only by a later one.
                let observed = if found { Observed::Remains } else { swept };
                clean &= observed == Observed::Absent;
                self.authority.observed(&row, observed)?;
            }
        }
        let staging = anthropic_staging_target(&self.service);
        let prefix = format!("{}/", self.service);
        let mut there = self.store.owned(&prefix)?;
        for name in account_targets(&self.service).filter(|name| !name.starts_with(&prefix)) {
            there.extend(self.store.owned(&name)?);
        }
        let legacy = self.authority.legacy_owed()?;
        // Earlier builds' names are this profile's only while its authority still owes their
        // cleanup; every open deletes the old staging name.
        for name in account_targets(&self.service).filter(|name| legacy || *name == staging) {
            clean &= !(lifetime == Lifetime::Verifying
                && there.iter().any(|found| found.target == name));
            clean &= self.store.delete(&name).is_ok();
        }
        let mut unattributed = 0;
        for stamped in self.generations()? {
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

    fn generations(&self) -> Result<Vec<Stamped>, VaultError> {
        Ok(self.store.owned(&format!(
            "{}/{CREDENTIAL_GENERATION_SEGMENT}/",
            self.service
        ))?)
    }
}

/// With no authority left to ask, only a name stamped with its path is this profile's, and an
/// unstamped one can't be told apart from another profile's: it remains, untouched.
fn erase_stamped(store: &dyn CredentialStore, service: &str, own: &Path) -> Erased {
    let Ok(listed) = store.owned(&format!("{service}/{CREDENTIAL_GENERATION_SEGMENT}/")) else {
        return Erased::Remains;
    };
    let mut clean = true;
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
            None => clean = false,
        }
    }
    if clean {
        Erased::Clean { unattributed: 0 }
    } else {
        Erased::Remains
    }
}
