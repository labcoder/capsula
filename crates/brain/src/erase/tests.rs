//! Erase at a maintenance start, on a real held folder: what goes, what a lock keeps, and that a
//! cut-short or blocked erase leaves its marker for the next start.

use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt as _;
use std::panic::{self, AssertUnwindSafe};

use kumochi_protocol::constants::{CLAUDE_CODE_DELETING, SHELL_LOCK};

use super::*;
use crate::connections::authority;
use crate::connections::vault::fake::{FakeStore, Fault};
use crate::test_support::Scratch;

const SERVICE: &str = "kumochi-erase-test";

struct Fixture {
    scratch: Scratch,
    local: PathBuf,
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
    let mut vault = Vault::with_lock(
        store.clone(),
        None,
        SERVICE,
        Arc::clone(&lock),
        authority::Missing::Create,
    )
    .expect("custody-bound vault");
    vault
        .save_anthropic_key(b"key-fixture")
        .expect("one-chunk key");
    drop(vault);
    // A real store at the current schema, task attention included, closed before the erase.
    drop(crate::store::Store::open(&local.join(STORE_FILE)).expect("store"));
    for file in [
        "kumochi.db-wal",
        "kumochi.db.purge-old",
        "stray.bin",
        CLAUDE_CODE_DELETING,
    ] {
        fs::write(local.join(file), b"sentinel").expect("planted file");
    }
    let config = local.join(CLAUDE_CODE_DIR).join("config");
    fs::create_dir_all(&config).expect("claude folder");
    fs::write(config.join(".credentials.json"), b"x").expect("sign-in file");
    fs::create_dir_all(local.join(LOGS_DIR)).expect("logs");
    fs::write(
        local.join(LOGS_DIR).join("kumochi-brain.2026-12-03.log"),
        b"line",
    )
    .expect("log");
    fs::write(roaming.join(CONFIG_FILE), "assistant_name = \"Sentinel\"\n").expect("settings");
    Fixture {
        scratch,
        profile: Profile {
            roaming,
            claude: local.clone(),
        },
        local,
        lock,
        store,
    }
}

fn erase(fixture: &Fixture) -> Remaining {
    run(
        &fixture.lock,
        &fixture.profile,
        fixture.store.clone(),
        SERVICE,
        || Ok(()),
    )
    .err()
    .unwrap_or_default()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir).map_or_default(|entries| {
        entries
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .into_string()
                    .expect("name")
            })
            .collect()
    });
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

fn only(categories: &[Category]) -> Remaining {
    let mut remaining = Remaining::default();
    for &category in categories {
        remaining.add(category);
    }
    remaining
}

/// A part with every manifest file at its size, as an install leaves it.
fn whole_part(models: &Path, part: VoicePart) -> PathBuf {
    let dir = models.join(part.dir());
    fs::create_dir_all(&dir).expect("part folder");
    let pins = part
        .files()
        .map(|file| (file.name, file.bytes))
        .chain(part.natives().iter().map(|file| (file.name, file.bytes)));
    for (name, bytes) in pins {
        File::create(dir.join(name))
            .and_then(|created| created.set_len(bytes))
            .expect("model file");
    }
    dir
}

