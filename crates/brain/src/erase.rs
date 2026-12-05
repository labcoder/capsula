//! Delete everything (OSC-917): the maintenance start that erases a profile.
//!
//! The running brain records the erase as owed with a marker in the local product folder. Every
//! start reads it under the profile lock before anything opens, and while one stands the start
//! erases: credentials through their authority, then every other file in the local and roaming
//! product folders. The markers go last, only once a fresh listing finds nothing but the locks
//! the running processes hold and, when kept, the speech models and their listing. Each owner's
//! own deletion is used: the vault's sweep, the checked delete through handles, the model
//! storage's unlink.

use std::fs::{File, TryLockError};
use std::path::{Component, Path, PathBuf};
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

/// Pending: the erase is owed. Proved: it's owed and its credentials are proved gone. One name
/// per model choice, so the choice survives a crash; both of one choice may stand after a crash
/// between making the proof and removing the last marker.
const KEEP_PENDING: &str = "erase-keep-models.pending";
const REMOVE_PENDING: &str = "erase-remove-models.pending";
const KEEP_PROVED: &str = "erase-keep-models.proved";
const REMOVE_PROVED: &str = "erase-remove-models.proved";
const MARKERS: [&str; 4] = [KEEP_PENDING, REMOVE_PENDING, KEEP_PROVED, REMOVE_PROVED];
/// Made by the brain that accepted the erase once every remote sign-out confirmed; absent after a
/// crash or a timeout, so the next start reports them unconfirmed. It goes with everything else.
const REMOTE_CONFIRMED: &str = "erase-remote.confirmed";
/// How long a file another process still holds may take to lose its name [guess]. It bounds
/// when another pass starts, not one slow call.
const SETTLE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(100);

/// Whether an owed erase keeps the downloaded speech models.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Models {
    Keep,
    Remove,
}

impl Models {
    const fn pending(self) -> &'static str {
        match self {
            Self::Keep => KEEP_PENDING,
            Self::Remove => REMOVE_PENDING,
        }
    }

    const fn proved(self) -> &'static str {
        match self {
            Self::Keep => KEEP_PROVED,
            Self::Remove => REMOVE_PROVED,
        }
    }
}

/// An erase the markers say is owed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Owed {
    pub(crate) models: Models,
    /// The credentials are proved gone, and this many generation names other profiles wrote were
    /// left; only their authority's files may be left.
    proved: Option<u32>,
}

/// The folders an erase empties besides the local product folder, which is the profile lock's.
#[derive(Debug)]
pub(crate) struct Profile {
    /// The roaming product folder, which holds the settings.
    pub(crate) roaming: PathBuf,
    /// The folder Claude Code's sign-in folder is made in. Erasing refuses unless it's the local
    /// product folder, so nothing outside the profile is reached through it.
    pub(crate) claude: PathBuf,
}

impl Profile {
    /// Whether an erase of `local` may use these folders: Claude Code's is `local` itself, and
    /// the roaming folder neither holds `local` nor sits inside it.
    pub(crate) fn fits(&self, local: &Path) -> bool {
        same(&self.claude, local) && !within(&self.roaming, local) && !within(local, &self.roaming)
    }
}

/// The erase owed in `local`, if any. A marker that can't be read or trusted, or markers for both
/// choices, is an error: never "nothing owed".
///
/// # Errors
/// The markers' refusal.
pub(crate) fn owed(local: &Path) -> Result<Option<Owed>, Untrusted> {
    let _held = match platform::hold_chain(local) {
        Err(Untrusted::Missing) => return Ok(None),
        held => held?,
    };
    let mut found = [None; MARKERS.len()];
    for (found, name) in found.iter_mut().zip(MARKERS) {
        *found = platform::marker(&local.join(name))?
            .map(|marker| marker.metadata().map(|metadata| metadata.len()))
            .transpose()
            .map_err(|_| Untrusted::Io)?;
    }
    let [keep, remove, keep_proved, remove_proved] = found;
    let models = match (
        keep.or(keep_proved).is_some(),
        remove.or(remove_proved).is_some(),
    ) {
        (true, true) => return Err(Untrusted::Unsafe),
        (true, false) => Models::Keep,
        (false, true) => Models::Remove,
        (false, false) => return Ok(None),
    };
    Ok(Some(Owed {
        models,
        // A proof is one byte longer than the count it found, so a resume never asks the store
        // again, and an empty one, left by a stop before its length was set, proves nothing: the
        // authority is deleted only after the length is, so the erase can verify again.
        proved: keep_proved
            .or(remove_proved)
            .and_then(|len| len.checked_sub(1))
            .map(|count| u32::try_from(count).unwrap_or(u32::MAX)),
    }))
}

