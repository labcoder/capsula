//! Exact-name credential operations, without vault commit policy.

use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};

use kumochi_protocol::Secret;
#[cfg(not(windows))]
use kumochi_protocol::message::Capability;
use zeroize::Zeroizing;

#[cfg(target_os = "macos")]
pub(crate) use super::macos::credential::MacCredentialStore as NativeCredentialStore;
/// This platform's store; code outside `platform` names only this one.
#[cfg(windows)]
pub(crate) use super::windows::WindowsCredentialStore as NativeCredentialStore;
#[cfg(windows)]
pub(crate) use super::windows::authority_gone;
#[cfg(windows)]
pub use super::windows::{delete_instance, store_instance};

/// Whether this platform's store lists names, so an erase can find every credential it wrote.
// shortcut: the Keychain adapter lists nothing yet; true there once its `owned` does.
pub(crate) const LISTS_NAMES: bool = cfg!(windows);

/// Credential Manager refused an instance-capability operation.
#[cfg(windows)]
#[derive(Debug, thiserror::Error)]
#[error("Credential Manager failed")]
pub struct CredentialError(#[from] keyring::Error);

/// The instance capability could not be stored or deleted.
#[cfg(not(windows))]
#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    /// This build has no native credential store.
    #[error("native credential storage is unsupported on this platform")]
    Unsupported,
}

impl CredentialError {
    #[cfg(windows)]
    pub(crate) fn raw_os_error(&self) -> Option<u32> {
        std::error::Error::source(&self.0)?
            .downcast_ref::<keyring::windows::Error>()
            .map(|error| error.0)
    }

    #[cfg(not(windows))]
    pub(crate) fn raw_os_error(&self) -> Option<u32> {
        match self {
            Self::Unsupported => None,
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) struct NativeCredentialStore;

#[cfg(not(any(windows, target_os = "macos")))]
impl CredentialStore for NativeCredentialStore {
    fn get(&self, _: &str) -> Result<Option<SecretBytes>, CredentialStoreError> {
        Err(CredentialStoreError::Unsupported)
    }

    fn set(&self, _: &str, _: &SecretBytes) -> Result<(), CredentialStoreError> {
        Err(CredentialStoreError::Unsupported)
    }

    fn delete(&self, _: &str) -> Result<(), CredentialStoreError> {
        Err(CredentialStoreError::Unsupported)
    }
}

/// This platform's native store, or Unsupported before the vault opens anything. On macOS only a
/// process that claims an application identifier is admitted, with every query pinned to it, so
/// an unclaimed read can't pass for an empty store; whether the OS honors the claim is proved only
/// by a signed run.
#[cfg_attr(
    windows,
    expect(
        clippy::unnecessary_wraps,
        reason = "admission refuses on other platforms; Credential Manager always opens"
    )
)]
pub(crate) fn admitted_store() -> Result<NativeCredentialStore, CredentialStoreError> {
    #[cfg(windows)]
    {
        Ok(NativeCredentialStore)
    }
    #[cfg(target_os = "macos")]
    {
        NativeCredentialStore::admitted()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Err(CredentialStoreError::Unsupported)
    }
}

/// First light's legacy check, once the pair is authenticated and before any state opens: every
/// name an earlier build wrote
/// must be absent, `live` is asked before each one, and the first answer stands for the process,
/// so the vault opened later sees it too.
///
/// # Errors
/// `Legacy` when a name may be there, or when `live` said no; `Unsupported` when no store is
/// admitted.
#[cfg(all(target_os = "macos", feature = "first-light"))]
pub(crate) fn legacy_preflight(live: &mut dyn FnMut() -> bool) -> Result<(), CredentialStoreError> {
    NativeCredentialStore::preflight(live)
}

/// The legacy check itself, on a test's own latch and status answers, for the startup tests.
#[cfg(all(test, target_os = "macos", feature = "first-light"))]
pub(crate) use super::macos::credential::legacy_absent;

/// Every other build opens no native store parent-bound, so it has nothing to check past.
#[cfg(not(all(target_os = "macos", feature = "first-light")))]
pub(crate) fn legacy_preflight(_: &mut dyn FnMut() -> bool) -> Result<(), CredentialStoreError> {
    Err(CredentialStoreError::Unsupported)
}

