//! Delete everything (OSC-917): the maintenance start that erases a profile.
//!
//! The running brain records the erase as owed with a marker in the local product folder. Every
//! start reads it under the profile lock before anything opens, and while it stands the start
//! erases: credentials through their authority, then every other file in the local and roaming
//! product folders. The marker goes last, only once a fresh listing finds nothing but the locks
//! the running processes hold and, when kept, the speech models. Each owner's own deletion is
//! used: the vault's sweep, the checked delete through handles, the model storage's unlink.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kumochi_protocol::constants::{
    AUTHORITY_FILE, CLAUDE_CODE_DIR, CLAUDE_CODE_LOCK, CONFIG_FILE, LOGS_DIR, SESSION_LOCK,
    SHELL_LOCK, STORE_FILE,
};
use kumochi_protocol::message::{Category, Remaining, ThreadId};
use kumochi_protocol::voice::{MODELS_DIR, VoicePart};

use crate::config::Config;
use crate::connections::vault::Vault;
use crate::connections::vault::erase::Erased;
use crate::platform::credential::CredentialStore;
use crate::platform::{self, SessionLock, Untrusted};

/// An owed erase that keeps the speech models, or removes them; one name each, so the choice
/// survives a crash.
const KEEP_MODELS: &str = "erase-keep-models.pending";
const REMOVE_MODELS: &str = "erase-remove-models.pending";
/// Made once the credentials are proved gone, before their authority is deleted.
const CONNECTIONS_PROVED: &str = "erase-connections.proved";
/// How long a file another process still holds may take to lose its name [guess].
const SETTLE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(100);

/// Whether an owed erase keeps the downloaded speech models.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Models {
    Keep,
    Remove,
}

/// What the user is told is still on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Category {
    History,
    Connections,
    ClaudeSignIn,
    Settings,
    Logs,
    Models,
    /// A file no category names, or the erase's own marker.
    Other,
}

impl Category {
    const fn bit(self) -> u8 {
        match self {
            Self::History => 1,
            Self::Connections => 1 << 1,
            Self::ClaudeSignIn => 1 << 2,
            Self::Settings => 1 << 3,
            Self::Logs => 1 << 4,
            Self::Models => 1 << 5,
            Self::Other => 1 << 6,
        }
    }
}

/// The categories an erase couldn't finish.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Remaining(u8);

impl Remaining {
    pub(crate) fn contains(self, category: Category) -> bool {
        self.0 & category.bit() != 0
    }

    pub(crate) fn is_empty(self) -> bool {
        self.0 == 0
    }

    fn add(&mut self, category: Category) {
        self.0 |= category.bit();
    }
}

/// The product folders an erase empties.
#[derive(Debug)]
pub(crate) struct Profile {
    /// The local product folder: the profile lock, the store, the authority, logs, models and
    /// Claude Code's folder.
    pub(crate) local: PathBuf,
    /// The roaming product folder, which holds the settings; none when there's no roaming root.
    pub(crate) roaming: Option<PathBuf>,
}

/// The erase owed in `local`, if any. A marker that can't be read or trusted, or both choices at
/// once, is an error: never "nothing owed".
///
/// # Errors
/// The marker's refusal.
pub(crate) fn owed(local: &Path) -> Result<Option<Models>, Untrusted> {
    let _held = match platform::hold_chain(local) {
        Err(Untrusted::Missing) => return Ok(None),
        held => held?,
    };
    let keep = platform::marker(&local.join(KEEP_MODELS))?.is_some();
    let remove = platform::marker(&local.join(REMOVE_MODELS))?.is_some();
    match (keep, remove) {
        (true, true) => Err(Untrusted::Unsafe),
        (true, false) => Ok(Some(Models::Keep)),
        (false, true) => Ok(Some(Models::Remove)),
        (false, false) => Ok(None),
    }
}

/// Records an erase as owed, made and flushed before the brain answers that it will happen.
///
/// # Errors
/// The marker's refusal: then the erase isn't owed, or may be, and the caller fails closed.
pub(crate) fn mark(local: &Path, models: Models) -> Result<(), Untrusted> {
    let _held = platform::hold_chain(local)?;
    platform::mark(&local.join(marker_name(models)))
}

fn marker_name(models: Models) -> &'static str {
    match models {
        Models::Keep => KEEP_MODELS,
        Models::Remove => REMOVE_MODELS,
    }
}

