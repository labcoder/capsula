//! The GPU voice's worker process. LFM3-Audio runs only in `kumochid --voice`, on Windows x64,
//! under the shared supervisor in a job of its own that runs one process, so a native exception,
//! abort, crash or hang costs that worker and never the brain. See `docs/development/voice.md`,
//! "The GPU voice worker".

#[cfg_attr(
    not(any(test, all(windows, target_arch = "x86_64"))),
    expect(dead_code, reason = "only the Windows x64 worker loads the voice")
)]
mod memory;
mod supervisor;
#[cfg(windows)]
mod worker;

use kumochi_protocol::frame::FrameError;

use crate::platform::{self, Mode};

pub use crate::platform::voice_wire::{GpuVoiceError, LoadFailure, Ready};
pub use supervisor::{DEADLINES, Deadlines, GpuVoiceHandle, GpuVoiceSupervisor};

/// Serves stdin/stdout after the caller initializes content-free logging.
///
/// # Errors
/// Returns an unsupported-runtime, framing or transport failure, never request contents.
pub fn serve() -> Result<(), FrameError> {
    platform::require_mode(Mode::Detached)?;
    #[cfg(windows)]
    let served = worker::serve();
    #[cfg(not(windows))]
    let served = Err(std::io::Error::from(std::io::ErrorKind::Unsupported).into());
    served
}
