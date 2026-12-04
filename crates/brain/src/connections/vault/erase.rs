//! Erasing every credential this profile wrote, for Delete everything (OSC-917).
//!
//! Only the authority's generation rows say which names are this profile's: a pathname stamp
//! names where a profile was, not which one it was. A name counts as gone only when a later
//! lifetime than its delete finds it absent before deleting anything, so an erase runs two passes
//! in two authority lifetimes and the second one verifies. None of an ordinary open's sweeps run.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kumochi_protocol::constants::account_targets;

use super::{Vault, VaultError, generation};
use crate::connections::authority::{Authority, Kind, Observed};
use crate::platform::credential::{CredentialStore, Owner};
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
    /// Nothing of this profile's is left. `unattributed` counts generation names without the
    /// required proof of ownership, which may be anyone's of this service and are never touched.
    Clean { unattributed: usize },
    /// A name of this profile's, or its authority's record of one, is still there, or whose a
    /// name is can't be told.
    Remains,
}

impl<S: CredentialStore> Vault<S> {
    /// Erases every name this profile's authority knows, in two authority lifetimes. `Clean` is
    /// the proof the caller needs before it deletes the authority.
    pub(crate) fn erase(store: S, service: &str, session: Arc<SessionLock>) -> Erased {
        let own = session.authority_path().to_path_buf();
        // The authority and SQLite's side files must be plain files with one name. Holding them
        // while SQLite opens them by path keeps that path on the files checked; once open, SQLite's
        // own handles do, and checking again covers a side file made or planted since.
        let files: Vec<PathBuf> = std::iter::once(own.clone())
            .chain(SIDECARS.iter().map(|suffix| {
                let mut name = own.clone().into_os_string();
                name.push(suffix);
                PathBuf::from(name)
            }))
            .collect();
        let checked = || {
            files
                .iter()
                .map(|file| platform::hold_plain(file))
                .collect::<Result<Vec<_>, _>>()
        };
        let Ok(held) = checked() else {
            return Erased::Remains;
        };
        if held.first().is_some_and(Option::is_none) {
            return match erase_listed(&store, service, &own, None) {
                Ok((true, _)) => Erased::Clean { unattributed: 0 },
                _ => Erased::Remains,
            };
        }
        let lock = Arc::clone(&session);
        let opened = Self::for_erase(store, service, session);
        drop(held);
        let Ok(mut vault) = opened else {
            return Erased::Remains;
        };
        if checked().is_err() || vault.erase_pass(&own, Lifetime::First).is_err() {
            return Erased::Remains;
        }
        let Ok(reopened) = Authority::open_for_erase(&lock) else {
            return Erased::Remains;
        };
        vault.authority = reopened;
        if checked().is_err() {
            return Erased::Remains;
        }
        vault
            .erase_pass(&own, Lifetime::Verifying)
            .unwrap_or(Erased::Remains)
    }

