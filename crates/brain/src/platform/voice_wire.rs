//! The GPU voice worker's messages, shared by the brain and `kumochid --voice`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::supervise::WorkerLost;

/// Why the GPU voice didn't load. A kind only: no native text, path or value crosses it.
#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoadFailure {
    /// Only Windows on x64 runs the GPU voice.
    #[error("the GPU voice is unsupported here")]
    Unsupported,
    /// The worker isn't in a job that lets it run alone, so it won't load native code.
    #[error("the voice worker isn't confined to one process")]
    Unconfined,
    /// The pinned natives didn't verify or load; the worker's log names the kind.
    #[error("the GPU voice's natives didn't load")]
    Natives,
    /// ggml reports no discrete GPU.
    #[error("no discrete GPU is reported")]
    NoGpu,
    /// A weight file is missing, unreadable or on an unsafe path.
    #[error("a weight file is missing or its path is unsafe")]
    WeightPath,
    /// A weight file doesn't match its pin.
    #[error("a weight file doesn't match its pin")]
    WeightPin,
    /// The backbone didn't load.
    #[error("the backbone didn't load")]
    Model,
    /// The audio projector didn't load, or it isn't LFM3-Audio's.
    #[error("the audio projector didn't load or can't speak")]
    Projector,
    /// The context couldn't be created.
    #[error("the context couldn't be created")]
    Context,
    /// The projector lacks the voice.
    #[error("the projector lacks the voice")]
    Voice,
    /// Free memory fell by less than a load that lands on the GPU takes.
    #[error("the model didn't land in the GPU's memory")]
    Spilled,
    /// The load left this process at its GPU budget, where Windows moves memory to shared memory.
    #[error("the load left no GPU memory to spare")]
    OverBudget,
    /// An earlier native failure used this worker up.
    #[error("an earlier native failure used this worker up")]
    Spent,
}

/// Why the GPU voice didn't answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GpuVoiceError {
    /// The worker died, broke its protocol or missed a deadline; this does not prove its exit.
    #[error("voice worker lost")]
    WorkerLost,
    /// A lost worker wasn't seen to exit, so nothing replaces it and the voice stays refused.
    #[error("voice worker exit unconfirmed")]
    ExitUnconfirmed,
    /// The GPU's free memory, in bytes, is short of the voice and its headroom.
    #[error("the GPU lacks room for the voice")]
    NoRoom {
        /// Free bytes when the load was refused.
        free: u64,
        /// The GPU's total bytes.
        total: u64,
    },
    /// The worker refused the load.
    #[error(transparent)]
    Load(#[from] LoadFailure),
}

impl From<WorkerLost> for GpuVoiceError {
    fn from(lost: WorkerLost) -> Self {
        match lost {
            WorkerLost::Lost => Self::WorkerLost,
            WorkerLost::ExitUnconfirmed => Self::ExitUnconfirmed,
        }
    }
}

/// A loaded voice: its output rate in Hz, and the GPU memory in bytes the load took and left.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ready {
    /// The PCM output rate.
    pub rate: u32,
    /// How far the GPU's free memory fell across the load.
    pub used: u64,
    /// Free memory after the load.
    pub free: u64,
    /// The GPU's total memory.
    pub total: u64,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum VoiceRequest {
    /// Load the natives once, then the weights, from the part folder `dir`, replacing any voice.
    Load { dir: PathBuf },
    /// Free the voice. The natives stay loaded until the worker exits.
    Unload,
}

impl std::fmt::Debug for VoiceRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Load { .. } => "Load",
            Self::Unload => "Unload",
        })
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum VoiceReply {
    Ready(Ready),
    NoRoom { free: u64, total: u64 },
    Failed(LoadFailure),
    Unloaded,
}

#[cfg(test)]
mod tests {
    use super::VoiceRequest;

    #[test]
    fn debug_shows_no_path() {
        let load = VoiceRequest::Load {
            dir: "C:\\private\\voice".into(),
        };
        assert_eq!(format!("{load:?}"), "Load");
    }
}
