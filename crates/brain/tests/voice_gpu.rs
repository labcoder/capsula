//! The GPU voice worker as the supervisor starts it. Run by hand with a discrete GPU, the ignored
//! test takes the real worker on copies of the pinned natives and weights: it loads, reports the
//! GPU memory the load took at the worker's context, finds both weights held against writers and
//! deleters, speaks one short English sentence, unloads and finds them free, and does it again; once
//! the worker exits, the holds are gone.
#![cfg(all(windows, target_arch = "x86_64"))]

#[cfg(test)]
#[path = "../../../tests/support/scratch.rs"]
#[expect(
    dead_code,
    reason = "the weights must sit under local app data, not the temp folder"
)]
mod scratch;

use std::fs::OpenOptions;
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use kumochi_brain::platform::Job;
use kumochi_brain::voice_gpu::{
    End, GpuVoiceError, GpuVoiceHandle, GpuVoiceSupervisor, Lang, LoadFailure, Spoken,
};
use kumochi_protocol::voice::{GPU_NATIVE_FILES, VoicePart};
use windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData;

const WORKER: &str = env!("CARGO_BIN_EXE_kumochid");
/// `ERROR_SHARING_VIOLATION`.
const SHARED: i32 = 32;
/// The `DELETE` access right.
const DELETE: u32 = 0x0001_0000;
/// The sentence the real voice speaks.
const SENTENCE: &str = "Hello there, this is a short test of the spoken voice.";

/// Opening `path` for writing, then for deletion: each `Ok` or its OS error.
fn opens(path: &Path) -> [Result<(), Option<i32>>; 2] {
    [
        OpenOptions::new().write(true).open(path),
        OpenOptions::new().access_mode(DELETE).open(path),
    ]
    .map(|opened| opened.map(drop).map_err(|error| error.raw_os_error()))
}

/// Wall-clock milliseconds, to line the test's steps up with an outside memory sampler.
fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("after 1970")
        .as_millis()
}

/// One Speak of [`SENTENCE`]: how it ended, the audio's length at `rate`, the time to its end
/// and the time to its first PCM.
async fn speak(voice: &GpuVoiceHandle, seq: u64, rate: u32) -> (End, Duration, Duration, Duration) {
    let started = Instant::now();
    let mut speech = voice
        .speak(seq, Lang::English, SENTENCE.to_owned())
        .expect("the speak starts");
    let (mut samples, mut first) = (0, None);
    let end = loop {
        match speech
            .next()
            .await
            .expect("an end")
            .expect("the voice speaks")
        {
            Spoken::Pcm(pcm) => {
                first.get_or_insert(started.elapsed());
                samples += pcm.len();
            }
            Spoken::Done(end) => break end,
        }
    };
    let audio = Duration::from_secs_f64(
        f64::from(u32::try_from(samples).expect("samples fit")) / f64::from(rate),
    );
    (
        end,
        audio,
        started.elapsed(),
        first.expect("PCM before the end"),
    )
}

/// The supervisor's worker runs alone in its job, so it gets past that check to the natives, which
/// an empty folder lacks.
#[tokio::test]
async fn a_supervised_worker_is_confined_and_needs_its_natives() {
    let part = scratch::Scratch::under(&std::env::temp_dir(), "voice-empty");
    let job = Arc::new(Job::new().expect("job"));
    let voice = GpuVoiceSupervisor::start(PathBuf::from(WORKER), Arc::clone(&job))
        .expect("the worker starts");
    assert_eq!(
        voice.load(part.to_path_buf()).await,
        Err(GpuVoiceError::Load(LoadFailure::Natives))
    );
    drop(voice);
    job.terminate().expect("the worker exits");
}

/// `VOICE_GPU_NATIVES` and `VOICE_GPU_WEIGHTS` name the folders holding the pinned files. Don't
/// run it while measuring.
#[tokio::test]
#[ignore = "needs a discrete GPU and the pinned files: loads LFM3-Audio on the GPU"]
async fn measure_real_voice() {
    let source = |name| {
        PathBuf::from(std::env::var_os(name).expect("set VOICE_GPU_NATIVES and VOICE_GPU_WEIGHTS"))
    };
    let (natives, weights) = (source("VOICE_GPU_NATIVES"), source("VOICE_GPU_WEIGHTS"));
    let local = kumochi_storage::known_folder(FOLDERID_LocalAppData).expect("local app data");
    let part = scratch::Scratch::under(&local, "voice-real");
    for pin in GPU_NATIVE_FILES {
        std::fs::copy(natives.join(pin.name), part.join(pin.name)).expect("a native copied");
    }
    for file in VoicePart::SpokenRepliesGpu.files() {
        std::fs::copy(weights.join(file.name), part.join(file.name)).expect("a weight copied");
    }
    let job = Arc::new(Job::new().expect("job"));
    let voice = GpuVoiceSupervisor::start(PathBuf::from(WORKER), Arc::clone(&job))
        .expect("the worker starts");
    for round in 0..2 {
        let started = Instant::now();
        let ready = voice
            .load(part.to_path_buf())
            .await
            .expect("the voice loads");
        println!(
            "load {round}: {ready:?} in {:?}, at {} ms",
            started.elapsed(),
            now_ms()
        );
        assert_eq!(ready.rate, 24_000);
        assert!(0 < ready.free && ready.free < ready.total, "{ready:?}");
        for file in VoicePart::SpokenRepliesGpu.files() {
            assert_eq!(
                opens(&part.join(file.name)),
                [Err(Some(SHARED)); 2],
                "{} while loaded",
                file.name
            );
        }
        // Lets an outside sampler at 1 Hz see the loaded voice before it speaks.
        tokio::time::sleep(Duration::from_secs(2)).await;
        println!("speak {round} starts at {} ms", now_ms());
        let (end, audio, wall, first) = speak(&voice, round, ready.rate).await;
        println!(
            "speak {round}: {end:?}, {audio:?} of audio in {wall:?}, first PCM after {first:?}, \
             ends at {} ms",
            now_ms()
        );
        assert_eq!(end, End::Spoken);
        assert!(
            Duration::from_secs(1) < audio && audio < Duration::from_secs(30),
            "{audio:?}"
        );
        assert!(
            wall.saturating_sub(first) <= audio,
            "PCM arrives slower than {} Hz",
            ready.rate
        );
        voice.unload().await.expect("the voice unloads");
        for file in VoicePart::SpokenRepliesGpu.files() {
            assert_eq!(
                opens(&part.join(file.name)),
                [Ok(()); 2],
                "{} after unload {round}",
                file.name
            );
        }
    }
    drop(voice);
    job.terminate()
        .expect("the worker exits before its folder goes");
    for file in VoicePart::SpokenRepliesGpu.files() {
        assert_eq!(
            opens(&part.join(file.name)),
            [Ok(()); 2],
            "{} after the exit",
            file.name
        );
    }
}
