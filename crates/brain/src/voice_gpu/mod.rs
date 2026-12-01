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

use kumochi_protocol::frame::FrameError;

use crate::platform::{self, Mode};

pub use crate::platform::voice_wire::{
    End, GpuVoiceError, Lang, LoadFailure, MAX_PCM_BYTES, MAX_SEGMENT_SECONDS, MAX_TEXT_BYTES,
    Ready, SpeakFailure,
};
pub use supervisor::{DEADLINES, Deadlines, GpuVoiceHandle, GpuVoiceSupervisor, Speech, Spoken};

/// Serves stdin/stdout after the caller initializes content-free logging.
///
/// # Errors
/// Returns an unsupported-runtime, framing or transport failure, never request contents.
pub fn serve() -> Result<(), FrameError> {
    platform::require_mode(Mode::Detached)?;
    platform::serve_voice()
}
