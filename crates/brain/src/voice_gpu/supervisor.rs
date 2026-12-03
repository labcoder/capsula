use std::borrow::Cow;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use kumochi_protocol::constants::VOICE_CONTAINER;
use kumochi_protocol::voice::VoicePart;
use tokio::time::Instant;

use super::text;
use crate::platform::voice_wire::{
    End, GpuVoiceError, Lang, LoadFailure, MAX_PCM_BYTES, Ready, VoiceReply, VoiceRequest,
    check_text,
};
use crate::platform::{Container, Job, ModelFiles};
use crate::supervise::{self, Generation, Handle, Kind, ReplyStream, Zeroed};

/// The GPU voice worker's kind for the shared supervisor.
pub(crate) struct GpuVoice;

impl Kind for GpuVoice {
    const ARG: &'static str = crate::VOICE_WORKER;
    const NAME: &'static str = "voice";
    /// A part folder's path or a Speak's text, and the encoding.
    const MAX_REQUEST: usize = 8 * 1024;
    /// `Pcm` at [`MAX_PCM_BYTES`], the largest reply, and its encoding.
    const MAX_REPLY: usize = 100 * 1024;
    /// Every reply one Speak sends: the worker sends at most this many, its end included, so a
    /// reader can start late and still get them all. [`Self::MAX_STREAM_BYTES`] bounds the memory.
    const STREAM_QUEUE: usize = Self::MAX_MESSAGES - 1;
    /// 30 s of 80 ms windows is 375, and the end.
    const MAX_MESSAGES: usize = 400;
    /// 30 s at 48 kHz of 16-bit samples, 2.88 MB, and each message's encoding.
    const MAX_STREAM_BYTES: usize = 3 * 1024 * 1024;
    /// The worker alone: mtmd.dll imports `CreateProcessW`, and nothing it starts may run.
    const PROCESS_LIMIT: Option<u32> = Some(1);
    type Request = VoiceRequest;
    type Reply = VoiceReply;
    type Assembly = Zeroed;

    fn is_terminal(reply: &VoiceReply) -> bool {
        !matches!(reply, VoiceReply::Pcm { .. })
    }
}

/// Each request's absolute budget, from the call through queueing, a respawn and the native work.
#[derive(Clone, Copy, Debug)]
pub struct Deadlines {
    /// Loading the natives once, hashing the weights and loading them.
    pub load: Duration,
    /// Freeing the voice.
    pub unload: Duration,
    /// One Speak, from the call to its end.
    pub speak: Duration,
    /// Answering a Cancel.
    pub cancel: Duration,
}

/// Load 60 s: on an RTX 3090 (24 GiB) a worker's first load, natives included, took 7.5 s and its
/// second 6.6 s [measured]; the rest is room for a slower disk or GPU [guess]. Unload 10 s [guess].
/// Speak 120 s: the first Speak this GPU ever ran, 4.2 s of speech, took 7.5 s with its first PCM
/// after 6.7 s; later a fresh worker's first, 3.5 s, took 0.73 s [measured], so 30 s of speech
/// takes about 6 s. In a fresh container profile the first PCM came after 6.4 s to 9.5 s in four
/// runs [measured]; the rest is room for a slower GPU [guess]. Cancel 60 s: the worker reads
/// requests between windows, so a Cancel can wait out a Speak's start, which on that first Speak
/// ran 6.7 s to its first PCM [measured]; the rest is the same room as a load's [guess].
pub const DEADLINES: Deadlines = Deadlines {
    load: Duration::from_secs(60),
    unload: Duration::from_secs(10),
    speak: Duration::from_secs(120),
    cancel: Duration::from_secs(60),
};

/// The GPU voice worker's lifecycle owner.
#[derive(Debug)]
pub struct GpuVoiceSupervisor;

impl GpuVoiceSupervisor {
    /// Starts the worker in a one-process job nested in `jobs`, in the [`VOICE_CONTAINER`]
    /// profile with no capabilities, with nothing loaded.
    ///
    /// # Errors
    /// Returns a container, job, process or thread creation failure.
    pub fn start(exe: PathBuf, jobs: Arc<Job>) -> io::Result<GpuVoiceHandle> {
        Self::with_deadlines(exe, jobs, DEADLINES, VOICE_CONTAINER, Container::grant_file)
    }

