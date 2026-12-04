//! Presenting to a compositor surface on the software adapter. A poison and a removal belong to
//! the process, so a case that makes either runs alone in a copy of this test binary.

use std::{
    cell::Cell,
    panic::{self, AssertUnwindSafe},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use super::{BUDGET, ORIGIN, RECORDS_BYTES, SQUARE_BYTES, frame, posed, red_square, shared};
use super::{software, upload};
use crate::{
    Built, Drawn, FrameBuf, Gpu, GpuFailure, Mesh, Released, Surface,
    stage::{Signal, Timer, Visual, Woke, dispatch, wait},
};

/// Set in the copy of this binary a case runs in.
pub(in crate::tests) const CHILD: &str = "RENDER_SURFACE_CHILD";
/// How long a copy may run before it is killed and its case fails.
const CHILD_DEADLINE: Duration = Duration::from_secs(60);
/// An 8 by 8 surface: four samples and two buffers of four bytes a pixel.
const SURFACE_8_BYTES: u64 = 8 * 8 * 24;
const ONE_DRAWN: Drawn = Drawn {
    drawn: 1,
    empty: 0,
    unbuilt: 0,
};

/// Runs `case` when this is the copy, or else runs test `name` alone in a copy and checks that
/// exactly that one test ran and passed within the deadline. The parent holds the device lock
/// while the copy runs, so device work takes turns.
fn in_child(name: &str, case: impl FnOnce()) {
    in_child_at(&format!("tests::gpu::surface::{name}"), case);
}

/// [`in_child`] for the test at `path` from the crate's root, in any module.
pub(in crate::tests) fn in_child_at(path: &str, case: impl FnOnce()) {
    let name = path;
    if std::env::var_os(CHILD).is_some() {
        return case();
    }
    let _one_at_a_time = shared();
    let mut copy = Command::new(std::env::current_exe().expect("this test binary"))
        .args([path, "--exact", "--test-threads=1"])
        .env(CHILD, "1")
        .stdout(Stdio::piped())
        .spawn()
        .expect("the copy starts");
    let deadline = Instant::now() + CHILD_DEADLINE;
    while copy.try_wait().expect("the copy's state").is_none() {
        if Instant::now() > deadline {
            drop(copy.kill());
            drop(copy.wait());
            panic!("{name} in a process of its own ran past {CHILD_DEADLINE:?}");
        }
        thread::sleep(Duration::from_millis(20));
    }
    let output = copy.wait_with_output().expect("the copy's output");
    let printed = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success()
            && printed.contains("running 1 test")
            && printed.contains("test result: ok. 1 passed;"),
        "{name} in a process of its own: {}\n{printed}",
        output.status
    );
}

fn visual() -> Visual {
    Visual::new().expect("a compositor visual")
}

/// An 8 by 8 surface on `visual`.
fn surface(gpu: &mut Gpu, visual: &Visual) -> Surface {
    gpu.surface(visual, [8, 8]).expect("a surface")
}

/// A red square uploaded, and a frame of one picture that draws it.
fn square(gpu: &mut Gpu, mesh: &mut Mesh) -> (Built, FrameBuf) {
    let built = upload(gpu, mesh, 1, 1, &[red_square([0.0, 0.0])]);
    let buf = frame(&[(built.geometry(), &[posed(0, 0, 1, [0.0, 0.0])])]);
    (built, buf)
}

fn release(gpu: &mut Gpu, surface: Surface) -> Released {
    gpu.release_surface(surface)
        .expect("this device's own surface")
}

/// Reads `gpu` a millisecond apart until its rest is recorded, for five seconds at most.
fn rest(gpu: &mut Gpu) {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        assert_eq!(gpu.observe(), Ok(()));
        if gpu.rested() {
            return;
        }
        thread::sleep(Duration::from_millis(1));
    }
    panic!("the device never came to rest");
}

/// Waits on `gpu`'s watch for `within` at most, past any message of this thread's.
fn woken(gpu: &Gpu, within: Duration) -> Option<Woke> {
    let signal = Signal::new().expect("an event");
    let mut timer = Timer::new().expect("a timer");
    let now = Instant::now();
    timer.arm(Some(now + within), now);
    loop {
        match wait(&signal, &mut timer, Some(gpu.watch())) {
            Some(Woke::Messages) => drop(dispatch()),
            woke => return woke,
        }
    }
}

