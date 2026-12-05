//! OSC-917: Delete everything removes every name this profile wrote, proved in a later
//! authority lifetime, and never a name another profile may own.

use kumochi_protocol::constants::account_targets;

use super::orphans::{plant, plant_named, present};
use super::*;
use crate::connections::vault::erase::Erased;

fn lock(path: &Path) -> Arc<SessionLock> {
    Arc::new(SessionLock::try_acquire(path).expect("test lock"))
}

/// The vault an ordinary start opens: custody-bound (v6) where the platform supports it, and only
/// such a profile's rows are proof an erase may delete.
fn open_native(store: &FakeStore, service: &str, path: &Path) -> Vault<FakeStore> {
    Vault::with_lock(
        store.clone(),
        None,
        service,
        lock(path),
        authority::Missing::Create,
    )
    .expect("fresh native authority")
}

/// A signed-in profile: a GitHub account and an Anthropic key.
fn signed_in(store: &FakeStore, service: &str, path: &Path) {
    let mut vault = open_native(store, service, path);
    for kind in [Kind::GitHub, Kind::AnthropicKey] {
        let bytes = Secret::new(Zeroizing::new(vec![7; 3000]));
        vault.write(kind, &bytes, None).expect("record");
    }
}

/// A profile with one single-chunk name.
#[cfg(windows)]
fn one_name(store: &FakeStore, service: &str, path: &Path) {
    let bytes = Secret::new(Zeroizing::new(vec![7; 3]));
    open_native(store, service, path)
        .write(Kind::GitHub, &bytes, None)
        .expect("record");
}

fn ours(store: &FakeStore, service: &str) -> Vec<String> {
    store
        .names()
        .into_iter()
        .filter(|name| name.starts_with(&format!("{service}/")))
        .collect()
}

#[cfg(not(windows))]
#[test]
fn erase_without_protected_files_refuses_without_changes() {
    let (scratch, path, service, store) = setup("erase-unsupported");
    let held = lock(&path);
    let authority = held.authority_path();
    assert!(matches!(
        crate::platform::hold_plain(authority),
        Err(crate::platform::Untrusted::Unsupported)
    ));
    let target = plant(&store, &service, 1, Some(authority));

    assert_eq!(Vault::erase(store.clone(), &service, held), Erased::Remains);
    assert_eq!(ours(&store, &service), [target]);
    let files: Vec<_> = std::fs::read_dir(scratch.dir())
        .expect("profile directory")
        .map(|entry| entry.expect("profile entry").file_name())
        .collect();
    assert_eq!(files, [SESSION_LOCK], "only the pre-existing lock remains");
}

#[cfg(windows)]
#[test]
fn recorded_names_go_and_a_name_without_a_row_is_left_alone() {
    let (_scratch, path, service, store) = setup("erase-clean");
    signed_in(&store, &service, &path);
    let stranger = plant(&store, &service, 9, None);
    assert_eq!(
        ours(&store, &service).len(),
        5,
        "two GitHub and two key chunks, and the stranger"
    );

    let erased = Vault::erase(store.clone(), &service, lock(&path));

    assert_eq!(
        erased,
        Erased::Clean { others: 1 },
        "this profile's authority file never wrote the stranger"
    );
    assert_eq!(ours(&store, &service), [stranger]);
    let left: i64 = raw(&path)
        .query_row(
            "SELECT count(*) FROM generations WHERE state <> 'swept'",
            [],
            |row| row.get(0),
        )
        .expect("authority rows");
    assert_eq!(left, 0, "every generation is swept, not just deleted");
}

#[cfg(windows)]
#[test]
fn inline_erase_only_accepts_recorded_credential_names() {
    let (_scratch, path, service, store) = setup("erase-inline");
    let held = lock(&path);
    let mut vault = Vault::with_lock(
        store.clone(),
        None,
        &service,
        Arc::clone(&held),
        authority::Missing::Create,
    )
    .expect("fresh native authority");
    assert!(vault.authority.uses_inline_host());
    vault.save_anthropic_key(b"offline-key-fixture").unwrap();
    let mine = ours(&store, &service).pop().expect("own key");
    let foreign = plant(&store, &service, 1, Some(held.authority_path()));
    let fixed = kumochi_protocol::constants::account_target(&service, "host");
    plant_named(&store, &fixed, Some(held.authority_path()));
    let host = vault.host_id().expect("inline host");
    drop(vault);

    assert_eq!(
        Vault::erase(store.clone(), &service, Arc::clone(&held)),
        Erased::Clean { others: 1 },
        "a generation without a row was never this file's, whatever its stamp"
    );
    assert!(!present(&store, &mine));
    assert!(present(&store, &foreign) && present(&store, &fixed));
    store.delete(&foreign).expect("its owner deletes it");
    assert_eq!(
        Vault::erase(store.clone(), &service, Arc::clone(&held)),
        Erased::Clean { others: 0 },
        "v6 never writes the names earlier builds wrote"
    );
    assert!(present(&store, &fixed));
    let reopened = Authority::open(&held, authority::Missing::Refuse).unwrap();
    let same_id = reopened.inline_host().unwrap().unwrap().expose() == host.expose();
    assert!(same_id, "maintenance does not reseed the inline host");
}

#[cfg(windows)]
#[test]
fn a_name_that_comes_back_remains_until_a_later_erase_finds_it_gone() {
    let (_scratch, path, service, store) = setup("erase-sticky");
    one_name(&store, &service, &path);
    // The one name comes back after the first pass's sweep and listing, and the second pass's
    // sweep.
    store.0.lock().expect("fake lock").sticky_deletes = 3;

    assert_eq!(
        Vault::erase(store.clone(), &service, lock(&path)),
        Erased::Remains
    );
    assert_eq!(
        ours(&store, &service).len(),
        0,
        "the second pass deleted it again"
    );
    assert_eq!(
        Vault::erase(store, &service, lock(&path)),
        Erased::Clean { others: 0 },
        "a retry proves the absence in a later lifetime"
    );
}

