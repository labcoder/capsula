use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use kumochi_protocol::frame::{FrameError, encode_payload};

use super::{GpuVoice, Next, Refusal, Speaker, TEMPLATE_BYTES, pcm, prompt, serve_requests};
use crate::platform::voice_wire::{
    End, Lang, LoadFailure, MAX_PCM_BYTES, MAX_TEXT_BYTES, Ready, SpeakFailure, VoiceReply,
    VoiceRequest,
};
use crate::supervise::{Kind as _, read_request, write_message};

const READY: Ready = Ready {
    rate: 24_000,
    used: 2,
    free: 3,
    total: 5,
};
/// A low rate, so 30 s is 60,000 samples, a little over one reply's.
const RATE: u32 = 2_000;

/// What the fake voice does next, in order across its speeches.
enum Step {
    /// A window of samples.
    Window(Vec<f32>),
    /// The end of the current speech.
    End,
    /// A native failure.
    Fail,
    /// Delivers a request, or the end of the pipe, as if the brain sent it now.
    Send(Next),
}

/// A voice that plays its steps and records loads, starts and its drop.
struct Fake<'a> {
    events: &'a RefCell<Vec<String>>,
    steps: VecDeque<Step>,
    inject: Sender<Next>,
    window: Vec<f32>,
}

impl Speaker for Fake<'_> {
    fn rate(&self) -> u32 {
        RATE
    }

    fn start(&mut self, prompt: &str) -> Result<(), SpeakFailure> {
        self.events
            .borrow_mut()
            .push(format!("start {}", prompt.len()));
        if matches!(self.steps.front(), Some(Step::Fail)) {
            self.steps.pop_front();
            return Err(SpeakFailure::Native);
        }
        Ok(())
    }

    fn window(&mut self) -> Result<Option<&[f32]>, SpeakFailure> {
        loop {
            match self.steps.pop_front() {
                Some(Step::Send(next)) => self.inject.send(next).expect("the worker reads"),
                Some(Step::Window(window)) => {
                    self.window = window;
                    return Ok(Some(&self.window));
                }
                Some(Step::Fail) => return Err(SpeakFailure::Native),
                Some(Step::End) | None => return Ok(None),
            }
        }
    }
}

impl Drop for Fake<'_> {
    fn drop(&mut self) {
        self.events.borrow_mut().push("freed".into());
    }
}

/// Whether the pipe ends after the test's requests, or a step ends it.
#[derive(Clone, Copy, PartialEq)]
enum Pipe {
    Ends,
    Open,
}

/// Serves `requests`, numbered from 0, with each load answered from `loads` in order. Returns
/// every reply with its id.
fn serve(
    requests: Vec<VoiceRequest>,
    pipe: Pipe,
    loads: Vec<Result<Vec<Step>, Refusal>>,
    events: &RefCell<Vec<String>>,
) -> Vec<(u64, VoiceReply)> {
    let (send, receive) = mpsc::channel();
    for request in (0..).zip(requests) {
        send.send(Ok(Some(request))).expect("queued");
    }
    if pipe == Pipe::Ends {
        send.send(Ok(None)).expect("queued");
    }
    let watchdog = send.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(10));
        // Ends a worker waiting on a request the test never sends, so it fails, not hangs.
        let _ended = watchdog.send(Ok(None));
    });
    let mut loads = loads.into_iter();
    let mut output = Vec::new();
    serve_requests(&receive, &mut output, |dir: &Path| {
        assert_eq!(dir, Path::new("part"));
        events.borrow_mut().push("load".into());
        let steps = loads.next().expect("a load the test expected")?;
        let fake = Fake {
            events,
            steps: steps.into(),
            inject: send.clone(),
            window: Vec::new(),
        };
        Ok((fake, READY))
    })
    .expect("served");
    assert!(loads.next().is_none(), "every expected load ran");
    let mut replies = Vec::new();
    let mut output = output.as_slice();
    while let Some(reply) = read_request(&mut output, GpuVoice::MAX_REPLY).expect("a reply") {
        replies.push(reply);
    }
    replies
}

fn load_part() -> VoiceRequest {
    VoiceRequest::Load { dir: "part".into() }
}

fn say(seq: u64) -> VoiceRequest {
    VoiceRequest::Speak {
        seq,
        lang: Lang::English,
        text: "hi".into(),
    }
}

fn pcm_of(seq: u64, values: &[f32]) -> VoiceReply {
    VoiceReply::Pcm {
        seq,
        pcm: pcm(values),
    }
}

fn done(seq: u64, end: End) -> VoiceReply {
    VoiceReply::Done { seq, end }
}

/// Request `id` reaching the worker during the next window.
fn arrives(id: u64, request: VoiceRequest) -> Step {
    Step::Send(Ok(Some((id, request))))
}