/// Where a diagnostic mode takes its own session lock; the product vault uses the profile's.
#[cfg(any(test, debug_assertions))]
pub(crate) fn native_session_lock_path() -> Result<std::path::PathBuf, CredentialStoreError> {
    #[cfg(windows)]
    {
        let path = super::session_lock_path().ok_or(CredentialStoreError::NoDataDir)?;
        let data = path.parent().ok_or(CredentialStoreError::NoDataDir)?;
        super::product_folder(data).map_err(|_| CredentialStoreError::NoDataDir)?;
        Ok(path)
    }
    #[cfg(not(windows))]
    {
        Err(CredentialStoreError::Unsupported)
    }
}

/// Replaces the instance capability for the given session.
///
/// # Errors
/// Returns Unsupported because this build has no native credential store.
#[cfg(not(windows))]
pub fn store_instance(_: u32, _: &Capability) -> Result<(), CredentialError> {
    Err(CredentialError::Unsupported)
}

/// Deletes the instance capability for the given session.
///
/// # Errors
/// Returns Unsupported because this build has no native credential store.
#[cfg(not(windows))]
pub fn delete_instance(_: u32) -> Result<(), CredentialError> {
    Err(CredentialError::Unsupported)
}

#[cfg(all(test, any(windows, target_os = "macos")))]
pub(crate) mod conformance;
#[cfg(all(test, any(windows, target_os = "macos")))]
pub(crate) mod fixture;

/// Secret bytes whose owned allocation is wiped on drop and whose debug output is redacted.
pub type SecretBytes = Secret<Zeroizing<Vec<u8>>>;

/// The storage design's chunk size, below Windows' 2,560-byte generic credential limit.
pub use kumochi_protocol::constants::CREDENTIAL_CHUNK_SIZE as CHUNK_SIZE;

/// A credential operation failed; no target name or secret is carried in an error.
#[derive(Debug, thiserror::Error)]
pub enum CredentialStoreError {
    /// This build has no native credential store.
    #[error("native credential storage is unsupported on this platform")]
    Unsupported,
    /// The native account data folder could not be resolved.
    #[error("account data directory is unavailable")]
    NoDataDir,
    /// A target is empty, contains a null, or exceeds the platform limit.
    #[error("invalid credential target")]
    InvalidTarget,
    /// A single blob exceeds the platform limit.
    #[error("credential blob is too large")]
    BlobTooLarge,
    /// The OS returned malformed credential metadata.
    #[error("invalid credential blob")]
    InvalidBlob,
    /// The OS refused a read with this error code.
    #[error("credential read failed ({0})")]
    Read(i32),
    /// The OS refused a write with this error code.
    #[error("credential write failed ({0})")]
    Write(i32),
    /// The OS refused a delete with this error code.
    #[error("credential delete failed ({0})")]
    Delete(i32),
    /// The store contradicted the account lane's own write or delete of this name, even
    /// after retries.
    #[error("credential store did not settle")]
    Unsettled,
    /// A name an earlier build wrote may still be in the store, so first light opens nothing.
    #[error("earlier credential names are present or unchecked")]
    Legacy,
}

/// What every stamp starts with: the owner format and its version.
const OWNER_PREFIX: &str = "kumochi-owner/1:";
/// Credential Manager's comment limit in UTF-16 units: `CRED_MAX_STRING_LENGTH` (256) counts the
/// terminator, and `CredWriteW` refuses a 256-unit comment with `RPC_X_INVALID_BOUND` (1734).
const MAX_STAMP: usize = 255;

/// The profile a generation's names belong to: `kumochi-owner/1:` and its authority file's
/// absolute path, which Windows keeps as each name's comment. Its Debug output carries no path.
#[derive(Clone, PartialEq, Eq)]
pub struct Owner(String);

impl Owner {
    /// The stamp for the authority at `authority`, or none when the path isn't absolute UTF-8 or
    /// the stamp doesn't fit the comment limit. A name written without one is never swept.
    // shortcut: an authority path too long to stamp leaves its names unsweepable, as every name
    // was before stamps.
    #[must_use]
    pub fn new(authority: &Path) -> Option<Self> {
        let path = authority.to_str().filter(|_| authority.is_absolute())?;
        let stamp = format!("{OWNER_PREFIX}{path}");
        (stamp.encode_utf16().count() <= MAX_STAMP).then_some(Self(stamp))
    }

