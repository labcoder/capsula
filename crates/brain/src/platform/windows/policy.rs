//! The system values a Claude Code child's environment needs, read from the OS rather than the
//! brain's own environment.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};

use windows_sys::Win32::System::SystemInformation::{
    GetSystemDirectoryW, GetSystemWindowsDirectoryW,
};

/// `SystemRoot`, `SystemDrive` and `PATH` (the system folder, then the Windows folder), from the
/// OS. Claude Code starts `where.exe` and `reg.exe`, which live there.
///
/// # Errors
/// When the OS doesn't give the folders, or the Windows folder has no drive letter.
pub fn system_env() -> io::Result<Vec<(OsString, OsString)>> {
    // SAFETY: `buf` holds `len` writable units for the duration of each call.
    let windows = folder(|buf, len| unsafe { GetSystemWindowsDirectoryW(buf, len) })?;
    // SAFETY: as above.
    let system = folder(|buf, len| unsafe { GetSystemDirectoryW(buf, len) })?;
    let units: Vec<u16> = windows.encode_wide().collect();
    let drive = match units.as_slice() {
        [letter, colon, ..]
            if *colon == u16::from(b':')
                && u8::try_from(*letter).is_ok_and(|byte| byte.is_ascii_alphabetic()) =>
        {
            OsString::from_wide(&units[..2])
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the Windows folder has no drive letter",
            ));
        }
    };
    let mut path = system;
    path.push(";");
    path.push(&windows);
    Ok(vec![
        ("SystemRoot".into(), windows),
        ("SystemDrive".into(), drive),
        ("PATH".into(), path),
    ])
}

/// Calls `read` with a growing buffer until the folder fits.
fn folder(read: impl Fn(*mut u16, u32) -> u32) -> io::Result<OsString> {
    let mut buf = vec![0_u16; 261];
    loop {
        let len =
            u32::try_from(buf.len()).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
        let wrote = usize::try_from(read(buf.as_mut_ptr(), len))
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
        if wrote == 0 {
            return Err(io::Error::last_os_error());
        }
        if wrote < buf.len() {
            buf.truncate(wrote);
            return Ok(OsString::from_wide(&buf));
        }
        buf.resize(wrote, 0);
    }
}
