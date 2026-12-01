//! The GPU voice's pinned llama.cpp natives (see `docs/development/voice-natives.md`, "The
//! loader"). Every library is checked against its pin and held before anything loads, and the
//! loader refuses a folder holding any other library. Nothing calls it until the voice worker does.

#[cfg(all(windows, target_arch = "x86_64"))]
#[expect(unsafe_code, reason = "loads and calls the pinned llama.cpp natives")]
mod native;
#[cfg(test)]
mod tests;
#[cfg(all(windows, target_arch = "x86_64"))]
mod verify;

use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) use native::Natives;
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) use verify::{Verified, verify};

/// The prefixes of the environment variables llama.cpp, ggml and OpenMP read. The worker's spawn
/// removes every one, and [`load`] refuses while any is set.
pub(crate) const ENVIRONMENT: [&str; 6] = ["GGML_", "LLAMA_", "MTMD_", "GGUF_", "KMP_", "OMP_"];

static ATTEMPTED: AtomicBool = AtomicBool::new(false);

/// Why the natives didn't load. It names a kind only, never a path, name or value.
#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LlamaError {
    #[error("the GPU voice's natives are unsupported on this platform")]
    #[cfg_attr(
        all(test, windows, target_arch = "x86_64"),
        expect(dead_code, reason = "only other platforms are unsupported")
    )]
    Unsupported,
    #[error("a load was already attempted in this process")]
    Again,
    #[error("a llama.cpp environment variable is set")]
    Environment,
    #[error("a native library is missing")]
    Missing,
    #[error("a native library doesn't match its pin")]
    Pin,
    #[error("the natives folder holds a library that isn't pinned")]
    Extra,
    #[error("the natives folder or a library in it is unsafe")]
    Path,
    #[error("the natives couldn't be read")]
    Io,
    #[error("a pinned library is already loaded from another folder")]
    Conflict,
    #[error("a system library the natives need is missing")]
    Dependency,
    #[error("a native library failed to load")]
    Load,
    #[error("a native library lacks an export")]
    Symbol,
    #[error("a native structure doesn't match its mirror")]
    Layout,
    #[error("no CPU variant runs on this processor")]
    NoCpu,
    #[error("a backend didn't register")]
    Register,
}

/// Refuses when any of the variable `names` starts with a prefix in [`ENVIRONMENT`].
fn check_environment(mut names: impl Iterator<Item = OsString>) -> Result<(), LlamaError> {
    let set = names.any(|name| {
        let name = name.to_string_lossy().to_ascii_uppercase();
        ENVIRONMENT.iter().any(|prefix| name.starts_with(prefix))
    });
    if set {
        return Err(LlamaError::Environment);
    }
    Ok(())
}

/// Loads the GPU voice's pinned natives from `dir`, once per process: any later call is
/// [`LlamaError::Again`], so a failure stays failed. In order, stopping at the first failure: the
/// environment, [`verify`], then the Windows loader.
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) fn load(dir: &Path) -> Result<Natives, LlamaError> {
    if ATTEMPTED.swap(true, Ordering::SeqCst) {
        return Err(LlamaError::Again);
    }
    check_environment(std::env::vars_os().map(|(name, _)| name))?;
    let pins = kumochi_protocol::voice::GPU_NATIVE_FILES;
    let verified = verify(dir, pins)?;
    native::load(dir, pins, verified)
}

/// Only Windows on x64 runs the GPU voice.
#[cfg(not(all(windows, target_arch = "x86_64")))]
pub(crate) fn load(_dir: &Path) -> Result<std::convert::Infallible, LlamaError> {
    if ATTEMPTED.swap(true, Ordering::SeqCst) {
        return Err(LlamaError::Again);
    }
    check_environment(std::env::vars_os().map(|(name, _)| name))?;
    Err(LlamaError::Unsupported)
}