#[test]
fn a_marker_reached_wakes_the_wait_and_a_device_at_rest_wakes_nothing() {
    in_child(
        "a_marker_reached_wakes_the_wait_and_a_device_at_rest_wakes_nothing",
        || {
            let mut gpu = software(BUDGET);
            assert!(gpu.rested(), "a new device has been handed nothing");
            let visual = visual();
            let surface = surface(&mut gpu, &visual);
            assert!(!gpu.rested(), "a configure hands the queue work");
            let (built, buf) = square(&mut gpu, &mut Mesh::new());
            assert_eq!(
                gpu.present(&surface, &buf, &[&built], ORIGIN),
                Ok(ONE_DRAWN)
            );
            let gate = gpu.hold();
            let queued = gpu.observe();
            let behind = woken(&gpu, Duration::from_millis(100));
            let again = (gpu.observe(), gpu.rested());
            gate.open();
            assert_eq!(queued, Ok(()), "the read that queues the marker");
            assert_eq!(
                behind,
                Some(Woke::Timer),
                "a marker behind held work wakes nothing"
            );
            assert_eq!(
                again,
                (Ok(()), false),
                "a marker queued and read again is not reached"
            );
            assert_eq!(
                woken(&gpu, Duration::from_secs(5)),
                Some(Woke::Device),
                "the marker wakes the wait"
            );
            assert_eq!(gpu.observe(), Ok(()));
            assert!(gpu.rested(), "reached, with the device still there");
            assert_eq!(
                woken(&gpu, Duration::from_millis(100)),
                Some(Woke::Timer),
                "a device at rest raises nothing"
            );
            assert_eq!(release(&mut gpu, surface), Released::Dropped);
            gpu.release_built(built).expect("its own geometry");
        },
    );
}

#[test]
fn a_device_removed_at_rest_gives_its_surface_back_and_a_new_device_presents() {
    in_child(
        "a_device_removed_at_rest_gives_its_surface_back_and_a_new_device_presents",
        || {
            let mut gpu = software(BUDGET);
            let visual = visual();
            let surface = surface(&mut gpu, &visual);
            let (built, buf) = square(&mut gpu, &mut Mesh::new());
            assert_eq!(
                gpu.present(&surface, &buf, &[&built], ORIGIN),
                Ok(ONE_DRAWN)
            );
            rest(&mut gpu);
            gpu.remove();
            assert_eq!(
                woken(&gpu, Duration::from_secs(5)),
                Some(Woke::Device),
                "the removal wakes the wait"
            );
            assert_eq!(gpu.observe(), Err(GpuFailure::Lost), "one read finds it");
            assert!(!gpu.spent(), "its surface is still configured");
            assert_eq!(release(&mut gpu, surface), Released::Dropped);
            assert_eq!(
                (gpu.charged(), Gpu::poisoned(), gpu.spent()),
                (RECORDS_BYTES + SQUARE_BYTES, false, true),
                "the charge is back and the device is ready to drop"
            );
            gpu.release_built(built).expect("its own geometry");
            drop(gpu);
            // Direct3D 12 opens a device on the adapter only once the removed one is let go.
            let mut gpu = software(BUDGET);
            let visual = self::visual();
            let surface = self::surface(&mut gpu, &visual);
            let (built, buf) = square(&mut gpu, &mut Mesh::new());
            let before = surface.swap_chain()[0];
            assert_eq!(
                gpu.present(&surface, &buf, &[&built], ORIGIN),
                Ok(ONE_DRAWN)
            );
            assert_eq!(
                surface.swap_chain()[0],
                before + 1,
                "the new device presents"
            );
            assert_eq!(release(&mut gpu, surface), Released::Dropped);
            gpu.release_built(built).expect("its own geometry");
        },
    );
}

#[test]
fn work_handed_after_a_rest_is_unproved_and_a_removal_then_forgets_the_surface() {
    in_child(
        "work_handed_after_a_rest_is_unproved_and_a_removal_then_forgets_the_surface",
        || {
            let mut gpu = software(BUDGET);
            let visual = visual();
            let surface = surface(&mut gpu, &visual);
            let (built, buf) = square(&mut gpu, &mut Mesh::new());
            assert_eq!(
                gpu.present(&surface, &buf, &[&built], ORIGIN),
                Ok(ONE_DRAWN)
            );
            rest(&mut gpu);
            assert_eq!(
                gpu.present(&surface, &buf, &[&built], ORIGIN),
                Ok(ONE_DRAWN)
            );
            assert!(!gpu.rested(), "the second frame is unproved");
            let _held = gpu.hold();
            assert_eq!(
                gpu.observe(),
                Ok(()),
                "its marker is queued behind held work"
            );
            gpu.remove();
            assert_eq!(
                woken(&gpu, Duration::from_secs(5)),
                Some(Woke::Device),
                "the removal wakes a wait whose marker is still out"
            );
            assert_eq!(gpu.observe(), Err(GpuFailure::Lost));
            assert!(!gpu.rested(), "a removal proves nothing");
            assert_eq!(release(&mut gpu, surface), Released::Forgotten);
            assert_eq!(
                (Gpu::poisoned(), gpu.spent()),
                (true, false),
                "work in flight at a loss poisons, as before, and the device is kept"
            );
            gpu.release_built(built).expect("its own geometry");
        },
    );
}

