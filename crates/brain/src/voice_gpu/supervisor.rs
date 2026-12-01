use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use crate::platform::Job;
use crate::platform::voice_wire::{GpuVoiceError, Ready, VoiceReply, VoiceRequest};
use crate::supervise::{self, Assembly, Generation, Handle, Kind};

/// The GPU voice worker's kind for the shared supervisor.
pub(crate) struct GpuVoice;

impl Kind for GpuVoice {
    const ARG: &'static str = crate::VOICE_WORKER;
    const NAME: &'static str = "voice";
    /// A part folder's path and its encoding.
    const MAX_REQUEST: usize = 8 * 1024;
    /// `Ready`, the largest reply, and its encoding.
    const MAX_REPLY: usize = 1024;
    /// The worker alone: mtmd.dll imports `CreateProcessW`, and nothing it starts may run.
    const PROCESS_LIMIT: Option<u32> = Some(1);
    type Request = VoiceRequest;
    type Reply = VoiceReply;
    type Assembly = Assembly;
}

/// Each request's absolute budget, from the call through queueing, a respawn and the native work.
#[derive(Clone, Copy, Debug)]
pub struct Deadlines {
    /// Loading the natives once, hashing the weights and loading them.
    pub load: Duration,
    /// Freeing the voice.
    pub unload: Duration,
}

/// Load 60 s: on an RTX 3090 (24 GiB) a worker's first load, natives included, took 7.5 s and its
/// second 6.6 s [measured]; the rest is room for a slower disk or GPU [guess]. Unload 10 s [guess].
pub const DEADLINES: Deadlines = Deadlines {
    load: Duration::from_secs(60),
    unload: Duration::from_secs(10),
};

/// The GPU voice worker's lifecycle owner.
#[derive(Debug)]
pub struct GpuVoiceSupervisor;

impl GpuVoiceSupervisor {
    /// Starts the worker in a one-process job nested in `jobs`, with nothing loaded.
    ///
    /// # Errors
    /// Returns a job, process or thread creation failure.
    pub fn start(exe: PathBuf, jobs: Arc<Job>) -> io::Result<GpuVoiceHandle> {
        Self::with_deadlines(exe, jobs, DEADLINES)
    }

    /// Starts with injected budgets so fixtures don't race the product's.
    ///
    /// # Errors
    /// As [`GpuVoiceSupervisor::start`].
    pub fn with_deadlines(
        exe: PathBuf,
        jobs: Arc<Job>,
        deadlines: Deadlines,
    ) -> io::Result<GpuVoiceHandle> {
        Ok(GpuVoiceHandle {
            inner: supervise::start::<GpuVoice>(exe, jobs)?,
            deadlines,
        })
    }
}

/// Requests to the worker; dropping the last handle stops it. A replacement has nothing loaded.
#[derive(Clone, Debug)]
pub struct GpuVoiceHandle {
    inner: Handle<GpuVoice>,
    deadlines: Deadlines,
}

impl GpuVoiceHandle {
    /// Loads the voice from the part folder `dir`, replacing any voice.
    ///
    /// # Errors
    /// Returns `NoRoom`, the worker's `Load` refusal, `WorkerLost` or `ExitUnconfirmed`.
    pub async fn load(&self, dir: PathBuf) -> Result<Ready, GpuVoiceError> {
        match self
            .send(VoiceRequest::Load { dir }, self.deadlines.load)
            .await?
        {
            (VoiceReply::Ready(ready), _) => Ok(ready),
            (VoiceReply::NoRoom { free, total }, _) => Err(GpuVoiceError::NoRoom { free, total }),
            (VoiceReply::Failed(failure), _) => Err(failure.into()),
            (VoiceReply::Unloaded, from) => Err(self.lose(from)),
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
            (VoiceReply::Ready(_) | VoiceReply::NoRoom { .. } | VoiceReply::Failed(_), from) => {
                Err(self.lose(from))
            }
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

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use super::{DEADLINES, GpuVoice, GpuVoiceHandle};
    use crate::platform::voice_wire::{
        GpuVoiceError, LoadFailure, Ready, VoiceReply, VoiceRequest,
    };
    use crate::supervise::{self, Generation, Kind as _, fixture};

    /// The kind's limit is the one place the worker's one-process job is asked for.
    #[test]
    fn the_worker_runs_alone_in_its_job() {
        assert_eq!(GpuVoice::PROCESS_LIMIT, Some(1));
    }

    #[tokio::test]
    async fn each_reply_maps_to_its_answer_and_a_mismatch_is_a_loss() {
        let (inner, mut requests) = supervise::detached::<GpuVoice>();
        let voice = GpuVoiceHandle {
            inner,
            deadlines: DEADLINES,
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
        for (reply, expected) in cases {
            let worker = async {
                let (request, answer) = requests.recv().await.expect("a request");
                assert!(matches!(request, VoiceRequest::Load { dir } if dir == Path::new("part")));
                answer.send(Ok((reply, Generation(0)))).expect("answered");
            };
            let (loaded, ()) = tokio::join!(voice.load(PathBuf::from("part")), worker);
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

    #[tokio::test]
    async fn a_mismatched_reply_ends_the_worker_and_starts_a_replacement() {
        let mut rig = fixture::start::<GpuVoice>();
        let mut losses = rig.handle.lost();
        let voice = GpuVoiceHandle {
            inner: rig.handle.clone(),
            deadlines: DEADLINES,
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