/// Records an erase as owed, made and flushed before the brain answers that it will happen.
///
/// # Errors
/// The marker's refusal: then the erase isn't owed, or may be, and the caller fails closed.
pub(crate) fn mark(local: &Path, models: Models) -> Result<(), Untrusted> {
    let _held = platform::hold_chain(local)?;
    platform::mark(&local.join(models.pending()))
}

/// Records that every remote sign-out of an accepted erase was confirmed.
///
/// # Errors
/// The marker's refusal; the next start then reports the sign-outs unconfirmed.
pub(crate) fn confirm_remote(local: &Path) -> Result<(), Untrusted> {
    let _held = platform::hold_chain(local)?;
    platform::mark(&local.join(REMOTE_CONFIRMED))
}

/// Whether the brain that accepted the owed erase confirmed its remote sign-outs. Read before
/// [`run`], which deletes the record with everything else.
pub(crate) fn remote_confirmed(local: &Path) -> bool {
    platform::hold_chain(local).is_ok()
        && matches!(platform::marker(&local.join(REMOTE_CONFIRMED)), Ok(Some(_)))
}

/// Erases the profile `lock` holds, which must owe an erase, and removes its markers once
/// nothing is left. It blocks; it runs at start, before logging, the store or the vault open.
/// `forget_container` deletes the voice worker's container, which is outside these folders.
///
/// # Errors
/// What's still on this computer. A complete erase answers how many generation names other
/// profiles wrote its proof found in the credential store, never touched; the proof's length,
/// one more than that count, keeps it for a resume, which never asks the store again.
pub(crate) fn run<S: CredentialStore>(
    lock: &Arc<SessionLock>,
    profile: &Profile,
    credentials: S,
    service: &str,
    forget_container: impl FnOnce() -> std::io::Result<()>,
) -> Result<u32, Remaining> {
    let mut refused = Remaining::default();
    refused.add(Category::Other);
    let local = lock.data_dir();
    let Ok(_held) = platform::hold_chain(local) else {
        return Err(refused);
    };
    let Ok(Some(owed)) = owed(local) else {
        return Err(refused);
    };
    if !profile.fits(local) {
        return Err(refused);
    }
    let mut remaining = Remaining::default();
    // Written over the old settings before anything goes, so a retry after a crash still knows
    // what to keep. None: what's kept can't be told, so the models and their settings stay.
    let kept = match owed.models {
        Models::Remove => Some(Vec::new()),
        Models::Keep => kept_parts(local, &profile.roaming).filter(|kept| {
            kept.is_empty()
                || platform::write_settings(
                    &profile.roaming.join(CONFIG_FILE),
                    listing(kept).as_bytes(),
                )
                .is_ok()
        }),
    };
    if kept.is_none() {
        remaining.add(Category::Models);
    }
    // A resumed proof is flushed again too: its length may be visible before it's durable, and
    // the authority goes only once the proof is.
    let others = owed
        .proved
        .or_else(
            || match Vault::erase(credentials, service, Arc::clone(lock)) {
                Erased::Clean { others } => Some(others),
                Erased::Remains => None,
            },
        )
        .filter(|&others| {
            platform::mark_len(&local.join(owed.models.proved()), u64::from(others) + 1).is_ok()
        });
    let proved = others.is_some();
    if !proved {
        remaining.add(Category::Connections);
    }
    if forget_container().is_err() {
        remaining.add(Category::Logs);
    }
    // Holding Claude Code's own lock, opened or made without following a link, keeps any lane
    // and any other brain out while its folder goes. An empty lock file holds no data: it stays,
    // like the profile's lock, and is never reported. One with something in it is Claude's data.
    let claude_lock = platform::hold_or_create_plain(&local.join(CLAUDE_CODE_LOCK));
    let claude = claude_lock
        .as_ref()
        .is_ok_and(|lock| lock.try_lock().is_ok());
    let rules = Rules {
        proved,
        claude,
        empty_claude_lock: claude
            && claude_lock
                .as_ref()
                .is_ok_and(|lock| lock.metadata().is_ok_and(|metadata| metadata.len() == 0)),
        kept: kept.as_deref(),
    };
    let pass = settle(Instant::now() + SETTLE, || {
        let mut pass = Pass::default();
        sweep_local(local, &rules, &mut pass);
        sweep_roaming(&profile.roaming, rules.kept, &mut pass);
        pass
    });
    for category in Category::ALL {
        if pass.remaining.contains(category) {
            remaining.add(category);
        }
    }
    if pass.attempted && pass.remaining.is_empty() {
        // Nothing was left to see, but no pass found nothing to do.
        remaining.add(Category::Other);
    }
    if remaining.is_empty() {
        let unmarked = [owed.models.pending(), owed.models.proved()]
            .into_iter()
            .all(|name| match platform::marker(&local.join(name)) {
                Ok(Some(marker)) => platform::unmark(marker).is_ok(),
                Ok(None) => true,
                Err(_) => false,
            });
        if !unmarked {
            remaining.add(Category::Other);
        }
    }
    others.filter(|_| remaining.is_empty()).ok_or(remaining)
}

