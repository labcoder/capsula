//! The hand-over's measurement, run in release by `cargo xtask bench render`: part a's direct
//! present (A), the same frame through a thread-less turn (B) and through the real thread (C),
//! paced at the refresh on the four-picture, 1,500-object fixture (docs/development/render.md).
//! The painter's, run by `cargo xtask bench painter`: recording alone against the painter.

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
use kumochi_shell_core::presenter::{self, SceneCache, Stage as _, fixture::step};

use super::{
    FAMILY, allocation, fixture,
    painter::{presenter_of, shown_host},
    render,
};
use crate::{
    BatchLease, Cursor, Drawn, Event, EventSink, Exit, FrameBuf, FrameLease, Gpu, HostId, Open,
    Outcome, Painter, Renderer, Report, RequestId, Stager, View,
    limits::{GPU_BUDGET, PICTURES},
    record,
    stage::{
        Control, Inbox, Signal, Stage, Submission, Timer, Turn, Woke, count, fresh, probe, queues,
        refresh,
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
        FAMILY.to_owned(),
    );
    stage.lend(Gpu::open(GPU_BUDGET).expect("a Direct3D 12 device"));
    let host = HostId::next();
    let open = Control::Open {
        open: Open::default(),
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
    let mut renderer = Renderer::new(Box::new(Route(route)), FAMILY);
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
        // The frame's marker wakes the stage first; the hold is the timer's.
        loop {
            let Turn::Idle(Some(due)) = stage.turn(&Instant::now) else {
                panic!("the hold is due");
            };
            let woke = stage.sleep(Some(due), Instant::now());
            if woke.expect("the wait holds") == Woke::Timer {
                break;
            }
        }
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

/// The fake stage's answer to the oldest queued frame, made on the owner thread: every listed
/// picture is presented and every part of a batch that rode is built. Whether a batch rode.
fn presented(inbox: &Inbox) -> (Event, bool) {
    let frame = inbox.frame().expect("a frame is queued");
    let rode = frame.input.as_ref().map(|batch| batch.parts().count());
    let mut outcomes = [None; PICTURES];
    for (place, _) in outcomes.iter_mut().zip(frame.buf.pictures()) {
        *place = Some(Outcome::Presented);
    }
    let report = Report::Frame {
        host: frame.host,
        submission: frame.id,
        at: Instant::now(),
        outcomes,
        taken: rode.map(|parts| u32::try_from(parts).expect("four parts")),
        tick: None,
    };
    (
        Event::frame(inbox, report, frame.buf, frame.input),
        rode.is_some(),
    )
}

#[test]
#[ignore = "a measurement of the owner thread, run by cargo xtask bench painter"]
fn the_painter_against_recording_alone() {
    let scenes = [500, 500, 250, 250]
        .into_iter()
        .zip(1..)
        .map(|(count, id)| {
            let steps = fixture::squares(count).into_iter();
            let steps = steps.map(|body| step(&format!(r#"{{"step":{body}}}"#)));
            (SceneId(id), steps.collect())
        });
    let (_presenter, frames, now) = presenter_of(scenes.collect());
    let (renderer, inbox) = Renderer::linked(|| {});
    let mut painter = Painter::with(renderer);
    shown_host(&mut painter, &inbox, &frames, now);
    let timer = Instant::now();
    assert!(painter.paint(&frames.borrow(), now).submitted);
    let cold = timer.elapsed().as_secs_f64() * 1e6;
    let (event, rode) = presented(&inbox);
    assert!(rode, "the cold frame copies the four views");
    painter.take(event, &frames.borrow(), now);
    eprintln!("painter cold_copy_us={cold:.1} views=4 objects=1500");

    let mut buf = FrameBuf::new();
    let mut totals = [[0_usize; 2]; 2];
    let mut p99s = [[0.0; 2]; ROUNDS + 1];
    let mut p50s = p99s;
    let mut two = Vec::with_capacity(2);
    for round in 0..=ROUNDS {
        for arm in (0..2).map(|n| (n + round) % 2) {
            let block = if round == 0 { WARM } else { BLOCK };
            let (mut walls, mut cycles, mut counts) = (Vec::with_capacity(BLOCK), 0, [0; 2]);
            let start_ms = epoch_ms();
            for _ in 0..block {
                pace();
                two.clear();
                let [allocated, freed] = if arm == 0 {
                    let (failed, counted) = timed(&mut two, &mut cycles, || {
                        allocation::activity(|| {
                            buf.clear();
                            frames.borrow().paint_with(|ticket, frame, cache| {
                                record(&mut buf, ticket.scene, ticket.hold_until, frame, cache)
                                    .map(|_| presenter::Drawn::Later)
                            })
                        })
                    });
                    assert!(!failed, "the four views record");
                    counted
                } else {
                    let (pass, drawn) = timed(&mut two, &mut cycles, || {
                        allocation::activity(|| painter.paint(&frames.borrow(), now))
                    });
                    assert_eq!((pass.submitted, pass.failed), (true, false));
                    let (event, rode) = presented(&inbox);
                    assert!(!rode, "a warm frame copies nothing");
                    let (taken, took) = timed(&mut two, &mut cycles, || {
                        allocation::activity(|| painter.take(event, &frames.borrow(), now))
                    });
                    assert!(!taken.failed);
                    [drawn[0] + took[0], drawn[1] + took[1]]
                };
                walls.push(two.iter().sum());
                counts = [counts[0] + allocated, counts[1] + freed];
            }
            let end_ms = epoch_ms();
            if round == 0 {
                continue;
            }
            let [p50, p99] = spread(&mut walls);
            (p50s[round][arm], p99s[round][arm]) = (p50, p99);
            totals[arm] = [totals[arm][0] + counts[0], totals[arm][1] + counts[1]];
            eprintln!(
                "painter arm={} round={round} start_ms={start_ms} end_ms={end_ms} p50_us={p50:.1} \
                 p99_us={p99:.1} cycles={} allocations={} frees={}",
                ["A", "B"][arm],
                cycles / u64::try_from(BLOCK).expect("a block"),
                counts[0],
                counts[1],
            );
        }
        if round > 0 {
            eprintln!(
                "painter round={round} b_minus_a_p50_us={:.1} b_minus_a_p99_us={:.1}",
                p50s[round][1] - p50s[round][0],
                p99s[round][1] - p99s[round][0],
            );
        }
    }
    assert_eq!(
        totals[1],
        [0, 0],
        "B allocates and frees nothing per frame once warm"
    );
}

/// How long each step of the memory measurement holds before its sample, so a release the driver
/// defers has landed.
const SETTLE: Duration = Duration::from_secs(10);

/// Prints this process's memory in MiB, to one decimal place, under `step`.
fn sample(step: &str) {
    let tenths = |bytes: u64| {
        let tenths = bytes * 10 / (1024 * 1024);
        format!("{}.{}", tenths / 10, tenths % 10)
    };
    let [committed, resident, local, shared] = probe::memory();
    eprintln!(
        "memory step={step} at_ms={} committed_mib={} working_set_mib={} gpu_dedicated_mib={} \
         gpu_shared_mib={}",
        epoch_ms(),
        tenths(committed),
        tenths(resident),
        tenths(local),
        tenths(shared),
    );
}

/// A wgpu future, ready when made on a native back end.
fn ready<T>(future: impl Future<Output = T>) -> T {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match std::pin::pin!(future).poll(&mut context) {
        std::task::Poll::Ready(value) => value,
        std::task::Poll::Pending => panic!("wgpu's native futures are ready when made"),
    }
}

/// A second device in the process, opened as `NativeShell`'s shader renderer opens its own at the
/// pinned revision (Direct3D 12, low power, its limits and memory hint), with one pipeline drawn
/// once, so the runtime, driver and compiler state the shell's shader Kumo loads is already here.
fn shader_device() -> (wgpu::Device, wgpu::Queue) {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        flags: wgpu::InstanceFlags::empty(),
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = ready(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        ..wgpu::RequestAdapterOptions::default()
    }))
    .expect("an adapter");
    let required_limits = wgpu::Limits {
        max_non_sampler_bindings: 65_536,
        ..wgpu::Limits::downlevel_webgl2_defaults()
    }
    .using_resolution(adapter.limits());
    let (device, queue) = ready(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits,
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        ..wgpu::DeviceDescriptor::default()
    }))
    .expect("a device");
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(
            "@vertex fn v(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
                return vec4f(vec2f(f32(i & 1u), f32(i >> 1u)) * 4.0 - 1.0, 0.0, 1.0);
            }
            @fragment fn f() -> @location(0) vec4f { return vec4f(1.0, 0.5, 0.0, 1.0); }"
                .into(),
        ),
    });
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: None,
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: None,
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(format.into())],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: 512,
            height: 512,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations::default(),
            })],
            ..wgpu::RenderPassDescriptor::default()
        });
        pass.set_pipeline(&pipeline);
        pass.draw(0..3, 0..1);
    }
    queue.submit([encoder.finish()]);
    let wait = wgpu::PollType::Wait {
        submission_index: None,
        timeout: Some(Duration::from_secs(10)),
    };
    device
        .poll(wait)
        .expect("the shader device's frame finishes");
    (device, queue)
}