#[cfg(windows)]
#[test]
fn a_refused_delete_remains_and_keeps_its_row() {
    let (_scratch, path, service, store) = setup("erase-refused");
    signed_in(&store, &service, &path);
    store.0.lock().expect("fake lock").refuse_deletes = true;

    assert_eq!(
        Vault::erase(store.clone(), &service, lock(&path)),
        Erased::Remains
    );
    assert_eq!(ours(&store, &service).len(), 4, "every name is still there");
    let owed: i64 = raw(&path)
        .query_row(
            "SELECT count(*) FROM generations WHERE state = 'removed'",
            [],
            |row| row.get(0),
        )
        .expect("authority rows");
    assert_eq!(owed, 2, "the authority still lists what it owes");
}

#[cfg(windows)]
#[test]
fn with_no_authority_every_name_stays_and_keeps_the_erase_owed() {
    let (_scratch, path, service, store) = setup("erase-no-authority");
    let own = lock(&path).authority_path().to_path_buf();
    let elsewhere = path.with_file_name("elsewhere.db");
    for (seed, stamp) in [
        (1, Some(own.as_path())),
        (2, Some(elsewhere.as_path())),
        (3, None),
    ] {
        let name = plant(&store, &service, seed, stamp);
        assert_eq!(
            Vault::erase(store.clone(), &service, lock(&path)),
            Erased::Remains,
            "a stamp names a path, not a profile, so any name may be this profile's"
        );
        assert!(present(&store, &name), "and it's never touched");
        store.delete(&name).expect("its owner deletes it");
    }
    assert!(!own.exists(), "an erase never makes an authority");
    assert_eq!(
        Vault::erase(store, &service, lock(&path)),
        Erased::Clean { others: 0 }
    );
}

#[cfg(windows)]
#[test]
fn a_name_deleted_again_in_the_verifying_lifetime_is_not_yet_proved_gone() {
    let (_scratch, path, service, store) = setup("erase-verify");
    one_name(&store, &service, &path);
    // The first pass's two deletes report success and leave the name, so the second lifetime
    // finds it, and its own delete is the one that removes it.
    store.0.lock().expect("fake lock").sticky_deletes = 2;

    assert_eq!(
        Vault::erase(store.clone(), &service, lock(&path)),
        Erased::Remains
    );
    assert_eq!(ours(&store, &service).len(), 0);
    assert_eq!(
        Vault::erase(store, &service, lock(&path)),
        Erased::Clean { others: 0 }
    );
}

#[test]
fn an_authority_with_a_second_name_is_never_opened() {
    for suffix in ["", "-journal"] {
        let (scratch, path, service, store) = setup(&format!("erase-linked-authority{suffix}"));
        signed_in(&store, &service, &path);
        let held = lock(&path);
        let mut file = held.authority_path().as_os_str().to_owned();
        file.push(suffix);
        if suffix.is_empty() {
            std::fs::hard_link(&file, scratch.dir().join("elsewhere.db")).expect("a second name");
        } else {
            let outside = scratch.dir().join("elsewhere");
            std::fs::write(&outside, b"").expect("a file outside");
            std::fs::hard_link(&outside, &file).expect("a sidecar with a second name");
        }

        assert_eq!(Vault::erase(store.clone(), &service, held), Erased::Remains);
        assert_eq!(
            ours(&store, &service).len(),
            4,
            "nothing was retired or deleted"
        );
    }
}

#[cfg(windows)]
#[test]
fn an_earlier_builds_name_stays_and_keeps_the_erase_owed() {
    let (_scratch, path, service, store) = setup("erase-legacy");
    open(&store, &service, &path).host_id().expect("host");
    let own = lock(&path).authority_path().to_path_buf();
    for (name, stamp) in account_targets(&service).zip([Some(own.as_path()), None]) {
        plant_named(&store, &name, stamp);
        assert_eq!(
            Vault::erase(store.clone(), &service, lock(&path)),
            Erased::Remains,
            "another profile of this edition may own it, whatever its stamp says"
        );
        assert!(present(&store, &name), "and it's never touched");
        store.delete(&name).expect("its owner deletes it");
    }
}

#[test]
fn with_no_authority_an_earlier_builds_name_still_remains() {
    let (_scratch, path, service, store) = setup("erase-legacy-no-authority");
    let staging = account_targets(&service)
        .last()
        .expect("the old staging name");
    plant_named(&store, &staging, None);

    assert_eq!(
        Vault::erase(store.clone(), &service, lock(&path)),
        Erased::Remains
    );
    assert!(present(&store, &staging), "and it's never touched");
}

#[cfg(windows)]
#[test]
fn a_side_file_that_appears_after_the_check_stops_the_erase() {
    let (scratch, path, service, store) = setup("erase-late-journal");
    signed_in(&store, &service, &path);
    let held = lock(&path);
    let mut journal = held.authority_path().as_os_str().to_owned();
    journal.push("-journal");
    let journal = PathBuf::from(journal);
    let planted = journal.clone();
    let outside = scratch.dir().join("elsewhere");
    std::fs::write(&outside, b"").expect("a file outside");
    store.0.lock().expect("fake lock").before_mutation = Some(Box::new(move || {
        std::fs::hard_link(&outside, &planted).expect("a side file with a second name");
    }));

    assert_eq!(Vault::erase(store, &service, held), Erased::Remains);
    assert!(journal.exists(), "the erase reached its first delete");
}
