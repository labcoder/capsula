//! The brain's protected operations on a held chain: marker files, deletion and model storage,
//! built from kumochi-storage's chain check, which documents the threat model.

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStringExt as _;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};

#[cfg(test)]
pub(crate) use kumochi_storage::checked::final_path_matches;
use kumochi_storage::checked::{
    Aces, Kind, Security, Trusted, attributes, check, open, open_checked, same_final_path,
};
use kumochi_storage::known_folder;
#[cfg(test)]
use kumochi_storage::user_sid;
#[cfg(test)]
pub(crate) use kumochi_storage::{DaclEntry, dacl_entries, dacl_sddl, set_dacl};
pub(crate) use kumochi_storage::{hold_chain, hold_chain as hold_model_chain, owner_only_dir};
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, ERROR_NOT_SUPPORTED,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_APPEND_DATA, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FULL_DIR_INFO,
    FILE_GENERIC_WRITE, FILE_ID_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
    FILE_READ_EA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
    FILE_WRITE_DATA, FILE_WRITE_EA, FileDispositionInfo, FileDispositionInfoEx,
    FileFullDirectoryInfo, FileFullDirectoryRestartInfo, FileIdInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx, READ_CONTROL, SYNCHRONIZE, SetFileInformationByHandle, WRITE_DAC,
    WRITE_OWNER,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_RoamingAppData,
};

use crate::platform::{Untrusted, UserFolders};

mod models;
pub(crate) use models::{
    check_model_final, create_model_dir, create_model_write, discard_model, hold_model_creation,
    keep_model_final, model_file, model_final, open_model_write, publish_model, remove_model_tree,
    resume_model_write, validate_model_path,
};

/// The rights that read what's in a file or folder.
const READS: u32 = FILE_READ_DATA | FILE_READ_EA;

/// The local application data folder as the shell knows it, for path-sensitive test scratch.
/// Product code takes its folders from kumochi-storage's resolver.
#[cfg(test)]
pub(crate) fn local_app_data() -> io::Result<PathBuf> {
    known_folder(FOLDERID_LocalAppData)
}

/// The user's profile folder as the shell knows it, not as `USERPROFILE` says.
pub(crate) fn profile_dir() -> io::Result<PathBuf> {
    known_folder(FOLDERID_Profile)
}

/// The user's own profile, roaming and local application data folders as the shell knows them,
/// never as the brain's environment says.
pub(crate) fn user_folders() -> io::Result<UserFolders> {
    Ok(UserFolders {
        profile: profile_dir()?,
        appdata: known_folder(FOLDERID_RoamingAppData)?,
        local_appdata: known_folder(FOLDERID_LocalAppData)?,
    })
}

/// Opens the file at `path` for reading, refusing writers and deleters while it's open, and
/// checks it like a held folder, and also against anyone untrusted appending. Its parent must be
/// held.
pub(crate) fn hold_file(path: &Path) -> Result<File, Untrusted> {
    open_checked(path, Kind::File, &Trusted::new()?)
}

/// Checks the folder `held` is open on, which [`owner_only_dir`] checked: no one but this user
/// and SYSTEM may read it, and through an inheritable entry no one untrusted may read, change,
/// delete or change the security of what's made in it. What's already in it isn't looked at, so files a browser
/// shared with its sandbox there don't matter. Nothing is re-secured.
pub(crate) fn private_dir(held: &File) -> Result<(), Untrusted> {
    let security = Security::read(held)?;
    let trusted = Trusted::new()?;
    let changes = DELETE
        | FILE_WRITE_DATA
        | FILE_APPEND_DATA
        | FILE_WRITE_EA
        | FILE_WRITE_ATTRIBUTES
        | FILE_DELETE_CHILD;
    if security.others_may(WRITE_DAC | WRITE_OWNER, &trusted, Aces::Inheritable)?
        || security.others_may(READS, &Trusted::readers()?, Aces::Inheritable)?
        || security.others_may(changes, &trusted, Aces::Inheritable)?
    {
        return Err(Untrusted::Unsafe);
    }
    Ok(())
}

