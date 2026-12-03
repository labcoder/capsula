//! OSC-1252: every generation write carries its owner's stamp, and each open deletes a bounded
//! batch of names no profile can retire. The policy tests sweep with an injected probe; one test
//! per platform goes through `open` and the native probe.

use kumochi_protocol::constants::CredentialLayout;

use super::*;
use crate::test_support::Captured;

/// An absolute authority path the native probe keeps on every platform (on Windows it judges
/// only plain `X:\` paths, never `\\?\` ones), for an injected probe to judge.
fn elsewhere(name: &str) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(format!(r"\\?\C:\kumochi-test-{name}\credentials.db"))
    } else {
        PathBuf::from(format!("/kumochi-test-{name}/credentials.db"))
    }
}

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

/// The authority path this vault stamps its writes with.
fn own_path(vault: &Vault<FakeStore>) -> PathBuf {
    let owner = vault.owner.as_ref().expect("the scratch path fits a stamp");
    Owner::parse(owner.stamp()).expect("a whole stamp")
}

/// The vault's own host name and the authority its stamp names.
fn own_host(store: &FakeStore, service: &str, planted: &[&str]) -> (String, PathBuf) {
    let state = store.0.lock().expect("fake lock");
    let mut own = state.values.keys().filter(|name| {
        name.starts_with(&format!("{service}/gen/host/")) && !planted.contains(&name.as_str())
    });
    let name = own.next().expect("the vault's host").clone();
    assert!(own.next().is_none(), "one host generation");
    let stamp = state
        .comments
        .get(&name)
        .expect("the host write is stamped");
    (name, Owner::parse(stamp).expect("a whole stamp"))
}

#[test]
fn a_stamped_orphan_goes_and_every_name_a_profile_may_own_stays() {
    let (_scratch, path, service, store) = setup("orphans-kinds");
    let (dead, live) = (elsewhere("dead"), elsewhere("live"));
    let orphan = plant(&store, &service, 1, Some(&dead));
    let lived = plant(&store, &service, 2, Some(&live));
    let unstamped = plant(&store, &service, 3, None);
    let mut vault = open(&store, &service, &path);
    vault.host_id().expect("host");
    let (host, stamped) = own_host(&store, &service, &[&orphan, &lived, &unstamped]);
    assert_eq!(
        stamped,
        own_path(&vault),
        "the vault's write names its own authority"
    );

    vault.sweep_orphans(&own_path(&vault), |at| at == dead);
    assert!(!present(&store, &orphan), "the deleted profile's name goes");
    for kept in [&lived, &unstamped, &host] {
        assert!(present(&store, kept), "{kept} is kept");
    }
}

#[test]
fn an_unknown_generation_stamped_with_this_profile_is_an_orphan() {
    let (_scratch, path, service, store) = setup("orphans-own");
    let mut vault = open(&store, &service, &path);
    vault.host_id().expect("host");
    let (host, own) = own_host(&store, &service, &[]);
    let recreated = plant(&store, &service, 7, Some(&own));
    vault.sweep_orphans(&own, |_| false);
    assert!(
        !present(&store, &recreated),
        "an earlier authority's name goes"
    );
    assert!(
        present(&store, &host),
        "a generation this authority has stays"
    );
}

#[test]
fn a_known_generation_stays_whatever_its_stamp_names() {
    let (_scratch, path, service, store) = setup("orphans-known");
    let mut vault = open(&store, &service, &path);
    vault.host_id().expect("host");
    let (host, own) = own_host(&store, &service, &[]);
    let dead = elsewhere("known-dead");
    let stamp = Owner::new(&dead).expect("a stamp").stamp().to_owned();
    store
        .0
        .lock()
        .expect("fake lock")
        .comments
        .insert(host.clone(), stamp);
    vault.sweep_orphans(&own, |_| true);
    assert!(present(&store, &host), "this authority's row keeps it");
}

#[test]
fn a_sweep_deletes_at_most_sixty_four_and_the_next_one_goes_on() {
    let (_scratch, path, service, store) = setup("orphans-bound");
    let dead = elsewhere("bound");
    let names: Vec<String> = (0..65)
        .map(|seed| plant(&store, &service, 100 + seed, Some(&dead)))
        .collect();
    let vault = open(&store, &service, &path);
    let own = own_path(&vault);
    vault.sweep_orphans(&own, |at| at == dead);
    let left: Vec<&String> = names.iter().filter(|name| present(&store, name)).collect();
    assert_eq!(left, [&names[64]], "64 go in name order; the last waits");
    vault.sweep_orphans(&own, |at| at == dead);
    assert!(!present(&store, &names[64]), "the next sweep takes it");
}

#[test]
fn a_refused_delete_waits_for_the_next_sweep() {
    let (_scratch, path, service, store) = setup("orphans-refused");
    let dead = elsewhere("refused");
    let orphan = plant(&store, &service, 9, Some(&dead));
    let vault = open(&store, &service, &path);
    let own = own_path(&vault);
    store.0.lock().expect("fake lock").refuse_deletes = true;
    vault.sweep_orphans(&own, |at| at == dead);
    assert!(present(&store, &orphan));
    store.0.lock().expect("fake lock").refuse_deletes = false;
    vault.sweep_orphans(&own, |at| at == dead);
    assert!(!present(&store, &orphan));
}

