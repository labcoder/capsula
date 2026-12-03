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

/// Why the worker refused or stopped a Speak. A kind only: no text, audio or native value.
#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpeakFailure {
    /// No voice is loaded.
    #[error("no voice is loaded")]
    NotLoaded,
    /// Its sequence number isn't above the last Speak's.
    #[error("a later speech came first")]
    Stale,
    /// The text is empty or longer than [`MAX_TEXT_BYTES`].
    #[error("the text is empty or too long")]
    Text,
    /// A native call failed while speaking, which uses the worker up.
    #[error("the voice failed while speaking")]
    Native,
    /// An earlier native failure used this worker up.
    #[error("an earlier native failure used this worker up")]
    Spent,
}

/// The longest text one Speak carries, in UTF-8 bytes once the prompt puts a space after each `<`.
/// It keeps the prompt and 30 s of audio inside the voice's context.
pub const MAX_TEXT_BYTES: usize = 960;
/// A UTF-8 character's contribution to the escaped text limit.
pub(crate) const fn text_bytes(ch: char) -> usize {
    ch.len_utf8() + if ch == '<' { 1 } else { 0 }
}

/// The most PCM one reply carries, in bytes: one second at 48 kHz of 16-bit samples.
pub const MAX_PCM_BYTES: usize = 96_000;
/// How long one Speak may run before it ends [`End::Capped`].
pub const MAX_SEGMENT_SECONDS: u32 = 30;

/// The language of a Speak's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lang {
    /// American English, the template's default.
    English,
}

/// How a Speak ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum End {
    /// The voice finished the text.
    Spoken,
    /// A Cancel for it arrived.
    Cancelled,
    /// A newer request arrived first.
    Superseded,
    /// It reached [`MAX_SEGMENT_SECONDS`].
    Capped,
}

/// Refuses `text` a Speak can't carry: empty, or over [`MAX_TEXT_BYTES`] with a byte added for
/// each `<`, as the prompt escapes it.
///
/// # Errors
/// Returns [`SpeakFailure::Text`].
pub(crate) fn check_text(text: &str) -> Result<(), SpeakFailure> {
    if text.is_empty() || text.chars().map(text_bytes).sum::<usize>() > MAX_TEXT_BYTES {
        Err(SpeakFailure::Text)
    } else {
        Ok(())
    }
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
    /// The worker's container couldn't be let read the part folder.
    #[error("the voice part couldn't be opened to its worker")]
    Grant,
    /// The worker refused the load.
    #[error(transparent)]
    Load(#[from] LoadFailure),
    /// The worker refused or stopped a Speak.
    #[error(transparent)]
    Speak(#[from] SpeakFailure),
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
    /// Speak `text` as `seq`, which must be above every earlier Speak's.
    Speak { seq: u64, lang: Lang, text: String },
    /// End Speak `seq` if it's still speaking.
    Cancel { seq: u64 },
}

impl std::fmt::Debug for VoiceRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Load { .. } => f.write_str("Load"),
            Self::Unload => f.write_str("Unload"),
            Self::Speak { seq, lang, text } => f
                .debug_struct("Speak")
                .field("seq", seq)
                .field("lang", lang)
                .field("bytes", &text.len())
                .finish(),
            Self::Cancel { seq } => f.debug_struct("Cancel").field("seq", seq).finish(),
        }
    }
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum VoiceReply {
    Ready(Ready),
    NoRoom {
        free: u64,
        total: u64,
    },
    Failed(LoadFailure),
    Unloaded,
    /// 16-bit little-endian mono samples at the loaded voice's rate; more follow.
    Pcm {
        seq: u64,
        pcm: Vec<u8>,
    },
    Done {
        seq: u64,
        end: End,
    },
    Cancelled {
        found: bool,
    },
    Refused(SpeakFailure),
}

impl std::fmt::Debug for VoiceReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ready(ready) => f.debug_tuple("Ready").field(ready).finish(),
            Self::NoRoom { free, total } => f
                .debug_struct("NoRoom")
                .field("free", free)
                .field("total", total)
                .finish(),
            Self::Failed(failure) => f.debug_tuple("Failed").field(failure).finish(),
            Self::Unloaded => f.write_str("Unloaded"),
            Self::Pcm { seq, pcm } => f
                .debug_struct("Pcm")
                .field("seq", seq)
                .field("bytes", &pcm.len())
                .finish(),
            Self::Done { seq, end } => f
                .debug_struct("Done")
                .field("seq", seq)
                .field("end", end)
                .finish(),
            Self::Cancelled { found } => f.debug_struct("Cancelled").field("found", found).finish(),
            Self::Refused(failure) => f.debug_tuple("Refused").field(failure).finish(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Lang, MAX_TEXT_BYTES, SpeakFailure, VoiceReply, VoiceRequest, check_text};

    #[test]
    fn debug_shows_no_path() {
        let load = VoiceRequest::Load {
            dir: "C:\\private\\voice".into(),
        };
        assert_eq!(format!("{load:?}"), "Load");
    }

    /// The marker is planted in the text and the audio; neither shows as text or as bytes.
    #[test]
    fn debug_shows_no_text_or_audio() {
        const MARKER: &str = "SENTINEL-7Q";
        let speak = VoiceRequest::Speak {
            seq: 3,
            lang: Lang::English,
            text: format!("say {MARKER}"),
        };
        let pcm = VoiceReply::Pcm {
            seq: 3,
            pcm: MARKER.as_bytes().to_vec(),
        };
        let shown = [format!("{speak:?}"), format!("{pcm:?}")];
        assert_eq!(
            shown,
            [
                "Speak { seq: 3, lang: English, bytes: 15 }",
                "Pcm { seq: 3, bytes: 11 }"
            ]
        );
        let bytes = format!("{:?}", MARKER.as_bytes());
        for shown in &shown {
            assert!(!shown.contains(MARKER), "{shown}");
            assert!(!shown.contains(&bytes[1..bytes.len() - 1]), "{shown}");
        }
    }

    #[test]
    fn text_must_be_present_and_at_most_the_cap_once_escaped() {
        let at = "a".repeat(960);
        assert_eq!(MAX_TEXT_BYTES, 960);
        assert_eq!(check_text(&at), Ok(()));
        assert_eq!(check_text(&format!("{at}a")), Err(SpeakFailure::Text));
        assert_eq!(check_text(""), Err(SpeakFailure::Text));
        assert_eq!(check_text("\u{e9}".repeat(480).as_str()), Ok(()));
        assert_eq!(
            check_text(&format!("a{}", "\u{e9}".repeat(480))),
            Err(SpeakFailure::Text)
        );
        assert_eq!(check_text(&"<".repeat(480)), Ok(()));
        assert_eq!(
            check_text(&format!("a{}", "<".repeat(480))),
            Err(SpeakFailure::Text)
        );
        assert_eq!(check_text(&format!("<{}", "a".repeat(958))), Ok(()));
        assert_eq!(
            check_text(&format!("<{}", "a".repeat(959))),
            Err(SpeakFailure::Text)
        );
    }
}