#[test]
fn a_complete_erase_leaves_only_the_held_locks() {
    let fixture = profile_in_use("erase-complete");
    let roaming = &fixture.profile.roaming;
    let _parent = platform::hold_chain(fixture.scratch.dir()).expect("checked ancestor chain");
    let roaming_custody = platform::owner_only_dir(roaming).expect("the product root is held");
    let shell_lock = format!("{SHELL_LOCK}-7.lock");
    let shell = File::create(fixture.local.join(&shell_lock)).expect("shell lock");
    shell.lock().expect("the shell holds its lock");
    // An unheld lock of the same shape is just a file.
    fs::write(fixture.local.join(format!("{SHELL_LOCK}-8.lock")), b"").expect("stale lock");
    // The shell still writes its log, as it does after a cold launch.
    let log = OpenOptions::new()
        .append(true)
        .open(
            fixture
                .local
                .join(LOGS_DIR)
                .join("kumochi-brain.2026-12-03.log"),
        )
        .expect("held log");
    mark(&fixture.local, Models::Remove).expect("owed");

    assert_eq!(erase(&fixture), Remaining::default());

    assert_eq!(
        names(&fixture.local),
        [
            CLAUDE_CODE_LOCK.to_owned(),
            shell_lock,
            SESSION_LOCK.to_owned()
        ]
    );
    assert_eq!(
        kumochi_storage::checked::same_final_path(&roaming_custody, roaming),
        Ok(true),
        "the same held root is still named"
    );
    assert_eq!(
        fs::read_dir(roaming)
            .expect("the held root remains readable")
            .count(),
        0
    );
    assert_eq!(credentials(&fixture.store), 0);
    assert_eq!(owed(&fixture.local), Ok(None), "the markers went last");
    drop((log, shell));
}

#[test]
fn a_file_held_without_delete_sharing_remains_and_the_erase_stays_owed() {
    let fixture = profile_in_use("erase-locked");
    mark(&fixture.local, Models::Remove).expect("owed");
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(fixture.local.join(STORE_FILE))
        .expect("a reader that shares nothing");

    assert_eq!(erase(&fixture), only(&[Category::History]));

    assert_eq!(
        names(&fixture.local),
        [
            CLAUDE_CODE_LOCK,
            REMOVE_PENDING,
            REMOVE_PROVED,
            STORE_FILE,
            SESSION_LOCK
        ]
    );
    assert_eq!(
        owed(&fixture.local),
        Ok(Some(Owed {
            models: Models::Remove,
            proved: Some(0)
        }))
    );
    drop(held);
    assert_eq!(erase(&fixture), Remaining::default());
    assert_eq!(names(&fixture.local), [CLAUDE_CODE_LOCK, SESSION_LOCK]);
}

#[test]
fn a_crash_mid_erase_resumes_at_the_next_start() {
    let fixture = profile_in_use("erase-crash");
    mark(&fixture.local, Models::Remove).expect("owed");
    fixture.store.arm(0, Fault::CrashAfter);

    let crashed = panic::catch_unwind(AssertUnwindSafe(|| erase(&fixture)));

    assert!(
        crashed.is_err(),
        "the fake store ended the process mid-sweep"
    );
    assert_eq!(
        owed(&fixture.local),
        Ok(Some(Owed {
            models: Models::Remove,
            proved: None
        }))
    );
    assert!(
        fixture.local.join(AUTHORITY_FILE).exists(),
        "its record outlives the crash"
    );
    assert_eq!(erase(&fixture), Remaining::default());
    assert_eq!(names(&fixture.local), [CLAUDE_CODE_LOCK, SESSION_LOCK]);
    assert_eq!(credentials(&fixture.store), 0);
}

#[test]
fn a_crash_after_the_proof_finishes_without_judging_other_names() {
    let fixture = profile_in_use("erase-proved");
    mark(&fixture.local, Models::Remove).expect("owed");
    // The proof was made, counting two other profiles' names, and the authority deleted; then
    // the process ended. The profile's own name is still listed, as one brought back would be.
    platform::mark_len(&fixture.local.join(REMOVE_PROVED), 3).expect("proof");
    platform::remove_tree(&fixture.local.join(AUTHORITY_FILE)).expect("authority gone");
    let before = fixture.store.names();

    assert_eq!(
        run(
            &fixture.lock,
            &fixture.profile,
            fixture.store.clone(),
            SERVICE,
            || Ok(())
        ),
        Ok(2),
        "the proof's own count, never one taken after it"
    );

    assert_eq!(
        fixture.store.names(),
        before,
        "a proved erase never asks the store again"
    );
    assert_eq!(names(&fixture.local), [CLAUDE_CODE_LOCK, SESSION_LOCK]);
}