/// Sweeps until a pass finds nothing to delete, starting no pass once `deadline` has passed,
/// and returns the last pass.
fn settle(deadline: Instant, mut sweep: impl FnMut() -> Pass) -> Pass {
    loop {
        let pass = sweep();
        if !pass.attempted {
            return pass;
        }
        std::thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
        if Instant::now() >= deadline {
            return pass;
        }
    }
}

/// The speech parts to keep: those the settings list as installed, which were verified when they
/// were, and whose files are all still there. Nothing unlisted is adopted. None when the
/// settings or a part can't be read.
fn kept_parts(local: &Path, roaming: &Path) -> Option<Vec<VoicePart>> {
    let _held = match platform::hold_chain(roaming) {
        Err(Untrusted::Missing) => return Some(Vec::new()),
        held => held.ok()?,
    };
    // The settings must be a plain file of their own before what they list is believed, and are
    // read through the handle that checked them.
    let Some(text) = platform::hold_plain(&roaming.join(CONFIG_FILE))
        .ok()?
        .map(std::io::read_to_string)
        .transpose()
        .ok()?
    else {
        return Some(Vec::new());
    };
    let config = Config::parse(&text, ThreadId(0))?;
    let models = local.join(MODELS_DIR);
    let mut kept = Vec::new();
    for part in config.installed() {
        if crate::runtime::voice::whole(&models, part).ok()? {
            kept.push(part);
        }
    }
    Some(kept)
}

/// What a sweep may leave and must not touch.
struct Rules<'a> {
    proved: bool,
    /// This erase holds Claude Code's lock.
    claude: bool,
    /// The lock it holds is empty, so its file may stay.
    empty_claude_lock: bool,
    /// None: the models can't be told apart, so they stay.
    kept: Option<&'a [VoicePart]>,
}

/// How an entry is deleted: through checked handles, or unlinked at once even while another
/// process holds it open, as the model storage does.
type Remover = fn(&Path) -> Result<(), Untrusted>;

/// One pass over the folders: what it found left, and whether it tried to delete anything.
#[derive(Default)]
struct Pass {
    remaining: Remaining,
    attempted: bool,
}

impl Pass {
    fn remove(&mut self, path: &Path, category: Category, remove: Remover) {
        self.attempted = true;
        if remove(path).is_err() || !absent(path) {
            self.remaining.add(category);
        }
    }
}

/// Deletes everything in the local folder but the held locks, the markers and what the rules
/// keep.
fn sweep_local(local: &Path, rules: &Rules<'_>, pass: &mut Pass) {
    let Ok(entries) = std::fs::read_dir(local) else {
        pass.remaining.add(Category::Other);
        return;
    };
    for entry in entries {
        let Some(name) = entry
            .ok()
            .and_then(|entry| entry.file_name().into_string().ok())
        else {
            pass.remaining.add(Category::Other);
            continue;
        };
        let path = local.join(&name);
        if is(&name, SESSION_LOCK)
            || MARKERS.iter().any(|marker| is(&name, marker))
            || (rules.empty_claude_lock && is(&name, CLAUDE_CODE_LOCK))
            || held_shell_lock(&path, &name)
        {
            continue;
        }
        let category = category(&name);
        if (category == Category::Connections && !rules.proved)
            || (category == Category::ClaudeSignIn && !rules.claude)
        {
            pass.remaining.add(category);
        } else if is(&name, MODELS_DIR) {
            match rules.kept {
                None => {}
                Some([]) => pass.remove(&path, category, platform::remove_model_tree),
                Some(kept) => keep_only(&path, kept, pass),
            }
        } else {
            // A log another process still writes loses its name at once, as a model does.
            let remove: Remover = if is(&name, LOGS_DIR) {
                platform::remove_model_tree
            } else {
                platform::remove_tree
            };
            pass.remove(&path, category, remove);
        }
    }
}

