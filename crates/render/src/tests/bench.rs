//! The hand-over's measurement, run in release by `cargo xtask bench render`: part a's direct
//! present (A), the same frame through a thread-less turn (B) and through the real thread (C),
//! paced at the refresh on the four-picture, 1,500-object fixture (docs/development/render.md).

use std::{
    sync::{
        Arc,
        atomic::Ordering::Relaxed,
        mpsc::{SyncSender, TrySendError, sync_channel},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use kumochi_protocol::message::SceneId;
use kumochi_scene::{Frame, GlobalBudget};
use kumochi_shell_core::presenter::{SceneCache, Stage as _};

use super::{allocation, fixture, render};
use crate::{
    BatchLease, Cursor, Drawn, Event, EventSink, Exit, FrameBuf, FrameLease, Gpu, HostId, Outcome,
    Renderer, Report, RequestId, Stager, View,
    limits::GPU_BUDGET,
    record,
    stage::{
        Control, Signal, Stage, Submission, Timer, Turn, count, fresh, probe, queues, refresh,
    },
};

/// Frames in one counted block of one arm: ten seconds at 144 Hz, so outside-load samples line up
/// with whole blocks.
const BLOCK: usize = 1_440;
/// Frames in one block of the warm-up round, which is neither printed nor counted.
const WARM: usize = 600;
/// Blocks of each arm, A, B and C interleaved with their order rotated, after one more that warms
/// them and is neither printed nor counted.
const ROUNDS: usize = 3;

struct Route(SyncSender<Event>);

impl EventSink for Route {
    fn post(&self, event: Event) -> Result<(), Event> {
        self.0
            .try_send(event)
            .map_err(|(TrySendError::Full(event) | TrySendError::Disconnected(event))| event)
    }
}

/// Sleeps to the next refresh, where a tick-driven producer submits.
fn pace() {
    let now = Instant::now();
    let (at, _) = refresh(now).expect("the compositor's timing");
    thread::sleep(at.saturating_duration_since(now));
}

/// Lists the four views, the last held until `hold`.
fn write(
    buf: &mut FrameBuf,
    frames: &[Frame],
    caches: &mut [Box<dyn SceneCache>],
    hold: Option<Instant>,
) {
    buf.clear();
    for (scene, (frame, cache)) in frames.iter().zip(caches).enumerate() {
        let last = hold.filter(|_| scene == 3);
        let scene = SceneId(u64::try_from(scene).expect("four scenes"));
        record(buf, scene, last, frame, &mut **cache).expect("the frame records");
    }
}

/// The wall clock in UTC epoch milliseconds, for lining a block up with outside samples.
fn epoch_ms() -> u128 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.expect("the clock is past 1970").as_millis()
}

/// Runs one frame of an arm, adding its wall time to `walls` and this thread's cycles to `cycles`.
fn timed<T>(walls: &mut Vec<Duration>, cycles: &mut u64, frame: impl FnOnce() -> T) -> T {
    let started = probe::cycles(None);
    let timer = Instant::now();
    let answer = frame();
    walls.push(timer.elapsed());
    *cycles += probe::cycles(None) - started;
    answer
}

/// p50 and p99 in microseconds.
fn spread(samples: &mut [Duration]) -> [f64; 2] {
    samples.sort_unstable();
    [50, 99].map(|q| samples[(samples.len() - 1) * q / 100].as_secs_f64() * 1e6)
}

#[test]
#[expect(clippy::too_many_lines, reason = "one measurement, read top to bottom")]
#[ignore = "a measurement on the hardware adapter, run by cargo xtask bench render"]
fn the_hand_over_against_a_direct_present() {
    let mut budget = GlobalBudget::default();
    let stager = Stager::new();
    let views: Vec<_> = [500, 500, 250, 250]
        .into_iter()
        .enumerate()
        .map(|(n, count)| fixture::view(&format!("v{n}"), &fixture::squares(count), &mut budget))
        .collect();
    let mut caches: Vec<_> = views.iter().map(|view| stager.stage(view)).collect();
    let frames: Vec<_> = views.iter().map(fixture::sample).collect();

    let id = fresh();
    let (sender, controls, inbox) = queues(id);
    let (route, events) = sync_channel(9);
    let signal = Arc::new(Signal::new().expect("an event"));
    let mut stage = Stage::new(
        inbox,
        Box::new(Route(route)),
        signal,
        Timer::new().expect("a timer"),
    );
    stage.lend(Gpu::open(GPU_BUDGET).expect("a Direct3D 12 device"));
    let host = HostId::next();
    let open = Control::Open {
        request: RequestId::next(),
        host,
    };
    controls.try_send(open).expect("a control slot");
    stage.turn(&Instant::now);
    let submit = |stage: &mut Stage, buf: FrameLease, input: Option<BatchLease>| {
        let item = Submission {
            host,
            id: crate::SubmissionId::next(),
            buf,
            input,
        };
        sender.try_send(item).expect("a frame slot");
        stage.turn(&Instant::now);
        let event = events.try_iter().last().expect("the frame's answer");
        event.into_parts()
    };
    let mut buf = FrameLease::new(id);
    write(&mut buf, &frames, &mut caches, None);
    let mut batch = BatchLease::new(id);
    for cache in &caches {
        assert_eq!(batch.add(render(&**cache), Cursor::START), Ok(None));
    }
    let (report, home, batch_home) = submit(&mut stage, buf, Some(batch));
    let presented = [Some(Outcome::Presented); 4];
    let built =
        matches!(report, Report::Frame { outcomes, taken: Some(4), .. } if outcomes == presented);
    assert!(built, "{report:?}");
    let mut buf = home.expect("its buffer");
    let mut batch = batch_home.expect("its batch");
    let scale = stage.window().expect("a live host").opened().scale;
    let view = View {
        origin: [0.0; 2],
        scale,
    };

    let (route, through) = sync_channel(9);
    let mut renderer = Renderer::new(Box::new(Route(route)));
    let (thread_host, _) = renderer.open().expect("the thread starts");
    let opened = renderer.settle(through.recv().expect("the open's receipt"));
    let report = opened.map(|answer| answer.report);
    let ok = matches!(report, Some(Report::Opened { result: Ok(_), .. }));
    assert!(ok, "{report:?}");
    let mut first = true;
    let mut totals = [[0_usize; 2]; 3];
    for round in 0..=ROUNDS {
        for arm in (0..3).map(|n| (n + round) % 3) {
            let block = if round == 0 { WARM } else { BLOCK };
            let (mut walls, mut cycles, mut counts) = (Vec::with_capacity(BLOCK), 0, [0; 2]);
            let stage_start = probe::cycles(Some(renderer.thread().expect("the stage thread")));
            let start_ms = epoch_ms();
            match arm {
                0 => {
                    let (gpu, surface, slots) = stage.direct();
                    let built: Vec<_> = slots.iter().flatten().collect();
                    for _ in 0..block {
                        pace();
                        let (drawn, [allocated, freed]) = timed(&mut walls, &mut cycles, || {
                            allocation::activity(|| gpu.present(surface, &buf, &built, view))
                        });
                        let all = Drawn {
                            drawn: 4,
                            empty: 0,
                            unbuilt: 0,
                        };
                        assert_eq!(drawn, Ok(all), "a direct present draws all four");
                        counts = [counts[0] + allocated, counts[1] + freed];
                    }
                }
                1 => {
                    for _ in 0..block {
                        pace();
                        let ((report, home, _), [allocated, freed]) =
                            timed(&mut walls, &mut cycles, || {
                                allocation::activity(|| submit(&mut stage, buf, None))
                            });
                        buf = home.expect("its buffer");
                        let shown = matches!(
                            report,
                            Report::Frame { outcomes, .. } if outcomes == presented
                        );
                        assert!(shown, "{report:?}");
                        counts = [counts[0] + allocated, counts[1] + freed];
                    }
                }
                _ => {
                    for _ in 0..block {
                        let mut lent = renderer.buffer().expect("a buffer at home");
                        write(&mut lent, &frames, &mut caches, None);
                        let input = first.then(|| {
                            let mut batch = renderer.input().expect("the batch at home");
                            for cache in &caches {
                                assert_eq!(batch.add(render(&**cache), Cursor::START), Ok(None));
                            }
                            batch
                        });
                        first = false;
                        pace();
                        let answer = timed(&mut walls, &mut cycles, || {
                            renderer
                                .submit(thread_host, lent, input)
                                .expect("the frame is admitted");
                            renderer.settle(through.recv().expect("the frame's answer"))
                        });
                        let report = answer.map(|answer| answer.report);
                        let shown = matches!(
                            report,
                            Some(Report::Frame { outcomes, .. }) if outcomes == presented
                        );
                        assert!(shown, "{report:?}");
                    }
                }
            }
            let end_ms = epoch_ms();
            let stage_cycles =
                probe::cycles(Some(renderer.thread().expect("the stage thread"))) - stage_start;
            if round == 0 {
                continue;
            }
            let [p50, p99] = spread(&mut walls);
            let frames = u64::try_from(BLOCK).expect("a block");
            totals[arm] = [totals[arm][0] + counts[0], totals[arm][1] + counts[1]];
            // The counter is this thread's, so the stage thread's allocations are unmeasured.
            let counted = if arm == 2 {
                "allocations_per_frame=uncounted frees_per_frame=uncounted held=uncounted"
                    .to_owned()
            } else {
                format!(
                    "allocations_per_frame={} frees_per_frame={} held={}",
                    counts[0] / BLOCK,
                    counts[1] / BLOCK,
                    counts[0].cast_signed() - counts[1].cast_signed()
                )
            };
            eprintln!(
                "render arm={} round={round} start_ms={start_ms} end_ms={end_ms} p50_us={p50:.1} \
                 p99_us={p99:.1} cycles={} stage_cycles={} {counted}",
                ["A", "B", "C"][arm],
                cycles / frames,
                stage_cycles / frames,
            );
        }
    }

    thread::sleep(Duration::from_millis(100));
    let thread = renderer.thread().expect("the stage thread");
    let (turns, cycles) = (count::TURNS.load(Relaxed), probe::cycles(Some(thread)));
    thread::sleep(Duration::from_secs(10));
    let idle = count::TURNS.load(Relaxed) - turns;
    let idle_cycles = probe::cycles(Some(renderer.thread().expect("the stage thread"))) - cycles;
    eprintln!("render idle seconds=10 turns={idle} stage_cycles={idle_cycles}");

    let mut late = Vec::with_capacity(200);
    for n in 0..200_u32 {
        pace();
        let (_, period) = refresh(Instant::now()).expect("the compositor's timing");
        let hold = Instant::now() + Duration::from_millis(20) + period * n / 200;
        write(&mut buf, &frames, &mut caches, Some(hold));
        assert_eq!(batch.add(render(&*caches[3]), Cursor::START), Ok(None));
        let (_, home, batch_home) = submit(&mut stage, buf, Some(batch));
        buf = home.expect("its buffer");
        batch = batch_home.expect("its batch");
        let Turn::Idle(Some(due)) = stage.turn(&Instant::now) else {
            panic!("the hold is due");
        };
        assert!(
            stage.sleep(Some(due), Instant::now()).is_some(),
            "the timer wakes"
        );
        stage.turn(&Instant::now);
        late.push(Instant::now().saturating_duration_since(hold));
    }
    let [p50, p99] = spread(&mut late);
    let most = late.last().map_or(0.0, |max| max.as_secs_f64() * 1e6);
    eprintln!("render holds=200 late_p50_us={p50:.1} late_p99_us={p99:.1} late_max_us={most:.1}");
    eprintln!(
        "render in_flight_most={} turns_at_limit={}",
        count::MOST.load(Relaxed),
        count::FULL.load(Relaxed)
    );
    assert_eq!(totals[1], totals[0], "B allocates and frees what A does");
    assert_eq!(idle, 0, "the idle stage takes no turn");
    assert_eq!(renderer.shutdown().wait(), Exit::Ended);
}
