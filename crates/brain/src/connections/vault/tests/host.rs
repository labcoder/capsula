use super::*;
use crate::connections::account::{Done, Job, Worker};
use crate::connections::clock::FixedClock;

fn open_inline(
    store: &FakeStore,
    service: &str,
    path: &Path,
    machine: u8,
) -> Result<Vault<FakeStore>, VaultError> {
    let session = Arc::new(SessionLock::try_acquire(path)?);
    let authority =
        Authority::open_with_inline_host(&session, authority::Missing::Create, machine)?;
    Ok(Vault::with_authority(
        store.clone(),
        None,
        service,
        session,
        authority,
    ))
}

fn load(store: &FakeStore, service: &str, path: &Path, machine: u8) -> Done {
    let store = store.clone();
    let service = service.to_owned();
    let path = path.to_owned();
    let mut worker = Worker::new(
        Box::new(move || open_inline(&store, &service, &path, machine)),
        Arc::new(FixedClock(1_800_000_000)),
    );
    worker.run(Job::Load { patient: false })
}

fn load_host(
    store: &FakeStore,
    service: &str,
    path: &Path,
    machine: u8,
) -> Secret<Zeroizing<String>> {
    let Done::Loaded(Ok(snapshot)) = load(store, service, path, machine) else {
        panic!("the credential worker loads the vault");
    };
    let host = snapshot.host.expect("host loaded");
    let saved = snapshot.account.expect("saved sign-in checked");
    assert!(
        saved.host.as_ref().map(Secret::expose) == Some(host.expose()),
        "the read-only sign-in check sees the same host"
    );
    host
}

#[test]
fn abandoned_fresh_profiles_do_not_grow_the_credential_store() {
    let (foreign, path, service, store) = setup("host-foreign");
    open(&store, &service, &path)
        .host_id()
        .expect("foreign host");
    let before = store.names();
    assert_eq!(before.len(), 1);
    let moved = foreign.dir().with_file_name("moved");
    std::fs::rename(foreign.dir(), moved).expect("move the closed legacy profile");

    let first = load_host(&store, &service, &path, 1);
    let host_rows: i64 = raw(&path)
        .query_row(
            "SELECT count(*) FROM generations WHERE kind = 'host'",
            [],
            |row| row.get(0),
        )
        .expect("host generation count");
    assert_eq!(host_rows, 0);
    assert!(
        load_host(&store, &service, &path, 1).expose() == first.expose(),
        "reopening retains the original host"
    );
    std::fs::remove_dir_all(foreign.dir()).expect("the test abandons its closed inline profile");
    assert!(
        load_host(&store, &service, &path, 1).expose() != first.expose(),
        "a fresh authority at the same pathname gets a distinct host"
    );
    assert!(
        store.names() == before,
        "reopening the old pathname keeps the legacy entry"
    );

    for _ in 0..16 {
        let profile = Scratch::new("host-abandoned");
        let lock = profile.dir().join(SESSION_LOCK);
        let host = load_host(&store, &service, &lock, 1);
        assert!(
            valid_host(host.expose()),
            "ordinary load returns a valid host"
        );
        assert!(store.names() == before, "only the foreign entry remains");
    }
}

#[test]
fn the_enabled_opener_keeps_an_existing_legacy_host() {
    let (_scratch, path, service, store) = setup("host-legacy");
    let legacy = open(&store, &service, &path)
        .host_id()
        .expect("legacy host");
    let names = store.names();
    assert_eq!(
        names.len(),
        1,
        "the legacy profile uses the credential store"
    );

    let reopened = load_host(&store, &service, &path, 2);
    assert!(
        reopened.expose() == legacy.expose(),
        "the host was not replaced"
    );
    assert!(store.names() == names, "the old host stays in place");
}

#[test]
fn a_profile_copied_to_another_machine_gets_a_new_host() {
    let (_original, path, service, store) = setup("host-original-machine");
    let mut vault = open_inline(&store, &service, &path, 1).expect("source vault");
    let original = vault.host_id().expect("source host");
    assert!(matches!(
        vault.save_account(&registration(&account("original"))),
        SaveResult::Committed
    ));
    store.0.lock().expect("fake lock").refuse_deletes = true;
    let replacement = registration(&account("replacement"));
    assert!(matches!(
        vault.save_account(&replacement),
        SaveResult::Committed
    ));
    store.0.lock().expect("fake lock").refuse_deletes = false;
    let before = store.names();
    assert_eq!(
        before.len(),
        2,
        "one active and one still-present retired account"
    );
    drop(vault);
    let (_copy, copied_path) = fork_dir(&path, "host-other-machine");

    let before_access = store.activity();
    let Done::Loaded(Ok(snapshot)) = load(&store, &service, &copied_path, 2) else {
        panic!("the credential worker loads the copied vault");
    };
    let saved = snapshot.account.expect("destination account check");
    assert!(
        matches!(saved.account, Ok(None)),
        "the copy cannot use the original account"
    );
    assert!(saved.notice, "old remote credentials were not revoked");
    let copied = snapshot.host.expect("destination host");
    assert!(
        copied.expose() != original.expose(),
        "the destination must never use the original host ID"
    );
    assert!(
        load_host(&store, &service, &copied_path, 2).expose() == copied.expose(),
        "the destination reopens with its own host ID"
    );
    assert!(
        store.names() == before,
        "both account generations survive recovery"
    );
    assert_eq!(
        store.activity(),
        before_access,
        "copy recovery performs no store operation"
    );
    assert!(
        load_host(&store, &service, &path, 1).expose() == original.expose(),
        "the source reopens with its own host ID"
    );
    assert!(matches!(
        open_inline(&store, &service, &path, 1).expect("source vault").load_account(),
        Ok(Some(saved)) if saved.expose() == replacement.expose()
    ));
}

#[test]
fn a_v6_authority_cannot_pose_as_legacy_and_reach_the_store() {
    let (_original, path, service, store) = setup("host-header-original");
    drop(open_inline(&store, &service, &path, 1).expect("source vault"));
    let (_copy, copied_path) = fork_dir(&path, "host-header-copy");
    raw(&copied_path)
        .execute_batch("PRAGMA user_version = 5")
        .expect("contradictory on-disk header");
    let before = store.activity();
    assert!(matches!(
        load(&store, &service, &copied_path, 2),
        Done::Loaded(Err(VaultError::Unreadable))
    ));
    assert_eq!(
        store.activity(),
        before,
        "the refused open cannot reach the store"
    );
}