#[test]
fn a_marker_reached_but_not_read_before_a_removal_proves_nothing() {
    in_child(
        "a_marker_reached_but_not_read_before_a_removal_proves_nothing",
        || {
            let mut gpu = software(BUDGET);
            let visual = visual();
            let surface = surface(&mut gpu, &visual);
            let (built, buf) = square(&mut gpu, &mut Mesh::new());
            assert_eq!(
                gpu.present(&surface, &buf, &[&built], ORIGIN),
                Ok(ONE_DRAWN)
            );
            assert_eq!(gpu.observe(), Ok(()), "the read that queues the marker");
            assert_eq!(
                woken(&gpu, Duration::from_secs(5)),
                Some(Woke::Device),
                "the queue reaches the marker"
            );
            gpu.remove();
            assert_eq!(
                gpu.observe(),
                Err(GpuFailure::Lost),
                "the first read after it finds only the removal"
            );
            assert!(!gpu.rested(), "nothing read the marker as reached in time");
            assert_eq!(release(&mut gpu, surface), Released::Forgotten);
            assert!(Gpu::poisoned(), "and the release poisons");
            gpu.release_built(built).expect("its own geometry");
        },
    );
}

#[test]
fn a_release_before_the_queue_is_done_forgets_the_surface_of_a_device_still_there() {
    in_child(
        "a_release_before_the_queue_is_done_forgets_the_surface_of_a_device_still_there",
        || {
            let mut gpu = software(BUDGET);
            let visual = visual();
            let surface = surface(&mut gpu, &visual);
            let (built, buf) = square(&mut gpu, &mut Mesh::new());
            assert_eq!(
                gpu.present(&surface, &buf, &[&built], ORIGIN),
                Ok(ONE_DRAWN)
            );
            // The frame's own submission retires first, so only the missing proof can refuse.
            let end = Instant::now() + Duration::from_secs(5);
            while gpu.in_flight() > 0 {
                assert!(
                    !gpu.step() && Instant::now() < end,
                    "the frame's submission retires"
                );
                thread::sleep(Duration::from_millis(1));
            }
            let gate = gpu.hold();
            let charged = gpu.charged();
            let released = gpu.release_polling(surface, 20).ok();
            let left = (gpu.charged(), Gpu::poisoned());
            gate.open();
            assert_eq!(
                released,
                Some(Released::Forgotten),
                "twenty polls and the queue never reaches the marker"
            );
            assert_eq!(
                left,
                (charged, true),
                "no rest proved, so no surface dropped, whatever the device looks like"
            );
            gpu.release_built(built).expect("its own geometry");
        },
    );
}

#[test]
fn each_present_counts_once_on_a_swap_chain_of_two_buffers() {
    let _one_at_a_time = shared();
    let mut gpu = software(BUDGET);
    let visual = visual();
    let surface = surface(&mut gpu, &visual);
    let (built, buf) = square(&mut gpu, &mut Mesh::new());
    let [before, buffers] = surface.swap_chain();
    assert_eq!(buffers, 2, "a latency of one keeps two buffers");
    for presents in 1..=3 {
        assert_eq!(
            gpu.present(&surface, &buf, &[&built], ORIGIN),
            Ok(ONE_DRAWN)
        );
        assert_eq!(
            surface.swap_chain()[0],
            before + presents,
            "one present each"
        );
    }
    assert_eq!(release(&mut gpu, surface), Released::Dropped);
    gpu.release_built(built).expect("its own geometry");
}

