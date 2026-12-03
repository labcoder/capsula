//! Erase at a maintenance start, on a real held folder: what goes, what a lock keeps, and that a
//! cut-short or blocked erase leaves its marker for the next start.

use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt as _;
use std::panic::{self, AssertUnwindSafe};

use kumochi_protocol::constants::{CLAUDE_CODE_DELETING, SHELL_LOCK};

use super::*;
use crate::connections::authority::{self, Authority};
use crate::connections::vault::fake::{FakeStore, Fault};
use crate::test_support::Scratch;

const SERVICE: &str = "kumochi-erase-test";

struct Fixture {
    _scratch: Scratch,
    profile: Profile,
    lock: Arc<SessionLock>,
    store: FakeStore,
}

/// A profile in use: history with a purge's copy, a signed-in vault, Claude Code's folder and an
/// unfinished Disconnect's marker, logs, settings and a file nothing names.
fn profile_in_use(name: &str) -> Fixture {
    let scratch = Scratch::trusted(name);
    let local = scratch.dir().join("local");
    let roaming = scratch.dir().join("roaming");
    for dir in [&local, &roaming] {
        fs::create_dir_all(dir).expect("product folder");
    }
    let lock = Arc::new(SessionLock::try_acquire(&local.join(SESSION_LOCK)).expect("profile lock"));
    let store = FakeStore::default();
    drop(Authority::open(&lock, authority::Missing::Create).expect("authority"));
    let mut vault = Vault::with_lock(
        store.clone(),
        None,
        SERVICE,
        Arc::clone(&lock),
        authority::Missing::Refuse,
    )
    .expect("vault");
    vault.host_id().expect("host");
    drop(vault);
    for file in [
        STORE_FILE,
        "kumochi.db-wal",
        "kumochi.db.purge-old",
        "stray.bin",
        CLAUDE_CODE_DELETING,
    ] {
        fs::write(local.join(file), b"sentinel").expect("planted file");
    }
    fs::create_dir_all(local.join(CLAUDE_CODE_DIR).join("config")).expect("claude folder");
    fs::write(
        local
            .join(CLAUDE_CODE_DIR)
            .join("config")
            .join(".credentials.json"),
        b"x",
    )
    .expect("sign-in file");
    fs::create_dir_all(local.join(LOGS_DIR)).expect("logs");
    fs::write(
        local.join(LOGS_DIR).join("kumochi-brain.2026-12-03.log"),
        b"line",
    )
    .expect("log");
    fs::write(roaming.join(CONFIG_FILE), "assistant_name = \"Sentinel\"\n").expect("settings");
    Fixture {
        _scratch: scratch,
        profile: Profile {
            local,
            roaming: Some(roaming),
        },
        lock,
        store,
    }
}

