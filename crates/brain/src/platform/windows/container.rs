//! The GPU voice worker's `AppContainer`: a per-user profile with no capabilities, so the OS refuses
//! every connection the worker makes, loopback and name lookups included. The profile's folder is
//! the worker's `LOCALAPPDATA`, `TEMP` and `TMP`; deleting the profile deletes it.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW,
    NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT, SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID,
    TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile,
    DeriveAppContainerSidFromAppContainerName, GetAppContainerFolderPath,
};
use windows_sys::Win32::Security::{
    ACE_FLAGS, ACL, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, FreeSid, GetLengthSid,
    GetTokenInformation, NO_INHERITANCE, OBJECT_INHERIT_ACE, PSECURITY_DESCRIPTOR, PSID,
    TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TokenCapabilities, TokenIsAppContainer,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_EXECUTE, FILE_GENERIC_READ};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::core::{HRESULT, PWSTR};

use super::remove_tree;

/// `HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS)`.
const ALREADY_EXISTS: HRESULT = 0x8007_00B7_u32.cast_signed();
/// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)`: a missing profile has no folder.
const NOT_FOUND: HRESULT = 0x8007_0002_u32.cast_signed();
/// What the container may do with what it's granted: read and run it, never change it.
pub(crate) const GRANTED: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;

/// An `AppContainer` profile: its SID and its own folder.
pub struct Container {
    sid: Vec<u8>,
    folder: PathBuf,
}

impl Container {
    /// Creates the profile `name` with no capabilities, or opens it when it already exists.
    ///
    /// # Errors
    /// Returns the OS's refusal.
    pub fn open(name: &str) -> io::Result<Self> {
        let name = wide(OsStr::new(name));
        let mut sid: PSID = null_mut();
        // SAFETY: `name` is NUL-terminated, no capabilities are passed, and `sid` is writable.
        let created = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                name.as_ptr(),
                name.as_ptr(),
                null(),
                0,
                &raw mut sid,
            )
        };
        if created == ALREADY_EXISTS {
            // SAFETY: as above.
            ok(unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &raw mut sid) })?;
        } else {
            ok(created)?;
        }
        let sid = copied_sid(&OwnedSid(sid))?;
        let folder = folder(&sid)?;
        Ok(Self { sid, folder })
    }

    /// Deletes the profile `name` and its folder; a missing profile is already deleted. What the
    /// container left in its folder goes first, each entry through [`remove_tree`], which deletes a
    /// junction or link as itself and never follows it, so the profile's own delete finds nothing
    /// that reaches outside the folder. A folder that can't be emptied keeps the profile.
    ///
    /// # Errors
    /// Returns the OS's refusal, or `Other` when the folder couldn't be emptied.
    pub fn delete(name: &str) -> io::Result<()> {
        let name = wide(OsStr::new(name));
        let mut sid: PSID = null_mut();
        // SAFETY: `name` is NUL-terminated and `sid` is writable.
        ok(unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &raw mut sid) })?;
        match folder(&copied_sid(&OwnedSid(sid))?) {
            Ok(folder) => empty(&folder)?,
            Err(error) if error.raw_os_error() == Some(NOT_FOUND) => {}
            Err(error) => return Err(error),
        }
        // SAFETY: `name` is NUL-terminated.
        ok(unsafe { DeleteAppContainerProfile(name.as_ptr()) })
    }

    /// Whether this process runs in an `AppContainer` with no capabilities.
    #[must_use]
    pub fn holds_this_process() -> bool {
        let mut token: HANDLE = null_mut();
        // SAFETY: the pseudo handle needs no closing.
        let process = unsafe { GetCurrentProcess() };
        // SAFETY: `process` is this process's pseudo handle and `token` is writable.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) } == 0 {
            return false;
        }
        let contained = first_word(token, TokenIsAppContainer) == Some(1)
            && first_word(token, TokenCapabilities) == Some(0);
        // SAFETY: `token` was opened above and is closed once.
        unsafe { CloseHandle(token) };
        contained
    }

    /// The profile's own folder.
    #[must_use]
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The SID, valid while `self` is.
    pub(crate) fn sid(&self) -> PSID {
        self.sid.as_ptr().cast_mut().cast()
    }

    /// Lets the container read and run the file `path`.
    ///
    /// # Errors
    /// Returns the OS's refusal to read or set `path`'s DACL, or `PermissionDenied` when it has
    /// none.
    pub fn grant_file(&self, path: &Path) -> io::Result<()> {
        self.grant(path, NO_INHERITANCE)
    }

    /// Lets the container read and run the folder `path` and everything it holds or will hold.
    ///
    /// # Errors
    /// As [`Container::grant_file`].
    pub fn grant_folder(&self, path: &Path) -> io::Result<()> {
        self.grant(path, CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE)
    }

    fn grant(&self, path: &Path, inheritance: ACE_FLAGS) -> io::Result<()> {
        let name = wide(path.as_os_str());
        let mut dacl: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `name` is NUL-terminated; `dacl` points into `descriptor`, freed below.
        let read = unsafe {
            GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &raw mut dacl,
                null_mut(),
                &raw mut descriptor,
            )
        };
        win32(read)?;
        if dacl.is_null() {
            // SAFETY: `descriptor` came from GetNamedSecurityInfoW and isn't used again.
            unsafe { LocalFree(descriptor) };
            // No DACL lets everyone in; one holding only this entry would shut everyone else out.
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let access = EXPLICIT_ACCESS_W {
            grfAccessPermissions: GRANTED,
            grfAccessMode: GRANT_ACCESS,
            grfInheritance: inheritance,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: null_mut(),
                MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                ptstrName: self.sid().cast(),
            },
        };
        let mut merged: *mut ACL = null_mut();
        // SAFETY: one entry naming a SID `self` keeps alive; `dacl` is the current DACL.
        let set = unsafe { SetEntriesInAclW(1, &raw const access, dacl, &raw mut merged) };
        // SAFETY: `descriptor` came from GetNamedSecurityInfoW and `dacl` isn't used again.
        unsafe { LocalFree(descriptor) };
        win32(set)?;
        // SAFETY: `name` is NUL-terminated and `merged` is the ACL just built.
        let applied = unsafe {
            SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                merged,
                null(),
            )
        };
        // SAFETY: `merged` came from SetEntriesInAclW and isn't used again.
        unsafe { LocalFree(merged.cast()) };
        win32(applied)
    }
}