#[test]
fn a_surface_charges_24_bytes_a_pixel_and_a_clean_release_gives_them_back() {
    let _one_at_a_time = shared();
    let mut gpu = software(RECORDS_BYTES + SURFACE_8_BYTES + SQUARE_BYTES);
    let visual = visual();
    let surface = surface(&mut gpu, &visual);
    assert_eq!(
        gpu.charged(),
        RECORDS_BYTES + SURFACE_8_BYTES,
        "exactly the budget's room"
    );
    let (built, buf) = square(&mut gpu, &mut Mesh::new());
    assert_eq!(
        gpu.present(&surface, &buf, &[&built], ORIGIN),
        Ok(ONE_DRAWN)
    );
    assert_eq!(gpu.submitted(), 1, "the frame was counted");
    assert_eq!(release(&mut gpu, surface), Released::Dropped);
    assert_eq!(
        gpu.charged(),
        RECORDS_BYTES + SQUARE_BYTES,
        "the surface's bytes are back"
    );
    gpu.release_built(built).expect("its own geometry");
}

#[test]
fn a_size_out_of_range_or_past_the_budget_charges_nothing() {
    let _one_at_a_time = shared();
    let mut gpu = software(RECORDS_BYTES + SURFACE_8_BYTES - 1);
    let visual = visual();
    let most = gpu.max_side();
    for size in [[0, 8], [8, 0], [most + 1, 8], [8, most + 1]] {
        assert_eq!(
            gpu.surface(&visual, size).err(),
            Some(GpuFailure::Size),
            "{size:?}"
        );
    }
    assert_eq!(
        gpu.surface(&visual, [most, 1]).err(),
        Some(GpuFailure::Budget),
        "the limit itself is in range"
    );
    assert_eq!(
        gpu.surface(&visual, [8, 8]).err(),
        Some(GpuFailure::Budget),
        "a byte short"
    );
    assert_eq!(gpu.charged(), RECORDS_BYTES, "no refusal charges anything");
}

#[test]
fn a_configure_core_refuses_is_refused_with_nothing_charged() {
    let _one_at_a_time = shared();
    let mut gpu = software(BUDGET);
    let visual = visual();
    let past = [gpu.max_side() + 1, 8];
    assert_eq!(
        gpu.configure(&visual, past).err(),
        Some(GpuFailure::Refused)
    );
    assert_eq!(gpu.charged(), RECORDS_BYTES, "nothing charged");
    assert!(!gpu.flagged(), "both scopes caught it");
    let surface = surface(&mut gpu, &visual);
    assert_eq!(release(&mut gpu, surface), Released::Dropped);
}

#[test]
fn a_draw_refused_after_the_take_discards_the_image_and_the_next_present_shows() {
    let _one_at_a_time = shared();
    let mut gpu = software(BUDGET);
    let visual = visual();
    let surface = surface(&mut gpu, &visual);
    let (built, buf) = square(&mut gpu, &mut Mesh::new());
    let [presents, _] = surface.swap_chain();
    let submitted = gpu.submitted();
    assert_eq!(
        gpu.present_with(&surface, &buf, &[&built], ORIGIN, Gpu::refuse),
        Err(GpuFailure::Refused)
    );
    assert_eq!(surface.swap_chain()[0], presents, "nothing was presented");
    assert_eq!(gpu.submitted(), submitted, "nothing was submitted");
    assert!(
        !Gpu::poisoned(),
        "a refusal on a valid device poisons nothing"
    );
    assert_eq!(
        gpu.present(&surface, &buf, &[&built], ORIGIN),
        Ok(ONE_DRAWN)
    );
    assert_eq!(surface.swap_chain()[0], presents + 1);
    assert_eq!(release(&mut gpu, surface), Released::Dropped);
    gpu.release_built(built).expect("its own geometry");
}

#[test]
fn a_surface_of_another_device_is_refused_and_handed_back() {
    let mut gpu = shared();
    let mut other = software(BUDGET);
    let visual = visual();
    let surface = surface(&mut other, &visual);
    assert_eq!(
        gpu.present(&surface, &FrameBuf::new(), &[], ORIGIN),
        Err(GpuFailure::Mismatch)
    );
    let surface = gpu
        .release_surface(surface)
        .expect_err("another device's surface is handed back");
    assert_eq!(release(&mut other, surface), Released::Dropped);
}

#[test]
fn a_removal_after_the_take_poisons_and_keeps_every_later_open_off() {
    in_child(
        "a_removal_after_the_take_poisons_and_keeps_every_later_open_off",
        || {
            let mut gpu = software(BUDGET);
            let visual = visual();
            let surface = surface(&mut gpu, &visual);
            let (built, buf) = square(&mut gpu, &mut Mesh::new());
            let taken = Cell::new(false);
            let answer = gpu.present_with(&surface, &buf, &[&built], ORIGIN, |device| {
                taken.set(true);
                Gpu::removing(device);
            });
            assert!(taken.get(), "the hook ran, so an image was taken");
            assert!(gpu.invalid(), "the device's own loss callback ran");
            assert_eq!(answer, Err(GpuFailure::Poisoned));
            assert_eq!(Gpu::software(BUDGET).err(), Some(GpuFailure::NoDevice));
            drop(surface);
            drop(gpu);
        },
    );
}