#[test]
fn a_sweep_tries_at_most_sixty_four_refused_deletes() {
    let (_scratch, path, service, store) = setup("orphans-refusal-cap");
    let dead = elsewhere("refusal-cap");
    let names: Vec<String> = (0..70)
        .map(|seed| plant(&store, &service, 300 + seed, Some(&dead)))
        .collect();
    let vault = open(&store, &service, &path);
    {
        let mut state = store.0.lock().expect("fake lock");
        state.refuse_deletes = true;
        state.mutations.clear();
    }
    vault.sweep_orphans(&own_path(&vault), |at| at == dead);
    let tried = store
        .0
        .lock()
        .expect("fake lock")
        .mutations
        .iter()
        .filter(|mutation| matches!(mutation, Mutation::Delete(name) if names.contains(name)))
        .count();
    assert_eq!(tried, 64);
    assert!(names.iter().all(|name| present(&store, name)));
}

#[test]
fn only_a_name_of_the_generation_shape_is_ever_swept() {
    let largest = CredentialLayout::new(MAX_RECORD_BYTES).expect("the largest record");
    assert_eq!(
        generation::MAX_CHUNKS,
        largest.chunks(),
        "the writer's bound"
    );
    assert_eq!(generation::MAX_CHUNKS, 25);
    assert!(CredentialLayout::new(MAX_RECORD_BYTES + 1).is_none());

    let (_scratch, path, service, store) = setup("orphans-shape");
    let dead = elsewhere("shape");
    let hex = "ab".repeat(16);
    let odd = [
        format!("{service}/gen/host/{hex}/01"),
        format!("{service}/gen/host/{hex}/25"),
        format!("{service}/gen/host/{hex}/0/0"),
        format!("{service}/gen/other/{hex}/0"),
        format!("{service}/gen/host/{}/0", hex.to_uppercase()),
        format!("{service}/gen/host/{}/0", &hex[1..]),
        format!("{service}/gen/host/{hex}"),
        format!("{service}/gen//{hex}/0"),
    ];
    for name in &odd {
        plant_named(&store, name, Some(&dead));
    }
    let swept = generation_target(&service, "anthropic", &hex, 24);
    plant_named(&store, &swept, Some(&dead));
    let vault = open(&store, &service, &path);
    vault.sweep_orphans(&own_path(&vault), |at| at == dead);
    for name in &odd {
        assert!(present(&store, name), "{name} is kept");
    }
    assert!(
        !present(&store, &swept),
        "the last chunk index the writer makes"
    );
}

#[test]
fn the_fake_store_prints_no_name_or_stamp() {
    let store = FakeStore::default();
    plant_named(&store, "name-SENTINEL", Some(&elsewhere("debug-SENTINEL")));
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

#[test]
fn the_sweep_logs_counts_only() {
    let (_scratch, path, service, store) = setup("orphans-log");
    let dead = elsewhere("log-SENTINEL");
    let orphan = plant(&store, &service, 0x5e17, Some(&dead));
    plant(&store, &service, 0x5e18, None);
    let vault = open(&store, &service, &path);
    let captured = Captured::default();
    let guard = captured.install();
    vault.sweep_orphans(&own_path(&vault), |at| at == dead);
    drop(guard);
    let logs = captured.text();
    assert!(
        logs.lines().any(|line| line.contains(" INFO ")
            && line.ends_with(
                "swept orphaned credentials orphans_seen=1 deleted=1 refused=0 kept_unstamped=1"
            )),
        "{logs}"
    );
    for private in [&service, &orphan, "SENTINEL", "5e17", "credentials.db"] {
        assert!(!logs.contains(private), "{private} reached the log");
    }
}

/// The wiring: an open sweeps with the native probe, which finds a deleted profile's file gone
/// and keeps a path it can't judge.
#[cfg(windows)]
#[test]
fn an_open_sweeps_a_deleted_profiles_names() {
    let (_scratch, path, service, store) = setup("orphans-open");
    let deleted = Scratch::new("orphans-open-deleted-profile");
    std::fs::create_dir_all(deleted.dir()).expect("the profile folder");
    let missing = deleted.dir().join(authority::FILE);
    let orphan = plant(&store, &service, 1, Some(&missing));
    let unjudged = plant(&store, &service, 2, Some(&elsewhere("open")));
    drop(open(&store, &service, &path));
    assert!(!present(&store, &orphan));
    assert!(present(&store, &unjudged));
}

/// Off Windows the native probe keeps every name, whatever its stamp names.
#[cfg(not(windows))]
#[test]
fn an_open_off_windows_keeps_every_name() {
    let (_scratch, path, service, store) = setup("orphans-open");
    let kept = plant(
        &store,
        &service,
        1,
        Some(Path::new("/kumochi-test-gone/credentials.db")),
    );
    drop(open(&store, &service, &path));
    assert!(present(&store, &kept));
    assert!(!crate::platform::credential::authority_gone(Path::new(
        "/kumochi-test-gone/credentials.db"
    )));
}