    /// Starts with injected budgets, container profile and `exe` grant, so fixtures don't race the
    /// product's and can refuse the grant on any account. The profile is created if it's missing
    /// and `grant` gives it read and run on `exe` where the user may change `exe`'s DACL. Under
    /// Program Files they can't, but every app package may already read and run it there, so a
    /// refused grant is logged and the start goes on; a container that really can't read `exe`
    /// fails the launch with its own error.
    ///
    /// # Errors
    /// As [`GpuVoiceSupervisor::start`].
    pub fn with_deadlines(
        exe: PathBuf,
        jobs: Arc<Job>,
        deadlines: Deadlines,
        container: &str,
        grant: fn(&Container, &Path) -> io::Result<()>,
    ) -> io::Result<GpuVoiceHandle> {
        Self::open(exe, jobs, deadlines, container, grant, None)
    }

    pub(crate) fn start_owned(
        exe: PathBuf,
        jobs: Arc<Job>,
        limit: Arc<Job>,
    ) -> io::Result<GpuVoiceHandle> {
        Self::open(
            exe,
            jobs,
            DEADLINES,
            VOICE_CONTAINER,
            Container::grant_file,
            Some(limit),
        )
    }

    fn open(
        exe: PathBuf,
        jobs: Arc<Job>,
        deadlines: Deadlines,
        container: &str,
        grant: fn(&Container, &Path) -> io::Result<()>,
        limit: Option<Arc<Job>>,
    ) -> io::Result<GpuVoiceHandle> {
        let container = Arc::new(Container::open(container)?);
        if let Err(error) = grant(&container, &exe) {
            tracing::warn!(kind = ?error.kind(), "the voice worker's executable wasn't granted");
        }
        Ok(GpuVoiceHandle {
            inner: supervise::start_with_limit::<GpuVoice>(
                exe,
                jobs,
                Some(Arc::clone(&container)),
                limit,
            )?,
            deadlines,
            container: Some(container),
        })
    }
}

/// Requests to the worker; dropping the last handle stops it. A replacement has nothing loaded.
#[derive(Clone, Debug)]
pub struct GpuVoiceHandle {
    inner: Handle<GpuVoice>,
    deadlines: Deadlines,
    /// The worker's container; `None` only in tests, where no worker runs.
    container: Option<Arc<Container>>,
}

impl GpuVoiceHandle {
    #[cfg(test)]
    pub(crate) fn fixture(rig: &crate::supervise::fixture::Rig<GpuVoice>) -> Self {
        Self {
            inner: rig.handle.clone(),
            deadlines: DEADLINES,
            container: None,
        }
    }

    /// Loads the voice from the part folder `dir`, replacing any voice. In order: the brain checks
    /// `dir`'s path, holds every folder on it and both weight files in it, grants the container
    /// read and run on `dir`, sends the Load, and releases its handles only once the Load has
    /// ended. A task of its own does that, so a caller that stops waiting doesn't release them
    /// early. The worker can't open the folders above its part from its container, so the brain's
    /// handles are what keep each folder, the part's own included, from being renamed or replaced
    /// between this check and the worker's opens.
    ///
    /// # Errors
    /// Returns `Load(WeightPath)` for a path or folder that fails the check, without asking the
    /// worker; `Grant`, `NoRoom`, the worker's `Load` refusal, `WorkerLost` or `ExitUnconfirmed`.
    pub async fn load(&self, dir: PathBuf) -> Result<Ready, GpuVoiceError> {
        self.load_tracked(dir).await.map(|(ready, _)| ready)
    }

    pub(crate) async fn load_tracked(
        &self,
        dir: PathBuf,
    ) -> Result<(Ready, Generation), GpuVoiceError> {
        let voice = self.clone();
        tokio::spawn(async move { voice.load_held(dir).await })
            .await
            .map_err(|_| GpuVoiceError::WorkerLost)?
    }

    pub(crate) fn ended(&self) -> tokio::sync::watch::Receiver<Option<Generation>> {
        self.inner.ended()
    }

