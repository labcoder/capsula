//! File operations the store needs with guarantees std doesn't give.

use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;

use windows_sys::Win32::Foundation::{ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};

/// Moves `from` over `to` and returns only once the move is on disk. Unlike `std::fs::rename`,
/// it never falls back to replacing a file another process still has open.
///
/// # Errors
/// Fails when either file is held or the move fails.
pub fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    move_file(from, to, MOVEFILE_REPLACE_EXISTING)
}

/// Moves a flushed sibling into an empty destination without replacement or a copy fallback.
pub(in crate::platform) fn publish_file(from: &Path, to: &Path) -> io::Result<()> {
    move_file(from, to, 0)
}

fn move_file(from: &Path, to: &Path, flags: u32) -> io::Result<()> {
    let from = wide(from);
    let to = wide(to);
    // SAFETY: both paths are NUL-terminated and outlive the call.
    let moved = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags | MOVEFILE_WRITE_THROUGH) };
    if moved == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Bytes this user may still write on the volume holding `dir`.
///
/// # Errors
/// Fails when the volume can't be queried.
pub fn free_space(dir: &Path) -> io::Result<u64> {
    let dir = wide(dir);
    let mut free = 0;
    // SAFETY: `dir` is NUL-terminated and outlives the call; `free` is a writable u64 and the
    // totals aren't asked for.
    let queried = unsafe {
        GetDiskFreeSpaceExW(
            dir.as_ptr(),
            &raw mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if queried == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(free)
}

/// [`free_space`] of `dir`, the held model folder's path: Windows' held handles already deny
/// renaming it.
///
/// # Errors
/// As [`free_space`].
pub fn model_free_space(dir: &Path, _: &File) -> io::Result<u64> {
    free_space(dir)
}

/// Whether a hard link failed because the volume has none, as on FAT and some network shares.
#[must_use]
pub fn links_unsupported(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        [ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED]
            .iter()
            .any(|unsupported| unsupported.cast_signed() == code)
    })
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}
