use std::time::Duration;

use kumochi_protocol::message::{RunId, SegmentId};
use tokio::runtime::Handle;
use tokio::time::timeout;

use super::*;
use crate::platform::voice_wire::{SpeakFailure, VoiceReply, VoiceRequest};
use crate::supervise::fixture;
use crate::voice::pump::Pump;
use crate::voice::tts::{Engine, TtsError, TtsEvent, TtsHandle};
use crate::voice_gpu::{End, supervisor::GpuVoice};

const WAIT: Duration = Duration::from_secs(5);

struct Cpu;

impl Engine for Cpu {
    type Stream = std::iter::Once<Result<Vec<f32>, TtsError>>;

    fn stream(&self, _: &str) -> Result<Self::Stream, TtsError> {
        Ok(std::iter::once(Ok(vec![0.0])))
    }
}

#[test]
fn pressure_refusals_are_not_automatic_retries() {
    for error in [
        GpuVoiceError::NoRoom { free: 1, total: 2 },
        GpuVoiceError::Load(LoadFailure::Spilled),
        GpuVoiceError::Load(LoadFailure::OverBudget),
    ] {
        assert_eq!(refused(error), LoadEvent::Failed);
    }
}

fn resident(
    rig: &fixture::Rig<GpuVoice>,
    commands: &mpsc::UnboundedSender<Command>,
) -> Arc<Resident> {
    let voice = GpuVoiceHandle::fixture(rig);
    Arc::new(Resident {
        rate: 24_000,
        ask: 11,
        ended: voice.ended(),
        voice,
        loaded: Generation(0),
        retired: AtomicBool::new(false),
        seq: AtomicU64::new(0),
        commands: commands.downgrade(),
    })
}

#[tokio::test]
async fn an_idle_generation_loss_routes_the_next_reply_to_cpu() {
    let mut rig = fixture::start::<GpuVoice>();
    let (commands, mut events) = mpsc::unbounded_channel();
    let ready = resident(&rig, &commands);
    track_loss(&ready);
    assert!(ready.usable());
    rig.handle
        .retirement()
        .request(Generation(0))
        .expect("worker retires");
    timeout(WAIT, rig.held())
        .await
        .expect("exit still unconfirmed");
    assert!(!ready.usable(), "readiness ends before exit confirmation");
    assert!(matches!(
        timeout(WAIT, events.recv())
            .await
            .expect("owner hears loss"),
        Some(Command::Stop(11, LoadEvent::Lost))
    ));
    let mut pump = pump().await;
    pump.speak(
        RunId(1),
        SegmentId(0),
        24_000,
        "Hello.".to_owned(),
        Some(ready),
    );
    pump.credit(RunId(1), 8);
    assert_eq!(
        timeout(WAIT, pump.next()).await.expect("CPU PCM"),
        (
            RunId(1),
            TtsEvent::Pcm {
                segment: 0,
                samples: vec![0]
            }
        )
    );
    rig.confirm.send(true).expect("confirm fixture exit");
    rig.actor.abort();
}

#[tokio::test]
async fn a_split_says_each_chunk_but_reports_one_segment() {
    let mut rig = fixture::start::<GpuVoice>();
    let (commands, _) = mpsc::unbounded_channel();
    let mut pump = pump().await;
    let run = RunId(1);
    let head = format!("<{}x;", "é".repeat(473));
    pump.speak(
        run,
        SegmentId(0),
        24_000,
        format!("{head} 42!"),
        Some(resident(&rig, &commands)),
    );
    pump.credit(run, 8);
    for (seq, expected) in [(0, head.as_str()), (1, "forty-two!")] {
        let (id, request) = timeout(WAIT, rig.next()).await.expect("GPU chunk");
        assert!(
            matches!(request, VoiceRequest::Speak { seq: sent, text, .. }
            if sent == seq && text == expected)
        );
        rig.reply(
            id,
            &VoiceReply::Pcm {
                seq,
                pcm: vec![0, 8],
            },
        )
        .await;
        rig.reply(
            id,
            &VoiceReply::Done {
                seq,
                end: End::Spoken,
            },
        )
        .await;
        assert_eq!(
            timeout(WAIT, pump.next()).await.expect("chunk PCM"),
            (
                run,
                TtsEvent::Pcm {
                    segment: 0,
                    samples: vec![2048]
                }
            )
        );
    }
    assert_eq!(
        timeout(WAIT, pump.next()).await.expect("segment end"),
        (
            run,
            TtsEvent::Done {
                segment: 0,
                total: 2
            }
        )
    );
    rig.actor.abort();
}

