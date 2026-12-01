//! Verify-and-hold for the pinned natives, before anything loads.

use std::fmt::Write as _;
use std::io::Read as _;
use std::path::Path;

use kumochi_protocol::voice::NativeFile;
use sha2::{Digest as _, Sha256};

use super::LlamaError;
use crate::platform::{ModelFiles, Untrusted};

/// The pinned libraries, checked and held in their folder. Nothing can write, delete or rename
/// them, or rename a folder above them, until this drops.
pub(crate) struct Verified {
    _files: ModelFiles,
}

impl std::fmt::Debug for Verified {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Verified").finish_non_exhaustive()
    }
}

/// Holds every one of `pins` in `dir` and checks each through its held handle for its size and
/// SHA-256, then refuses if `dir` holds any other `*.dll`. The pins import four libraries that
/// aren't pinned (`MSVCP140.dll`, `VCRUNTIME140.dll`, `VCRUNTIME140_1.dll` and `vulkan-1.dll`), and
/// a file named like one of them beside the pins must never be taken for the system's.
pub(crate) fn verify(dir: &Path, pins: &[NativeFile]) -> Result<Verified, LlamaError> {
    let names = pins.iter().map(|pin| pin.name).collect::<Vec<_>>();
    let mut held = ModelFiles::open(dir, &names).map_err(|error| match error {
        Untrusted::Missing => LlamaError::Missing,
        Untrusted::Reparse | Untrusted::Unsafe => LlamaError::Path,
        Untrusted::Io => LlamaError::Io,
    })?;
    for (file, pin) in held.files.iter_mut().zip(pins) {
        if file.metadata().map_err(|_| LlamaError::Io)?.len() != pin.bytes {
            return Err(LlamaError::Pin);
        }
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 1 << 16];
        loop {
            match file.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => hash.update(&buffer[..count]),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(LlamaError::Io),
            }
        }
        let mut hex = String::with_capacity(64);
        for byte in hash.finalize() {
            write!(hex, "{byte:02x}").map_err(|_| LlamaError::Io)?;
        }
        if hex != pin.sha256 {
            return Err(LlamaError::Pin);
        }
    }
    for entry in std::fs::read_dir(dir).map_err(|_| LlamaError::Io)? {
        let name = entry.map_err(|_| LlamaError::Io)?.file_name();
        let library = Path::new(&name)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("dll"));
        let name = name.to_string_lossy().to_ascii_lowercase();
        if library && !names.contains(&name.as_str()) {
            return Err(LlamaError::Extra);
        }
    }
    Ok(Verified { _files: held })
}