/// The next answer through the thread's route, settled by the renderer.
fn answer(renderer: &mut Renderer, through: &std::sync::mpsc::Receiver<Event>) -> Report {
    let event = through
        .recv_timeout(Duration::from_secs(10))
        .expect("the stage answers");
    renderer.settle(event).expect("an answer").report
}

/// Submits the first `views` of the four views to `host`, with the geometry of `build` in the
/// batch, and waits for its answer: every listed picture presented.
fn draw(
    renderer: &mut Renderer,
    through: &std::sync::mpsc::Receiver<Event>,
    host: HostId,
    (frames, caches): (&[Frame], &mut [Box<dyn SceneCache>]),
    views: usize,
    build: std::ops::Range<usize>,
) {
    let mut lent = renderer.buffer().expect("a buffer at home");
    write(&mut lent, &frames[..views], &mut caches[..views], None);
    let mut batch = renderer.input().expect("the batch at home");
    for cache in &caches[build] {
        assert_eq!(batch.add(render(&**cache), Cursor::START), Ok(None));
    }
    renderer
        .submit(host, lent, Some(batch))
        .expect("the frame is admitted");
    let report = answer(renderer, through);
    let presented = matches!(
        report,
        Report::Frame { outcomes, .. }
            if outcomes.iter().take(views).all(|outcome| *outcome == Some(Outcome::Presented))
    );
    assert!(presented, "{report:?}");
}