    /// The comment text.
    #[must_use]
    pub fn stamp(&self) -> &str {
        &self.0
    }

    /// The authority path a comment names, when it's a whole stamp of this version.
    #[must_use]
    pub fn parse(comment: &str) -> Option<PathBuf> {
        let path = comment.strip_prefix(OWNER_PREFIX)?;
        (!path.is_empty() && comment.encode_utf16().count() <= MAX_STAMP).then(|| path.into())
    }
}

impl fmt::Debug for Owner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Owner(***)")
    }
}

/// One listed name and the owner its stamp names; it never holds a value. Its Debug output
/// carries neither.
pub struct Stamped {
    /// The exact name.
    pub target: String,
    /// The authority path its stamp names, or none for a missing or foreign comment.
    pub owner: Option<PathBuf>,
}

impl fmt::Debug for Stamped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Stamped(***)")
    }
}

/// Synchronous storage by exact target name, with no implicit name mapping. The one listing,
/// [`Self::owned`], returns names and stamps only, for the vault's orphan sweep.
///
/// Callers run blocking vault work off the core loop and hold the vault's session lock until
/// the entire operation finishes, including when its async waiter is cancelled.
pub trait CredentialStore: Send + Sync {
    /// Reads one bounded blob. Only a missing credential returns `None`.
    ///
    /// # Errors
    /// Returns an error for invalid targets, malformed blobs, or a refused OS read.
    fn get(&self, target: &str) -> Result<Option<SecretBytes>, CredentialStoreError>;

    /// Writes one bounded blob, replacing only this exact target.
    ///
    /// # Errors
    /// Returns an error for invalid targets, oversized blobs, or a refused OS write.
    fn set(&self, target: &str, secret: &SecretBytes) -> Result<(), CredentialStoreError>;

    /// Deletes this exact target. Deleting a missing credential succeeds.
    ///
    /// # Errors
    /// Returns an error for invalid targets or any OS failure other than not-found.
    fn delete(&self, target: &str) -> Result<(), CredentialStoreError>;

    /// [`Self::set`], with `owner`'s stamp beside the bytes where the store keeps one; a store
    /// that keeps none just writes.
    ///
    /// # Errors
    /// As [`Self::set`].
    fn set_owned(
        &self,
        target: &str,
        secret: &SecretBytes,
        _owner: Option<&Owner>,
    ) -> Result<(), CredentialStoreError> {
        self.set(target, secret)
    }

    /// Every generic name starting with `prefix`, in name order, with its stamp's owner. Values
    /// are never copied or read.
    ///
    /// # Errors
    /// `Unsupported` where the store can't list names, which turns the orphan sweep off; a
    /// refused listing otherwise.
    fn owned(&self, _prefix: &str) -> Result<Vec<Stamped>, CredentialStoreError> {
        Err(CredentialStoreError::Unsupported)
    }
}

/// Whether a stamped authority is gone for good; anything uncertain keeps its names.
#[cfg(not(windows))]
pub(crate) fn authority_gone(_: &Path) -> bool {
    false
}

/// What one path component is, read without following it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(windows),
    expect(dead_code, reason = "only Windows stamps an owner")
)]
pub(crate) enum Entry {
    Directory,
    /// A junction, a symbolic link or a mount point, which may lead anywhere.
    Reparse,
    Other,
}

