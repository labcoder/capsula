//! Standalone timing workloads for the renderer. Build them with `cargo bench --no-run` and run
//! the printed executable with one workload name, one at a time on an otherwise idle machine.
#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "timing samples and usage are the benchmark output"
)]

use std::{
    hint::black_box,
    process::ExitCode,
    time::{Duration, Instant},
};

use kumochi_protocol::message::SceneId;
use kumochi_render::{
    BuildInput, Built, Cursor, FrameBuf, Gpu, GpuFailure, Mesh, RenderCache, Stager, View, record,
};
use kumochi_scene::GlobalBudget;
use kumochi_shell_core::presenter::{SceneCache, Stage};

#[path = "../../scene/tests/support/allocation.rs"]
#[expect(
    dead_code,
    reason = "the shared test allocator includes additional instrumentation"
)]
mod allocation;
#[path = "../../scene/benches/workloads/dispatch.rs"]
mod dispatch;
#[path = "../src/tests/fixture.rs"]
#[expect(
    dead_code,
    reason = "the shared fixtures also build views only the tests draw"
)]
mod fixture;

fn main() -> ExitCode {
    dispatch::run(&[
        ("mesh_at_limits", mesh_at_limits),
        ("upload_at_limits", upload_at_limits),
        ("draw_at_limits", draw_at_limits),
        ("copy_labels", copy_labels),
        ("record_frame", record_frame),
    ])
}

fn render(cache: &dyn SceneCache) -> &RenderCache {
    let cache: &dyn std::any::Any = cache;
    cache.downcast_ref().expect("a render cache")
}

fn report(workload: &str, samples: &mut [Duration], extra: &str) {
    samples.sort_unstable();
    let at = |q: usize| samples[(samples.len() - 1) * q / 100].as_secs_f64() * 1e6;
    println!(
        "workload={workload} samples={} p50_us={:.1} p99_us={:.1} max_us={:.1} {extra}",
        samples.len(),
        at(50),
        at(99),
        at(100)
    );
}

/// The owner's copy and the stage's mesh build of one view at the global paint caps.
fn mesh_at_limits() {
    let view = fixture::view(
        "limits",
        &fixture::at_limits(),
        &mut GlobalBudget::default(),
    );
    let stager = Stager::new();
    let boxed = stager.stage(&view);
    let cache = render(&*boxed);
    let mut input = BuildInput::new();
    let mut mesh = Mesh::new();
    let (mut copies, mut builds) = (Vec::with_capacity(64), Vec::with_capacity(64));
    for run in 0..72 {
        input.wipe();
        let timer = Instant::now();
        let rest = input
            .add(black_box(cache), Cursor::START)
            .expect("the view copies");
        assert_eq!(rest, None, "the view fits one batch");
        let copy = timer.elapsed();
        let timer = Instant::now();
        mesh.begin(cache.id());
        mesh.extend(black_box(&input)).expect("the view builds");
        mesh.finish().expect("in one batch");
        let build = timer.elapsed();
        if run >= 8 {
            copies.push(copy);
            builds.push(build);
        }
    }
    let counts = format!(
        "vertices={} indices={} fixed_bytes={} input={input:?}",
        mesh.vertices().len(),
        mesh.indices().len(),
        stager.fixed_bytes()
    );
    report("copy-at-limits", &mut copies, "");
    report("mesh-at-limits", &mut builds, &counts);
}

