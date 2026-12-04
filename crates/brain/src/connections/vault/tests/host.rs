use super::*;
use crate::connections::account::{Done, Job, Worker};
use crate::connections::clock::FixedClock;

fn load_host(store: &FakeStore, service: &str, path: &Path) -> Secret<Zeroizing<String>> {
    let store = store.clone();
    let service = service.to_owned();
    let path = path.to_owned();
    let mut worker = Worker::new(
        Box::new(move || {
            let session = Arc::new(SessionLock::try_acquire(&path)?);
            let authority = Authority::open_with_inline_host(&session, authority::Missing::Create)?;
            Ok(Vault::with_authority(
                store.clone(),
                None,
                &service,
                session,
                authority,
            ))
        }),
        Arc::new(FixedClock(1_800_000_000)),
    );
    let Done::Loaded(result) = worker.run(Job::Load { patient: false }) else {
        panic!("the credential worker answers a load");
    };
    let snapshot = result.expect("vault loaded");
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

    let first = load_host(&store, &service, &path);
    let host_rows: i64 = raw(&path)
        .query_row(
            "SELECT count(*) FROM generations WHERE kind = 'host'",
            [],
            |row| row.get(0),
        )
        .expect("host generation count");
    assert_eq!(host_rows, 0);
    assert!(
        load_host(&store, &service, &path).expose() == first.expose(),
        "reopening retains the original host"
    );
    std::fs::remove_dir_all(foreign.dir()).expect("the test abandons its closed inline profile");
    assert!(
        load_host(&store, &service, &path).expose() != first.expose(),
        "a fresh authority at the same pathname gets a distinct host"
    );
    assert!(
        store.names() == before,
        "reopening the old pathname keeps the legacy entry"
    );

    for _ in 0..16 {
        let profile = Scratch::new("host-abandoned");
        let lock = profile.dir().join(SESSION_LOCK);
        let host = load_host(&store, &service, &lock);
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
        "default-off still uses the credential store"
    );

    let reopened = load_host(&store, &service, &path);
    assert!(
        reopened.expose() == legacy.expose(),
        "the host was not replaced"
    );
    assert!(store.names() == names, "the old host stays in place");
}