#[test]
fn an_empty_proof_from_a_stop_before_its_length_proves_nothing() {
    let fixture = profile_in_use("erase-empty-proof");
    mark(&fixture.local, Models::Remove).expect("owed");
    let theirs =
        kumochi_protocol::constants::generation_target(SERVICE, "github", &"ab".repeat(16), 0);
    fixture
        .store
        .set(
            &theirs,
            &kumochi_protocol::Secret::new(zeroize::Zeroizing::new(vec![1])),
        )
        .expect("a name another profile wrote");
    platform::mark(&fixture.local.join(REMOVE_PROVED)).expect("a proof stopped before its length");
    assert_eq!(
        owed(&fixture.local),
        Ok(Some(Owed {
            models: Models::Remove,
            proved: None
        }))
    );

    assert_eq!(
        run(
            &fixture.lock,
            &fixture.profile,
            fixture.store.clone(),
            SERVICE,
            || Ok(())
        ),
        Ok(1),
        "the erase verified again and counted"
    );
    assert_eq!(fixture.store.names(), [theirs]);
}

#[test]
fn a_proof_keeps_its_count_when_the_erase_resumes() {
    let fixture = profile_in_use("erase-resumed");
    mark(&fixture.local, Models::Remove).expect("owed");
    let mine = fixture.store.names();
    let theirs =
        kumochi_protocol::constants::generation_target(SERVICE, "github", &"ef".repeat(16), 0);
    let bytes = || kumochi_protocol::Secret::new(zeroize::Zeroizing::new(vec![1]));
    fixture
        .store
        .set(&theirs, &bytes())
        .expect("a name another profile wrote");
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(fixture.local.join(STORE_FILE))
        .expect("a reader that shares nothing");
    let resumed = || {
        run(
            &fixture.lock,
            &fixture.profile,
            fixture.store.clone(),
            SERVICE,
            || Ok(()),
        )
    };

    assert_eq!(resumed(), Err(only(&[Category::History])));
    assert_eq!(
        owed(&fixture.local),
        Ok(Some(Owed {
            models: Models::Remove,
            proved: Some(1)
        }))
    );
    drop(held);
    for name in &mine {
        fixture.store.set(name, &bytes()).expect("brought back");
    }
    assert_eq!(
        resumed(),
        Ok(1),
        "a name brought back after the proof isn't counted as another profile's"
    );
}

#[test]
fn credentials_that_wont_go_keep_their_authority() {
    let fixture = profile_in_use("erase-sticky");
    mark(&fixture.local, Models::Remove).expect("owed");
    fixture.store.0.lock().expect("fake lock").refuse_deletes = true;

    assert_eq!(erase(&fixture), only(&[Category::Connections]));

    assert!(names(&fixture.local).contains(&AUTHORITY_FILE.to_owned()));
    assert_eq!(credentials(&fixture.store), 1);
    fixture.store.0.lock().expect("fake lock").refuse_deletes = false;
    assert_eq!(erase(&fixture), Remaining::default());
    assert_eq!(credentials(&fixture.store), 0);
}

#[test]
fn a_complete_erase_counts_another_profiles_credential_and_leaves_it() {
    let fixture = profile_in_use("erase-others");
    mark(&fixture.local, Models::Remove).expect("owed");
    let theirs =
        kumochi_protocol::constants::generation_target(SERVICE, "chatgpt", &"cd".repeat(16), 0);
    fixture
        .store
        .set(
            &theirs,
            &kumochi_protocol::Secret::new(zeroize::Zeroizing::new(vec![1])),
        )
        .expect("a name another profile wrote");

    assert_eq!(
        run(
            &fixture.lock,
            &fixture.profile,
            fixture.store.clone(),
            SERVICE,
            || Ok(())
        ),
        Ok(1)
    );
    assert_eq!(fixture.store.names(), [theirs], "it's never touched");
    assert_eq!(names(&fixture.local), [CLAUDE_CODE_LOCK, SESSION_LOCK]);
}

