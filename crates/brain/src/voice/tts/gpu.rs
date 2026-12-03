use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::time::Instant;

use super::{Speak, TtsError};
use crate::voice::gpu::Resident;
use crate::voice_gpu::{DEADLINES, End, Speech, Spoken, text};

pub(super) fn frames<'a>(
    voice: &'a Resident,
    text: &'a str,
    speak: &'a Speak,
    runtime: Handle,
    mut generation: watch::Receiver<u32>,
) -> impl Iterator<Item = Result<Vec<f32>, TtsError>> + 'a {
    let mut chunks = text::chunks(text);
    let until = Instant::now() + DEADLINES.speak;
    let mut active: Option<Speech> = None;
    std::iter::from_fn(move || {
        loop {
            if !voice.usable() {
                return Some(Err(TtsError::Synthesis));
            }
            if active.is_none() {
                match voice.speak(chunks.next()?.to_owned()) {
                    Ok(speech) => active = Some(speech),
                    Err(_) => {
                        voice.lost();
                        return Some(Err(TtsError::Synthesis));
                    }
                }
            }
            let speech = active.as_mut().expect("the next chunk has a Speak");
            let next = runtime.block_on(async {
                Some(tokio::select! {
                    biased;
                    _ = generation.wait_for(|g| *g != speak.generation) => return None,
                    () = speak.out.closed() => return None,
                    next = tokio::time::timeout_at(until, speech.next()) => next.ok().flatten().unwrap_or(Err(crate::voice_gpu::GpuVoiceError::WorkerLost)),
                })
            });
            match next? {
                Ok(Spoken::Pcm(pcm)) => {
                    return Some(Ok(pcm
                        .into_iter()
                        .map(|sample| f32::from(sample) / -f32::from(i16::MIN))
                        .collect()));
                }
                Ok(Spoken::Done(End::Spoken)) => active = None,
                Ok(Spoken::Done(End::Capped)) => return Some(Err(TtsError::TooLong)),
                Ok(Spoken::Done(_)) => return Some(Err(TtsError::Synthesis)),
                Err(_) => {
                    voice.lost();
                    return Some(Err(TtsError::Synthesis));
                }
            }
        }
    })
}
