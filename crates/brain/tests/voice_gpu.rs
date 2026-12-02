//! The GPU voice worker as the supervisor starts it, each test in its own container profile,
//! deleted however the test ends. Run by hand with a discrete GPU, the ignored test takes the real
//! worker on copies of the pinned natives and weights: it loads, reports the GPU memory the load
//! took at the worker's context, finds both weights held against writers and deleters, speaks one
//! short English sentence, unloads and finds them free, and once the worker exits, the holds are
//! gone. It does that twice, in two workers sharing the profile and its shader cache.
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

use kumochi_brain::platform::{Container, Job};
use kumochi_brain::voice_gpu::{
    DEADLINES, End, GpuVoiceError, GpuVoiceHandle, GpuVoiceSupervisor, Lang, LoadFailure, Spoken,
};
use kumochi_protocol::voice::{GPU_NATIVE_FILES, VoicePart};
use windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData;

const WORKER: &str = env!("CARGO_BIN_EXE_kumochid");
/// `ERROR_SHARING_VIOLATION`.
const SHARED: i32 = 32;
/// `ERROR_SHARING_VIOLATION` as an `HRESULT`, which the profile functions return.
const SHARED_HRESULT: i32 = 0x8007_0020_u32.cast_signed();
/// The `DELETE` access right.
const DELETE: u32 = 0x0001_0000;
/// The sentence the real voice speaks.
const SENTENCE: &str = "Hello there, this is a short test of the spoken voice.";

/// A container profile of this test's own, deleted when it drops.
struct Profile(String);

impl Profile {
    fn new(test: &str) -> Self {
        Self(format!("KumochiTest.{}.{test}", std::process::id()))
    }

    /// Starts a worker in `job` in this profile.
    fn start(&self, job: &Arc<Job>) -> GpuVoiceHandle {
        GpuVoiceSupervisor::with_deadlines(
            PathBuf::from(WORKER),
            Arc::clone(job),
            DEADLINES,
            &self.0,
            Container::grant_file,
        )
        .expect("the worker starts")
    }

    /// Deletes the profile, giving an ended worker's last handles in its folder up to 5 s to close:
    /// until then a file it still holds can't go, and neither can the folder the profile's delete
    /// or the emptying before it (`Other`) finds it in.
    fn delete(&self) -> std::io::Result<()> {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            match Container::delete(&self.0) {
                Err(error)
                    if (error.raw_os_error() == Some(SHARED_HRESULT)
                        || error.kind() == std::io::ErrorKind::Other)
                        && Instant::now() < until =>
                {
                    std::thread::sleep(Duration::from_millis(100));
                }
                deleted => return deleted,
            }
        }
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let deleted = self.delete();
        assert!(
            deleted.is_ok() || std::thread::panicking(),
            "profile {} wasn't deleted",
            self.0
        );
    }
}

/// Every file under `folder`, with its size, as `path bytes` lines.
fn listing(folder: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("a readable folder") {
            let entry = entry.expect("an entry");
            let meta = entry.metadata().expect("its metadata");
            if meta.is_dir() {
                pending.push(entry.path());
            } else {
                let path = entry.path();
                let inside = path.strip_prefix(folder).expect("inside");
                found.push(format!("{} {}", inside.display(), meta.len()));
            }
        }
    }
    found.sort();
    found
}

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

/// The supervisor's worker runs alone in its job, so it gets past that check to the natives, which a
/// folder of empty weights, enough for the brain's path check, lacks.
#[tokio::test]
async fn a_supervised_worker_is_confined_and_needs_its_natives() {
    let local = kumochi_storage::known_folder(FOLDERID_LocalAppData).expect("local app data");
    let part = scratch::Scratch::under(&local, "voice-empty");
    for file in VoicePart::SpokenRepliesGpu.files() {
        std::fs::write(part.to_path_buf().join(file.name), b"").expect("an empty weight");
    }
    let profile = Profile::new("confined");
    let job = Arc::new(Job::new().expect("job"));
    let voice = profile.start(&job);
    assert_eq!(
        voice.load(part.to_path_buf()).await,
        Err(GpuVoiceError::Load(LoadFailure::Natives))
    );
    drop(voice);
    job.terminate().expect("the worker exits");
}