/// [`authority_gone`] with the drive check and the entry read supplied. It walks the stamped
/// path from its drive root one component at a time and answers gone only when the first missing
/// component's parent is a plain directory. A reparse point on the way, an existing file, or any
/// error but not-found keeps the names.
#[cfg_attr(
    not(windows),
    expect(dead_code, reason = "only Windows stamps an owner")
)]
pub(crate) fn gone(
    path: &Path,
    fixed: impl FnOnce(&[u16; 4]) -> bool,
    entry: impl Fn(&Path) -> io::Result<Entry>,
) -> bool {
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return false;
    };
    let Prefix::Disk(drive) = prefix.kind() else {
        return false;
    };
    if components.next() != Some(Component::RootDir)
        || !components.all(|component| matches!(component, Component::Normal(_)))
        || path
            .to_str()
            .and_then(|path| path.get(2..))
            .is_none_or(|rest| rest.contains(['/', ':']))
    {
        return false;
    }
    let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
    let mut walked = PathBuf::from(format!("{}:\\", char::from(drive)));
    if !fixed(&root) || !matches!(entry(&walked), Ok(Entry::Directory)) {
        return false;
    }
    for component in path.components().skip(2) {
        walked.push(component);
        match entry(&walked) {
            Ok(Entry::Directory) => {}
            Ok(Entry::Reparse | Entry::Other) => return false,
            Err(error) => return error.kind() == io::ErrorKind::NotFound,
        }
    }
    false
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    /// A test binary claims no application identifier, so macOS refuses it here rather than
    /// opening a store whose reads would come back empty.
    #[test]
    fn an_unentitled_or_unsupported_host_gets_no_native_store() {
        assert!(matches!(
            admitted_store(),
            Err(CredentialStoreError::Unsupported)
        ));
    }

    #[test]
    fn native_credentials_are_unsupported() {
        let capability = Capability::new([1; kumochi_protocol::message::CAPABILITY_LEN]);
        assert!(matches!(
            native_session_lock_path(),
            Err(CredentialStoreError::Unsupported)
        ));
        assert!(matches!(
            crate::credential::store(0, &capability),
            Err(CredentialError::Unsupported)
        ));
        assert!(matches!(
            crate::credential::delete(0),
            Err(CredentialError::Unsupported)
        ));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_stub_store_refuses_every_call() {
        let name = "test-only-credential";
        let secret = Secret::new(Zeroizing::new(vec![1]));
        assert!(matches!(
            NativeCredentialStore.get(name),
            Err(CredentialStoreError::Unsupported)
        ));
        assert!(matches!(
            NativeCredentialStore.set(name, &secret),
            Err(CredentialStoreError::Unsupported)
        ));
        assert!(matches!(
            NativeCredentialStore.delete(name),
            Err(CredentialStoreError::Unsupported)
        ));
    }
}

#[cfg(test)]
mod stamp_tests {
    #[cfg(windows)]
    use std::io;
    use std::path::{Path, PathBuf};

    #[cfg(windows)]
    use super::Stamped;
    use super::{MAX_STAMP, OWNER_PREFIX, Owner};

    #[test]
    fn an_owner_stamps_a_path_of_255_utf16_units_and_not_256() {
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let units = MAX_STAMP - OWNER_PREFIX.len() - root.len();
        let fits = format!("{root}{}", "\u{e9}".repeat(units));
        assert!(fits.len() > units + root.len(), "two UTF-8 bytes per unit");
        let owner = Owner::new(Path::new(&fits)).expect("exactly 255 units");
        assert_eq!(owner.stamp().encode_utf16().count(), 255);
        assert_eq!(Owner::parse(owner.stamp()), Some(PathBuf::from(&fits)));
        assert!(
            Owner::new(Path::new(&format!("{fits}a"))).is_none(),
            "256 units"
        );
    }

    #[test]
    fn a_stamp_parses_only_whole_and_at_this_version() {
        let fits = format!(
            "{OWNER_PREFIX}{}",
            "a".repeat(MAX_STAMP - OWNER_PREFIX.len())
        );
        assert_eq!(fits.encode_utf16().count(), 255);
        assert!(Owner::parse(&fits).is_some(), "exactly 255 units");
        assert_eq!(Owner::parse(&format!("{fits}a")), None, "256 units");
        for foreign in [
            "",
            "kumochi-owner/1",
            "kumochi-owner/1:",
            "kumochi-owner/2:C:\\p\\credentials.db",
            "kumochi-ownr/1:C:\\p\\credentials.db",
            " kumochi-owner/1:C:\\p\\credentials.db",
        ] {
            assert_eq!(Owner::parse(foreign), None, "{foreign:?}");
        }
        assert_eq!(
            Owner::parse("kumochi-owner/1:C:\\p:q\\credentials.db"),
            Some(PathBuf::from("C:\\p:q\\credentials.db")),
            "a second colon parses, and the path probe refuses it"
        );
    }

