//! Source observations for an opt-in drawing timing consumer.

use std::time::Instant;

use kumochi_protocol::message::{RunId, SceneId};

/// The live step identity shared with the brain's drawing receipts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrawKey {
    /// The run that supplied the step.
    pub run: RunId,
    /// The scene that owns the step.
    pub scene: SceneId,
    /// The zero-based lifetime step index in the scene.
    pub index: u32,
}

/// Presenter and speech-link observations for drawing receipts, without any scene content. Only
/// [`DrawTiming::Onset`] carries a time: the conductor's prediction, which no reader can stamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawTiming {
    /// Preparation passed the presenter's checks and entered the ready window.
    Ready(DrawKey),
    /// The presenter installed the step's activated view and paint cache.
    Active {
        /// The installed step.
        key: DrawKey,
        /// The narration time supplied at activation, before the maximum with the entrance span.
        segment_ms: u64,
        /// Time from activation to the last entrance's end, or zero if there are no entrances.
        entrance_ms: u64,
        /// The step has nonblank `say` text, regardless of whether it is spoken or reserves time.
        narrated: bool,
    },
    /// The presenter accepted a successful shown sample for the current step.
    Shown {
        /// The step that the sample showed.
        key: DrawKey,
        /// The frame epoch that owns the accepted sample.
        epoch: u64,
    },
    /// A step under conduction passed its onset check and activated.
    Onset {
        /// The activated step.
        key: DrawKey,
        /// The conductor's predicted onset on the session clock; none when the step activated on
        /// its authored clock, as a step without speech or one that fell back to silence does.
        at: Option<Instant>,
    },
    /// The speech link handed an announced step to the speaker as its narrated head.
    Narrate {
        /// The head step.
        key: DrawKey,
        /// The step's speech segment in its run.
        segment: u32,
    },
    /// The speech link opened the speaker's output gate for the step.
    Allowed(DrawKey),
    /// The speaker reported the step's allowed speech over, its final audio queued.
    SpeechEnded {
        /// The step whose speech ended.
        key: DrawKey,
        /// Whether its speech was heard to the end.
        played: bool,
    },
}
