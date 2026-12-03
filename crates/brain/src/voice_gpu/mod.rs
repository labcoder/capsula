//! The GPU voice's worker process. LFM3-Audio runs only in `kumochid --voice`, on Windows x64,
//! under the shared supervisor in a job of its own that runs one process, so a native exception,
//! abort, crash or hang costs that worker and never the brain. See `docs/development/voice.md`,
//! "The GPU voice worker".

#[cfg_attr(
    not(any(test, all(windows, target_arch = "x86_64"))),
    expect(dead_code, reason = "only the Windows x64 worker loads the voice")
)]
pub(crate) mod memory;
mod numbers;
pub(crate) mod supervisor;
pub(crate) mod text;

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

/// Dev builds only: `cargo xtask live voice-fetch`. Fetches the pinned natives archive once,
/// through the production downloader, into a folder of its own in the data folder, then deletes
/// the folder. Returns 0 when the archive and every native matched its pin, 20 when the folder or
/// the runtime can't be made, and 30 and up for the download's error.
#[cfg(debug_assertions)]
#[must_use]
pub fn fetch_check() -> u8 {
    use crate::voice::download::{DownloadError, Downloader, FetchPhase, Progress};

    let Some(models) = platform::data_dir().map(|data| data.join("voice-fetch-check")) else {
        return 20;
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 20;
    };
    let (progress, _) = tokio::sync::watch::channel(Progress {
        phase: FetchPhase::Downloading,
        done: 0,
        total: 0,
    });
    let (_cancel, cancelled) = tokio::sync::watch::channel(false);
    let fetched = runtime.block_on(async {
        Downloader::new(models.clone())?
            .fetch_natives(&progress, &cancelled)
            .await
    });
    let removed = std::fs::remove_dir_all(&models);
    match fetched {
        Ok(()) if removed.is_ok() => 0,
        Ok(()) => 20,
        Err(DownloadError::UnsupportedPlatform) => 30,
        Err(DownloadError::NoSpace { .. }) => 31,
        Err(DownloadError::Refused) => 32,
        Err(DownloadError::Size) => 33,
        Err(DownloadError::Hash) => 34,
        Err(DownloadError::Timeout) => 35,
        Err(DownloadError::Transport) => 36,
        Err(DownloadError::Io) => 37,
        Err(DownloadError::Cancelled) => 38,
        Err(DownloadError::ModelPath) => 39,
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