#[test]
fn an_unprovable_credential_keeps_the_erase_owed_even_with_no_authority_file() {
    let fixture = profile_in_use("erase-unprovable");
    mark(&fixture.local, Models::Remove).expect("owed");
    platform::remove_tree(&fixture.local.join(AUTHORITY_FILE)).expect("authority gone");
    fixture
        .store
        .set(
            &kumochi_protocol::constants::generation_target(SERVICE, "host", &"ab".repeat(16), 0),
            &kumochi_protocol::Secret::new(zeroize::Zeroizing::new(vec![1])),
        )
        .expect("an unstamped name nobody can place");

    assert_eq!(erase(&fixture), only(&[Category::Connections]));
    assert_eq!(
        owed(&fixture.local),
        Ok(Some(Owed {
            models: Models::Remove,
            proved: None
        }))
    );
}

#[test]
fn a_container_that_stays_keeps_the_erase_owed() {
    let fixture = profile_in_use("erase-container");
    mark(&fixture.local, Models::Remove).expect("owed");

    let remaining = run(
        &fixture.lock,
        &fixture.profile,
        fixture.store.clone(),
        SERVICE,
        || Err(std::io::Error::other("refused")),
    );

    assert_eq!(remaining, Err(only(&[Category::Logs])));
    assert!(owed(&fixture.local).is_ok_and(|owed| owed.is_some()));
}

#[test]
fn keeping_models_with_no_settings_file_lists_nothing_and_finishes() {
    let fixture = profile_in_use("erase-keep-none");
    whole_part(&fixture.local.join(MODELS_DIR), VoicePart::SpokenReplies);
    fs::remove_file(fixture.profile.roaming.join(CONFIG_FILE)).expect("no settings");
    mark(&fixture.local, Models::Keep).expect("owed");

    assert_eq!(erase(&fixture), Remaining::default());
    assert_eq!(
        names(&fixture.local),
        [CLAUDE_CODE_LOCK, SESSION_LOCK],
        "nothing listed, nothing kept"
    );
}

/// A roaming folder that was never made, or whose parent is gone, has no settings to erase: the
/// erase finishes and makes neither, where a held root is emptied in place.
#[test]
fn a_roaming_folder_that_isnt_there_has_no_settings_and_makes_none() {
    for (name, parent_gone) in [
        ("erase-roaming-never", false),
        ("erase-roaming-parent-gone", true),
    ] {
        let mut fixture = profile_in_use(name);
        fs::remove_dir_all(&fixture.profile.roaming).expect("no roaming folder");
        if parent_gone {
            fixture.profile.roaming = fixture.scratch.dir().join("gone").join("roaming");
        }
        mark(&fixture.local, Models::Remove).expect("owed");
        assert_eq!(erase(&fixture), Remaining::default(), "{name}");
        assert!(
            !fixture.profile.roaming.exists(),
            "{name}: the erase makes no settings folder"
        );
        assert_eq!(
            fixture.profile.roaming.parent().expect("a parent").exists(),
            !parent_gone,
            "{name}: nor the folder above it"
        );
    }
}

#[test]
fn a_mixed_case_marker_survives_an_incomplete_erase() {
    let fixture = profile_in_use("erase-case");
    let marker = REMOVE_PENDING.to_ascii_uppercase();
    platform::mark(&fixture.local.join(&marker)).expect("owed");
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(fixture.local.join(STORE_FILE))
        .expect("a reader that shares nothing");

    assert!(erase(&fixture).contains(Category::History));

    assert!(
        names(&fixture.local).contains(&marker),
        "the owed erase stays owed"
    );
    drop(held);
}

