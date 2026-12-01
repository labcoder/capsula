use std::io;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use kumochi_protocol::frame::FrameError;

use crate::platform::voice_wire::{
    End, Lang, LoadFailure, MAX_PCM_BYTES, MAX_SEGMENT_SECONDS, Ready, SpeakFailure, VoiceReply,
    VoiceRequest, check_text,
};
use crate::supervise::{Kind as _, read_request, write_message};
use crate::voice_gpu::supervisor::GpuVoice;

/// A request from the brain, the end of the pipe, or a framing failure.
type Next = Result<Option<(u64, VoiceRequest)>, FrameError>;

/// A loaded voice that speaks a rendered prompt one window at a time.
pub(crate) trait Speaker {
    /// The PCM output rate, in Hz.
    fn rate(&self) -> u32;
    /// Starts speaking `prompt`, ending any earlier speech.
    fn start(&mut self, prompt: &str) -> Result<(), SpeakFailure>;
    /// The next window of F32 samples, which may be empty, or `None` once the speech has ended.
    fn window(&mut self) -> Result<Option<&[f32]>, SpeakFailure>;
}

/// A refused load: its reply, and whether a native call failed, which uses the worker up.
struct Refusal {
    reply: VoiceReply,
    spent: bool,
}

impl Refusal {
    #[cfg(any(test, target_arch = "x86_64"))]
    const fn kept(failure: LoadFailure) -> Self {
        Self {
            reply: VoiceReply::Failed(failure),
            spent: false,
        }
    }

    const fn spent(failure: LoadFailure) -> Self {
        Self {
            reply: VoiceReply::Failed(failure),
            spent: true,
        }
    }
}

/// Serves stdin/stdout after the caller initializes content-free logging.
///
/// One thread reads requests, so a Cancel or a newer request reaches the voice between windows;
/// this one owns the natives and writes every reply. Every native call runs inside one fail-stop
/// boundary, as the speech worker's do: llama.cpp's functions are declared `C-unwind`, and
/// anything that unwinds to here aborts the process without serving another request on that
/// native state. The natives' logging goes nowhere, so nothing but replies reaches stdout.
///
/// # Errors
/// Returns a framing or transport failure, never request contents.
pub(crate) fn serve() -> Result<(), FrameError> {
    crate::platform::quiet_failures();
    let (send, requests) = mpsc::channel();
    std::thread::Builder::new()
        .name("voice-requests".into())
        .spawn(move || {
            let mut input = io::stdin().lock();
            loop {
                let next = read_request(&mut input, GpuVoice::MAX_REQUEST);
                let more = matches!(next, Ok(Some(_)));
                if send.send(next).is_err() || !more {
                    return;
                }
            }
        })?;
    let mut natives = None;
    match std::panic::catch_unwind(AssertUnwindSafe(|| {
        serve_requests(&requests, &mut io::stdout().lock(), |dir| {
            load(&mut natives, dir)
        })
    })) {
        Ok(served) => served,
        Err(_) => std::process::abort(),
    }
}

/// Answers each request in turn until the pipe closes. A Load or an Unload frees any voice first.
/// After a native failure every Load and Speak is refused, so a failure stays failed. A folder
/// holding a NUL names no file, so it's refused before the natives load from it.
fn serve_requests<V: Speaker>(
    requests: &Receiver<Next>,
    output: &mut impl io::Write,
    mut load: impl FnMut(&Path) -> Result<(V, Ready), Refusal>,
) -> Result<(), FrameError> {
    let mut voice = None;
    let mut spent = false;
    let mut last = None;
    let mut held = None;
    loop {
        let next = held
            .take()
            .unwrap_or_else(|| requests.recv().unwrap_or(Ok(None)));
        let Some((id, request)) = next? else {
            return Ok(());
        };
        let reply = match request {
            VoiceRequest::Speak { seq, .. } if last.is_some_and(|last| seq <= last) => {
                VoiceReply::Refused(SpeakFailure::Stale)
            }
            VoiceRequest::Speak { seq, lang, text } => {
                last = Some(seq);
                match voice.as_mut() {
                    _ if spent => VoiceReply::Refused(SpeakFailure::Spent),
                    None => VoiceReply::Refused(SpeakFailure::NotLoaded),
                    Some(_) if check_text(&text).is_err() => {
                        VoiceReply::Refused(SpeakFailure::Text)
                    }
                    Some(speaker) => {
                        (spent, held) =
                            speak(speaker, requests, output, (id, seq), &prompt(lang, &text))?;
                        continue;
                    }
                }
            }
            VoiceRequest::Cancel { .. } => VoiceReply::Cancelled { found: false },
            VoiceRequest::Unload => {
                drop(voice.take());
                VoiceReply::Unloaded
            }
            VoiceRequest::Load { dir } => {
                drop(voice.take());
                if spent {
                    VoiceReply::Failed(LoadFailure::Spent)
                } else if dir.as_os_str().as_encoded_bytes().contains(&0) {
                    VoiceReply::Failed(LoadFailure::WeightPath)
                } else {
                    match load(&dir) {
                        Ok((loaded, ready)) => {
                            voice = Some(loaded);
                            VoiceReply::Ready(ready)
                        }
                        Err(refusal) => {
                            spent = refusal.spent;
                            refusal.reply
                        }
                    }
                }
            }
        };
        reply_to(output, id, &reply)?;
    }
}