    async fn load_held(&self, dir: PathBuf) -> Result<(Ready, Generation), GpuVoiceError> {
        let (checked, container) = (dir.clone(), self.container.clone());
        let chain = tokio::task::spawn_blocking(move || {
            let names: Vec<_> = VoicePart::SpokenRepliesGpu
                .files()
                .map(|file| file.name)
                .collect();
            let chain = ModelFiles::open(&checked, &names)
                .map_err(|_| GpuVoiceError::Load(LoadFailure::WeightPath))?;
            if let Some(container) = container {
                container
                    .grant_folder(&checked)
                    .map_err(|_| GpuVoiceError::Grant)?;
            }
            Ok::<_, GpuVoiceError>(chain)
        })
        .await
        .map_err(|_| GpuVoiceError::WorkerLost)??;
        // shortcut: a lost Load releases the chain as it returns, while the supervisor is still
        // ending that worker; hold it to the worker's exit if a lost worker's last opens matter.
        let reply = self
            .send(VoiceRequest::Load { dir }, self.deadlines.load)
            .await;
        drop(chain);
        match reply? {
            (VoiceReply::Ready(ready), from) if (8_000..=48_000).contains(&ready.rate) => {
                Ok((ready, from))
            }
            (VoiceReply::NoRoom { free, total }, _) => Err(GpuVoiceError::NoRoom { free, total }),
            (VoiceReply::Failed(failure), _) => Err(failure.into()),
            (_, from) => Err(self.lose(from)),
        }
    }

    /// Frees the voice. The natives stay loaded until the worker exits.
    ///
    /// # Errors
    /// Returns `WorkerLost` or `ExitUnconfirmed`; neither proves the voice was freed.
    pub async fn unload(&self) -> Result<(), GpuVoiceError> {
        match self
            .send(VoiceRequest::Unload, self.deadlines.unload)
            .await?
        {
            (VoiceReply::Unloaded, _) => Ok(()),
            (_, from) => Err(self.lose(from)),
        }
    }

    /// Spells numbers in `text` for the GPU voice and speaks it as `seq`, which must be above
    /// every earlier Speak's. A newer request or [`GpuVoiceHandle::cancel`] ends it.
    ///
    /// # Errors
    /// Returns `Speak(Text)` if the raw or spelled text can't fit a Speak, `WorkerLost` when the
    /// queue is full, or `ExitUnconfirmed`.
    pub fn speak(&self, seq: u64, lang: Lang, text: String) -> Result<Speech, GpuVoiceError> {
        check_text(&text)?;
        let spelled = match lang {
            Lang::English => text::english(&text),
        };
        let text = match spelled {
            Cow::Borrowed(_) => text,
            Cow::Owned(spelled) => spelled,
        };
        self.speak_prepared(seq, lang, text)
    }

    /// Sends one already-normalized chunk without spelling numbers a second time.
    pub(crate) fn speak_prepared(
        &self,
        seq: u64,
        lang: Lang,
        text: String,
    ) -> Result<Speech, GpuVoiceError> {
        check_text(&text)?;
        let until = Instant::now() + self.deadlines.speak;
        Ok(Speech {
            stream: self
                .inner
                .request_stream(VoiceRequest::Speak { seq, lang, text }, until)?,
            voice: self.clone(),
            seq,
            done: false,
        })
    }

    /// Ends Speak `seq` if it's still speaking, and says whether it was; that Speak ends
    /// `Cancelled`.
    ///
    /// # Errors
    /// Returns `WorkerLost` or `ExitUnconfirmed`.
    pub async fn cancel(&self, seq: u64) -> Result<bool, GpuVoiceError> {
        match self
            .send(VoiceRequest::Cancel { seq }, self.deadlines.cancel)
            .await?
        {
            (VoiceReply::Cancelled { found }, _) => Ok(found),
            (_, from) => Err(self.lose(from)),
        }
    }

    async fn send(
        &self,
        request: VoiceRequest,
        budget: Duration,
    ) -> Result<(VoiceReply, Generation), GpuVoiceError> {
        let until = Instant::now() + budget;
        Ok(self.inner.request(request, until).await?)
    }

    /// A reply that doesn't answer its request: the worker `from` can't be trusted, so it's
    /// ended and the supervisor starts a replacement.
    fn lose(&self, from: Generation) -> GpuVoiceError {
        match self.inner.retirement().request(from) {
            Ok(()) => GpuVoiceError::WorkerLost,
            Err(lost) => lost.into(),
        }
    }
}