#[test]
fn kept_models_keep_their_files_and_their_listing_alone() {
    let fixture = profile_in_use("erase-keep");
    let models = fixture.local.join(MODELS_DIR);
    let part = VoicePart::SpokenReplies;
    let dir = whole_part(&models, part);
    fs::write(dir.join("left.part"), b"partial").expect("partial download");
    // Listed but incomplete, and whole but never listed: neither is kept.
    fs::create_dir_all(models.join(VoicePart::SpeechInput.dir())).expect("incomplete part");
    whole_part(&models, VoicePart::SpokenRepliesGpu);
    let roaming = &fixture.profile.roaming;
    let _parent = platform::hold_chain(fixture.scratch.dir()).expect("checked ancestor chain");
    let roaming_custody = platform::owner_only_dir(roaming).expect("the product root is held");
    fs::write(
        roaming.join(CONFIG_FILE),
        "user_name = \"Sentinel\"\n[voice]\ninstalled = [\"spoken-replies\", \"speech-input\"]\ntalk_back = true\n",
    )
    .expect("settings");
    mark(&fixture.local, Models::Keep).expect("owed");

    assert_eq!(erase(&fixture), Remaining::default());

    assert_eq!(
        names(&fixture.local),
        [CLAUDE_CODE_LOCK, MODELS_DIR, SESSION_LOCK]
    );
    assert_eq!(names(&models), [part.dir()]);
    let mut manifest: Vec<String> = part
        .files()
        .map(|file| file.name.to_owned())
        .chain(part.natives().iter().map(|file| file.name.to_owned()))
        .collect();
    manifest.sort();
    assert_eq!(names(&dir), manifest);
    assert_eq!(
        kumochi_storage::checked::same_final_path(&roaming_custody, roaming),
        Ok(true),
        "the same held root still contains the listing"
    );
    assert_eq!(names(roaming), [CONFIG_FILE]);
    assert_eq!(
        fs::read_to_string(roaming.join(CONFIG_FILE)).expect("listing"),
        "[voice]\ninstalled = [\"spoken-replies\"]\n",
        "no name, preference or unlisted part survives"
    );
}

#[test]
fn a_kept_listing_outlives_a_settings_folder_that_wont_empty() {
    let fixture = profile_in_use("erase-keep-retry");
    let models = fixture.local.join(MODELS_DIR);
    let part = VoicePart::SpokenReplies;
    whole_part(&models, part);
    let roaming = &fixture.profile.roaming;
    fs::write(
        roaming.join(CONFIG_FILE),
        "user_name = \"Sentinel\"\n[voice]\ninstalled = [\"spoken-replies\"]\n",
    )
    .expect("settings");
    fs::write(roaming.join("held.tmp"), b"x").expect("sibling");
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(roaming.join("held.tmp"))
        .expect("a reader that shares nothing");
    mark(&fixture.local, Models::Keep).expect("owed");

    assert_eq!(erase(&fixture), only(&[Category::Settings]));
    drop(held);
    assert_eq!(
        erase(&fixture),
        Remaining::default(),
        "the retry still knows the listing"
    );

    assert_eq!(names(&models), [part.dir()]);
    assert_eq!(names(roaming), [CONFIG_FILE]);
}

#[test]
fn settings_with_a_second_name_are_never_believed_or_followed() {
    let fixture = profile_in_use("erase-linked-settings");
    let models = fixture.local.join(MODELS_DIR);
    whole_part(&models, VoicePart::SpokenReplies);
    let outside = fixture.scratch.dir().join("outside.toml");
    let text = "[voice]\ninstalled = [\"spoken-replies\"]\n";
    fs::write(&outside, text).expect("a file outside the profile");
    let config = fixture.profile.roaming.join(CONFIG_FILE);
    fs::remove_file(&config).expect("old settings");
    fs::hard_link(&outside, &config).expect("a second name");
    mark(&fixture.local, Models::Keep).expect("owed");

    let remaining = erase(&fixture);

    assert_eq!(remaining, only(&[Category::Models, Category::Settings]));
    assert_eq!(
        names(&models),
        [VoicePart::SpokenReplies.dir()],
        "unsure, so kept"
    );
    assert_eq!(fs::read_to_string(&outside).expect("outside"), text);
    assert!(owed(&fixture.local).is_ok_and(|owed| owed.is_some()));
}