/// Started outside a container, the worker refuses at once, while its stdin is still open.
#[test]
fn an_uncontained_worker_refuses_to_serve() {
    let job = Job::limited(1).expect("job");
    let (worker, pipes) =
        Job::spawn_piped(Path::new(WORKER), kumochi_brain::VOICE_WORKER, &[&job]).expect("started");
    assert!(
        worker
            .exits_within(Duration::from_secs(10))
            .expect("waited"),
        "the worker exits"
    );
    assert_eq!(worker.exit_code().expect("its code"), 1);
    drop(pipes);
}

/// Leaves `exe` readable and runnable by its owner and every app package, and fully controlled by
/// the system alone, as Program Files does.
#[expect(
    clippy::disallowed_methods,
    reason = "this test runs icacls as an owned child under the shared spawn lock"
)]
fn read_and_run_only(exe: &Path) {
    let _spawning = kumochi_brain::platform::spawn_lock();
    let status = std::process::Command::new("icacls")
        .arg(exe)
        .args([
            "/inheritance:r",
            "/grant:r",
            "*S-1-3-4:(RX)",
            "*S-1-15-2-1:(RX)",
            "*S-1-5-18:(F)",
        ])
        .stdout(std::process::Stdio::null())
        .status()
        .expect("icacls runs");
    assert!(status.success(), "the copy's DACL is set");
}

/// Where the user can't change the worker's DACL, as under Program Files, every app package may
/// already read and run it, so the worker starts contained whatever its grant does: first with the
/// grant refused, as no account's privileges can undo, then with the real grant.
#[tokio::test]
async fn a_worker_whose_grant_is_refused_still_starts_contained() {
    let local = kumochi_storage::known_folder(FOLDERID_LocalAppData).expect("local app data");
    let folder = scratch::Scratch::under(&local, "voice-readonly-exe");
    let exe = folder.to_path_buf().join("kumochid.exe");
    std::fs::copy(WORKER, &exe).expect("a copy of the worker");
    read_and_run_only(&exe);
    let part = scratch::Scratch::under(&local, "voice-readonly-part");
    for file in VoicePart::SpokenRepliesGpu.files() {
        std::fs::write(part.to_path_buf().join(file.name), b"").expect("an empty weight");
    }
    let profile = Profile::new("readonly");
    let refused: fn(&Container, &Path) -> std::io::Result<()> =
        |_, _| Err(std::io::ErrorKind::PermissionDenied.into());
    for grant in [refused, Container::grant_file] {
        let job = Arc::new(Job::new().expect("job"));
        let voice = GpuVoiceSupervisor::with_deadlines(
            exe.clone(),
            Arc::clone(&job),
            DEADLINES,
            &profile.0,
            grant,
        )
        .expect("the worker starts");
        assert_eq!(
            voice.load(part.to_path_buf()).await,
            Err(GpuVoiceError::Load(LoadFailure::Natives))
        );
        drop(voice);
        job.terminate().expect("the worker exits");
    }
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
    let profile = Profile::new("real");
    let folder = Container::open(&profile.0)
        .expect("the profile")
        .folder()
        .to_path_buf();
    for round in 0..2 {
        let job = Arc::new(Job::new().expect("job"));
        let voice = profile.start(&job);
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
        drop(voice);
        job.terminate()
            .expect("the worker exits before its folder goes");
        for file in VoicePart::SpokenRepliesGpu.files() {
            assert_eq!(
                opens(&part.join(file.name)),
                [Ok(()); 2],
                "{} after exit {round}",
                file.name
            );
        }
        println!(
            "container folder after worker {round}: {:?}",
            listing(&folder)
        );
    }
    profile.delete().expect("the profile is deleted");
    assert!(!folder.exists(), "the profile's folder goes with it");
}