/// What a Speak sends: PCM in order, then how it ended.
#[derive(PartialEq, Eq)]
pub enum Spoken {
    /// Mono 16-bit samples at the loaded voice's rate.
    Pcm(Vec<i16>),
    /// The end; nothing follows.
    Done(End),
}

impl std::fmt::Debug for Spoken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pcm(samples) => f
                .debug_struct("Pcm")
                .field("samples", &samples.len())
                .finish(),
            Self::Done(end) => f.debug_tuple("Done").field(end).finish(),
        }
    }
}

/// One Speak's replies. Dropping it before its end cancels the Speak. Debug prints no audio.
#[derive(Debug)]
pub struct Speech {
    voice: GpuVoiceHandle,
    stream: ReplyStream<GpuVoice>,
    seq: u64,
    done: bool,
}

impl Speech {
    /// The next PCM or the end, then `None`. A reply for another Speak, or PCM that's empty,
    /// odd or over [`MAX_PCM_BYTES`], loses the worker. A reader can't fall behind: every reply a
    /// Speak sends waits for it, however late it reads. Only the Speak's deadline ends a stream
    /// early, with `WorkerLost` after the replies already queued.
    pub async fn next(&mut self) -> Option<Result<Spoken, GpuVoiceError>> {
        if self.done {
            return None;
        }
        let next = match self.stream.next().await? {
            Ok((VoiceReply::Pcm { seq, pcm }, _))
                if seq == self.seq
                    && !pcm.is_empty()
                    && pcm.len() <= MAX_PCM_BYTES
                    && pcm.len() % 2 == 0 =>
            {
                let samples = pcm.as_chunks::<2>().0;
                return Some(Ok(Spoken::Pcm(
                    samples
                        .iter()
                        .map(|pair| i16::from_le_bytes(*pair))
                        .collect(),
                )));
            }
            Ok((VoiceReply::Done { seq, end }, _)) if seq == self.seq => Ok(Spoken::Done(end)),
            Ok((VoiceReply::Refused(failure), _)) => Err(failure.into()),
            Ok((_, from)) => Err(self.voice.lose(from)),
            Err(lost) => Err(lost.into()),
        };
        self.done = true;
        Some(next)
    }
}

impl Drop for Speech {
    /// Sends a Cancel for a Speak that hasn't ended, so the worker stops speaking into nothing.
    /// Its answer doesn't matter: a lost worker is replaced anyway. Without a runtime, nothing.
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let (voice, seq) = (self.voice.clone(), self.seq);
            drop(runtime.spawn(async move { voice.cancel(seq).await.ok() }));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use super::{DEADLINES, GpuVoice, GpuVoiceHandle, Spoken};
    use crate::platform::voice_wire::{
        End, GpuVoiceError, Lang, LoadFailure, MAX_PCM_BYTES, MAX_TEXT_BYTES, Ready, SpeakFailure,
        VoiceReply, VoiceRequest,
    };
    use crate::platform::{self, ModelFiles};
    use crate::supervise::{self, Generation, Kind as _, fixture};
    use crate::test_support::Scratch;
    use kumochi_protocol::voice::VoicePart;

    /// The kind's limit is the one place the worker's one-process job is asked for.
    #[test]
    fn the_worker_runs_alone_in_its_job() {
        assert_eq!(GpuVoice::PROCESS_LIMIT, Some(1));
    }

    #[tokio::test]
    async fn speak_sends_spelled_text_to_the_gpu_worker() {
        let mut rig = fixture::start::<GpuVoice>();
        let voice = GpuVoiceHandle {
            inner: rig.handle.clone(),
            deadlines: DEADLINES,
            container: None,
        };
        let mut speech = voice
            .speak(1, Lang::English, "About 42.".to_owned())
            .expect("sent");
        let (id, request) = rig.next().await;
        assert!(matches!(
            request,
            VoiceRequest::Speak { text, .. } if text == "About forty-two."
        ));
        rig.reply(
            id,
            &VoiceReply::Done {
                seq: 1,
                end: End::Spoken,
            },
        )
        .await;
        assert_eq!(speech.next().await, Some(Ok(Spoken::Done(End::Spoken))));
        rig.actor.abort();
    }

