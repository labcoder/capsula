use std::io;
use std::panic::AssertUnwindSafe;
use std::path::Path;

use kumochi_protocol::frame::FrameError;

use crate::platform::voice_wire::{LoadFailure, Ready, VoiceReply, VoiceRequest};
use crate::supervise::{Kind as _, read_request, write_message};
use crate::voice_gpu::memory;
use crate::voice_gpu::supervisor::GpuVoice;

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
/// Every native call runs inside one fail-stop boundary, as the speech worker's do: llama.cpp's
/// functions are declared `C-unwind`, and anything that unwinds to here aborts the process
/// without serving another request on that native state.
///
/// # Errors
/// Returns a framing or transport failure, never request contents.
pub(crate) fn serve() -> Result<(), FrameError> {
    crate::platform::quiet_failures();
    let mut natives = None;
    match std::panic::catch_unwind(AssertUnwindSafe(|| {
        serve_requests(&mut io::stdin().lock(), &mut io::stdout().lock(), |dir| {
            load(&mut natives, dir)
        })
    })) {
        Ok(served) => served,
        Err(_) => std::process::abort(),
    }
}

/// Answers each request in turn until the pipe closes. Any voice is freed before the next
/// request runs. After a native failure every load is refused, so a failure stays failed. A
/// folder holding a NUL names no file, so it's refused before the natives load from it.
fn serve_requests<L>(
    input: &mut impl io::Read,
    output: &mut impl io::Write,
    mut load: impl FnMut(&Path) -> Result<(L, Ready), Refusal>,
) -> Result<(), FrameError> {
    let mut voice = None;
    let mut spent = false;
    while let Some((id, request)) = read_request(input, GpuVoice::MAX_REQUEST)? {
        drop(voice.take());
        let reply = match request {
            VoiceRequest::Load { .. } if spent => VoiceReply::Failed(LoadFailure::Spent),
            VoiceRequest::Load { dir } if dir.as_os_str().as_encoded_bytes().contains(&0) => {
                VoiceReply::Failed(LoadFailure::WeightPath)
            }
            VoiceRequest::Load { dir } => match load(&dir) {
                Ok((loaded, ready)) => {
                    voice = Some(loaded);
                    VoiceReply::Ready(ready)
                }
                Err(refusal) => {
                    spent = refusal.spent;
                    refusal.reply
                }
            },
            VoiceRequest::Unload => VoiceReply::Unloaded,
        };
        write_message(output, id, &reply, GpuVoice::MAX_REPLY)?;
    }
    Ok(())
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
fn load(_: &mut Option<()>, _: &Path) -> Result<((), Ready), Refusal> {
    Err(Refusal::spent(LoadFailure::Unsupported))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    use kumochi_protocol::frame::{FrameError, encode_payload};

    use super::{GpuVoice, Refusal, load, serve_requests};
    use crate::platform::voice_wire::{LoadFailure, Ready, VoiceReply, VoiceRequest};
    use crate::supervise::{Kind as _, read_request, write_message};

    const READY: Ready = Ready {
        rate: 24_000,
        used: 2,
        free: 3,
        total: 5,
    };

    /// A voice that records its drop.
    struct Held<'a>(&'a RefCell<Vec<&'static str>>);

    impl Drop for Held<'_> {
        fn drop(&mut self) {
            self.0.borrow_mut().push("freed");
        }
    }

    /// Serves `requests` with `answers` playing the loader, in order; returns the replies.
    fn serve(
        requests: &[VoiceRequest],
        answers: Vec<Result<(), Refusal>>,
        events: &RefCell<Vec<&'static str>>,
    ) -> Vec<VoiceReply> {
        let mut input = Vec::new();
        for (id, request) in (0..).zip(requests) {
            write_message(&mut input, id, request, GpuVoice::MAX_REQUEST).expect("request written");
        }
        let mut answers = answers.into_iter();
        let mut output = Vec::new();
        serve_requests(&mut input.as_slice(), &mut output, |dir: &Path| {
            assert_eq!(dir, Path::new("part"));
            events.borrow_mut().push("load");
            let answer = answers.next().expect("a load the test expected");
            answer.map(|()| (Held(events), READY))
        })
        .expect("served");
        assert!(answers.next().is_none(), "every expected load ran");
        let mut replies = Vec::new();
        let mut output = output.as_slice();
        for (expected, _) in (0..).zip(requests) {
            let (id, reply) = read_request::<VoiceReply>(&mut output, GpuVoice::MAX_REPLY)
                .expect("a reply")
                .expect("not the end");
            assert_eq!(id, expected);
            replies.push(reply);
        }
        assert!(output.is_empty());
        replies
    }

    fn load_part() -> VoiceRequest {
        VoiceRequest::Load { dir: "part".into() }
    }

    #[test]
    fn a_native_failure_refuses_every_later_load() {
        let events = RefCell::new(Vec::new());
        let replies = serve(
            &[load_part(), load_part(), VoiceRequest::Unload, load_part()],
            vec![Err(Refusal::spent(LoadFailure::Model))],
            &events,
        );
        assert_eq!(
            replies,
            [
                VoiceReply::Failed(LoadFailure::Model),
                VoiceReply::Failed(LoadFailure::Spent),
                VoiceReply::Unloaded,
                VoiceReply::Failed(LoadFailure::Spent),
            ]
        );
        assert_eq!(*events.borrow(), ["load"]);
    }

    #[test]
    fn a_refusal_that_isnt_native_leaves_the_worker_usable() {
        let events = RefCell::new(Vec::new());
        let no_room = Refusal {
            reply: VoiceReply::NoRoom { free: 1, total: 4 },
            spent: false,
        };
        let replies = serve(
            &[load_part(), load_part(), load_part(), load_part()],
            vec![
                Err(no_room),
                Err(Refusal::kept(LoadFailure::Spilled)),
                Err(Refusal::kept(LoadFailure::OverBudget)),
                Ok(()),
            ],
            &events,
        );
        assert_eq!(
            replies,
            [
                VoiceReply::NoRoom { free: 1, total: 4 },
                VoiceReply::Failed(LoadFailure::Spilled),
                VoiceReply::Failed(LoadFailure::OverBudget),
                VoiceReply::Ready(READY),
            ]
        );
    }

    #[test]
    fn the_voice_is_freed_before_the_next_request_runs() {
        let events = RefCell::new(Vec::new());
        let replies = serve(
            &[
                load_part(),
                load_part(),
                VoiceRequest::Unload,
                VoiceRequest::Unload,
            ],
            vec![Ok(()), Ok(())],
            &events,
        );
        assert_eq!(
            replies,
            [
                VoiceReply::Ready(READY),
                VoiceReply::Ready(READY),
                VoiceReply::Unloaded,
                VoiceReply::Unloaded,
            ]
        );
        assert_eq!(*events.borrow(), ["load", "freed", "load", "freed"]);
    }

    #[test]
    fn a_folder_holding_a_nul_is_refused_before_the_loader() {
        let events = RefCell::new(Vec::new());
        let replies = serve(
            &[VoiceRequest::Load {
                dir: PathBuf::from("pa\0rt"),
            }],
            Vec::new(),
            &events,
        );
        assert_eq!(replies, [VoiceReply::Failed(LoadFailure::WeightPath)]);
        assert!(events.borrow().is_empty());
    }

    /// A test process isn't in a job that lets it run alone, so the real load refuses before the
    /// natives, and for good.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn an_unconfined_worker_never_loads_the_natives() {
        let refusal = load(&mut None, Path::new("part"))
            .map(drop)
            .expect_err("refused");
        assert_eq!(refusal.reply, VoiceReply::Failed(LoadFailure::Unconfined));
        assert!(refusal.spent);
    }

    #[test]
    fn the_largest_reply_fits_its_cap() {
        let largest = VoiceReply::Ready(Ready {
            rate: u32::MAX,
            used: u64::MAX,
            free: u64::MAX,
            total: u64::MAX,
        });
        let mut bytes = Vec::new();
        write_message(&mut bytes, u64::MAX, &largest, GpuVoice::MAX_REPLY).expect("fits");
        assert_eq!(
            read_request::<VoiceReply>(&mut bytes.as_slice(), GpuVoice::MAX_REPLY)
                .expect("read")
                .expect("a reply"),
            (u64::MAX, largest)
        );
    }

    /// A tag byte and a two-byte length leave 8,189 bytes of the cap for the folder.
    #[test]
    fn the_longest_folder_that_fits_is_read_and_one_byte_more_is_refused() {
        let load = |len| VoiceRequest::Load {
            dir: "a".repeat(len).into(),
        };
        let read = |request: &VoiceRequest| {
            let mut bytes = Vec::new();
            write_message(&mut bytes, 0, request, 2 * GpuVoice::MAX_REQUEST).expect("written");
            read_request::<VoiceRequest>(&mut bytes.as_slice(), GpuVoice::MAX_REQUEST)
        };
        let longest = load(8_189);
        assert_eq!(
            encode_payload(&longest).expect("encoded").len(),
            GpuVoice::MAX_REQUEST
        );
        assert!(matches!(
            read(&longest),
            Ok(Some((0, VoiceRequest::Load { dir }))) if dir.as_os_str().len() == 8_189
        ));
        assert!(matches!(read(&load(8_190)), Err(FrameError::Chunks)));
    }
}