async fn pump() -> Pump {
    let (reports, mut loaded) = Reports::new();
    let tts = TtsHandle::spawn_with(Handle::current(), reports, |_| Ok(Cpu)).expect("TTS starts");
    tts.load(PathBuf::new(), 1);
    assert_eq!(
        timeout(WAIT, loaded.recv())
            .await
            .expect("CPU loaded")
            .expect("load report")
            .event,
        LoadEvent::Loaded
    );
    Pump::new(tts)
}

#[tokio::test]
async fn a_reply_keeps_its_voice_when_gpu_readiness_changes() {
    let mut rig = fixture::start::<GpuVoice>();
    let (commands, mut events) = mpsc::unbounded_channel();
    let ready = resident(&rig, &commands);
    let mut pump = pump().await;

    for (run, segment, resident) in [
        (1, 0, None),
        (1, 1, Some(Arc::clone(&ready))),
        (2, 0, Some(Arc::clone(&ready))),
        (2, 1, Some(Arc::clone(&ready))),
        (2, 2, None),
        (3, 0, Some(Arc::clone(&ready))),
    ] {
        let (run, segment) = (RunId(run), SegmentId(segment));
        pump.speak(run, segment, 24_000, "There are 42.".to_owned(), resident);
        pump.credit(run, 8);
        if run == RunId(2) && segment.0 <= 1 {
            let (id, request) = timeout(WAIT, rig.next()).await.expect("GPU Speak");
            assert!(
                matches!(request, VoiceRequest::Speak { seq, text, .. } if seq == u64::from(segment.0) && text == "There are forty-two.")
            );
            if segment == SegmentId(0) {
                rig.reply(
                    id,
                    &VoiceReply::Pcm {
                        seq: 0,
                        pcm: vec![0, 8],
                    },
                )
                .await;
                rig.reply(
                    id,
                    &VoiceReply::Done {
                        seq: 0,
                        end: End::Spoken,
                    },
                )
                .await;
            } else {
                rig.reply(id, &VoiceReply::Refused(SpeakFailure::Native))
                    .await;
                assert!(matches!(
                    timeout(WAIT, events.recv()).await.expect("worker loss"),
                    Some(Command::Stop(11, LoadEvent::Lost))
                ));
            }
        }
        let event = timeout(WAIT, pump.next()).await.expect("synthesis event");
        if run == RunId(2) && segment != SegmentId(0) {
            assert_eq!(
                event,
                (
                    run,
                    TtsEvent::Failed {
                        segment: segment.0,
                        error: TtsError::Synthesis
                    }
                )
            );
        } else {
            assert_eq!(
                event,
                (
                    run,
                    TtsEvent::Pcm {
                        segment: segment.0,
                        samples: vec![if run == RunId(2) { 2048 } else { 0 }]
                    }
                )
            );
            assert_eq!(
                timeout(WAIT, pump.next()).await.expect("synthesis end"),
                (
                    run,
                    TtsEvent::Done {
                        segment: segment.0,
                        total: 1
                    }
                )
            );
        }
    }
    rig.actor.abort();
}

#[tokio::test]
async fn abandoning_a_gpu_reply_cancels_its_native_speak() {
    let mut rig = fixture::start::<GpuVoice>();
    let (commands, _) = mpsc::unbounded_channel();
    let ready = resident(&rig, &commands);
    let mut pump = pump().await;
    pump.speak(
        RunId(1),
        SegmentId(0),
        24_000,
        "Hello.".to_owned(),
        Some(Arc::clone(&ready)),
    );
    let (id, request) = timeout(WAIT, rig.next()).await.expect("GPU Speak");
    assert!(matches!(request, VoiceRequest::Speak { seq: 0, .. }));
    pump.cancel(RunId(1));
    let (cancel, request) = timeout(WAIT, rig.next()).await.expect("GPU Cancel");
    assert!(matches!(request, VoiceRequest::Cancel { seq: 0 }));
    rig.reply(
        id,
        &VoiceReply::Done {
            seq: 0,
            end: End::Cancelled,
        },
    )
    .await;
    rig.reply(cancel, &VoiceReply::Cancelled { found: true })
        .await;
    assert!(ready.usable());
    rig.actor.abort();
}