    fn for_erase(store: S, service: &str, session: Arc<SessionLock>) -> Result<Self, VaultError> {
        let authority = Authority::open_for_erase(&session)?;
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

    /// Retires every kind, deletes every retired generation's names, then lists what's left under
    /// the service. A verifying pass is clean only when nothing it deletes was there when it began.
    fn erase_pass(&mut self, own: &Path, lifetime: Lifetime) -> Result<Erased, VaultError> {
        self.authority.release_quarantine(&KINDS)?;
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
        let (listed, unattributed) =
            erase_listed(&self.store, &self.service, own, Some(&self.authority))?;
        Ok(if clean && listed && self.authority.all_swept()? {
            Erased::Clean { unattributed }
        } else {
            Erased::Remains
        })
    }
}

/// Deletes each listed generation name `authority` knows; nothing else proves a name is this
/// profile's. In the legacy layout a name that may still be this profile's stays untouched and
/// the erase isn't clean: one stamped with this authority's path, which a profile that lived here
/// and moved away carries too, an unstamped name earlier builds wrote, or any unstamped name with
/// no authority to ask. Returns whether nothing of this profile's, or that may be, was
/// there, and how many unstamped generations the authority disowns.
fn erase_listed(
    store: &dyn CredentialStore,
    service: &str,
    own: &Path,
    authority: Option<&Authority>,
) -> Result<(bool, usize), VaultError> {
    let prefix = format!("{service}/");
    let mut listed = store.owned(&prefix)?;
    let recorded_only = authority.is_some_and(Authority::uses_inline_host);
    if !recorded_only {
        for name in account_targets(service).filter(|name| !name.starts_with(&prefix)) {
            listed.extend(store.owned(&name)?);
        }
    }
    let (mut clean, mut unattributed) = (true, 0);
    for stamped in listed {
        let found = generation::generation_of(service, &stamped.target);
        if found.is_none()
            && (recorded_only || !account_targets(service).any(|name| name == stamped.target))
        {
            continue;
        }
        let known = match (found, authority) {
            (Some(found), Some(authority)) => authority.knows(found)?,
            _ => false,
        };
        if known {
            clean = false;
            store.delete(&stamped.target).ok();
        } else if recorded_only || stamped.owner.is_none() {
            if found.is_some() && authority.is_some() {
                unattributed += 1;
            } else {
                clean = false;
            }
        } else if stamped.owner.as_deref() == Some(own) {
            clean = false;
        }
    }
    Ok((clean, unattributed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kumochi_protocol::constants::SESSION_LOCK;

    use crate::connections::authority::Missing;
    use crate::connections::vault::fake::FakeStore;
    use crate::test_support::Scratch;

    #[test]
    fn legacy_erase_at_a_reused_path_keeps_the_moved_profiles_credential() {
        let scratch = Scratch::new("erase-reused-path");
        let root = scratch.dir().join("profile");
        let path = root.join(SESSION_LOCK);
        let moved = scratch.dir().join("moved");
        let store = FakeStore::default();
        let service = "erase-reused-path";
        let mut original = Vault::with_service(store.clone(), service, &path).unwrap();
        original.save_anthropic_key(b"original-fixture").unwrap();
        let original_name = store.names().pop().unwrap();
        drop(original);
        std::fs::rename(root, &moved).unwrap();

        let mut fresh = Vault::with_service(store.clone(), service, &path).unwrap();
        fresh.save_anthropic_key(b"replacement-fixture").unwrap();
        drop(fresh);
        assert_eq!(store.names().len(), 2);

        let lock = Arc::new(SessionLock::try_acquire(&path).unwrap());
        for lifetime in [Lifetime::First, Lifetime::Verifying] {
            let mut vault = Vault::for_erase(store.clone(), service, Arc::clone(&lock)).unwrap();
            let status = vault.erase_pass(lock.authority_path(), lifetime).unwrap();
            assert_eq!(
                store.names().as_slice(),
                std::slice::from_ref(&original_name)
            );
            assert_eq!(status, Erased::Remains, "the kept name is reported");
        }

        let relocated = Vault::with_service(store, service, &moved.join(SESSION_LOCK)).unwrap();
        assert!(
            relocated
                .read_bytes(Kind::AnthropicKey)
                .unwrap()
                .unwrap()
                .expose()
                .as_slice()
                == b"original-fixture",
            "the moved profile still loads its own key"
        );
    }

    #[derive(Clone, Copy)]
    enum AnchorLoss {
        BeforeOrdinaryOpen,
        DuringOwedErase,
    }

    #[test]
    fn erase_reaches_local_quarantine_and_keeps_foreign_names() {
        for loss in [AnchorLoss::BeforeOrdinaryOpen, AnchorLoss::DuringOwedErase] {
            erase_after_anchor_loss(loss);
        }
    }

    fn erase_after_anchor_loss(loss: AnchorLoss) {
        let profile = Scratch::new("erase-quarantine");
        let lock = Arc::new(
            SessionLock::try_acquire(
                &profile
                    .dir()
                    .join(kumochi_protocol::constants::SESSION_LOCK),
            )
            .unwrap(),
        );
        let store = FakeStore::default();
        let service = "erase-quarantine";
        let wrap = |authority| Vault {
            authority,
            store: store.clone(),
            staging: None,
            service: service.to_owned(),
            paste: None,
            owner: Owner::new(lock.authority_path()),
            _session: Arc::clone(&lock),
        };
        let mut original =
            wrap(Authority::open_with_inline_custody(&lock, Missing::Create, 1, 1).unwrap());
        original.save_anthropic_key(b"offline-key-fixture").unwrap();
        let revision = original
            .authority
            .current(Kind::AnthropicKey)
            .unwrap()
            .revision;
        let staged = original.authority.begin_paste(revision, 16).unwrap();
        let staged_name = kumochi_protocol::constants::generation_target(
            service,
            "anthropic",
            &staged.generation().hex(),
            0,
        );
        store
            .set(
                &staged_name,
                &kumochi_protocol::Secret::new(zeroize::Zeroizing::new(vec![7; 16])),
            )
            .unwrap();
        drop(original);

        let foreign =
            kumochi_protocol::constants::generation_target(service, "host", &"ab".repeat(16), 0);
        store
            .set(
                &foreign,
                &kumochi_protocol::Secret::new(zeroize::Zeroizing::new(vec![7])),
            )
            .unwrap();
        let open_erase = || wrap(Authority::open_for_erase_with_custody(&lock, 2, 1).unwrap());
        let mut recovered = if matches!(loss, AnchorLoss::DuringOwedErase) {
            let vault = open_erase();
            assert!(matches!(
                vault.authority.inline_host(),
                Err(crate::connections::authority::AuthorityError::Corrupt)
            ));
            vault
        } else {
            let mut vault =
                wrap(Authority::open_with_inline_custody(&lock, Missing::Refuse, 2, 1).unwrap());
            vault.sweep();
            vault
        };
        assert_eq!(
            store.names().len(),
            3,
            "quarantine does not sweep at ordinary open"
        );
        assert_eq!(
            recovered
                .erase_pass(lock.authority_path(), Lifetime::First)
                .unwrap(),
            Erased::Remains
        );
        assert_eq!(store.names().as_slice(), std::slice::from_ref(&foreign));
        drop(recovered);

        let mut verifying = open_erase();
        assert_eq!(
            verifying
                .erase_pass(lock.authority_path(), Lifetime::Verifying)
                .unwrap(),
            Erased::Clean { unattributed: 1 }
        );
        assert_eq!(store.names(), [foreign]);
    }
}
