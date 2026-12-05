//! Erasing every credential this profile wrote, for Delete everything (OSC-917).
//!
//! Only a v6 authority's generation rows say which names are this profile's alone: a pathname
//! stamp names where a profile was, not which one it was, and every copy of a v5 profile's folder
//! holds the same rows, with nothing to tell the original (OSC-1345). A v5 authority is never
//! opened for an erase, so it changes nothing and stays `Remains`. A name counts as gone only when
//! a later lifetime than its delete finds it absent before deleting anything, so an erase runs two
//! passes in two authority lifetimes and the second one verifies. None of an ordinary open's
//! sweeps run. This profile is its v6 authority file (owner, OSC-1366): a generation name that file
//! has no row for was never written through it, so it's never touched and doesn't keep the erase
//! owed; [`others`] counts what's left for the user to be told.

use std::path::PathBuf;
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
    /// Nothing of this profile's, or that may be, is left.
    Clean,
    /// A name of this profile's, or its authority's record of one, is still there, or whose a
    /// name is can't be told.
    Remains,
}

impl<S: CredentialStore> Vault<S> {
    /// Erases every name this profile's authority knows, in two authority lifetimes. `Clean` is
    /// the proof the caller needs before it deletes the authority.
    pub(crate) fn erase(store: S, service: &str, session: Arc<SessionLock>) -> Erased {
        let path = session.authority_path().to_path_buf();
        // The authority and SQLite's side files must be plain files with one name. Holding them
        // while SQLite opens them by path keeps that path on the files checked; once open, SQLite's
        // own handles do, and checking again covers a side file made or planted since.
        let files: Vec<PathBuf> = std::iter::once(path.clone())
            .chain(SIDECARS.iter().map(|suffix| {
                let mut name = path.clone().into_os_string();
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
            return match erase_listed(&store, service, None) {
                Ok(true) => Erased::Clean,
                _ => Erased::Remains,
            };
        }
        let lock = Arc::clone(&session);
        let opened = Self::for_erase(store, service, session);
        drop(held);
        let Ok(mut vault) = opened else {
            return Erased::Remains;
        };
        if checked().is_err() || vault.erase_pass(Lifetime::First).is_err() {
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
            .erase_pass(Lifetime::Verifying)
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
    fn erase_pass(&mut self, lifetime: Lifetime) -> Result<Erased, VaultError> {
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
        let listed = erase_listed(&self.store, &self.service, Some(&self.authority))?;
        Ok(if clean && listed && self.authority.all_swept()? {
            Erased::Clean
        } else {
            Erased::Remains
        })
    }
}

/// Deletes each listed generation name `authority` knows; nothing else proves a name is this
/// profile's. A pathname stamp can't: a profile that moved away keeps it, and this profile's own
/// names keep an old path. A v6 authority's names it has no row for are another file's and are
/// skipped; a quarantined one stays untouched and may be this profile's. With no authority every
/// name, including those earlier builds wrote, may be. Returns whether none of these was there.
fn erase_listed(
    store: &dyn CredentialStore,
    service: &str,
    authority: Option<&Authority>,
) -> Result<bool, VaultError> {
    let prefix = format!("{service}/");
    let mut listed = store.owned(&prefix)?;
    let recorded_only = authority.is_some_and(Authority::uses_inline_host);
    if !recorded_only {
        for name in account_targets(service).filter(|name| !name.starts_with(&prefix)) {
            listed.extend(store.owned(&name)?);
        }
    }
    let mut clean = true;
    for stamped in listed {
        let found = generation::generation_of(service, &stamped.target);
        if found.is_none()
            && (recorded_only || !account_targets(service).any(|name| name == stamped.target))
        {
            continue;
        }
        let (known, recorded) = match (found, authority) {
            (Some(found), Some(authority)) => (authority.knows(found)?, authority.recorded(found)?),
            _ => (false, false),
        };
        if recorded_only && !recorded {
            continue;
        }
        clean = false;
        if known {
            store.delete(&stamped.target).ok();
        }
    }
    Ok(clean)
}

/// How many generation names are listed under `service`. Once an erase has proved every name of
/// this profile's gone, each one left is another profile's, which the user is told about.
///
/// # Errors
/// The listing's refusal, including a store that can't list names.
pub(crate) fn others(store: &dyn CredentialStore, service: &str) -> Result<u32, VaultError> {
    let listed = store.owned(&format!("{service}/"))?;
    let count = listed
        .iter()
        .filter(|stamped| generation::generation_of(service, &stamped.target).is_some())
        .count();
    Ok(u32::try_from(count).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kumochi_protocol::constants::{AUTHORITY_FILE, SESSION_LOCK};

    use crate::connections::authority::Missing;
    use crate::connections::vault::fake::FakeStore;
    use crate::test_support::Scratch;

    /// One pass as [`Vault::erase`] runs it: an authority it can't open for an erase remains.
    fn pass(
        store: &FakeStore,
        service: &str,
        lock: &Arc<SessionLock>,
        lifetime: Lifetime,
    ) -> Erased {
        Vault::for_erase(store.clone(), service, Arc::clone(lock))
            .map_or(Erased::Remains, |mut vault| {
                vault.erase_pass(lifetime).unwrap_or(Erased::Remains)
            })
    }

    /// The authority's lifetime and every generation's state, as another process reads them.
    fn rows(lock: &SessionLock) -> (i64, Vec<String>) {
        let conn = rusqlite::Connection::open(lock.authority_path()).unwrap();
        let lifetime = conn
            .query_row("SELECT lifetime FROM control", [], |row| row.get(0))
            .unwrap();
        let states = conn
            .prepare("SELECT state FROM generations ORDER BY rowid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        (lifetime, states)
    }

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
        drop(original);
        std::fs::rename(root, &moved).unwrap();

        let mut fresh = Vault::with_service(store.clone(), service, &path).unwrap();
        fresh.save_anthropic_key(b"replacement-fixture").unwrap();
        drop(fresh);
        let both = store.names();
        assert_eq!(both.len(), 2);

        let lock = Arc::new(SessionLock::try_acquire(&path).unwrap());
        for lifetime in [Lifetime::First, Lifetime::Verifying] {
            assert_eq!(pass(&store, service, &lock, lifetime), Erased::Remains);
            assert_eq!(store.names(), both, "a v5 erase deletes neither");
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

    #[test]
    fn erasing_a_copied_v5_profile_keeps_the_originals_credential() {
        let scratch = Scratch::new("erase-copied-v5");
        let original = scratch.dir().join("original");
        let copy = scratch.dir().join("copy");
        let store = FakeStore::default();
        let service = "erase-copied-v5";
        let mut vault =
            Vault::with_service(store.clone(), service, &original.join(SESSION_LOCK)).unwrap();
        vault.save_anthropic_key(b"original-fixture").unwrap();
        let revision = vault.authority.current(Kind::GitHub).unwrap().revision;
        drop(vault.authority.begin(Kind::GitHub, revision, 1).unwrap());
        drop(vault);
        std::fs::create_dir(&copy).unwrap();
        for entry in std::fs::read_dir(&original).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), copy.join(entry.file_name())).unwrap();
        }
        let shared = store.names();
        assert_eq!(shared.len(), 1);

        let lock = Arc::new(SessionLock::try_acquire(&copy.join(SESSION_LOCK)).unwrap());
        let copied = rows(&lock);
        assert_eq!(copied.1, ["active", "pending"]);
        for lifetime in [Lifetime::First, Lifetime::Verifying] {
            assert_eq!(
                pass(&store, service, &lock, lifetime),
                Erased::Remains,
                "the kept name is reported"
            );
            assert_eq!(store.names(), shared);
            assert_eq!(rows(&lock), copied, "nothing is armed for a later sweep");
        }
        drop(lock);

        let kept = Vault::with_service(store, service, &original.join(SESSION_LOCK))
            .unwrap()
            .read_bytes(Kind::AnthropicKey)
            .unwrap()
            .unwrap();
        assert!(
            kept.expose().as_slice() == b"original-fixture",
            "the original still loads its key"
        );
    }

    #[test]
    fn a_v6_authority_recreated_at_a_v5_path_keeps_the_old_credential() {
        let scratch = Scratch::new("erase-recreated-v6");
        let path = scratch.dir().join(SESSION_LOCK);
        let store = FakeStore::default();
        let service = "erase-recreated-v6";
        let mut legacy = Vault::with_service(store.clone(), service, &path).unwrap();
        legacy.save_anthropic_key(b"legacy-fixture").unwrap();
        let old_name = store.names().pop().unwrap();
        drop(legacy);
        for entry in std::fs::read_dir(scratch.dir()).unwrap() {
            let entry = entry.unwrap();
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(AUTHORITY_FILE)
            {
                std::fs::remove_file(entry.path()).unwrap();
            }
        }

        let lock = Arc::new(SessionLock::try_acquire(&path).unwrap());
        let vault = |authority| Vault {
            authority,
            store: store.clone(),
            staging: None,
            service: service.to_owned(),
            paste: None,
            owner: Owner::new(lock.authority_path()),
            _session: Arc::clone(&lock),
        };
        let fresh = Authority::open_with_inline_custody(&lock, Missing::Create, 1, 1).unwrap();
        assert!(fresh.uses_inline_host());
        drop(fresh);
        for lifetime in [Lifetime::First, Lifetime::Verifying] {
            let mut erasing = vault(Authority::open_for_erase_with_custody(&lock, 1, 1).unwrap());
            assert_eq!(
                erasing.erase_pass(lifetime).unwrap(),
                Erased::Clean,
                "a name this file has no row for was never written through it"
            );
            assert_eq!(store.names().as_slice(), std::slice::from_ref(&old_name));
        }
    }

    #[test]
    fn names_this_file_never_recorded_are_left_and_counted() {
        let scratch = Scratch::new("erase-unrecorded");
        let lock = Arc::new(SessionLock::try_acquire(&scratch.dir().join(SESSION_LOCK)).unwrap());
        let store = FakeStore::default();
        let service = "erase-unrecorded";
        let wrap = |authority| Vault {
            authority,
            store: store.clone(),
            staging: None,
            service: service.to_owned(),
            paste: None,
            owner: Owner::new(lock.authority_path()),
            _session: Arc::clone(&lock),
        };
        let bytes = || kumochi_protocol::Secret::new(zeroize::Zeroizing::new(vec![7]));
        let mut profile =
            wrap(Authority::open_with_inline_custody(&lock, Missing::Create, 1, 1).unwrap());
        profile.save_anthropic_key(b"first-fixture").unwrap();
        let replaced = store.names().pop().unwrap();
        profile.save_anthropic_key(b"second-fixture").unwrap();
        drop(profile);
        let elsewhere = scratch.dir().join("elsewhere").join(AUTHORITY_FILE);
        let mut unrecorded: Vec<String> = [Some(lock.authority_path()), Some(&elsewhere), None]
            .into_iter()
            .enumerate()
            .map(|(seed, stamp)| {
                let name = kumochi_protocol::constants::generation_target(
                    service,
                    "chatgpt",
                    &format!("{seed:032x}"),
                    0,
                );
                let owner = stamp.and_then(Owner::new);
                store.set_owned(&name, &bytes(), owner.as_ref()).unwrap();
                name
            })
            .collect();
        let legacy = kumochi_protocol::constants::account_target(service, "host");
        store.set(&legacy, &bytes()).unwrap();
        unrecorded.push(legacy);
        unrecorded.sort();
        let open_erase = || wrap(Authority::open_for_erase_with_custody(&lock, 1, 1).unwrap());

        assert_eq!(
            open_erase().erase_pass(Lifetime::First).unwrap(),
            Erased::Remains,
            "its own deletes are proved only in a later lifetime"
        );
        assert_eq!(
            open_erase().erase_pass(Lifetime::Verifying).unwrap(),
            Erased::Clean,
            "names this file never recorded don't keep the erase owed, whatever their stamps"
        );
        assert_eq!(store.names(), unrecorded, "and they're never touched");
        assert_eq!(
            others(&store, service).unwrap(),
            3,
            "the generation names, not the fixed one"
        );

        store
            .set_owned(
                &replaced,
                &bytes(),
                Owner::new(lock.authority_path()).as_ref(),
            )
            .unwrap();
        assert_eq!(
            open_erase().erase_pass(Lifetime::Verifying).unwrap(),
            Erased::Remains,
            "a generation this file swept is still its own when its name comes back"
        );
        assert_eq!(store.names(), unrecorded);
        assert_eq!(
            open_erase().erase_pass(Lifetime::Verifying).unwrap(),
            Erased::Clean
        );

        rusqlite::Connection::open(lock.authority_path())
            .unwrap()
            .execute(
                "UPDATE generations SET state = 'quarantined', custody = ?1 WHERE kind = 'anthropic' AND rowid = (SELECT min(rowid) FROM generations WHERE kind = 'anthropic')",
                [[2_u8; 32].as_slice()],
            )
            .unwrap();
        store.set(&replaced, &bytes()).unwrap();
        assert_eq!(
            open_erase().erase_pass(Lifetime::Verifying).unwrap(),
            Erased::Remains,
            "a quarantined reference may be this profile's"
        );
        assert!(
            store.names().contains(&replaced),
            "and it isn't proof enough to delete"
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
            recovered.erase_pass(Lifetime::First).unwrap(),
            Erased::Remains
        );
        assert_eq!(store.names().as_slice(), std::slice::from_ref(&foreign));
        drop(recovered);

        let mut verifying = open_erase();
        assert_eq!(
            verifying.erase_pass(Lifetime::Verifying).unwrap(),
            Erased::Clean,
            "a name without a row was never this profile's"
        );
        assert_eq!(store.names().as_slice(), std::slice::from_ref(&foreign));
        drop(verifying);

        store.delete(&foreign).unwrap();
        assert_eq!(
            open_erase().erase_pass(Lifetime::Verifying).unwrap(),
            Erased::Clean
        );
    }
}