#[test]
fn a_removal_seen_with_a_surface_configured_forgets_it_at_release_and_keeps_every_open_off() {
    in_child(
        "a_removal_seen_with_a_surface_configured_forgets_it_at_release_and_keeps_every_open_off",
        || {
            let mut gpu = software(BUDGET);
            let visual = visual();
            let surface = surface(&mut gpu, &visual);
            let (built, buf) = square(&mut gpu, &mut Mesh::new());
            assert_eq!(
                gpu.present(&surface, &buf, &[&built], ORIGIN),
                Ok(ONE_DRAWN)
            );
            gpu.remove();
            assert_eq!(
                gpu.present(&surface, &buf, &[&built], ORIGIN),
                Err(GpuFailure::Lost),
                "the records' write sees the loss"
            );
            assert!(!Gpu::poisoned(), "the loss alone poisons nothing");
            assert_eq!(release(&mut gpu, surface), Released::Forgotten);
            assert!(Gpu::poisoned(), "the release decides, and poisons");
            gpu.release_built(built).expect("its own geometry");
            drop(gpu);
            assert_eq!(Gpu::software(BUDGET).err(), Some(GpuFailure::NoDevice));
        },
    );
}

#[test]
fn a_removal_nothing_has_seen_still_forgets_the_surface_at_release() {
    in_child(
        "a_removal_nothing_has_seen_still_forgets_the_surface_at_release",
        || {
            let mut gpu = software(BUDGET);
            let visual = visual();
            let surface = surface(&mut gpu, &visual);
            let (built, buf) = square(&mut gpu, &mut Mesh::new());
            assert_eq!(
                gpu.present(&surface, &buf, &[&built], ORIGIN),
                Ok(ONE_DRAWN)
            );
            gpu.remove();
            assert!(!gpu.flagged(), "no call has seen the removal");
            assert_eq!(release(&mut gpu, surface), Released::Forgotten);
            assert!(Gpu::poisoned(), "Direct3D's own answer poisons");
            gpu.release_built(built).expect("its own geometry");
        },
    );
}

#[test]
fn a_destroyed_device_with_a_surface_configured_forgets_it_at_release() {
    in_child(
        "a_destroyed_device_with_a_surface_configured_forgets_it_at_release",
        || {
            let mut gpu = software(BUDGET);
            let visual = visual();
            let surface = surface(&mut gpu, &visual);
            let (built, buf) = square(&mut gpu, &mut Mesh::new());
            assert_eq!(
                gpu.present(&surface, &buf, &[&built], ORIGIN),
                Ok(ONE_DRAWN)
            );
            gpu.destroy();
            assert_eq!(
                gpu.present(&surface, &buf, &[&built], ORIGIN),
                Err(GpuFailure::Lost)
            );
            assert!(
                gpu.flagged(),
                "the latch holds a loss Direct3D doesn't report"
            );
            assert_eq!(release(&mut gpu, surface), Released::Forgotten);
            assert!(Gpu::poisoned(), "the latch alone poisons");
            gpu.release_built(built).expect("its own geometry");
        },
    );
}

#[test]
fn a_panic_with_the_image_held_poisons_and_pins_the_surface_device_and_queue() {
    in_child(
        "a_panic_with_the_image_held_poisons_and_pins_the_surface_device_and_queue",
        || {
            let mut gpu = software(BUDGET);
            let instance = gpu.instance();
            let visual = visual();
            let surface = surface(&mut gpu, &visual);
            let (built, buf) = square(&mut gpu, &mut Mesh::new());
            let unwound = panic::catch_unwind(AssertUnwindSafe(|| {
                gpu.present_with(&surface, &buf, &[&built], ORIGIN, |_| panic!("the hook"))
            }));
            assert!(unwound.is_err(), "the hook's panic unwound through present");
            assert!(Gpu::poisoned(), "the unwind poisoned");
            assert_eq!(Gpu::software(BUDGET).err(), Some(GpuFailure::NoDevice));
            assert_eq!(
                gpu.present(&surface, &buf, &[&built], ORIGIN),
                Err(GpuFailure::Poisoned)
            );
            assert_eq!(release(&mut gpu, surface), Released::Forgotten);
            drop(built);
            drop(gpu);
            let report = instance.generate_report().expect("a core instance");
            let held = [
                report.surfaces.num_allocated,
                report.hub.devices.num_allocated,
                report.hub.queues.num_allocated,
            ];
            assert_eq!(
                held,
                [1, 1, 1],
                "the surface, the device and the queue are still registered"
            );
        },
    );
}