    #[cfg(windows)]
    #[test]
    fn an_owner_stamps_only_an_absolute_path_that_fits_and_prints_none() {
        let path = Path::new("C:\\Users\\someone-SENTINEL\\credentials.db");
        let owner = Owner::new(path).expect("fits");
        assert_eq!(Owner::parse(owner.stamp()).as_deref(), Some(path));
        assert_eq!(format!("{owner:?}"), "Owner(***)");
        let stamped = Stamped {
            target: "SENTINEL-target".to_owned(),
            owner: Some(path.to_owned()),
        };
        assert_eq!(format!("{stamped:?}"), "Stamped(***)");
        assert!(Owner::new(Path::new("relative\\credentials.db")).is_none());
        let long = format!("C:\\{}", "a".repeat(MAX_STAMP));
        assert!(Owner::new(Path::new(&long)).is_none(), "too long to stamp");
    }

    /// A real local junction, which needs no admin rights, on the way to a missing file.
    #[cfg(windows)]
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "this test makes its junction with cmd under the shared spawn lock"
    )]
    fn a_junction_on_the_way_keeps_the_names() {
        let scratch = crate::test_support::Scratch::new("authority-junction");
        let target = scratch.dir().join("target");
        std::fs::create_dir_all(&target).expect("the junction's target");
        let link = scratch.dir().join("link");
        let made = {
            let _spawning = crate::platform::spawn_lock();
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(&target)
                .output()
                .expect("cmd runs")
        };
        assert!(made.status.success(), "mklink /J made the junction");
        let behind = Path::new("profile").join("credentials.db");
        assert!(
            super::authority_gone(&target.join(&behind)),
            "the same missing child under plain folders is gone"
        );
        assert!(
            !super::authority_gone(&link.join(&behind)),
            "a junction on the way keeps the names"
        );
    }

    #[cfg(windows)]
    #[test]
    fn only_a_missing_component_under_plain_directories_is_gone() {
        use super::Entry::{self, Directory, Other, Reparse};

        let gone = |path: &str, fixed: bool, entries: &[(&str, Entry)]| {
            super::gone(
                Path::new(path),
                |_| fixed,
                |at: &Path| {
                    entries
                        .iter()
                        .find(|(path, _)| Path::new(path) == at)
                        .map(|(_, entry)| *entry)
                        .ok_or_else(|| io::ErrorKind::NotFound.into())
                },
            )
        };
        let file = "C:\\profile\\inner\\credentials.db";
        let root = ("C:\\", Directory);
        let profile = ("C:\\profile", Directory);
        let inner = ("C:\\profile\\inner", Directory);
        assert!(gone(file, true, &[root, profile, inner]), "a missing leaf");
        assert!(gone(file, true, &[root, profile]), "a missing intermediate");
        assert!(
            !gone(
                file,
                true,
                &[root, profile, ("C:\\profile\\inner", Reparse)]
            ),
            "an ancestor junction, whose target may be absent for now"
        );
        assert!(
            !gone(file, true, &[root, ("C:\\profile", Reparse)]),
            "a mount point further up"
        );
        assert!(
            !gone(file, true, &[root, ("C:\\profile", Other)]),
            "a file where a folder should be"
        );
        let present = ("C:\\profile\\inner\\credentials.db", Other);
        assert!(!gone(file, true, &[root, profile, inner, present]));
        let folder = ("C:\\profile\\inner\\credentials.db", Directory);
        assert!(
            !gone(file, true, &[root, profile, inner, folder]),
            "a folder at the file's path"
        );
        assert!(
            !gone(file, false, &[root, profile, inner]),
            "not a fixed drive"
        );
        assert!(!gone(file, true, &[]), "the volume root is missing too");
        assert!(
            !super::gone(
                Path::new(file),
                |_| true,
                |at: &Path| {
                    if at == Path::new("C:\\") {
                        Ok(Directory)
                    } else {
                        Err(io::ErrorKind::PermissionDenied.into())
                    }
                }
            ),
            "any other error keeps it"
        );
        for other in [
            "profile\\credentials.db",
            "\\profile\\credentials.db",
            "C:profile\\credentials.db",
            "\\\\server\\share\\credentials.db",
            "\\\\?\\C:\\profile\\credentials.db",
            "C:\\profile\\..\\credentials.db",
            "C:\\profile/credentials.db",
            "C:\\profile\\credentials.db:stream",
        ] {
            assert!(!gone(other, true, &[root, profile, inner]), "{other}");
        }
    }
}