/// Prints neither the SID nor the folder, whose path names the user.
impl std::fmt::Debug for Container {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Container").finish_non_exhaustive()
    }
}

/// Deletes everything in `folder`, a missing one included, and keeps the folder. The container
/// can't rename the folder itself, and [`remove_tree`] refuses an entry whose path resolves
/// elsewhere.
fn empty(folder: &Path) -> io::Result<()> {
    let entries = match std::fs::read_dir(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        remove_tree(&entry?.path())
            .map_err(|_| io::Error::other("the profile's folder couldn't be emptied"))?;
    }
    Ok(())
}

/// The first 32 bits of `token`'s information `class`: a flag or a group count. `None` when it
/// doesn't fit 32 bytes, as a capability list with any entry doesn't.
fn first_word(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Option<u32> {
    let mut buffer = [0_u64; 4];
    let mut len = 0;
    // SAFETY: `buffer` is writable for the 32 bytes passed and `token` is open for queries.
    let read =
        unsafe { GetTokenInformation(token, class, buffer.as_mut_ptr().cast(), 32, &raw mut len) };
    (read != 0).then(|| u32::try_from(buffer[0] & u64::from(u32::MAX)).unwrap_or(u32::MAX))
}

/// The bytes of the SID `owned` holds.
fn copied_sid(owned: &OwnedSid) -> io::Result<Vec<u8>> {
    // SAFETY: `owned` holds the valid SID the OS returned.
    let len = unsafe { GetLengthSid(owned.0) };
    let len = usize::try_from(len).map_err(|_| io::ErrorKind::InvalidData)?;
    // SAFETY: a valid SID spans `GetLengthSid` bytes, read before `owned` frees them.
    Ok(unsafe { std::slice::from_raw_parts(owned.0.cast::<u8>(), len) }.to_vec())
}

/// A SID the OS allocated, freed with `FreeSid`.
struct OwnedSid(PSID);

impl Drop for OwnedSid {
    fn drop(&mut self) {
        // SAFETY: the profile functions document `FreeSid` as the SID's release; it runs once.
        unsafe { FreeSid(self.0) };
    }
}

/// The folder of the profile with `sid`.
fn folder(sid: &[u8]) -> io::Result<PathBuf> {
    let mut text: PWSTR = null_mut();
    // SAFETY: `sid` holds a valid SID and `text` is writable; it's freed with LocalFree below.
    if unsafe { ConvertSidToStringSidW(sid.as_ptr().cast_mut().cast(), &raw mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut path: PWSTR = null_mut();
    // SAFETY: `text` is the NUL-terminated SID string and `path` is writable.
    let found = unsafe { GetAppContainerFolderPath(text, &raw mut path) };
    // SAFETY: `text` came from ConvertSidToStringSidW and isn't used again.
    unsafe { LocalFree(text.cast()) };
    ok(found)?;
    // SAFETY: the OS returned a NUL-terminated path, freed with CoTaskMemFree once copied.
    let folder = unsafe { copied(path) };
    // SAFETY: `path` came from GetAppContainerFolderPath and isn't used again.
    unsafe { CoTaskMemFree(path.cast()) };
    Ok(folder.into())
}

/// Copies the NUL-terminated UTF-16 text at `text`.
///
/// # Safety
/// `text` points to UTF-16 units ending in a NUL.
unsafe fn copied(text: *const u16) -> OsString {
    let mut len = 0;
    loop {
        // SAFETY: every unit up to and including the NUL is in the same allocation.
        let unit = unsafe { text.add(len) };
        // SAFETY: as above, and readable.
        if unsafe { *unit } == 0 {
            break;
        }
        len += 1;
    }
    // SAFETY: the `len` units before the NUL are readable.
    OsString::from_wide(unsafe { std::slice::from_raw_parts(text, len) })
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

fn ok(result: HRESULT) -> io::Result<()> {
    if result < 0 {
        return Err(io::Error::from_raw_os_error(result));
    }
    Ok(())
}

fn win32(status: u32) -> io::Result<()> {
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status.cast_signed()));
    }
    Ok(())
}

#[cfg(test)]
#[path = "container/tests.rs"]
mod tests;