#[test]
fn a_submission_refused_with_a_surface_configured_poisons_and_the_release_forgets() {
    in_child(
        "a_submission_refused_with_a_surface_configured_poisons_and_the_release_forgets",
        || {
            let mut gpu = software(BUDGET);
            let visual = visual();
            let surface = surface(&mut gpu, &visual);
            let doomed = gpu.target(8, 8).expect("a target");
            doomed.destroy_image();
            assert_eq!(
                gpu.draw(&doomed, &FrameBuf::new(), None, &[], ORIGIN),
                Err(GpuFailure::Poisoned)
            );
            assert!(Gpu::poisoned(), "an uncounted submission poisons");
            assert_eq!(release(&mut gpu, surface), Released::Forgotten);
            gpu.release_target(doomed).expect("its own target");
        },
    );
}

#[test]
fn a_submission_refused_before_any_surface_leaves_a_later_release_clean() {
    let _one_at_a_time = shared();
    let mut gpu = software(BUDGET);
    let doomed = gpu.target(8, 8).expect("a target");
    doomed.destroy_image();
    assert_eq!(
        gpu.draw(&doomed, &FrameBuf::new(), None, &[], ORIGIN),
        Err(GpuFailure::Refused)
    );
    let visual = visual();
    let surface = surface(&mut gpu, &visual);
    let (built, buf) = square(&mut gpu, &mut Mesh::new());
    assert_eq!(
        gpu.present(&surface, &buf, &[&built], ORIGIN),
        Ok(ONE_DRAWN)
    );
    assert_eq!(release(&mut gpu, surface), Released::Dropped);
    assert!(
        !Gpu::poisoned(),
        "with no surface up, a refusal poisons nothing"
    );
    gpu.release_built(built).expect("its own geometry");
    gpu.release_target(doomed).expect("its own target");
}

#[test]
fn a_surface_dropped_without_release_poisons_and_every_entry_refuses() {
    in_child(
        "a_surface_dropped_without_release_poisons_and_every_entry_refuses",
        || {
            let mut gpu = software(BUDGET);
            let visual = visual();
            let surface = surface(&mut gpu, &visual);
            let mut mesh = Mesh::new();
            let (built, buf) = square(&mut gpu, &mut mesh);
            let target = gpu.target(1, 1).expect("a target");
            assert!(!Gpu::poisoned());
            drop(surface);
            assert!(Gpu::poisoned(), "a plain drop poisons");
            assert_eq!(Gpu::software(BUDGET).err(), Some(GpuFailure::NoDevice));
            assert_eq!(gpu.upload(&mesh, None).err(), Some(GpuFailure::Poisoned));
            assert_eq!(gpu.target(1, 1).err(), Some(GpuFailure::Poisoned));
            assert_eq!(
                gpu.draw(&target, &buf, None, &[&built], ORIGIN),
                Err(GpuFailure::Poisoned)
            );
            assert_eq!(
                gpu.surface(&visual, [8, 8]).err(),
                Some(GpuFailure::Poisoned)
            );
        },
    );
}

#[test]
fn a_release_whose_work_has_not_retired_forgets_the_surface_and_keeps_its_charge() {
    in_child(
        "a_release_whose_work_has_not_retired_forgets_the_surface_and_keeps_its_charge",
        || {
            let mut gpu = software(BUDGET);
            let visual = visual();
            let surface = surface(&mut gpu, &visual);
            let (built, buf) = square(&mut gpu, &mut Mesh::new());
            assert_eq!(
                gpu.present(&surface, &buf, &[&built], ORIGIN),
                Ok(ONE_DRAWN)
            );
            gpu.count_unretired();
            let charged = gpu.charged();
            assert_eq!(
                gpu.release_polling(surface, 3).ok(),
                Some(Released::Forgotten),
                "three polls and the count never retires"
            );
            assert_eq!(
                gpu.charged(),
                charged,
                "a forgotten surface keeps its charge"
            );
            assert!(Gpu::poisoned(), "and poisons");
        },
    );
}