#[test]
#[ignore = "a measurement on the hardware adapter that shows a host, run by cargo xtask bench memory"]
fn the_drawing_device_across_a_host_s_life() {
    // The whole measurement, teardown included, ends by this deadline or fails the process; the
    // sender's drop at the test's end, or its unwind, stands the watchdog down.
    let (_armed, deadline) = sync_channel::<()>(0);
    thread::spawn(move || {
        let waited = deadline.recv_timeout(Duration::from_secs(300));
        if waited == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            eprintln!("memory deadline_s=300 passed");
            std::process::exit(1);
        }
    });
    let mut budget = GlobalBudget::default();
    let stager = Stager::new();
    let views: Vec<_> = [500, 500, 250, 250]
        .into_iter()
        .enumerate()
        .map(|(n, count)| fixture::view(&format!("v{n}"), &fixture::squares(count), &mut budget))
        .collect();
    let mut caches: Vec<_> = views.iter().map(|view| stager.stage(view)).collect();
    let frames: Vec<_> = views.iter().map(fixture::sample).collect();
    probe::memory();
    sample("start");
    let shader = shader_device();
    thread::sleep(SETTLE);
    sample("shader");
    let (route, through) = sync_channel(9);
    let mut renderer = Renderer::new(Box::new(Route(route)), FAMILY);
    thread::sleep(SETTLE);
    sample("renderer");
    for round in ["first", "second"] {
        let started = Instant::now();
        let (host, _) = renderer.open().expect("the open is sent");
        let report = answer(&mut renderer, &through);
        let opened = started.elapsed();
        assert!(
            matches!(report, Report::Opened { result: Ok(_), .. }),
            "{report:?}"
        );
        draw(
            &mut renderer,
            &through,
            host,
            (&frames, &mut caches),
            1,
            0..1,
        );
        let first = started.elapsed();
        eprintln!(
            "memory round={round} open_ms={:.1} first_present_ms={:.1}",
            opened.as_secs_f64() * 1e3,
            first.as_secs_f64() * 1e3
        );
        thread::sleep(SETTLE);
        sample(&format!("{round}-one"));
        draw(
            &mut renderer,
            &through,
            host,
            (&frames, &mut caches),
            4,
            1..4,
        );
        thread::sleep(SETTLE);
        sample(&format!("{round}-four"));
        renderer
            .barrier([None; PICTURES], None)
            .expect("the barrier is sent");
        let report = answer(&mut renderer, &through);
        assert!(
            matches!(report, Report::Barrier { cleared: true, .. }),
            "{report:?}"
        );
        sample(&format!("{round}-clear"));
        thread::sleep(SETTLE);
        sample(&format!("{round}-clear+10s"));
        renderer.retire(host).expect("the retire is sent");
        let report = answer(&mut renderer, &through);
        assert!(
            matches!(report, Report::Retired { gone: true, .. }),
            "{report:?}"
        );
        sample(&format!("{round}-retired"));
        thread::sleep(SETTLE);
        sample(&format!("{round}-retired+10s"));
    }
    assert_eq!(renderer.shutdown().wait(), Exit::Ended);
    thread::sleep(SETTLE);
    sample("ended");
    drop(shader);
}