#[test]
fn a_roaming_folder_inside_the_local_one_is_refused_before_anything_goes() {
    let mut fixture = profile_in_use("erase-overlap");
    fixture.profile.roaming = fixture.local.join("ROAMING");
    fs::create_dir_all(&fixture.profile.roaming).expect("nested roaming");
    mark(&fixture.local, Models::Remove).expect("owed");
    let before = names(&fixture.local);

    assert_eq!(erase(&fixture), only(&[Category::Other]));
    assert_eq!(names(&fixture.local), before);
    assert_eq!(credentials(&fixture.store), 1);
}

#[test]
fn a_marker_for_both_choices_is_refused_not_ignored() {
    let fixture = profile_in_use("erase-both");
    mark(&fixture.local, Models::Keep).expect("keep");
    mark(&fixture.local, Models::Remove).expect("remove");
    assert_eq!(owed(&fixture.local), Err(Untrusted::Unsafe));
    fs::remove_file(fixture.local.join(KEEP_PENDING)).expect("one choice left");
    fs::create_dir(fixture.local.join(KEEP_PENDING)).expect("a folder at its name");
    assert!(owed(&fixture.local).is_err(), "a folder isn't a marker");
}

#[test]
fn claude_codes_lock_file_stays_released_and_unreported() {
    let fixture = profile_in_use("erase-claude-lock");
    let lock = fixture.local.join(CLAUDE_CODE_LOCK);
    fs::write(&lock, b"").expect("a lane's lock file");
    mark(&fixture.local, Models::Remove).expect("owed");

    assert_eq!(erase(&fixture), Remaining::default());

    assert_eq!(names(&fixture.local), [CLAUDE_CODE_LOCK, SESSION_LOCK]);
    drop(SessionLock::try_acquire(&lock).expect("released"));
}

#[test]
fn no_pass_starts_once_the_settle_deadline_has_passed() {
    let deadline = Instant::now() + POLL * 3 / 2;
    let mut starts = Vec::new();

    settle(deadline, || {
        starts.push(Instant::now());
        Pass {
            remaining: Remaining::default(),
            attempted: true,
        }
    });

    assert_ne!(starts.len(), 0);
    assert!(starts.iter().all(|start| *start < deadline));
}

#[test]
fn a_claude_lock_with_something_in_it_is_claudes_data() {
    let fixture = profile_in_use("erase-claude-lock-data");
    let lock = fixture.local.join(CLAUDE_CODE_LOCK);
    fs::write(&lock, b"x").expect("a lock file with data");
    mark(&fixture.local, Models::Remove).expect("owed");

    assert_eq!(erase(&fixture), only(&[Category::ClaudeSignIn]));
    assert_eq!(fs::read(&lock).expect("still there"), b"x");
}

#[test]
fn with_no_lock_file_the_erase_makes_one_and_holds_it_while_claudes_folder_goes() {
    let fixture = profile_in_use("erase-claude-lock-made");
    let lock = fixture.local.join(CLAUDE_CODE_LOCK);
    let (taken, attempts) = std::sync::mpsc::channel();
    let probe = lock.clone();
    platform::pause_after_check(
        fixture.local.join(CLAUDE_CODE_DIR),
        Box::new(move || {
            let attempt = SessionLock::try_acquire(&probe).map(drop);
            taken.send(attempt.is_ok()).expect("the test waits");
        }),
    );
    mark(&fixture.local, Models::Remove).expect("owed");

    assert_eq!(erase(&fixture), Remaining::default());

    assert_eq!(attempts.try_recv(), Ok(false), "nothing else could take it");
    assert_eq!(fs::read(&lock).expect("made"), b"");
}
