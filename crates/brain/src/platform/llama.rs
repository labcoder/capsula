//! The GPU voice's pinned llama.cpp natives (see `docs/development/voice-natives.md`, "The
//! loader"). Every library is checked against its pin and held before anything loads, and the
//! loader refuses a folder holding any other library. The GPU voice worker is its only caller.

#[cfg(all(windows, target_arch = "x86_64"))]
#[expect(unsafe_code, reason = "loads and calls the pinned llama.cpp natives")]
mod native;
#[cfg(test)]
mod tests;
#[cfg(all(windows, target_arch = "x86_64"))]
mod verify;
#[cfg(all(windows, target_arch = "x86_64"))]
#[expect(
    unsafe_code,
    reason = "loads and frees the GPU voice's model through the natives"
)]
mod voice;

use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) use native::Natives;
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) use verify::{Verified, Weights, verify, verify_weights};
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) use voice::Voice;

/// The prefixes of the environment variables llama.cpp, ggml, OpenMP and the Vulkan loader read.
/// `INTEL_` and `VK_` name libraries that libomp's ITT loader and vulkan-1 load. [`load`] refuses
/// while any is set; the worker will start from an allow-listed environment.
pub(crate) const ENVIRONMENT: [&str; 9] = [
    "GGML_", "LLAMA_", "MTMD_", "GGUF_", "KMP_", "OMP_", "LIBOMP_", "INTEL_", "VK_",
];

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

/// What a load gives on this platform.
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) type Loaded = Natives;
/// Only Windows on x64 runs the GPU voice.
#[cfg(not(all(windows, target_arch = "x86_64")))]
pub(crate) type Loaded = std::convert::Infallible;

/// Loads the GPU voice's pinned natives from `dir`, once per process: any later call is
/// [`LlamaError::Again`], so a failure stays failed. `dir` must be absolute, in the form the Known
/// Folder gives it, since the loader's module paths are compared with it as text.
pub(crate) fn load(dir: &Path) -> Result<Loaded, LlamaError> {
    load_once(&ATTEMPTED, std::env::vars_os().map(|(name, _)| name), dir)
}

/// [`load`] with its flag and environment passed in. In order, stopping at the first failure: the
/// attempt is used up, the environment `names` are checked, then [`verify`] and the Windows loader.
fn load_once(
    attempted: &AtomicBool,
    names: impl Iterator<Item = OsString>,
    dir: &Path,
) -> Result<Loaded, LlamaError> {
    if attempted.swap(true, Ordering::SeqCst) {
        return Err(LlamaError::Again);
    }
    check_environment(names)?;
    load_checked(dir)
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn load_checked(dir: &Path) -> Result<Natives, LlamaError> {
    let pins = kumochi_protocol::voice::GPU_NATIVE_FILES;
    let verified = verify(dir, pins)?;
    native::load(dir, pins, verified)
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
fn load_checked(_dir: &Path) -> Result<std::convert::Infallible, LlamaError> {
    Err(LlamaError::Unsupported)
}