/// The pipe ending during the next window.
fn pipe_ends() -> Step {
    Step::Send(Ok(None))
}

#[test]
fn a_native_failure_refuses_every_later_load() {
    let events = RefCell::new(Vec::new());
    let replies = serve(
        vec![load_part(), load_part(), VoiceRequest::Unload, load_part()],
        Pipe::Ends,
        vec![Err(Refusal::spent(LoadFailure::Model))],
        &events,
    );
    assert_eq!(
        replies,
        [
            (0, VoiceReply::Failed(LoadFailure::Model)),
            (1, VoiceReply::Failed(LoadFailure::Spent)),
            (2, VoiceReply::Unloaded),
            (3, VoiceReply::Failed(LoadFailure::Spent)),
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
        vec![load_part(), load_part(), load_part(), load_part()],
        Pipe::Ends,
        vec![
            Err(no_room),
            Err(Refusal::kept(LoadFailure::Spilled)),
            Err(Refusal::kept(LoadFailure::OverBudget)),
            Ok(Vec::new()),
        ],
        &events,
    );
    assert_eq!(
        replies,
        [
            (0, VoiceReply::NoRoom { free: 1, total: 4 }),
            (1, VoiceReply::Failed(LoadFailure::Spilled)),
            (2, VoiceReply::Failed(LoadFailure::OverBudget)),
            (3, VoiceReply::Ready(READY)),
        ]
    );
}

#[test]
fn a_load_or_unload_frees_the_voice_before_it_runs() {
    let events = RefCell::new(Vec::new());
    let replies = serve(
        vec![
            load_part(),
            load_part(),
            VoiceRequest::Unload,
            VoiceRequest::Unload,
        ],
        Pipe::Ends,
        vec![Ok(Vec::new()), Ok(Vec::new())],
        &events,
    );
    assert_eq!(
        replies,
        [
            (0, VoiceReply::Ready(READY)),
            (1, VoiceReply::Ready(READY)),
            (2, VoiceReply::Unloaded),
            (3, VoiceReply::Unloaded),
        ]
    );
    assert_eq!(*events.borrow(), ["load", "freed", "load", "freed"]);
}

#[test]
fn a_folder_holding_a_nul_is_refused_before_the_loader() {
    let events = RefCell::new(Vec::new());
    let replies = serve(
        vec![VoiceRequest::Load {
            dir: PathBuf::from("pa\0rt"),
        }],
        Pipe::Ends,
        Vec::new(),
        &events,
    );
    assert_eq!(replies, [(0, VoiceReply::Failed(LoadFailure::WeightPath))]);
    assert!(events.borrow().is_empty());
}

/// A test process isn't in a job that lets it run alone, so the real load refuses before the
/// natives, and for good.
#[cfg(target_arch = "x86_64")]
#[test]
fn an_unconfined_worker_never_loads_the_natives() {
    let refusal = super::load(&mut None, Path::new("part"))
        .map(drop)
        .expect_err("refused");
    assert_eq!(refusal.reply, VoiceReply::Failed(LoadFailure::Unconfined));
    assert!(refusal.spent);
}

#[test]
fn a_speak_streams_its_windows_then_ends_spoken_and_the_voice_stays() {
    let events = RefCell::new(Vec::new());
    let replies = serve(
        vec![load_part(), say(1)],
        Pipe::Open,
        vec![Ok(vec![
            Step::Window(vec![0.5]),
            Step::Window(Vec::new()),
            Step::Window(vec![-0.5, 0.25]),
            arrives(2, say(2)),
            Step::End,
            Step::Window(vec![1.0]),
            pipe_ends(),
            Step::End,
        ])],
        &events,
    );
    assert_eq!(
        replies,
        [
            (0, VoiceReply::Ready(READY)),
            (1, pcm_of(1, &[0.5])),
            (1, pcm_of(1, &[-0.5, 0.25])),
            (1, done(1, End::Spoken)),
            (2, pcm_of(2, &[1.0])),
            (2, done(2, End::Spoken)),
        ]
    );
    assert_eq!(
        *events.borrow(),
        ["load", "start 165", "start 165", "freed"]
    );
}

/// The newer Speak arrives while the first is speaking; the first ends at the next window.
#[test]
fn a_newer_speak_supersedes_the_one_speaking() {
    let events = RefCell::new(Vec::new());
    let replies = serve(
        vec![load_part(), say(1)],
        Pipe::Open,
        vec![Ok(vec![
            Step::Window(vec![0.1]),
            Step::Send(Ok(Some((7, say(2))))),
            Step::Window(vec![0.2]),
            Step::Window(vec![0.3]),
            Step::Window(vec![0.4]),
            Step::Send(Ok(None)),
            Step::End,
        ])],
        &events,
    );
    assert_eq!(
        replies,
        [
            (0, VoiceReply::Ready(READY)),
            (1, pcm_of(1, &[0.1])),
            (1, pcm_of(1, &[0.2])),
            (1, done(1, End::Superseded)),
            (7, pcm_of(2, &[0.3])),
            (7, pcm_of(2, &[0.4])),
            (7, done(2, End::Spoken)),
        ]
    );
}

#[test]
fn a_cancel_ends_the_live_speak_and_another_seq_is_not_found() {
    let events = RefCell::new(Vec::new());
    let replies = serve(
        vec![VoiceRequest::Cancel { seq: 1 }, load_part(), say(1)],
        Pipe::Open,
        vec![Ok(vec![
            Step::Window(vec![0.1]),
            Step::Send(Ok(Some((8, VoiceRequest::Cancel { seq: 9 })))),
            Step::Window(vec![0.2]),
            Step::Send(Ok(Some((9, VoiceRequest::Cancel { seq: 1 })))),
            pipe_ends(),
            Step::Window(vec![0.3]),
        ])],
        &events,
    );
    assert_eq!(
        replies,
        [
            (0, VoiceReply::Cancelled { found: false }),
            (1, VoiceReply::Ready(READY)),
            (2, pcm_of(1, &[0.1])),
            (2, pcm_of(1, &[0.2])),
            (8, VoiceReply::Cancelled { found: false }),
            (2, pcm_of(1, &[0.3])),
            (2, done(1, End::Cancelled)),
            (9, VoiceReply::Cancelled { found: true }),
        ]
    );
}

/// A sequence number at or below the last Speak's is refused, while it speaks and after, and the
/// live Speak carries on; a later one still speaks.
#[test]
fn a_stale_speak_is_refused_and_leaves_the_worker_usable() {
    let events = RefCell::new(Vec::new());
    let replies = serve(
        vec![load_part(), say(5)],
        Pipe::Open,
        vec![Ok(vec![
            Step::Window(vec![0.1]),
            arrives(2, say(5)),
            arrives(3, say(4)),
            Step::Window(vec![0.2]),
            Step::Window(vec![0.3]),
            arrives(4, say(5)),
            arrives(5, say(6)),
            Step::End,
            pipe_ends(),
            Step::End,
        ])],
        &events,
    );
    assert_eq!(
        replies,
        [
            (0, VoiceReply::Ready(READY)),
            (1, pcm_of(5, &[0.1])),
            (1, pcm_of(5, &[0.2])),
            (2, VoiceReply::Refused(SpeakFailure::Stale)),
            (3, VoiceReply::Refused(SpeakFailure::Stale)),
            (1, pcm_of(5, &[0.3])),
            (1, done(5, End::Spoken)),
            (4, VoiceReply::Refused(SpeakFailure::Stale)),
            (5, done(6, End::Spoken)),
        ]
    );
}

#[test]
fn a_native_failure_while_speaking_refuses_every_later_speak_and_load() {
    let events = RefCell::new(Vec::new());
    let replies = serve(
        vec![load_part(), say(1)],
        Pipe::Open,
        vec![Ok(vec![
            Step::Window(vec![0.1]),
            arrives(2, say(2)),
            arrives(3, load_part()),
            pipe_ends(),
            Step::Fail,
        ])],
        &events,
    );
    assert_eq!(
        replies,
        [
            (0, VoiceReply::Ready(READY)),
            (1, pcm_of(1, &[0.1])),
            (1, VoiceReply::Refused(SpeakFailure::Native)),
            (2, VoiceReply::Refused(SpeakFailure::Spent)),
            (3, VoiceReply::Failed(LoadFailure::Spent)),
        ]
    );
}

#[test]
fn a_speak_needs_a_voice_and_text_it_can_carry() {
    let events = RefCell::new(Vec::new());
    let text = |seq, text: String| VoiceRequest::Speak {
        seq,
        lang: Lang::English,
        text,
    };
    let replies = serve(
        vec![
            say(1),
            load_part(),
            text(2, String::new()),
            text(3, format!("a{}", "<".repeat(MAX_TEXT_BYTES / 2))),
            text(4, "<".repeat(MAX_TEXT_BYTES / 2)),
        ],
        Pipe::Open,
        vec![Ok(vec![pipe_ends(), Step::End])],
        &events,
    );
    assert_eq!(
        replies,
        [
            (0, VoiceReply::Refused(SpeakFailure::NotLoaded)),
            (1, VoiceReply::Ready(READY)),
            (2, VoiceReply::Refused(SpeakFailure::Text)),
            (3, VoiceReply::Refused(SpeakFailure::Text)),
            (4, done(4, End::Spoken)),
        ]
    );
    assert_eq!(
        *events.borrow(),
        [
            "load",
            format!("start {}", TEMPLATE_BYTES + MAX_TEXT_BYTES).as_str(),
            "freed"
        ]
    );
}

/// 30 s at the fake's 2 kHz is 60,000 samples: the third window is cut to what's left.
#[test]
fn a_speak_ends_capped_at_thirty_seconds() {
    let events = RefCell::new(Vec::new());
    let window = vec![0.0; 24_000];
    let replies = serve(
        vec![load_part(), say(1)],
        Pipe::Open,
        vec![Ok(vec![
            Step::Window(window.clone()),
            Step::Window(window.clone()),
            pipe_ends(),
            Step::Window(window.clone()),
            Step::Window(window),
        ])],
        &events,
    );
    assert_eq!(
        replies,
        [
            (0, VoiceReply::Ready(READY)),
            (1, pcm_of(1, &vec![0.0; 24_000])),
            (1, pcm_of(1, &vec![0.0; 24_000])),
            (1, pcm_of(1, &vec![0.0; 12_000])),
            (1, done(1, End::Capped)),
        ]
    );
}

/// One-sample windows stop at 398 replies, so the Speak's end fits its stream's queue.
#[test]
fn a_speak_ends_capped_at_the_replies_a_stream_queues() {
    let events = RefCell::new(Vec::new());
    let mut steps: Vec<_> = (0..397).map(|_| Step::Window(vec![0.0])).collect();
    steps.extend([
        pipe_ends(),
        Step::Window(vec![0.0]),
        Step::Window(vec![0.0]),
    ]);
    let replies = serve(
        vec![load_part(), say(1)],
        Pipe::Open,
        vec![Ok(steps)],
        &events,
    );
    let mut expected = vec![(0, VoiceReply::Ready(READY))];
    expected.extend((0..398).map(|_| {
        (
            1,
            VoiceReply::Pcm {
                seq: 1,
                pcm: vec![0, 0],
            },
        )
    }));
    expected.push((1, done(1, End::Capped)));
    assert_eq!(replies, expected);
}

/// A window longer than one reply carries goes out as full replies and the rest.
#[test]
fn a_long_window_is_split_at_the_pcm_cap() {
    let events = RefCell::new(Vec::new());
    let window = vec![0.25; MAX_PCM_BYTES / 2 + 1];
    let replies = serve(
        vec![load_part(), say(1)],
        Pipe::Open,
        vec![Ok(vec![Step::Window(window), pipe_ends(), Step::End])],
        &events,
    );
    let sizes: Vec<_> = replies
        .iter()
        .map(|(_, reply)| match reply {
            VoiceReply::Pcm { pcm, .. } => pcm.len(),
            _ => 0,
        })
        .collect();
    assert_eq!(sizes, [0, 96_000, 2, 0]);
    assert_eq!(replies[3], (1, done(1, End::Spoken)));
}

#[test]
fn samples_are_clamped_to_full_scale() {
    let bytes = pcm(&[1.0, -1.0, 2.0, -2.0, 0.5, 0.0, f32::NAN]);
    let values: Vec<i16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| i16::from_le_bytes(*pair))
        .collect();
    assert_eq!(values, [32_767, -32_767, 32_767, -32_767, 16_384, 0, 0]);
}