    #[tokio::test]
    async fn speak_checks_the_escaped_spelled_text_limit() {
        let mut rig = fixture::start::<GpuVoice>();
        let voice = GpuVoiceHandle {
            inner: rig.handle.clone(),
            deadlines: DEADLINES,
            container: None,
        };
        let filler = "x".repeat(MAX_TEXT_BYTES - "< forty-two".len() - 1);
        let overflow = format!("<{filler} 42!");
        assert!(matches!(
            voice.speak(1, Lang::English, overflow),
            Err(GpuVoiceError::Speak(SpeakFailure::Text))
        ));
        let at_limit = format!("<{filler} 42");
        let mut speech = voice.speak(2, Lang::English, at_limit).expect("sent");
        let (id, request) = rig.next().await;
        assert!(matches!(
            request,
            VoiceRequest::Speak { seq: 2, text, .. } if text == format!("<{filler} forty-two")
        ));
        rig.reply(
            id,
            &VoiceReply::Done {
                seq: 2,
                end: End::Spoken,
            },
        )
        .await;
        assert_eq!(speech.next().await, Some(Ok(Spoken::Done(End::Spoken))));
        rig.actor.abort();
    }

    #[tokio::test]
    async fn each_reply_maps_to_its_answer_and_a_mismatch_is_a_loss() {
        let (inner, mut requests) = supervise::detached::<GpuVoice>();
        let voice = GpuVoiceHandle {
            inner,
            deadlines: DEADLINES,
            container: None,
        };
        let ready = Ready {
            rate: 24_000,
            used: 7,
            free: 5,
            total: 12,
        };
        let cases = [
            (VoiceReply::Ready(ready), Ok(ready)),
            (
                VoiceReply::NoRoom { free: 3, total: 9 },
                Err(GpuVoiceError::NoRoom { free: 3, total: 9 }),
            ),
            (
                VoiceReply::Failed(LoadFailure::Spent),
                Err(GpuVoiceError::Load(LoadFailure::Spent)),
            ),
            (VoiceReply::Unloaded, Err(GpuVoiceError::WorkerLost)),
        ];
        let scratch = Scratch::trusted("voice-load-replies");
        let part = part_in(&scratch.dir().join("part"));
        if refuses_every_load(&part) {
            assert_eq!(
                voice.load(part).await,
                Err(GpuVoiceError::Load(LoadFailure::WeightPath))
            );
            return;
        }
        for (reply, expected) in cases {
            let worker = async {
                let (request, answer) = requests.recv().await.expect("a request");
                assert!(matches!(request, VoiceRequest::Load { dir } if dir == part));
                answer.send(Ok((reply, Generation(0)))).expect("answered");
            };
            let (loaded, ()) = tokio::join!(voice.load(part.clone()), worker);
            assert_eq!(loaded, expected);
        }
        for (reply, expected) in [
            (VoiceReply::Unloaded, Ok(())),
            (
                VoiceReply::Failed(LoadFailure::Model),
                Err(GpuVoiceError::WorkerLost),
            ),
        ] {
            let worker = async {
                let (request, answer) = requests.recv().await.expect("a request");
                assert!(matches!(request, VoiceRequest::Unload));
                answer.send(Ok((reply, Generation(0)))).expect("answered");
            };
            let (unloaded, ()) = tokio::join!(voice.unload(), worker);
            assert_eq!(unloaded, expected);
        }
    }