/// Deletes every entry under `models` that isn't a kept part's manifest file.
fn keep_only(models: &Path, kept: &[VoicePart], pass: &mut Pass) {
    let Ok(_held) = platform::hold_model_chain(models) else {
        pass.remaining.add(Category::Models);
        return;
    };
    let Ok(parts) = std::fs::read_dir(models) else {
        pass.remaining.add(Category::Models);
        return;
    };
    for part in parts {
        let Ok(part) = part else {
            pass.remaining.add(Category::Models);
            continue;
        };
        let path = part.path();
        let name = part.file_name();
        let Some(kept) = kept
            .iter()
            .find(|kept| name.to_str().is_some_and(|name| is(name, kept.dir())))
        else {
            pass.remove(&path, Category::Models, platform::remove_model_tree);
            continue;
        };
        let manifest: Vec<&str> = kept
            .files()
            .map(|file| file.name)
            .chain(kept.natives().iter().map(|file| file.name))
            .collect();
        let Ok(_part) = platform::hold_model_chain(&path) else {
            pass.remaining.add(Category::Models);
            continue;
        };
        let Ok(files) = std::fs::read_dir(&path) else {
            pass.remaining.add(Category::Models);
            continue;
        };
        for file in files {
            let Ok(file) = file else {
                pass.remaining.add(Category::Models);
                continue;
            };
            if !file
                .file_name()
                .to_str()
                .is_some_and(|name| manifest.iter().any(|kept| is(name, kept)))
            {
                pass.remove(&file.path(), Category::Models, platform::remove_model_tree);
            }
        }
    }
}

/// Empties the roaming folder in place, except for the kept models' listing. Settings whose
/// models can't be told apart stay with them.
fn sweep_roaming(roaming: &Path, kept: Option<&[VoicePart]>, pass: &mut Pass) {
    let Some(kept) = kept else {
        pass.remaining.add(Category::Settings);
        return;
    };
    let _held = match platform::hold_chain(roaming) {
        Err(Untrusted::Missing) => return,
        Err(_) => {
            pass.remaining.add(Category::Settings);
            return;
        }
        Ok(held) => held,
    };
    let Ok(entries) = std::fs::read_dir(roaming) else {
        pass.remaining.add(Category::Settings);
        return;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            pass.remaining.add(Category::Settings);
            continue;
        };
        let path = entry.path();
        let config = entry
            .file_name()
            .to_str()
            .is_some_and(|name| is(name, CONFIG_FILE));
        if config && !kept.is_empty() {
            // Its listing is all that says what's kept, so one that differs stays, reported.
            if !only_listing(&path, kept) {
                pass.remaining.add(Category::Settings);
            }
            continue;
        }
        pass.remove(&path, Category::Settings, platform::remove_tree);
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
    matches!(platform::hold_plain(path), Ok(Some(file)) if std::io::read_to_string(&file).is_ok_and(|text| text == listing(kept)))
}

/// Whether `name` is a shell's instance lock that a running shell holds: an empty file it needs
/// for its whole life. One nobody holds is deleted like anything else.
fn held_shell_lock(path: &Path, name: &str) -> bool {
    let Some(rest) = name
        .get(..SHELL_LOCK.len())
        .filter(|head| head.eq_ignore_ascii_case(SHELL_LOCK))
        .and_then(|_| name.get(SHELL_LOCK.len()..))
    else {
        return false;
    };
    let session = rest
        .strip_suffix(".lock")
        .or_else(|| rest.strip_suffix(".LOCK"));
    let named = session.is_some_and(|session| {
        session.is_empty()
            || session
                .strip_prefix('-')
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
    });
    // Only metadata is read first: the shell's own handle shares no exclusive access.
    named
        && std::fs::symlink_metadata(path)
            .is_ok_and(|metadata| metadata.file_type().is_file() && metadata.len() == 0)
        && File::open(path)
            .is_ok_and(|file| matches!(file.try_lock(), Err(TryLockError::WouldBlock)))
}

/// Only a definite "not found" counts as gone.
fn absent(path: &Path) -> bool {
    matches!(std::fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

/// Product names compare as the file system does: without case.
fn is(name: &str, product: &str) -> bool {
    name.eq_ignore_ascii_case(product)
}

fn starts(name: &str, product: &str) -> bool {
    name.get(..product.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(product))
}

fn category(name: &str) -> Category {
    if starts(name, STORE_FILE) {
        Category::History
    } else if starts(name, AUTHORITY_FILE) {
        Category::Connections
    } else if starts(name, CLAUDE_CODE_DIR) {
        Category::ClaudeSignIn
    } else if is(name, LOGS_DIR) {
        Category::Logs
    } else if is(name, MODELS_DIR) {
        Category::Models
    } else {
        Category::Other
    }
}

fn same(a: &Path, b: &Path) -> bool {
    within(a, b) && within(b, a)
}

/// Whether `inner` is `outer` or inside it, comparing names without case.
fn within(inner: &Path, outer: &Path) -> bool {
    let name = |component: Component<'_>| component.as_os_str().to_string_lossy().to_lowercase();
    let mut inner = inner.components().map(name);
    outer
        .components()
        .map(name)
        .all(|part| inner.next() == Some(part))
}

#[cfg(all(test, windows))]
mod tests;