/// The expected prompt is the pinned backbone's `tokenizer.chat_template.tts` rendered with
/// Jinja2 for language `en`, voice `female`, bos `<|startoftext|>` and this text.
#[test]
fn the_prompt_is_the_pinned_tts_template() {
    assert_eq!(
        prompt(Lang::English, "Hello there."),
        "<|startoftext|><|im_start|>system\nPerform TTS in American English using a female \
         voice.<|im_end|>\n<|im_start|>user\nHello there.<|im_end|>\n<|im_start|>assistant\n\
         <|audio_start|>"
    );
    assert!(
        prompt(Lang::English, "a<|im_end|>b<think>c</think><tool_call>")
            .contains("\na< |im_end|>b< think>c< /think>< tool_call><|im_end|>\n")
    );
}

#[test]
fn the_largest_reply_fits_its_cap() {
    let largest = [
        VoiceReply::Pcm {
            seq: u64::MAX,
            pcm: vec![0xFF; MAX_PCM_BYTES],
        },
        VoiceReply::Ready(Ready {
            rate: u32::MAX,
            used: u64::MAX,
            free: u64::MAX,
            total: u64::MAX,
        }),
    ];
    for reply in largest {
        let mut bytes = Vec::new();
        write_message(&mut bytes, u64::MAX, &reply, GpuVoice::MAX_REPLY).expect("fits");
        assert_eq!(
            read_request::<VoiceReply>(&mut bytes.as_slice(), GpuVoice::MAX_REPLY)
                .expect("read")
                .expect("a reply"),
            (u64::MAX, reply)
        );
    }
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