    /// PCM at the cap reaches the caller as samples, then the end; PCM one sample over it is a
    /// lost worker.
    #[tokio::test]
    async fn speech_takes_pcm_up_to_its_cap_then_its_end() {
        let mut rig = fixture::start::<GpuVoice>();
        let voice = GpuVoiceHandle {
            inner: rig.handle.clone(),
            deadlines: DEADLINES,
            container: None,
        };
        let mut speech = voice
            .speak(7, Lang::English, "hi".to_owned())
            .expect("sent");
        let (id, request) = rig.next().await;
        assert!(matches!(request, VoiceRequest::Speak { seq: 7, .. }));
        let pcm = [0x01, 0x80].repeat(MAX_PCM_BYTES / 2);
        rig.reply(id, &VoiceReply::Pcm { seq: 7, pcm }).await;
        rig.reply(
            id,
            &VoiceReply::Done {
                seq: 7,
                end: End::Spoken,
            },
        )
        .await;
        assert_eq!(
            speech.next().await,
            Some(Ok(Spoken::Pcm(vec![-32_767; MAX_PCM_BYTES / 2])))
        );
        assert_eq!(speech.next().await, Some(Ok(Spoken::Done(End::Spoken))));
        assert_eq!(speech.next().await, None);

        let mut speech = voice
            .speak(8, Lang::English, "hi".to_owned())
            .expect("sent");
        let (id, _) = rig.next().await;
        let pcm = vec![0; MAX_PCM_BYTES + 2];
        rig.reply(id, &VoiceReply::Pcm { seq: 8, pcm }).await;
        assert_eq!(speech.next().await, Some(Err(GpuVoiceError::WorkerLost)));
        assert_eq!(speech.next().await, None);
        rig.actor.abort();
    }

    /// Whether this platform's folder check refuses every path, as it does off Windows, so a Load
    /// never reaches the worker.
    fn refuses_every_load(part: &Path) -> bool {
        ModelFiles::open(part, &[]).is_err_and(platform::is_unsupported)
    }

    /// Renames `folder` to `name` beside it and back: `Ok` or the rename's OS error.
    fn renamed(folder: &Path, name: &str) -> Result<(), Option<i32>> {
        let moved = folder.with_file_name(name);
        let renamed = std::fs::rename(folder, &moved);
        if renamed.is_ok() {
            std::fs::rename(&moved, folder).expect("renamed back");
        }
        renamed.map_err(|error| error.raw_os_error())
    }

    /// A part folder at `dir` holding an empty file for each weight.
    fn part_in(dir: &std::path::Path) -> PathBuf {
        std::fs::create_dir_all(dir).expect("a part folder");
        for file in VoicePart::SpokenRepliesGpu.files() {
            std::fs::write(dir.join(file.name), b"").expect("a file");
        }
        dir.to_path_buf()
    }

    fn voice_on(rig: &fixture::Rig<GpuVoice>) -> GpuVoiceHandle {
        GpuVoiceHandle {
            inner: rig.handle.clone(),
            deadlines: DEADLINES,
            container: None,
        }
    }

    /// The worker's longest Speak, 398 PCM replies and its end, all queued before the reader starts.
    #[tokio::test]
    async fn a_reader_that_starts_after_the_whole_speak_gets_every_reply() {
        let mut rig = fixture::start::<GpuVoice>();
        let mut speech = voice_on(&rig)
            .speak(1, Lang::English, "hi".to_owned())
            .expect("sent");
        let (id, _) = rig.next().await;
        for sample in 0..398_i16 {
            let pcm = sample.to_le_bytes().to_vec();
            rig.reply(id, &VoiceReply::Pcm { seq: 1, pcm }).await;
        }
        rig.reply(
            id,
            &VoiceReply::Done {
                seq: 1,
                end: End::Capped,
            },
        )
        .await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        for sample in 0..398_i16 {
            assert_eq!(speech.next().await, Some(Ok(Spoken::Pcm(vec![sample]))));
        }
        assert_eq!(speech.next().await, Some(Ok(Spoken::Done(End::Capped))));
        assert_eq!(speech.next().await, None);
        rig.actor.abort();
    }

    /// A Speech dropped before its end cancels its Speak; one dropped after sends nothing.
    #[tokio::test]
    async fn dropping_an_unfinished_speech_cancels_it() {
        let mut rig = fixture::start::<GpuVoice>();
        let voice = voice_on(&rig);
        let speech = voice
            .speak(3, Lang::English, "hi".to_owned())
            .expect("sent");
        let (id, _) = rig.next().await;
        rig.reply(
            id,
            &VoiceReply::Pcm {
                seq: 3,
                pcm: vec![0, 0],
            },
        )
        .await;
        drop(speech);
        let (cancel, request) = rig.next().await;
        assert!(matches!(request, VoiceRequest::Cancel { seq: 3 }));
        rig.reply(
            id,
            &VoiceReply::Done {
                seq: 3,
                end: End::Cancelled,
            },
        )
        .await;
        rig.reply(cancel, &VoiceReply::Cancelled { found: true })
            .await;

        let mut speech = voice
            .speak(4, Lang::English, "hi".to_owned())
            .expect("sent");
        let (id, _) = rig.next().await;
        rig.reply(
            id,
            &VoiceReply::Done {
                seq: 4,
                end: End::Spoken,
            },
        )
        .await;
        assert_eq!(speech.next().await, Some(Ok(Spoken::Done(End::Spoken))));
        drop(speech);
        rig.expect_idle(Duration::from_millis(300)).await;
        rig.actor.abort();
    }