/// Erases the profile under `lock`, which the caller holds, and removes the marker once nothing
/// is left. It blocks; it runs at start, before logging, the store or the vault open.
pub(crate) fn run<S: CredentialStore>(
    profile: &Profile,
    models: Models,
    lock: &Arc<SessionLock>,
    credentials: S,
    service: &str,
) -> Remaining {
    let Ok(_held) = platform::hold_chain(&profile.local) else {
        let mut remaining = Remaining::default();
        remaining.add(Category::Other);
        return remaining;
    };
    let kept = match models {
        Models::Keep => kept_parts(profile),
        Models::Remove => Vec::new(),
    };
    let proof = profile.local.join(CONNECTIONS_PROVED);
    let proved = platform::marker(&proof).is_ok_and(|found| found.is_some())
        || (matches!(
            Vault::erase(credentials, service, Arc::clone(lock)),
            Erased::Clean { .. }
        ) && platform::mark(&proof).is_ok());
    // Holding Claude Code's own lock keeps any lane out while its folder goes.
    let claude = SessionLock::try_acquire(&profile.local.join(CLAUDE_CODE_LOCK)).ok();
    let skip = |name: &str| {
        (!proved && name.starts_with(AUTHORITY_FILE))
            || (claude.is_none() && name.starts_with(CLAUDE_CODE_DIR))
    };
    let deadline = Instant::now() + SETTLE;
    let mut remaining = loop {
        let mut remaining = Remaining::default();
        sweep_local(&profile.local, &kept, &skip, &mut remaining);
        sweep_roaming(profile.roaming.as_deref(), &kept, &mut remaining);
        if !proved {
            remaining.add(Category::Connections);
        }
        if remaining.is_empty() || Instant::now() >= deadline {
            break remaining;
        }
        std::thread::sleep(POLL);
    };
    if let Some(claude) = claude {
        drop(claude);
        if platform::remove_tree(&profile.local.join(CLAUDE_CODE_LOCK)).is_err() {
            remaining.add(Category::ClaudeSignIn);
        }
    }
    if remaining.is_empty() {
        let unmarked = [CONNECTIONS_PROVED, marker_name(models)]
            .into_iter()
            .all(|name| match platform::marker(&profile.local.join(name)) {
                Ok(Some(marker)) => platform::unmark(marker).is_ok(),
                Ok(None) => true,
                Err(_) => false,
            });
        if !unmarked {
            remaining.add(Category::Other);
        }
    }
    remaining
}

/// The speech parts to keep: those the settings list as installed, which were verified when they
/// were, and whose files are all still there. Nothing unlisted is adopted.
fn kept_parts(profile: &Profile) -> Vec<VoicePart> {
    let models = profile.local.join(MODELS_DIR);
    Config::load(profile.roaming.clone(), ThreadId(0))
        .installed()
        .into_iter()
        .filter(|&part| matches!(crate::runtime::voice::whole(&models, part), Ok(true)))
        .collect()
}

/// Deletes everything in the local folder but the held locks, the markers, what `skip` names and
/// the kept models, then notes what's still there.
fn sweep_local(
    local: &Path,
    kept: &[VoicePart],
    skip: &dyn Fn(&str) -> bool,
    remaining: &mut Remaining,
) {
    let Ok(entries) = std::fs::read_dir(local) else {
        remaining.add(Category::Other);
        return;
    };
    for entry in entries {
        let Ok(name) = entry.map(|entry| entry.file_name()) else {
            remaining.add(Category::Other);
            continue;
        };
        let Some(name) = name.to_str() else {
            remaining.add(Category::Other);
            continue;
        };
        if [
            SESSION_LOCK,
            KEEP_MODELS,
            REMOVE_MODELS,
            CONNECTIONS_PROVED,
            CLAUDE_CODE_LOCK,
        ]
        .contains(&name)
            || held_shell_lock(local, name)
        {
            continue;
        }
        let path = local.join(name);
        let gone = if skip(name) {
            false
        } else if name == MODELS_DIR && !kept.is_empty() {
            keep_only(&path, kept)
        } else if name == LOGS_DIR || name == MODELS_DIR {
            // A log another process still writes loses its name at once, as a model does.
            platform::remove_model_tree(&path).is_ok() && !exists(&path)
        } else {
            platform::remove_tree(&path).is_ok() && !exists(&path)
        };
        if !gone {
            remaining.add(category(name));
        }
    }
}