/// Speaks `prompt` as request `id`, Speak `seq`, until the voice ends, [`MAX_SEGMENT_SECONDS`],
/// the most PCM replies a stream queues beside its end, a Cancel for it, or any other request,
/// which is handed back to run next. A Cancel for another Speak and a Speak whose `seq` isn't above
/// this one's are answered on the way. Returns whether a native call failed, and that request.
fn speak(
    voice: &mut impl Speaker,
    requests: &Receiver<Next>,
    output: &mut impl io::Write,
    (id, seq): (u64, u64),
    prompt: &str,
) -> Result<(bool, Option<Next>), FrameError> {
    if let Err(failure) = voice.start(prompt) {
        reply_to(output, id, &VoiceReply::Refused(failure))?;
        return Ok((true, None));
    }
    let cap = usize::try_from(u64::from(MAX_SEGMENT_SECONDS) * u64::from(voice.rate()))
        .unwrap_or(usize::MAX);
    let (mut sent, mut messages) = (0, 0);
    let (end, next) = loop {
        match requests.try_recv() {
            Err(TryRecvError::Empty) => {}
            Ok(Ok(Some((cancel, VoiceRequest::Cancel { seq: target })))) => {
                let found = target == seq;
                if found {
                    reply_to(
                        output,
                        id,
                        &VoiceReply::Done {
                            seq,
                            end: End::Cancelled,
                        },
                    )?;
                }
                reply_to(output, cancel, &VoiceReply::Cancelled { found })?;
                if found {
                    return Ok((false, None));
                }
                continue;
            }
            Ok(Ok(Some((stale, VoiceRequest::Speak { seq: newer, .. })))) if newer <= seq => {
                reply_to(output, stale, &VoiceReply::Refused(SpeakFailure::Stale))?;
                continue;
            }
            Ok(next) => break (End::Superseded, Some(next)),
            Err(TryRecvError::Disconnected) => break (End::Superseded, Some(Ok(None))),
        }
        let window = match voice.window() {
            Ok(Some(window)) => window,
            Ok(None) => break (End::Spoken, None),
            Err(failure) => {
                reply_to(output, id, &VoiceReply::Refused(failure))?;
                return Ok((true, None));
            }
        };
        let window = &window[..window.len().min(cap - sent)];
        for chunk in window
            .chunks(MAX_PCM_BYTES / 2)
            .take(GpuVoice::STREAM_QUEUE - 1 - messages)
        {
            reply_to(
                output,
                id,
                &VoiceReply::Pcm {
                    seq,
                    pcm: pcm(chunk),
                },
            )?;
            (sent, messages) = (sent + chunk.len(), messages + 1);
        }
        if sent == cap || messages == GpuVoice::STREAM_QUEUE - 1 {
            break (End::Capped, None);
        }
    };
    reply_to(output, id, &VoiceReply::Done { seq, end })?;
    Ok((false, next))
}

/// The pinned backbone's "tts" chat template, its `tokenizer.chat_template.tts`, rendered as
/// llama.cpp renders it (b12774 `common/chat.cpp` lines 945-955) in American English with the
/// female voice, before and after the text.
const BEFORE: &str = "<|startoftext|><|im_start|>system\nPerform TTS in American English using a \
                      female voice.<|im_end|>\n<|im_start|>user\n";