    /// PCM for another Speak, empty or odd, and an end for another Speak each lose the worker. A
    /// refusal after PCM is the Speak's error and the end.
    #[tokio::test]
    async fn speech_loses_the_worker_on_a_reply_it_cant_trust() {
        let other = |seq| VoiceReply::Done {
            seq,
            end: End::Spoken,
        };
        let cases = [
            (
                VoiceReply::Pcm {
                    seq: 6,
                    pcm: vec![0, 0],
                },
                GpuVoiceError::WorkerLost,
            ),
            (
                VoiceReply::Pcm {
                    seq: 5,
                    pcm: Vec::new(),
                },
                GpuVoiceError::WorkerLost,
            ),
            (
                VoiceReply::Pcm {
                    seq: 5,
                    pcm: vec![0, 0, 0],
                },
                GpuVoiceError::WorkerLost,
            ),
            (other(4), GpuVoiceError::WorkerLost),
            (
                VoiceReply::Refused(SpeakFailure::Native),
                GpuVoiceError::Speak(SpeakFailure::Native),
            ),
        ];
        for (reply, expected) in cases {
            let mut rig = fixture::start::<GpuVoice>();
            let mut speech = voice_on(&rig)
                .speak(5, Lang::English, "hi".to_owned())
                .expect("sent");
            let (id, _) = rig.next().await;
            rig.reply(
                id,
                &VoiceReply::Pcm {
                    seq: 5,
                    pcm: vec![1, 0],
                },
            )
            .await;
            rig.reply(id, &reply).await;
            assert_eq!(speech.next().await, Some(Ok(Spoken::Pcm(vec![1]))));
            assert_eq!(speech.next().await, Some(Err(expected)));
            assert_eq!(speech.next().await, None);
            rig.actor.abort();
        }
    }

    #[tokio::test]
    async fn a_cancel_answers_whether_it_found_the_speak_and_a_mismatch_is_a_loss() {
        let (inner, mut requests) = supervise::detached::<GpuVoice>();
        let voice = GpuVoiceHandle {
            inner,
            deadlines: DEADLINES,
            container: None,
        };
        for (reply, expected) in [
            (VoiceReply::Cancelled { found: true }, Ok(true)),
            (VoiceReply::Cancelled { found: false }, Ok(false)),
            (VoiceReply::Unloaded, Err(GpuVoiceError::WorkerLost)),
        ] {
            let worker = async {
                let (request, answer) = requests.recv().await.expect("a request");
                assert!(matches!(request, VoiceRequest::Cancel { seq: 9 }));
                answer.send(Ok((reply, Generation(0)))).expect("answered");
            };
            let (cancelled, ()) = tokio::join!(voice.cancel(9), worker);
            assert_eq!(cancelled, expected);
        }
    }

    /// From the request until the worker's answer, neither the part folder nor the folder above it
    /// can be renamed; once the Load has ended, both can.
    #[tokio::test]
    async fn the_brain_holds_the_parts_folders_until_the_load_ends() {
        let mut rig = fixture::start::<GpuVoice>();
        let voice = voice_on(&rig);
        let scratch = Scratch::trusted("voice-load-chain");
        let above = scratch.dir().join("models");
        let part = part_in(&above.join("part"));
        if refuses_every_load(&part) {
            assert_eq!(
                voice.load(part).await,
                Err(GpuVoiceError::Load(LoadFailure::WeightPath))
            );
            rig.expect_idle(Duration::from_millis(300)).await;
            rig.actor.abort();
            return;
        }
        let renames = || {
            [
                renamed(&above, "moved-models"),
                renamed(&part, "moved-part"),
            ]
        };
        let worker = async {
            let (id, request) = rig.next().await;
            assert!(matches!(request, VoiceRequest::Load { .. }));
            assert_eq!(renames(), [Err(Some(5)), Err(Some(5))]);
            rig.reply(id, &VoiceReply::Failed(LoadFailure::Model)).await;
        };
        let (loaded, ()) = tokio::join!(voice.load(part.clone()), worker);
        assert_eq!(loaded, Err(GpuVoiceError::Load(LoadFailure::Model)));
        assert_eq!(renames(), [Ok(()), Ok(())]);
        rig.actor.abort();
    }

