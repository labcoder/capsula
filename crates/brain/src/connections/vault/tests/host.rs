use super::*;
use crate::connections::account::{Done, Job, Worker};
use crate::connections::clock::FixedClock;
use crate::connections::marker::{Disposition, MarkerUpdate};

fn open_inline(
    store: &FakeStore,
    service: &str,
    path: &Path,
    machine: (u8, u8),
) -> Result<Vault<FakeStore>, VaultError> {
    let session = Arc::new(SessionLock::try_acquire(path)?);
    let authority = Authority::open_with_inline_custody(
        &session,
        authority::Missing::Create,
        machine.0,
        machine.1,
    )?;
    Ok(Vault::with_authority(
        store.clone(),
        None,
        service,
        session,
        authority,
    ))
}

fn load(store: &FakeStore, service: &str, path: &Path, machine: (u8, u8)) -> Done {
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
    machine: (u8, u8),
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

    let first = load_host(&store, &service, &path, (1, 1));
    let host_rows: i64 = raw(&path)
        .query_row(
            "SELECT count(*) FROM generations WHERE kind = 'host'",
            [],
            |row| row.get(0),
        )
        .expect("host generation count");
    assert_eq!(host_rows, 0);
    assert!(
        load_host(&store, &service, &path, (1, 1)).expose() == first.expose(),
        "reopening retains the original host"
    );
    std::fs::remove_dir_all(foreign.dir()).expect("the test abandons its closed inline profile");
    assert!(
        load_host(&store, &service, &path, (1, 1)).expose() != first.expose(),
        "a fresh authority at the same pathname gets a distinct host"
    );
    assert!(
        store.names() == before,
        "reopening the old pathname keeps the legacy entry"
    );

    for _ in 0..16 {
        let profile = Scratch::new("host-abandoned");
        let lock = profile.dir().join(SESSION_LOCK);
        let host = load_host(&store, &service, &lock, (1, 1));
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

    let reopened = load_host(&store, &service, &path, (2, 1));
    assert!(
        reopened.expose() == legacy.expose(),
        "the host was not replaced"
    );
    assert!(store.names() == names, "the old host stays in place");
}

#[test]
fn a_profile_copied_to_another_machine_gets_a_new_host() {
    let (_original, path, service, store) = setup("host-original-machine");
    let mut vault = open_inline(&store, &service, &path, (1, 1)).expect("source vault");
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
    let Done::Loaded(Ok(snapshot)) = load(&store, &service, &copied_path, (2, 2)) else {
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
        load_host(&store, &service, &copied_path, (2, 2)).expose() == copied.expose(),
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
    let retained: i64 = raw(&copied_path)
        .query_row(
            "SELECT count(*) FROM generations WHERE state = 'quarantined'",
            [],
            |row| row.get(0),
        )
        .expect("retained records");
    assert_eq!(
        retained, 2,
        "reseeding never loses references to source entries"
    );
    assert!(
        load_host(&store, &service, &path, (1, 1)).expose() == original.expose(),
        "the source reopens with its own host ID"
    );
    assert!(matches!(
        open_inline(&store, &service, &path, (1, 1)).expect("source vault").load_account(),
        Ok(Some(saved)) if saved.expose() == replacement.expose()
    ));
}

#[test]
fn returning_a_copy_to_a_different_profile_never_reclaims_original_credentials() {
    let (_original, path, service, store) = setup("host-original-return");
    let source_account = registration(&account("source"));
    let mut source = open_inline(&store, &service, &path, (1, 1)).unwrap();
    assert!(matches!(
        source.save_account(&source_account),
        SaveResult::Committed
    ));
    drop(source);
    let (_copy, copied_path) = fork_dir(&path, "host-away-before-return");
    let on_other_machine = registration(&account("other-machine"));
    let mut destination = open_inline(&store, &service, &copied_path, (2, 2)).unwrap();
    assert!(matches!(
        destination.save_account(&on_other_machine),
        SaveResult::Committed
    ));
    drop(destination);
    let (_returned, returned) = fork_dir(&copied_path, "host-returned-copy");
    let before_return = store.activity();
    let mut copy = open_inline(&store, &service, &returned, (1, 3)).unwrap();
    assert!(matches!(copy.load_account(), Ok(None)));
    assert!(matches!(
        copy.saved_sign_in(None).unwrap().account,
        Ok(None)
    ));
    assert!(
        !copy.authority.all_swept().unwrap(),
        "erase must preserve its unresolved inventory"
    );
    copy.update_marker(MarkerUpdate::Promote(Disposition::Erase))
        .unwrap();
    copy.update_marker(MarkerUpdate::Checkpoint {
        list_empty_on_disk: true,
    })
    .unwrap();
    assert!(matches!(copy.delete_for_sign_out(), DeleteResult::Gone));
    assert_eq!(
        store.activity(),
        before_return,
        "matching A's anchor cannot clean A's other profile"
    );
    assert!(matches!(
        open_inline(&store, &service, &copied_path, (2, 2)).unwrap().load_account(),
        Ok(Some(saved)) if saved.expose() == on_other_machine.expose()
    ));
    assert!(matches!(
        open_inline(&store, &service, &path, (1, 1)).unwrap().load_account(),
        Ok(Some(saved)) if saved.expose() == source_account.expose()
    ));
}

#[test]
fn disconnect_sweeps_local_quarantine_after_losing_the_anchor() {
    let (_profile, path, service, store) = setup("host-anchor-loss");
    let mut old = open_inline(&store, &service, &path, (1, 1)).unwrap();
    let host = old.host_id().unwrap();
    let saved = registration(&account("saved"));
    assert!(matches!(old.save_account(&saved), SaveResult::Committed));
    let own = store.names();
    let foreign = super::orphans::plant(&store, &service, 3, None);
    drop(old);

    let before = store.activity();
    let mut recovered = open_inline(&store, &service, &path, (2, 1)).unwrap();
    let replacement = recovered.host_id().unwrap();
    assert!(
        replacement.expose() != host.expose(),
        "the old host is never reused"
    );
    let saved = recovered.saved_sign_in(None).unwrap();
    assert!(matches!(saved.account, Err(SavedSignInFailure::Missing)));
    assert_eq!(
        store.activity(),
        before,
        "startup does not read or sweep the quarantine"
    );
    assert!(recovered.forget_saved_sign_in(saved.revision).is_none());
    recovered
        .update_marker(MarkerUpdate::Checkpoint {
            list_empty_on_disk: true,
        })
        .unwrap();
    assert!(matches!(
        recovered.delete_for_sign_out(),
        DeleteResult::Gone
    ));
    assert_eq!(store.names(), [foreign]);
    let state = store.0.lock().unwrap();
    assert!(
        state
            .mutations
            .iter()
            .any(|action| matches!(action, Mutation::Delete(name) if *name == own[0]))
    );
    assert!(
        !state
            .mutations
            .iter()
            .any(|action| matches!(action, Mutation::Delete(name) if *name != own[0]))
    );
    assert!(
        recovered.marker().unwrap().notice,
        "Disconnect never claims remote revocation"
    );
}

#[test]
fn a_staged_only_key_offers_exact_removal_on_its_origin_but_not_a_copy() {
    use crate::connections::anthropic::{KeyError, KeyOp};
    let (_profile, path, service, store) = setup("host-anchor-local-stage");
    let mut original = open_inline(&store, &service, &path, (1, 1)).unwrap();
    let staged = original.authority.begin_paste(0, 16).unwrap();
    let target = generation_target(&service, "anthropic", &staged.generation().hex(), 0);
    store
        .set(&target, &Secret::new(Zeroizing::new(vec![7; 16])))
        .unwrap();
    drop(original);

    let (_profile, copied) = fork_dir(&path, "host-anchor-foreign-stage");
    let mut copy = open_inline(&store, &service, &copied, (2, 2)).unwrap();
    assert!(matches!(copy.anthropic(KeyOp::Load), (_, Ok(None))));
    assert_eq!(store.names().as_slice(), std::slice::from_ref(&target));
    let mut origin = open_inline(&store, &service, &path, (2, 1)).unwrap();
    let (Some(revision), Err(KeyError::Vault(VaultError::Fenced))) = origin.anthropic(KeyOp::Load)
    else {
        panic!("a local quarantined paste offers removal at its current revision");
    };
    assert_eq!(revision, 1);
    assert!(matches!(
        origin.anthropic(KeyOp::Remove(revision)),
        (None, Ok(None))
    ));
    assert_eq!(store.names(), Vec::<String>::new());
}

#[test]
fn a_v6_authority_cannot_pose_as_legacy_and_reach_the_store() {
    let (_original, path, service, store) = setup("host-header-original");
    drop(open_inline(&store, &service, &path, (1, 1)).expect("source vault"));
    let (_copy, copied_path) = fork_dir(&path, "host-header-copy");
    raw(&copied_path)
        .execute_batch("PRAGMA user_version = 5")
        .expect("contradictory on-disk header");
    let before = store.activity();
    assert!(matches!(
        load(&store, &service, &copied_path, (2, 2)),
        Done::Loaded(Err(VaultError::Unreadable))
    ));
    assert_eq!(
        store.activity(),
        before,
        "the refused open cannot reach the store"
    );
}
