//! The data pipe's reader: it decodes each frame, counts its bytes for credit, and tags the
//! frames that name scenes so their destructors run on the dropper.

use std::io::{BufReader, Read};

use async_channel::Sender;
use kumochi_protocol::frame::{self, FrameError, Pipe};
use kumochi_protocol::message::DataToShell;
use kumochi_scene::deferred::Deferred;
use zeroize::Zeroize;

#[cfg(not(any(test, feature = "test-support")))]
use crate::platform::PipeClient;
use crate::presenter::Naming;

use super::{LinkEvent, READ_BUFFER, SessionIo, narrated, output, queued};

/// Counts the bytes read through it, so each frame's size is known for its credit.
pub(super) struct Counted<R> {
    pub(super) inner: R,
    pub(super) bytes: usize,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.bytes += read;
        Ok(read)
    }
}

/// What a data frame names for a shell that draws nothing, and the one decision of which frames
/// are scene data: `read_data` tags exactly the frames this names as [`LinkEvent::SceneData`].
/// Every frame kind is listed by name, so a new one doesn't compile until it's decided here.
#[must_use]
pub fn scene_naming(message: &DataToShell) -> Option<Naming<'_>> {
    Some(match message {
        DataToShell::SceneBegin { scene, .. } | DataToShell::SceneStepCommit { scene, .. } => {
            Naming::Draws(*scene)
        }
        DataToShell::SceneSnapshotV1 { chunk } => Naming::Retained(chunk.scene),
        DataToShell::SceneCutApplied { scene, cut, .. } if cut.activated == 0 => {
            Naming::Retires(std::slice::from_ref(scene))
        }
        DataToShell::ScenesRemoved { scenes } | DataToShell::ScenesReplaced { scenes, .. } => {
            Naming::Retires(scenes)
        }
        DataToShell::SceneCutApplied { .. } | DataToShell::SceneEnd { .. } => Naming::Other,
        DataToShell::AssistantText { .. }
        | DataToShell::StepCommit { .. }
        | DataToShell::RunEnd { .. }
        | DataToShell::ThreadList { .. }
        | DataToShell::Page { .. }
        | DataToShell::PageFailed { .. }
        | DataToShell::SceneSnapshot { .. }
        | DataToShell::Models { .. }
        | DataToShell::Transcript(_)
        | DataToShell::SegmentQueued { .. }
        | DataToShell::SpeechPcm(_)
        | DataToShell::IssueCard(_)
        | DataToShell::IssueCardRead { .. }
        | DataToShell::IssueCardsDone { .. }
        | DataToShell::IssueReview { .. }
        | DataToShell::HoldWords { .. }
        | DataToShell::HoldStored { .. }
        | DataToShell::EventsChanged { .. } => return None,
    })
}

/// Reads data frames and passes them on until the pipe ends. A malformed frame, or the data pipe
/// ending, ends the whole connection, so the link reconnects instead of leaving the shell
/// connected with nothing arriving.
pub(super) fn read_data(
    #[cfg(not(any(test, feature = "test-support")))] data: &PipeClient,
    #[cfg(any(test, feature = "test-support"))] data: impl Read,
    finish: impl FnOnce(),
    events: &Sender<LinkEvent>,
    generation: u64,
    credit: &SessionIo,
    queued: Option<(&output::OutputOwner, Option<&narrated::Narrated>)>,
) {
    let mut ingress = queued::Reader::default();
    let mut reader = Counted {
        inner: BufReader::with_capacity(READ_BUFFER, data),
        bytes: 0,
    };
    loop {
        reader.bytes = 0;
        match frame::read::<DataToShell>(&mut reader, Pipe::Data) {
            Ok(Some(message)) => {
                // At most the data cap and a header.
                let bytes = u32::try_from(reader.bytes).unwrap_or(u32::MAX);
                let message = if let Some((owner, narrated)) = queued {
                    match ingress.frame(owner, generation, message, bytes, credit, narrated) {
                        Ok(Some(message)) => message,
                        Ok(None) => continue,
                        Err(()) => break,
                    }
                } else {
                    message
                };
                // No output was announced on Legacy. Unexpected PCM is never shown.
                let message = match message {
                    DataToShell::SpeechPcm(mut pcm) => {
                        pcm.samples.zeroize();
                        credit.grant(bytes);
                        continue;
                    }
                    message => message,
                };
                let event = if scene_naming(&message).is_some() {
                    LinkEvent::SceneData {
                        generation,
                        frame: Deferred::new(message, reader.bytes),
                        bytes,
                    }
                } else {
                    LinkEvent::Data {
                        generation,
                        message,
                        bytes,
                    }
                };
                if events.send_blocking(event).is_err() {
                    break;
                }
            }
            Ok(None) => break,
            Err(FrameError::Io(error)) => {
                tracing::debug!(%error, "data pipe closed");
                break;
            }
            Err(error) => {
                tracing::warn!(%error, "the brain broke the data pipe's protocol");
                break;
            }
        }
    }
    finish();
}