    /// A caller that stops waiting once the Load reaches the worker leaves the part folder held
    /// until the worker answers.
    #[tokio::test]
    async fn a_dropped_load_keeps_the_folders_held_until_the_worker_answers() {
        let mut rig = fixture::start::<GpuVoice>();
        let voice = voice_on(&rig);
        let scratch = Scratch::trusted("voice-load-dropped");
        let part = part_in(&scratch.dir().join("part"));
        if refuses_every_load(&part) {
            assert_eq!(
                voice.load(part).await,
                Err(GpuVoiceError::Load(LoadFailure::WeightPath))
            );
            rig.actor.abort();
            return;
        }
        let id = tokio::select! {
            loaded = voice.load(part.clone()) => panic!("the load ended first: {loaded:?}"),
            (id, request) = rig.next() => {
                assert!(matches!(request, VoiceRequest::Load { .. }));
                id
            }
        };
        assert_eq!(renamed(&part, "moved-part"), Err(Some(5)));
        rig.reply(id, &VoiceReply::Failed(LoadFailure::Model)).await;
        let until = Instant::now() + Duration::from_secs(5);
        while renamed(&part, "moved-part").is_err() {
            assert!(
                Instant::now() < until,
                "the folder stays held after the answer"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        rig.actor.abort();
    }

    /// A relative path, a missing folder and a folder missing a file fail the brain's check, and
    /// the worker hears nothing.
    #[tokio::test]
    async fn a_load_whose_path_fails_the_check_never_reaches_the_worker() {
        let mut rig = fixture::start::<GpuVoice>();
        let voice = voice_on(&rig);
        let scratch = Scratch::trusted("voice-load-refused");
        let short = part_in(&scratch.dir().join("short"));
        let weight = VoicePart::SpokenRepliesGpu
            .files()
            .next()
            .expect("a weight");
        std::fs::remove_file(short.join(weight.name)).expect("one fewer");
        for dir in [PathBuf::from("part"), scratch.dir().join("missing"), short] {
            assert_eq!(
                voice.load(dir).await,
                Err(GpuVoiceError::Load(LoadFailure::WeightPath))
            );
        }
        rig.expect_idle(Duration::from_millis(300)).await;
        rig.actor.abort();
    }

    /// The marker is planted in the samples; it shows neither as text nor as bytes.
    #[test]
    fn spoken_debug_shows_no_audio() {
        const MARKER: i16 = 12_345;
        let shown = format!("{:?}", Spoken::Pcm(vec![MARKER; 3]));
        assert_eq!(shown, "Pcm { samples: 3 }");
        assert!(!shown.contains("12345"), "{shown}");
        let bytes = format!("{:?}", MARKER.to_le_bytes());
        assert!(!shown.contains(&bytes[1..bytes.len() - 1]), "{shown}");
    }

    #[tokio::test]
    async fn a_mismatched_reply_ends_the_worker_and_starts_a_replacement() {
        let mut rig = fixture::start::<GpuVoice>();
        let mut losses = rig.handle.lost();
        let voice = GpuVoiceHandle {
            inner: rig.handle.clone(),
            deadlines: DEADLINES,
            container: None,
        };
        let worker = async {
            let (id, request) = rig.next().await;
            assert!(matches!(request, VoiceRequest::Unload));
            rig.reply(id, &VoiceReply::Failed(LoadFailure::Model)).await;
        };
        let (unloaded, ()) = tokio::join!(voice.unload(), worker);
        assert_eq!(unloaded, Err(GpuVoiceError::WorkerLost));
        rig.held().await;
        rig.confirm.send(true).expect("the exit is seen");
        assert_eq!(losses.recv().await, Ok(Generation(0)));
        tokio::time::timeout(Duration::from_secs(5), async {
            while rig.spawns.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a replacement is started");
        rig.actor.abort();
    }
}