/// Makes the empty marker file at `path` and flushes it, or takes the one an earlier deletion
/// left there. Nothing at `path` is truncated or followed: an existing one must be a plain file
/// with no other name, trusted like a held file. Its parent must be held.
pub(crate) fn mark(path: &Path) -> Result<(), Untrusted> {
    mark_len(path, 0)
}

/// [`mark`], then sets the marker's length to `len`, an empty one an earlier stop left included:
/// a length is read through the handle [`marker`] opens, which has no access to the bytes. The
/// name exists before the length does, so a reader must give an empty marker no meaning.
pub(crate) fn mark_len(path: &Path, len: u64) -> Result<(), Untrusted> {
    let options = |create: bool| {
        let mut options = File::options();
        options
            .write(create)
            .create_new(create)
            .access_mode(FILE_GENERIC_WRITE | READ_CONTROL | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        options
    };
    let marker = match options(true).open(path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => options(false).open(path),
        opened => opened,
    }
    .map_err(|_| Untrusted::Io)?;
    check_marker(&marker, path)?;
    if len > 0 {
        marker.set_len(len).map_err(|_| Untrusted::Io)?;
    }
    marker.sync_all().map_err(|_| Untrusted::Io)
}

/// The marker at `path` open for deleting, or `None` when nothing is there. Something there
/// that isn't a marker [`mark`] would take is refused, so no deletion follows it. Its parent
/// must be held.
pub(crate) fn marker(path: &Path) -> Result<Option<File>, Untrusted> {
    let marker = match File::options()
        .access_mode(DELETE | READ_CONTROL | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        opened => opened.map_err(|_| Untrusted::Io)?,
    };
    check_marker(&marker, path)?;
    Ok(Some(marker))
}

/// The plain file at `path` with no other name, checked like a marker and open for reading, or
/// `None` when nothing is there. It shares reading and writing but never deleting, so while it's
/// open no one can rename or delete the file, and a later open by path, SQLite's included, reaches
/// the file this checked. Its parent must be held.
pub(crate) fn hold_plain(path: &Path) -> Result<Option<File>, Untrusted> {
    let file = match plain().open(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        opened => opened.map_err(|_| Untrusted::Io)?,
    };
    check_marker(&file, path)?;
    Ok(Some(file))
}

/// [`hold_plain`], making an empty file when nothing is there: the handle that creates it, or
/// the one that opens the file already there, is the one checked and returned.
pub(crate) fn hold_or_create_plain(path: &Path) -> Result<File, Untrusted> {
    let file = match plain().write(true).create_new(true).open(path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => plain().open(path),
        opened => opened,
    }
    .map_err(|_| Untrusted::Io)?;
    check_marker(&file, path)?;
    Ok(file)
}

/// Opens a path itself, never a link's target, for reading, sharing reading and writing but never
/// deleting. Asking to write only lets it create; the access stays read-only.
fn plain() -> std::fs::OpenOptions {
    let mut options = File::options();
    options
        .access_mode(FILE_READ_DATA | SYNCHRONIZE | READ_CONTROL | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    options
}

/// Deletes the marker [`marker`] opened, through its handle.
pub(crate) fn unmark(marker: File) -> Result<(), Untrusted> {
    delete_on_close(&marker)?;
    drop(marker);
    Ok(())
}

/// A marker must be a plain file with no other name, trusted like a held file.
pub(in crate::platform) fn check_marker(marker: &File, path: &Path) -> Result<(), Untrusted> {
    check(marker, path, Kind::File, &Trusted::new()?)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `info` is writable and the handle is open for the call.
    if unsafe { GetFileInformationByHandle(marker.as_raw_handle(), &raw mut info) } == 0 {
        return Err(Untrusted::Io);
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 || info.nNumberOfLinks != 1 {
        return Err(Untrusted::Unsafe);
    }
    Ok(())
}

/// Deletes `path` and everything in it, a missing one included. Each entry is opened without
/// following a reparse point, must be the object its path names, and is deleted through that
/// handle; who else may change it doesn't matter, as deleting it reaches nothing outside the tree.
/// A reparse point (a junction, a symbolic link or a placeholder) is deleted as the link itself and
/// never followed. A folder stays open, so no one can rename it, while what's in it is listed
/// through a second handle shown to be the same folder, and deleted. An entry whose path now
/// resolves elsewhere, because a folder above it became a junction, stops the deletion. Its parent
/// must be held.
pub(crate) fn remove_tree(path: &Path) -> Result<(), Untrusted> {
    match remove_entry(path) {
        Err(Untrusted::Missing) => Ok(()),
        removed => removed,
    }
}

fn remove_entry(path: &Path) -> Result<(), Untrusted> {
    let entry = open(path, Kind::Folder, DELETE)?;
    #[cfg(test)]
    opened(path, &entry);
    let attributes = attributes(&entry)?;
    if !same_final_path(&entry, path)? {
        return Err(Untrusted::Reparse);
    }
    // A reparse point is deleted as the link itself, through this handle; its target is never listed.
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 && attributes & FILE_ATTRIBUTE_DIRECTORY != 0
    {
        #[cfg(test)]
        paused(path);
        // It shares delete with `entry` alone, which shares it with no one.
        let listing = listing(
            &entry,
            path,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        )?;
        #[cfg(test)]
        opened(path, &listing);
        for name in names(&listing)? {
            match remove_entry(&path.join(name)) {
                Ok(()) | Err(Untrusted::Missing) => {}
                Err(error) => return Err(error),
            }
        }
    }
    delete_on_close(&entry)
}

/// Deletes what `entry` is open on, with DELETE, once its last handle closes.
fn delete_on_close(entry: &File) -> Result<(), Untrusted> {
    set_disposition(entry, Disposition::Legacy).map_err(|_| Untrusted::Io)
}

/// Deletes what `entry` is open on, with DELETE, once `entry` closes. With POSIX semantics its name
/// leaves the folder then even while another process, such as a virus scan, still has it open, so
/// the folder above can be deleted next. Only a volume or driver that refuses them gets the legacy
/// delete, whose name stays until the last handle closes. Model storage only: elsewhere a delete
/// stays unfinished while anyone still holds the file.
fn unlink_on_close(entry: &File) -> Result<(), Untrusted> {
    match set_disposition(entry, Disposition::Posix) {
        Err(error)
            if matches!(
                error.raw_os_error().map(i32::cast_unsigned),
                Some(ERROR_INVALID_FUNCTION | ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED)
            ) =>
        {
            set_disposition(entry, Disposition::Legacy)
        }
        set => set,
    }
    .map_err(|_| Untrusted::Io)
}

#[derive(Clone, Copy)]
enum Disposition {
    Posix,
    Legacy,
}

/// Marks what `entry` is open on for deletion, the way `disposition` names.
fn set_disposition(entry: &File, disposition: Disposition) -> io::Result<()> {
    let posix = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    };
    let legacy = FILE_DISPOSITION_INFO { DeleteFile: true };
    let (class, info, size) = match disposition {
        Disposition::Posix => (
            FileDispositionInfoEx,
            (&raw const posix).cast::<std::ffi::c_void>(),
            size_of_val(&posix),
        ),
        Disposition::Legacy => (
            FileDispositionInfo,
            (&raw const legacy).cast::<std::ffi::c_void>(),
            size_of_val(&legacy),
        ),
    };
    let size = u32::try_from(size).map_err(|_| io::ErrorKind::InvalidInput)?;
    // SAFETY: `info` points to the initialized record `class` takes, readable for `size` bytes,
    // and the handle is open for the call.
    let set = unsafe { SetFileInformationByHandle(entry.as_raw_handle(), class, info, size) };
    if set == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The folder at `path`, which `entry` holds, opened again to list it. The trailing separator
/// opens only a folder, and it must be the object `entry` holds, so nothing put at the name since
/// is listed.
fn listing(entry: &File, path: &Path, share: u32) -> Result<File, Untrusted> {
    let mut folder = path.as_os_str().to_owned();
    folder.push(r"\");
    let listing = File::options()
        .access_mode(FILE_LIST_DIRECTORY)
        .share_mode(share)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(folder)
        .map_err(|_| Untrusted::Io)?;
    if file_id(&listing)? != file_id(entry)? {
        return Err(Untrusted::Reparse);
    }
    Ok(listing)
}

/// The volume and file ID of what `opened` is open on.
pub(in crate::platform) fn file_id(opened: &File) -> Result<(u64, [u8; 16]), Untrusted> {
    let mut info = FILE_ID_INFO::default();
    let size = u32::try_from(size_of::<FILE_ID_INFO>()).map_err(|_| Untrusted::Io)?;
    // SAFETY: `info` is writable for `size` bytes and the handle is open for the call.
    let read = unsafe {
        GetFileInformationByHandleEx(
            opened.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size,
        )
    };
    if read == 0 {
        return Err(Untrusted::Io);
    }
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

/// The names in the folder open as `folder`, read through its handle.
fn names(folder: &File) -> Result<Vec<OsString>, Untrusted> {
    let mut buffer = vec![0_u64; 8 * 1024];
    let size = u32::try_from(buffer.len() * size_of::<u64>()).map_err(|_| Untrusted::Io)?;
    let mut names = Vec::new();
    let mut class = FileFullDirectoryRestartInfo;
    loop {
        // SAFETY: `buffer` is writable for `size` bytes and aligned for the records, and the
        // handle is open for the call.
        let read = unsafe {
            GetFileInformationByHandleEx(
                folder.as_raw_handle(),
                class,
                buffer.as_mut_ptr().cast(),
                size,
            )
        };
        if read == 0 {
            return match io::Error::last_os_error().raw_os_error() {
                Some(code) if code == ERROR_NO_MORE_FILES.cast_signed() => Ok(names),
                _ => Err(Untrusted::Io),
            };
        }
        class = FileFullDirectoryInfo;
        let bytes: Vec<u8> = buffer.iter().flat_map(|word| word.to_ne_bytes()).collect();
        let mut at = 0;
        loop {
            let field = |offset: usize| {
                bytes
                    .get(at + offset..at + offset + 4)
                    .and_then(|field| <[u8; 4]>::try_from(field).ok())
                    .and_then(|field| usize::try_from(u32::from_ne_bytes(field)).ok())
                    .ok_or(Untrusted::Io)
            };
            let next = field(0)?;
            let len = field(std::mem::offset_of!(FILE_FULL_DIR_INFO, FileNameLength))?;
            let start = at + std::mem::offset_of!(FILE_FULL_DIR_INFO, FileName);
            let units = bytes
                .get(start..start + len)
                .ok_or(Untrusted::Io)?
                .as_chunks::<2>()
                .0
                .iter()
                .map(|unit| u16::from_ne_bytes(*unit))
                .collect::<Vec<u16>>();
            let name = OsString::from_wide(&units);
            if name != "." && name != ".." {
                names.push(name);
            }
            if next == 0 {
                break;
            }
            at += next;
        }
    }
}

/// A hook the deletion walk runs once, when it has checked the folder at the path.
#[cfg(test)]
type Pause = (PathBuf, Box<dyn FnOnce() + Send>);

#[cfg(test)]
static PAUSES: std::sync::Mutex<Vec<Pause>> = std::sync::Mutex::new(Vec::new());

/// Runs `hook` once, when the deletion walk has checked the folder at `path` and before it lists
/// what's in it.
#[cfg(test)]
pub(crate) fn pause_after_check(path: PathBuf, hook: Box<dyn FnOnce() + Send>) {
    PAUSES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((path, hook));
}

#[cfg(test)]
pub(crate) fn paused(path: &Path) {
    let hook = {
        let mut pauses = PAUSES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let at = pauses.iter().position(|(paused, _)| paused == path);
        at.map(|at| pauses.swap_remove(at).1)
    };
    if let Some(hook) = hook {
        hook();
    }
}

/// Each handle the walks opened, with the access it was granted.
#[cfg(test)]
static OPENED: std::sync::Mutex<Vec<(PathBuf, u32)>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn opened(path: &Path, handle: &File) {
    use windows_sys::Wdk::Foundation::{NtQueryObject, ObjectBasicInformation};
    use windows_sys::Win32::System::WindowsProgramming::PUBLIC_OBJECT_BASIC_INFORMATION;
    let mut info = PUBLIC_OBJECT_BASIC_INFORMATION::default();
    let size = u32::try_from(size_of::<PUBLIC_OBJECT_BASIC_INFORMATION>()).expect("a small struct");
    // SAFETY: `info` is writable for `size` bytes and the handle is open for the call.
    let status = unsafe {
        NtQueryObject(
            handle.as_raw_handle(),
            ObjectBasicInformation,
            (&raw mut info).cast(),
            size,
            std::ptr::null_mut(),
        )
    };
    assert!(status >= 0, "the handle's access reads");
    OPENED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((path.to_owned(), info.GrantedAccess));
}

/// The access each handle the walks opened on `path` was granted, in order.
#[cfg(test)]
fn granted(path: &Path) -> Vec<u32> {
    OPENED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|(opened, _)| opened == path)
        .map(|&(_, access)| access)
        .collect()
}

/// This user's SID, for tests to expect.
#[cfg(test)]
pub(crate) fn this_user() -> String {
    user_sid().expect("this user's SID")
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::path::PathBuf;

    use super::{
        DELETE, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, Kind, READ_CONTROL, Untrusted, granted,
    };
    use crate::scratch::Scratch;
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;

    /// What reading an entry's attributes and security needs. Opening by name always adds
    /// SYNCHRONIZE and read-attributes.
    const LOOK: u32 = READ_CONTROL | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    /// What listing a folder needs.
    const LIST: u32 = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    /// An `AppContainer` capability's SID, as a browser's sandbox has.
    const SANDBOX: &str = "S-1-15-3-1024-1-2-3-4-5-6-7-8";

    /// An owner-only tree under a trusted root; other accounts may change the temp folder.
    fn scratch(name: &str) -> (Scratch, PathBuf) {
        let scratch = Scratch::under(&super::local_app_data().expect("local app data"), name);
        let root = scratch.join("owner-only");
        drop(super::owner_only_dir(&root).expect("an owner-only folder"));
        fs::write(root.join("file"), b"contents").expect("a file");
        fs::create_dir(root.join("folder")).expect("a folder");
        (scratch, root)
    }

    #[test]
    fn the_delete_reads_no_file_data_and_lists_only_a_folder() {
        let (_scratch, root) = scratch("delete");
        super::remove_tree(&root).expect("deleted");
        assert!(!root.exists(), "the tree is gone");
        assert_eq!(granted(&root), [LOOK | DELETE, LIST]);
        assert_eq!(granted(&root.join("file")), [LOOK | DELETE]);
        assert_eq!(granted(&root.join("folder")), [LOOK | DELETE, LIST]);
    }

    /// A browser's cache file grants its sandbox (an `AppContainer` capability) Modify.
    #[test]
    fn a_tree_holding_a_file_a_sandbox_may_change_is_deleted() {
        let (_scratch, root) = scratch("delete-sandboxed");
        let cache = root.join("folder").join("cache");
        fs::write(&cache, b"cache").expect("a file");
        super::set_dacl(&cache, |user| {
            format!("D:P(A;;FA;;;{user})(A;;0x1301bf;;;{SANDBOX})")
        });
        super::remove_tree(&root).expect("deleted");
        assert!(!root.exists(), "the tree is gone");
    }

    #[test]
    fn a_link_in_the_tree_is_deleted_and_its_target_kept() {
        let (scratch, root) = scratch("delete-link");
        let outside = scratch.join("outside");
        fs::create_dir(&outside).expect("outside");
        fs::write(outside.join("kept.txt"), b"kept").expect("a file outside");
        let link = root.join("folder").join("link");
        fs::create_dir(&link).expect("an empty folder");
        crate::platform::sherpa::tests::set_junction(&link, &outside).expect("a junction");
        super::remove_tree(&root).expect("deleted");
        assert!(!root.exists(), "the tree is gone");
        assert_eq!(
            fs::read(outside.join("kept.txt")).expect("still there"),
            b"kept"
        );
    }

    /// A folder made a junction between two entries' deletes takes the walk outside the tree; the
    /// final-path check refuses what the junction reaches.
    #[test]
    fn an_entry_reached_through_a_junction_is_refused_and_kept() {
        let (scratch, root) = scratch("delete-through-junction");
        let outside = scratch.join("outside");
        fs::create_dir(&outside).expect("outside");
        fs::write(outside.join("kept.txt"), b"kept").expect("a file outside");
        let link = root.join("link");
        fs::create_dir(&link).expect("an empty folder");
        crate::platform::sherpa::tests::set_junction(&link, &outside).expect("a junction");
        assert_eq!(
            super::remove_tree(&link.join("kept.txt")),
            Err(Untrusted::Reparse)
        );
        assert_eq!(
            fs::read(outside.join("kept.txt")).expect("still there"),
            b"kept"
        );
    }

    /// Outside model storage, a delete stays unfinished while anyone still holds a file.
    #[test]
    fn a_tree_stays_while_another_handle_reads_a_file() {
        let (_scratch, root) = scratch("delete-held");
        let reader = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(root.join("file"))
            .expect("a reader");
        assert_eq!(super::remove_tree(&root), Err(Untrusted::Io));
        assert!(root.exists(), "the folder stays while the file is held");
        drop(reader);
        super::remove_tree(&root).expect("deleted once the reader closes");
        assert!(!root.exists(), "the tree is gone");
    }

    #[test]
    fn a_folder_swapped_after_its_check_is_never_listed() {
        let (_scratch, root) = scratch("swap");
        let folder = root.join("folder");
        let entry = super::open(&folder, Kind::Folder, 0).expect("the folder opens");
        fs::rename(&folder, root.join("moved")).expect("moved while open for its attributes");
        fs::create_dir(&folder).expect("another folder at its name");
        let listed = |entry| super::listing(entry, &folder, FILE_SHARE_READ).err();
        assert_eq!(listed(&entry), Some(Untrusted::Reparse));
        fs::remove_dir(&folder).expect("that folder removed");
        fs::write(&folder, b"contents").expect("a file at its name");
        assert_eq!(
            listed(&entry),
            Some(Untrusted::Io),
            "a file never opens to be listed"
        );
    }

    #[test]
    fn the_default_local_app_data_chain_passes_the_existing_boundary() {
        let (_scratch, root) = scratch("local-app-data-chain");
        let roaming_profile = root.join("Profile");
        let local = roaming_profile.join("AppData").join("Local");
        fs::create_dir_all(&local).expect("ordinary profile chain");
        super::models::validate_model_path(&local).expect("ordinary local profile drive");

        let moved = root.join("Moved");
        let held = super::hold_chain(&local).expect("ordinary local application data");
        assert!(
            fs::rename(&roaming_profile, &moved).is_err(),
            "a held ancestor cannot move"
        );
        assert!(
            local.is_dir(),
            "a refused move preserves the original chain"
        );
        assert!(!moved.exists());
        drop(held);
        fs::rename(&roaming_profile, &moved).expect("releasing the chain allows the move");
        assert!(moved.join("AppData").join("Local").is_dir());
    }
}