/// Uploading one view's mesh at the global paint caps to the default adapter, then the
/// submission that carries its writes: an empty frame drawn into a small image. The budget holds
/// about forty of the mesh, so a GPU that falls behind answers `Budget` and the loop waits for it
/// outside the timed spans.
fn upload_at_limits() {
    /// Samples the store holds.
    const MOST: usize = 32_768;
    /// Requested bytes the device may hold.
    const BUDGET: u64 = 64 << 20;
    /// Waits for the GPU, a millisecond each, a run makes before it gives up.
    const WAITS: u32 = 10_000;
    let view = fixture::view(
        "limits",
        &fixture::at_limits(),
        &mut GlobalBudget::default(),
    );
    let boxed = Stager::new().stage(&view);
    let cache = render(&*boxed);
    let mut input = BuildInput::new();
    let rest = input.add(cache, Cursor::START).expect("the view copies");
    assert_eq!(rest, None, "the view fits one batch");
    let mut mesh = Mesh::new();
    mesh.begin(cache.id());
    mesh.extend(&input).expect("the view builds");
    mesh.finish().expect("in one batch");
    let mut gpu = Gpu::open(BUDGET).expect("a Direct3D 12 device");
    let target = gpu.target(64, 64).expect("a small image");
    let frame = FrameBuf::new();
    let origin = View {
        origin: [0.0, 0.0],
        scale: 1.0,
    };
    // Three seconds of uploads whatever their pace, so a once-a-second sampler sees whole
    // intervals; samples are kept only while the store has room.
    let (mut uploads, mut submits) = (Vec::with_capacity(MOST), Vec::with_capacity(MOST));
    let started = Instant::now();
    let (mut run, mut waits) = (0_u32, 0_u32);
    while run < 72 || started.elapsed() < Duration::from_secs(3) {
        let timer = Instant::now();
        let uploaded = gpu.upload(black_box(&mesh), None);
        let upload = timer.elapsed();
        // Released meshes hold the budget until the GPU retires the submissions that read them.
        if matches!(uploaded, Err(GpuFailure::Budget)) {
            waits += 1;
            assert!(waits <= WAITS, "the GPU retires what the loop releases");
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        let built = uploaded.expect("the mesh uploads");
        let timer = Instant::now();
        gpu.draw(&target, &frame, None, &[], origin)
            .expect("the frame draws");
        let submit = timer.elapsed();
        assert!(
            gpu.release_built(built).is_ok(),
            "the device's own geometry"
        );
        if run >= 8 && uploads.len() < MOST {
            uploads.push(upload);
            submits.push(submit);
        }
        run += 1;
    }
    let active = started.elapsed().as_secs_f64();
    let counts = format!(
        "vertices={} indices={} pieces={} runs={run} seconds={active:.3} waits={waits} \
         wait_bound={WAITS}",
        mesh.vertices().len(),
        mesh.indices().len(),
        mesh.pieces().len()
    );
    report("upload-at-limits", &mut uploads, &counts);
    report("submit-after-upload", &mut submits, "");
}

/// One draw of a frame at the global object cap, the four views of stroked squares
/// `record_frame` writes, each from its own uploaded geometry, into one image on the default
/// adapter. Only the draw is timed; setup and the pacing between draws are outside it.
fn draw_at_limits() {
    /// Samples the store holds.
    const MOST: usize = 32_768;
    let mut budget = GlobalBudget::default();
    let stager = Stager::new();
    let views: Vec<_> = [500, 500, 250, 250]
        .into_iter()
        .enumerate()
        .map(|(n, count)| fixture::view(&format!("v{n}"), &fixture::squares(count), &mut budget))
        .collect();
    let mut caches: Vec<_> = views.iter().map(|view| stager.stage(view)).collect();
    let mut gpu = Gpu::open(1 << 30).expect("a Direct3D 12 device");
    let mut input = BuildInput::new();
    let mut mesh = Mesh::new();
    let built: Vec<Built> = caches
        .iter()
        .map(|boxed| {
            let cache = render(&**boxed);
            input.wipe();
            let rest = input.add(cache, Cursor::START).expect("the view copies");
            assert_eq!(rest, None, "the view fits one batch");
            mesh.begin(cache.id());
            mesh.extend(&input).expect("the view builds");
            mesh.finish().expect("in one batch");
            gpu.upload(&mesh, None).expect("the mesh uploads")
        })
        .collect();
    let shown: Vec<&Built> = built.iter().collect();
    let mut buf = FrameBuf::new();
    for (scene, (view, cache)) in views.iter().zip(&mut caches).enumerate() {
        let scene = SceneId(u64::try_from(scene).expect("four scenes"));
        record(&mut buf, scene, None, &fixture::sample(view), &mut **cache)
            .expect("the frame records");
    }
    let target = gpu.target(256, 256).expect("an image");
    let origin = View {
        origin: [0.0, 0.0],
        scale: 1.0,
    };
    // Three seconds of draws whatever their pace, so a once-a-second sampler sees whole
    // intervals; samples are kept only while the store has room.
    let mut samples = Vec::with_capacity(MOST);
    let started = Instant::now();
    let mut run = 0_u32;
    while run < 72 || started.elapsed() < Duration::from_secs(3) {
        let timer = Instant::now();
        let drawn = gpu
            .draw(&target, black_box(&buf), None, &shown, origin)
            .expect("the frame draws");
        let draw = timer.elapsed();
        black_box(drawn);
        if run >= 8 && samples.len() < MOST {
            samples.push(draw);
        }
        run += 1;
        // Paced outside the span: one frame of this size takes the GPU far under a millisecond,
        // so submissions can't pile up, and three seconds bound them to a few thousand.
        std::thread::sleep(Duration::from_millis(1));
    }
    let active = started.elapsed().as_secs_f64();
    let records: usize = buf
        .pictures()
        .iter()
        .map(|picture| buf.records(picture).len())
        .sum();
    let counts = format!(
        "pictures={} records={records} runs={run} seconds={active:.3}",
        buf.pictures().len()
    );
    report("draw-at-limits", &mut samples, &counts);
}

/// The owner's copy of a view whose labels pass one batch: thirteen tables at the cell cap,
/// about 1.6 MB of number text, copied batch by batch with a wipe after each.
fn copy_labels() {
    let view = fixture::view("tables", &fixture::tables(), &mut GlobalBudget::default());
    let boxed = Stager::new().stage(&view);
    let cache = render(&*boxed);
    let mut input = BuildInput::new();
    let mut samples = Vec::with_capacity(64);
    let mut batches = 0;
    for run in 0..72 {
        batches = 0;
        let timer = Instant::now();
        let mut from = Some(Cursor::START);
        while let Some(at) = from {
            from = input.add(black_box(cache), at).expect("each batch copies");
            input.wipe();
            batches += 1;
        }
        if run >= 8 {
            samples.push(timer.elapsed());
        }
    }
    report("copy-labels", &mut samples, &format!("batches={batches}"));
}

/// Writing one frame's records for four views at the global object cap.
fn record_frame() {
    /// Samples the store holds.
    const MOST: usize = 1 << 18;
    let mut budget = GlobalBudget::default();
    let stager = Stager::new();
    let views: Vec<_> = [500, 500, 250, 250]
        .into_iter()
        .enumerate()
        .map(|(n, count)| fixture::view(&format!("v{n}"), &fixture::squares(count), &mut budget))
        .collect();
    let mut caches: Vec<_> = views.iter().map(|view| stager.stage(view)).collect();
    let frames: Vec<_> = views.iter().map(fixture::sample).collect();
    let mut buf = FrameBuf::new();
    let mut write = |buf: &mut FrameBuf| {
        buf.clear();
        for (scene, (frame, cache)) in frames.iter().zip(&mut caches).enumerate() {
            let scene = SceneId(u64::try_from(scene).expect("four scenes"));
            record(buf, scene, None, black_box(frame), &mut **cache).expect("the frame records");
        }
    };
    for _ in 0..64 {
        write(&mut buf);
    }
    // Three seconds of writes whatever their pace, so a once-a-second sampler sees whole
    // intervals; samples are kept only while the store has room, so nothing allocates.
    let mut samples = Vec::with_capacity(MOST);
    let mut run = 0_u32;
    let started = Instant::now();
    let ((), [allocations, frees]) = allocation::activity(|| {
        while run < 1024 || started.elapsed() < Duration::from_secs(3) {
            let start = Instant::now();
            write(&mut buf);
            let took = start.elapsed();
            if samples.len() < MOST {
                samples.push(took);
            }
            run += 1;
        }
    });
    let active = started.elapsed().as_secs_f64();
    assert_eq!(allocations, 0, "writing records allocates nothing");
    assert_eq!(frees, 0, "writing records frees nothing");
    let records: usize = buf
        .pictures()
        .iter()
        .map(|picture| buf.records(picture).len())
        .sum();
    report(
        "record-four-views",
        &mut samples,
        &format!(
            "allocations={allocations} frees={frees} records={records} runs={run} \
             seconds={active:.3}"
        ),
    );
}
