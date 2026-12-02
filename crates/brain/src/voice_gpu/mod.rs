//! The GPU voice's worker process. LFM3-Audio runs only in `kumochid --voice`, on Windows x64,
//! under the shared supervisor in a job of its own that runs one process, so a native exception,
//! abort, crash or hang costs that worker and never the brain. See `docs/development/voice.md`,
//! "The GPU voice worker".

#[cfg_attr(
    not(any(test, all(windows, target_arch = "x86_64"))),
    expect(dead_code, reason = "only the Windows x64 worker loads the voice")
)]
pub(crate) mod memory;
pub(crate) mod supervisor;

use std::io;

use kumochi_protocol::constants::{VOICE_CONTAINER, VOICE_LOG};
use kumochi_protocol::frame::FrameError;

use crate::platform::{self, Container, Mode};

pub use crate::platform::voice_wire::{
    End, GpuVoiceError, Lang, LoadFailure, MAX_PCM_BYTES, MAX_SEGMENT_SECONDS, MAX_TEXT_BYTES,
    Ready, SpeakFailure,
};
pub use supervisor::{DEADLINES, Deadlines, GpuVoiceHandle, GpuVoiceSupervisor, Speech, Spoken};

/// Deletes the worker's container profile, and with it the shader cache in its folder, once the
/// GPU part is gone. It blocks.
pub(crate) fn forget_container() {
    if let Err(error) = Container::delete(VOICE_CONTAINER) {
        tracing::warn!(kind = ?error.kind(), "the GPU voice's container wasn't deleted");
    }
}

/// Serves stdin/stdout in the worker's container, with content-free logging in its folder. Outside
/// an `AppContainer` with no capabilities it refuses, before logging or anything native.
///
/// # Errors
/// Returns an unsupported-runtime failure, `PermissionDenied` outside a container, or a logging,
/// framing or transport failure, never request contents.
pub fn serve() -> Result<(), FrameError> {
    platform::require_mode(Mode::Detached)?;
    if !Container::holds_this_process() {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
    }
    crate::logging::init_contained(VOICE_LOG).map_err(io::Error::other)?;
    platform::serve_voice()
}