/// Deletes every entry under `models` that isn't a kept part's manifest file. True when that's
/// all that's left.
fn keep_only(models: &Path, kept: &[VoicePart]) -> bool {
    let Ok(_held) = platform::hold_model_chain(models) else {
        return false;
    };
    let Ok(parts) = std::fs::read_dir(models) else {
        return false;
    };
    let mut clean = true;
    for part in parts {
        let Ok(part) = part else {
            return false;
        };
        let path = part.path();
        let Some(kept) = kept
            .iter()
            .find(|kept| part.file_name().to_str() == Some(kept.dir()))
        else {
            clean &= platform::remove_model_tree(&path).is_ok() && !exists(&path);
            continue;
        };
        let manifest: Vec<&str> = kept
            .files()
            .map(|file| file.name)
            .chain(kept.natives().iter().map(|file| file.name))
            .collect();
        let Ok(files) = std::fs::read_dir(&path) else {
            return false;
        };
        for file in files {
            let Ok(file) = file else {
                return false;
            };
            if file
                .file_name()
                .to_str()
                .is_some_and(|name| manifest.contains(&name))
            {
                continue;
            }
            let path = file.path();
            clean &= platform::remove_model_tree(&path).is_ok() && !exists(&path);
        }
    }
    clean
}

/// Empties the roaming folder; when models are kept, leaves only their listing in a fresh
/// `config.toml`, so the next start loads them. Removes the folder when nothing is kept.
fn sweep_roaming(roaming: Option<&Path>, kept: &[VoicePart], remaining: &mut Remaining) {
    let Some(roaming) = roaming else {
        return;
    };
    let mut clean = match platform::hold_chain(roaming) {
        Err(Untrusted::Missing) if kept.is_empty() => return,
        Err(Untrusted::Missing) => true,
        Err(_) => false,
        Ok(_held) => std::fs::read_dir(roaming).is_ok_and(|entries| {
            entries.fold(true, |clean, entry| {
                let Ok(entry) = entry else {
                    return false;
                };
                let path = entry.path();
                let listed = !kept.is_empty()
                    && entry.file_name() == CONFIG_FILE
                    && only_listing(&path, kept);
                let gone = listed || (platform::remove_tree(&path).is_ok() && !exists(&path));
                clean && gone
            })
        }),
    };
    if clean && !kept.is_empty() && !only_listing(&roaming.join(CONFIG_FILE), kept) {
        clean =
            platform::write_settings(&roaming.join(CONFIG_FILE), listing(kept).as_bytes()).is_ok();
    } else if clean && kept.is_empty() {
        clean = roaming
            .parent()
            .is_some_and(|parent| platform::hold_chain(parent).is_ok())
            && platform::remove_tree(roaming).is_ok()
            && !exists(roaming);
    }
    if !clean {
        remaining.add(Category::Settings);
    }
}

/// The settings that list `kept` as installed, and nothing else.
fn listing(kept: &[VoicePart]) -> String {
    let names: Vec<String> = kept
        .iter()
        .map(|part| format!("{:?}", part.dir()))
        .collect();
    format!("[voice]\ninstalled = [{}]\n", names.join(", "))
}

fn only_listing(path: &Path, kept: &[VoicePart]) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| text == listing(kept))
}

/// Whether `name` is a shell's instance lock that a running shell holds: an empty file it
/// needs for its whole life. One nobody holds is deleted like anything else.
fn held_shell_lock(local: &Path, name: &str) -> bool {
    name.starts_with(SHELL_LOCK)
        && Path::new(name)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("lock"))
        && File::open(local.join(name)).is_ok_and(|file| file.try_lock().is_err())
}

fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn category(name: &str) -> Category {
    if name.starts_with(STORE_FILE) {
        Category::History
    } else if name.starts_with(AUTHORITY_FILE) {
        Category::Connections
    } else if name.starts_with(CLAUDE_CODE_DIR) {
        Category::ClaudeSignIn
    } else if name == LOGS_DIR {
        Category::Logs
    } else if name == MODELS_DIR {
        Category::Models
    } else {
        Category::Other
    }
}

#[cfg(all(test, windows))]
mod tests;