const AFTER: &str = "<|im_end|>\n<|im_start|>assistant\n<|audio_start|>";
/// The template's bytes, which bound its tokens.
#[cfg(any(test, target_arch = "x86_64"))]
pub(crate) const TEMPLATE_BYTES: usize = BEFORE.len() + AFTER.len();

/// The prompt for `text`. Every `<` in the text gets a space after it: each of the backbone's 140
/// special tokens starts with `<`, so the text can't name one.
fn prompt(lang: Lang, text: &str) -> String {
    match lang {
        Lang::English => format!("{BEFORE}{}{AFTER}", text.replace('<', "< ")),
    }
}

/// F32 samples as 16-bit little-endian PCM, clamped to full scale and rounded; NaN is silence.
fn pcm(samples: &[f32]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| {
            #[expect(
                clippy::as_conversions,
                clippy::cast_possible_truncation,
                reason = "clamped to ±i16::MAX and rounded first, and the cast saturates"
            )]
            let pcm = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16;
            pcm.to_le_bytes()
        })
        .collect()
}

fn reply_to(output: &mut impl io::Write, id: u64, reply: &VoiceReply) -> Result<(), FrameError> {
    write_message(output, id, reply, GpuVoice::MAX_REPLY)
}

/// In order, stopping at the first failure: the worker's own one-process job and the natives
/// (both once, then kept for the process), the weights held and hashed, admission, the model, and
/// the two placement checks.
#[cfg(target_arch = "x86_64")]
fn load(
    natives: &mut Option<&'static crate::platform::llama::Natives>,
    dir: &Path,
) -> Result<(crate::platform::llama::Voice<'static>, Ready), Refusal> {
    use crate::platform::llama::{self, LlamaError};
    use crate::voice_gpu::memory;

    let natives = if let Some(loaded) = *natives {
        loaded
    } else {
        if !matches!(crate::platform::own_process_limit(), Ok(Some(1))) {
            return Err(Refusal::spent(LoadFailure::Unconfined));
        }
        let loaded = llama::load(dir).map_err(|error| {
            tracing::warn!(kind = ?error, "the voice natives didn't load");
            Refusal::spent(LoadFailure::Natives)
        })?;
        *natives.insert(Box::leak(Box::new(loaded)))
    };
    let weights = llama::verify_weights(dir).map_err(|error| {
        Refusal::kept(if error == LlamaError::Pin {
            LoadFailure::WeightPin
        } else {
            LoadFailure::WeightPath
        })
    })?;
    let before = natives
        .gpu_memory()
        .ok_or(Refusal::kept(LoadFailure::NoGpu))?;
    if !memory::admits(before.free) {
        return Err(Refusal {
            reply: VoiceReply::NoRoom {
                free: before.free,
                total: before.total,
            },
            spent: false,
        });
    }
    let voice = natives.open_voice(weights).map_err(Refusal::spent)?;
    let after = natives
        .gpu_memory()
        .ok_or(Refusal::spent(LoadFailure::NoGpu))?;
    if memory::spilled(before.free, after.free) {
        return Err(Refusal::kept(LoadFailure::Spilled));
    }
    if memory::over_budget(after.free) {
        return Err(Refusal::kept(LoadFailure::OverBudget));
    }
    let ready = Ready {
        rate: voice.rate(),
        used: before.free.saturating_sub(after.free),
        free: after.free,
        total: after.total,
    };
    Ok((voice, ready))
}

#[cfg(not(target_arch = "x86_64"))]
fn load(_: &mut Option<()>, _: &Path) -> Result<(NoVoice, Ready), Refusal> {
    Err(Refusal::spent(LoadFailure::Unsupported))
}

/// No voice loads off x64.
#[cfg(not(target_arch = "x86_64"))]
enum NoVoice {}

#[cfg(not(target_arch = "x86_64"))]
impl Speaker for NoVoice {
    fn rate(&self) -> u32 {
        match *self {}
    }

    fn start(&mut self, _: &str) -> Result<(), SpeakFailure> {
        match *self {}
    }

    fn window(&mut self) -> Result<Option<&[f32]>, SpeakFailure> {
        match *self {}
    }
}

#[cfg(test)]
#[path = "voice_worker_tests.rs"]
mod tests;
