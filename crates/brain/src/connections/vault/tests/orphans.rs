//! Ordinary startup must leave credentials from an unrecognized generation alone.

use super::*;

/// Plants one chunk of a generation no authority has under `name`, stamped for `authority`.
pub(super) fn plant_named(store: &FakeStore, name: &str, authority: Option<&Path>) {
    let mut state = store.0.lock().expect("fake lock");
    state
        .values
        .insert(name.to_owned(), Secret::new(Zeroizing::new(vec![1])));
    if let Some(authority) = authority {
        let stamp = Owner::new(authority).expect("a stamp").stamp().to_owned();
        state.comments.insert(name.to_owned(), stamp);
    }
}

pub(super) fn plant(
    store: &FakeStore,
    service: &str,
    seed: u32,
    authority: Option<&Path>,
) -> String {
    let name = generation_target(service, "host", &format!("{seed:032x}"), 0);
    plant_named(store, &name, authority);
    name
}

pub(super) fn present(store: &FakeStore, name: &str) -> bool {
    store.names().iter().any(|listed| listed == name)
}

const FIXTURE_KEY: &[u8] = b"offline-key-fixture";

fn save_key(store: &FakeStore, service: &str, lock: &Path) -> Vec<String> {
    let mut vault = open(store, service, lock);
    vault.save_anthropic_key(FIXTURE_KEY).expect("fixture key");
    let names = store.names();
    assert_eq!(names.len(), 1);
    let stamped = store.owned(&names[0]).expect("listed fixture key");
    assert_eq!(stamped.len(), 1);
    assert!(
        stamped[0].owner.as_deref() == Some(lock.with_file_name(authority::FILE).as_path()),
        "the written credential is stamped with the original authority path"
    );
    names
}

fn assert_key_restored(store: &FakeStore, service: &str, lock: &Path) {
    let key = open(store, service, lock)
        .read_bytes(Kind::AnthropicKey)
        .expect("credential chunks remain readable")
        .expect("the authority still has a current key");
    assert!(
        key.expose().as_slice() == FIXTURE_KEY,
        "the original key loads"
    );
}

#[test]
fn opening_another_profile_keeps_a_renamed_profiles_key() {
    let (_other, other_lock, service, store) = setup("rename-other");
    let profile = Scratch::trusted("rename-profile");
    let lock = profile.dir().join(SESSION_LOCK);
    let names = save_key(&store, &service, &lock);
    let moved = profile.dir().with_file_name("moved");
    std::fs::rename(profile.dir(), &moved).expect("move the closed profile");

    drop(open(&store, &service, &other_lock));
    assert!(
        store.names() == names,
        "a different root must keep the credential"
    );

    drop(open(&store, &service, &lock));
    assert!(
        store.names() == names,
        "reusing the old pathname doesn't prove ownership"
    );
    assert_key_restored(&store, &service, &moved.join(SESSION_LOCK));
}

#[test]
fn opening_another_profile_keeps_a_key_while_its_authority_is_missing() {
    let (_other, other_lock, service, store) = setup("missing-other");
    let profile = Scratch::trusted("missing-profile");
    let lock = profile.dir().join(SESSION_LOCK);
    let names = save_key(&store, &service, &lock);
    let db = lock.with_file_name(authority::FILE);
    let away = db.with_extension("away");
    std::fs::rename(&db, &away).expect("move just the closed authority out of the way");

    drop(open(&store, &service, &other_lock));
    assert!(
        store.names() == names,
        "a missing database must not revoke the key"
    );

    std::fs::rename(away, db).expect("restore the original authority");
    assert_key_restored(&store, &service, &lock);
}

#[test]
fn the_fake_store_prints_no_name_or_stamp() {
    let store = FakeStore::default();
    let path = std::env::temp_dir().join("owner-SENTINEL");
    let owner = Owner::new(&path).expect("a stamp");
    store
        .set_owned(
            "name-SENTINEL",
            &Secret::new(Zeroizing::new(vec![1])),
            Some(&owner),
        )
        .expect("stamped fixture value");
    let printed = format!("{store:?}");
    assert!(printed.contains("values: 1"), "{printed}");
    assert!(!printed.contains("SENTINEL"), "{printed}");
    assert!(
        !printed
            .as_bytes()
            .windows(8)
            .any(|bytes| bytes == b"SENTINEL")
    );
}
