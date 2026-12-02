//! OSC-1252: every generation write carries its owner's stamp, and each open deletes a bounded
//! batch of names no profile can retire.

use super::*;
use crate::test_support::Captured;

/// Plants one chunk of a generation no authority has under `name`, stamped for `authority`.
fn plant_named(store: &FakeStore, name: &str, authority: Option<&Path>) {
    let mut state = store.0.lock().expect("fake lock");
    state
        .values
        .insert(name.to_owned(), Secret::new(Zeroizing::new(vec![1])));
    if let Some(authority) = authority {
        let stamp = Owner::new(authority).expect("a stamp").stamp().to_owned();
        state.comments.insert(name.to_owned(), stamp);
    }
}

fn plant(store: &FakeStore, service: &str, seed: u32, authority: Option<&Path>) -> String {
    let name = generation_target(service, "host", &format!("{seed:032x}"), 0);
    plant_named(store, &name, authority);
    name
}

fn present(store: &FakeStore, name: &str) -> bool {
    store.names().iter().any(|listed| listed == name)
}

/// An authority path in a folder no profile is in any more.
fn deleted_profile(name: &str) -> (Scratch, PathBuf) {
    let scratch = Scratch::new(name);
    let path = scratch.dir().join(authority::FILE);
    (scratch, path)
}

/// The vault's own host name and the authority its stamp names.
fn own_host(store: &FakeStore, service: &str, planted: &[&str]) -> (String, PathBuf) {
    let state = store.0.lock().expect("fake lock");
    let mut own = state.values.keys().filter(|name| {
        name.starts_with(&format!("{service}/gen/host/")) && !planted.contains(&name.as_str())
    });
    let name = own.next().expect("the vault's host").clone();
    assert!(own.next().is_none(), "one host generation");
    let path = Owner::parse(
        state
            .comments
            .get(&name)
            .expect("the host write is stamped"),
    )
    .expect("a whole stamp");
    (name, path)
}

#[test]
fn a_stamped_orphan_goes_and_every_name_a_profile_may_own_stays() {
    let (_scratch, path, service, store) = setup("orphans-kinds");
    let (_deleted, missing) = deleted_profile("orphans-deleted-profile");
    let live = Scratch::new("orphans-live-profile");
    std::fs::create_dir_all(live.dir()).expect("live folder");
    let live_authority = live.dir().join(authority::FILE);
    std::fs::write(&live_authority, b"").expect("live authority");
    let orphan = plant(&store, &service, 1, Some(&missing));
    let lived = plant(&store, &service, 2, Some(&live_authority));
    let unstamped = plant(&store, &service, 3, None);
    let mut vault = open(&store, &service, &path);
    assert!(
        !present(&store, &orphan),
        "the deleted profile's name is swept at open"
    );
    vault.host_id().expect("host");
    drop(vault);
    let (host, own) = own_host(&store, &service, &[&orphan, &lived, &unstamped]);
    assert!(own.ends_with(authority::FILE) && own.is_absolute());

    drop(open(&store, &service, &path));
    for kept in [&lived, &unstamped, &host] {
        assert!(present(&store, kept), "{kept} is kept");
    }
}

#[test]
fn an_unknown_generation_stamped_with_this_profile_is_an_orphan() {
    let (_scratch, path, service, store) = setup("orphans-own");
    let mut vault = open(&store, &service, &path);
    vault.host_id().expect("host");
    drop(vault);
    let (host, own) = own_host(&store, &service, &[]);
    let recreated = plant(&store, &service, 7, Some(&own));
    drop(open(&store, &service, &path));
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
fn an_open_deletes_at_most_sixty_four_and_the_next_one_goes_on() {
    let (_scratch, path, service, store) = setup("orphans-bound");
    let (_deleted, missing) = deleted_profile("orphans-bound-profile");
    let names: Vec<String> = (0..65)
        .map(|seed| plant(&store, &service, 100 + seed, Some(&missing)))
        .collect();
    drop(open(&store, &service, &path));
    let left: Vec<&String> = names.iter().filter(|name| present(&store, name)).collect();
    assert_eq!(left, [&names[64]], "64 go in name order; the last waits");
    drop(open(&store, &service, &path));
    assert!(!present(&store, &names[64]), "the next open takes it");
}

#[test]
fn a_refused_delete_waits_for_the_next_open() {
    let (_scratch, path, service, store) = setup("orphans-refused");
    let (_deleted, missing) = deleted_profile("orphans-refused-profile");
    let orphan = plant(&store, &service, 9, Some(&missing));
    store.0.lock().expect("fake lock").refuse_deletes = true;
    drop(open(&store, &service, &path));
    assert!(present(&store, &orphan));
    store.0.lock().expect("fake lock").refuse_deletes = false;
    drop(open(&store, &service, &path));
    assert!(!present(&store, &orphan));
}

#[test]
fn only_a_name_of_the_generation_shape_is_ever_swept() {
    let (_scratch, path, service, store) = setup("orphans-shape");
    let (_deleted, missing) = deleted_profile("orphans-shape-profile");
    let hex = "ab".repeat(16);
    let odd = [
        format!("{service}/gen/host/{hex}/01"),
        format!("{service}/gen/host/{hex}/64"),
        format!("{service}/gen/host/{hex}/0/0"),
        format!("{service}/gen/other/{hex}/0"),
        format!("{service}/gen/host/{}/0", hex.to_uppercase()),
        format!("{service}/gen/host/{}/0", &hex[1..]),
        format!("{service}/gen/host/{hex}"),
        format!("{service}/gen//{hex}/0"),
    ];
    for name in &odd {
        plant_named(&store, name, Some(&missing));
    }
    let swept = generation_target(&service, "anthropic", &hex, 63);
    plant_named(&store, &swept, Some(&missing));
    drop(open(&store, &service, &path));
    for name in &odd {
        assert!(present(&store, name), "{name} is kept");
    }
    assert!(!present(&store, &swept));
}

#[test]
fn the_sweep_logs_counts_only() {
    let (_scratch, path, service, store) = setup("orphans-log");
    let (_deleted, missing) = deleted_profile("orphans-log-profile-SENTINEL");
    let orphan = plant(&store, &service, 0x5e17, Some(&missing));
    plant(&store, &service, 0x5e18, None);
    let captured = Captured::default();
    let guard = captured.install();
    drop(open(&store, &service, &path));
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