fn erase(fixture: &Fixture, models: Models) -> Remaining {
    run(
        &fixture.profile,
        models,
        &fixture.lock,
        fixture.store.clone(),
        SERVICE,
    )
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .map(|entry| {
                    entry
                        .expect("entry")
                        .file_name()
                        .into_string()
                        .expect("name")
                })
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn credentials(store: &FakeStore) -> usize {
    store
        .names()
        .iter()
        .filter(|name| name.starts_with(SERVICE))
        .count()
}

#[test]
fn a_complete_erase_leaves_only_the_held_locks() {
    let fixture = profile_in_use("erase-complete");
    let shell_lock = format!("{SHELL_LOCK}-7.lock");
    let shell = File::create(fixture.profile.local.join(&shell_lock)).expect("shell lock");
    shell.lock().expect("the shell holds its lock");
    // The shell still writes its log, as it does after a cold launch.
    let log = OpenOptions::new()
        .append(true)
        .open(
            fixture
                .profile
                .local
                .join(LOGS_DIR)
                .join("kumochi-brain.2026-12-03.log"),
        )
        .expect("held log");
    mark(&fixture.profile.local, Models::Remove).expect("owed");

    assert_eq!(erase(&fixture, Models::Remove), Remaining::default());

    assert_eq!(
        names(&fixture.profile.local),
        [shell_lock, SESSION_LOCK.to_owned()]
    );
    let roaming = fixture.profile.roaming.as_deref().expect("roaming");
    assert!(!roaming.exists(), "the settings folder goes too");
    assert_eq!(credentials(&fixture.store), 0);
    assert_eq!(
        owed(&fixture.profile.local),
        Ok(None),
        "the marker went last"
    );
    drop((log, shell));
}

#[test]
fn a_file_held_without_delete_sharing_remains_and_the_erase_stays_owed() {
    let fixture = profile_in_use("erase-locked");
    mark(&fixture.profile.local, Models::Remove).expect("owed");
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(fixture.profile.local.join(STORE_FILE))
        .expect("a reader that shares nothing");

    let remaining = erase(&fixture, Models::Remove);

    assert!(remaining.contains(Category::History));
    assert!(!remaining.contains(Category::Settings) && !remaining.contains(Category::Logs));
    assert_eq!(
        names(&fixture.profile.local),
        [CONNECTIONS_PROVED, REMOVE_MODELS, STORE_FILE, SESSION_LOCK]
    );
    assert_eq!(owed(&fixture.profile.local), Ok(Some(Models::Remove)));
    drop(held);
    assert_eq!(erase(&fixture, Models::Remove), Remaining::default());
    assert_eq!(names(&fixture.profile.local), [SESSION_LOCK]);
}

#[test]
fn a_crash_mid_erase_resumes_at_the_next_start() {
    let fixture = profile_in_use("erase-crash");
    mark(&fixture.profile.local, Models::Remove).expect("owed");
    fixture.store.arm(0, Fault::CrashAfter);

    let crashed = panic::catch_unwind(AssertUnwindSafe(|| erase(&fixture, Models::Remove)));

    assert!(
        crashed.is_err(),
        "the fake store ended the process mid-sweep"
    );
    assert_eq!(owed(&fixture.profile.local), Ok(Some(Models::Remove)));
    assert!(
        fixture.profile.local.join(AUTHORITY_FILE).exists(),
        "its record outlives the crash"
    );
    assert_eq!(erase(&fixture, Models::Remove), Remaining::default());
    assert_eq!(names(&fixture.profile.local), [SESSION_LOCK]);
    assert_eq!(credentials(&fixture.store), 0);
}

#[test]
fn credentials_that_wont_go_keep_their_authority() {
    let fixture = profile_in_use("erase-sticky");
    mark(&fixture.profile.local, Models::Remove).expect("owed");
    fixture.store.0.lock().expect("fake lock").refuse_deletes = true;

    let remaining = erase(&fixture, Models::Remove);

    assert!(remaining.contains(Category::Connections));
    assert!(names(&fixture.profile.local).contains(&AUTHORITY_FILE.to_owned()));
    assert_eq!(credentials(&fixture.store), 1);
    fixture.store.0.lock().expect("fake lock").refuse_deletes = false;
    assert_eq!(erase(&fixture, Models::Remove), Remaining::default());
    assert_eq!(credentials(&fixture.store), 0);
}

#[test]
fn kept_models_keep_their_files_and_their_listing_alone() {
    let fixture = profile_in_use("erase-keep");
    let models = fixture.profile.local.join(MODELS_DIR);
    let part = VoicePart::SpokenReplies;
    let dir = models.join(part.dir());
    fs::create_dir_all(&dir).expect("part folder");
    for file in part.files() {
        File::create(dir.join(file.name))
            .and_then(|created| created.set_len(file.bytes))
            .expect("model file");
    }
    fs::write(dir.join("left.part"), b"partial").expect("partial download");
    fs::create_dir_all(models.join(VoicePart::SpeechInput.dir())).expect("unlisted part");
    let roaming = fixture.profile.roaming.as_deref().expect("roaming");
    fs::write(
        roaming.join(CONFIG_FILE),
        "user_name = \"Sentinel\"\n[voice]\ninstalled = [\"spoken-replies\", \"speech-input\"]\ntalk_back = true\n",
    )
    .expect("settings");
    mark(&fixture.profile.local, Models::Keep).expect("owed");

    assert_eq!(erase(&fixture, Models::Keep), Remaining::default());

    assert_eq!(names(&fixture.profile.local), [MODELS_DIR, SESSION_LOCK]);
    assert_eq!(names(&models), [part.dir()]);
    let mut manifest: Vec<String> = part.files().map(|file| file.name.to_owned()).collect();
    manifest.sort();
    assert_eq!(names(&dir), manifest);
    assert_eq!(names(roaming), [CONFIG_FILE]);
    assert_eq!(
        fs::read_to_string(roaming.join(CONFIG_FILE)).expect("listing"),
        "[voice]\ninstalled = [\"spoken-replies\"]\n",
        "no name, preference or unlisted part survives"
    );
}

#[test]
fn a_marker_for_both_choices_is_refused_not_ignored() {
    let fixture = profile_in_use("erase-both");
    mark(&fixture.profile.local, Models::Keep).expect("keep");
    mark(&fixture.profile.local, Models::Remove).expect("remove");
    assert_eq!(owed(&fixture.profile.local), Err(Untrusted::Unsafe));
    fs::remove_file(fixture.profile.local.join(KEEP_MODELS)).expect("one choice left");
    fs::create_dir(fixture.profile.local.join(KEEP_MODELS)).expect("a folder at its name");
    assert!(
        owed(&fixture.profile.local).is_err(),
        "a folder isn't a marker"
    );
}
