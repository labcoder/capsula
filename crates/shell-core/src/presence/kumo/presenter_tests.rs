//! The presenter's clock: what an instant shows depends on the time since a change, not on the
//! frames the cap let through.

use std::time::{Duration, Instant};

use super::{Facts, FrameState, Mood, Motion, Presentation, Presenter, Run, Voice, Wake};
use crate::link::LinkState;
use crate::presence::frame_rate::{Focus, KumoRate};

/// A 144 Hz display's frame, and the 48 a second the 60 cap fits to it.
const REFRESH: Duration = Duration::from_nanos(6_944_444);
const FRAME_48: Duration = Duration::from_nanos(20_833_333);

fn run(run: Run) -> Facts {
    Facts {
        run,
        ..Facts::READY
    }
}

fn lift(f: &FrameState) -> f32 {
    f.body_lift
}

fn light(f: &FrameState) -> f32 {
    f.glow_k
}

fn mouth(f: &FrameState) -> f32 {
    f.mouth
}

fn skew(f: &FrameState) -> f32 {
    f.eyes[1].lid - f.eyes[0].lid
}

fn smile(f: &FrameState) -> f32 {
    f.eyes[0].smile
}

fn droop(f: &FrameState) -> f32 {
    f.eyes[1].droop
}

fn opacity(f: &FrameState) -> f32 {
    f.opacity
}

fn saturation(f: &FrameState) -> f32 {
    f.saturation
}

fn eye_height(f: &FrameState) -> f32 {
    f.eyes[0].half_h
}

/// The channels two frames are compared on.
fn channels(f: &FrameState) -> Vec<f32> {
    let mut all = vec![
        f.body_scale.x,
        f.body_scale.y,
        f.body_lift,
        f.glow_k,
        f.glow_r,
        f.glow_pos.x,
        f.glow_pos.y,
        f.time,
        f.opacity,
        f.saturation,
        f.mouth,
        f.rain,
    ];
    for eye in f.eyes {
        all.extend([
            eye.center.x,
            eye.center.y,
            eye.half_w,
            eye.half_h,
            eye.lid,
            eye.smile,
            eye.droop,
        ]);
    }
    all
}

type Channel = fn(&FrameState) -> f32;

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of every channel a state adds, and the same checks on each"
)]
fn every_channel_a_state_adds_eases_from_the_pose_on_screen_and_lands_exactly() {
    // Notices from `old` have finished their own motion, so only the change itself moves them.
    let old = Instant::now();
    let at = old + Duration::from_secs(10);
    let change = at + Duration::from_secs(1);
    let ready = Facts::READY;
    let listening = Facts {
        listening: true,
        ..ready
    };
    let speaking = Facts {
        voice: Voice::Speaking,
        ..ready
    };
    let offline = Facts {
        link: LinkState::Reconnecting,
        ..ready
    };
    let quiet = Facts {
        voice: Voice::Off,
        ..ready
    };
    let blink = Wake::At(change + Duration::from_millis(3600));
    let rows: [(Facts, Facts, &str, Channel, f32, f32, Wake); 11] = [
        (ready, listening, "lift", lift, 0.0, 0.025, Wake::Frame),
        (listening, ready, "light", light, 0.55, 0.0, blink),
        (ready, speaking, "mouth", mouth, 0.0, 0.25, Wake::Frame),
        (
            ready,
            run(Run::Thinking),
            "skew",
            skew,
            0.0,
            0.1,
            Wake::Frame,
        ),
        (
            ready,
            run(Run::Done(change)),
            "smile",
            smile,
            0.0,
            1.0,
            Wake::Frame,
        ),
        (
            ready,
            run(Run::NeedsYou(old)),
            "lift",
            lift,
            0.0,
            0.055,
            Wake::None,
        ),
        (
            run(Run::Failed(old)),
            ready,
            "droop",
            droop,
            0.4,
            0.0,
            blink,
        ),
        (ready, offline, "opacity", opacity, 1.0, 0.5, Wake::None),
        (
            ready,
            offline,
            "saturation",
            saturation,
            1.0,
            0.0,
            Wake::None,
        ),
        (
            ready,
            offline,
            "eye height",
            eye_height,
            0.098,
            0.02,
            Wake::None,
        ),
        (ready, quiet, "opacity", opacity, 1.0, 0.8, Wake::None),
    ];
    for (from, to, name, channel, before, after, rest) in rows {
        let what = format!("{:?} to {:?}: {name}", from.mood(at), to.mood(change));
        let mut presenter = Presenter::new(from.mood(at), 1);
        let shown = presenter.present(from, at, Motion::Full, 0.0);
        assert!((channel(&shown.pose) - before).abs() < 1e-6, "{what}");
        let first = presenter.present(to, change, Motion::Full, 0.0);
        assert_eq!(
            (channel(&first.pose), first.next_wake),
            (channel(&shown.pose), Wake::Frame),
            "{what}: the change starts from the pose on screen and moves"
        );
        let second = presenter.present(to, change + FRAME_48, Motion::Full, 0.0);
        let moved = channel(&second.pose);
        assert!(
            before.min(after) < moved && moved < before.max(after),
            "{what}: on its way after one frame, {moved}"
        );
        let mut last = second;
        for frame in 2..=67_u32 {
            last = presenter.present(to, change + FRAME_48 * frame, Motion::Full, 0.0);
        }
        assert!(
            (channel(&last.pose) - after).abs() < 1e-6,
            "{what}: lands on {after}, not {}",
            channel(&last.pose)
        );
        assert_eq!(last.next_wake, rest, "{what}");
        if rest == Wake::None {
            let later = presenter.present(to, change + Duration::from_secs(5), Motion::Full, 0.0);
            assert_eq!(
                later, last,
                "{what}: a landed still state draws nothing new"
            );
        }
    }
}

/// Two seconds of a 144 Hz display's frames, presenting the frames `rate` admits in `focus`:
/// Thinking until frame 31, Working from it. Returns each presented frame's number and pose.
fn thinking_then_working(rate: KumoRate, focus: Focus) -> Vec<(u32, Presentation)> {
    let start = Instant::now();
    let mut presenter = Presenter::new(Mood::Thinking, 1);
    let mut shown = vec![(
        0,
        presenter.present(run(Run::Thinking), start, Motion::Full, 0.0),
    )];
    for n in 1..=288 {
        let at = start + REFRESH * n;
        if presenter.admits(rate, focus, at, Some(REFRESH)) {
            let facts = run(if n < 31 { Run::Thinking } else { Run::Working });
            shown.push((n, presenter.present(facts, at, Motion::Full, 0.0)));
        }
    }
    shown
}

#[test]
fn a_change_shows_the_same_pose_at_the_same_instant_at_every_cap() {
    let focused = thinking_then_working(KumoRate::Balanced, Focus::Main);
    let ambient = thinking_then_working(KumoRate::Balanced, Focus::Ambient);
    let uncapped = thinking_then_working(KumoRate::Uncapped, Focus::Main);
    // The caps fit 144 Hz at 48 and 28.8 a second; the first frame after the start always draws.
    assert_eq!(
        [focused.len(), ambient.len(), uncapped.len()],
        [1 + 96, 1 + 58, 1 + 288]
    );
    // Every fifteenth refresh from the first is one all three present, the change's among them.
    let mut compared = 0;
    for (n, slow) in &ambient {
        if n % 15 != 1 {
            continue;
        }
        let pick = |run: &[(u32, Presentation)]| {
            run.iter()
                .find(|(m, _)| m == n)
                .map(|(_, shown)| *shown)
                .expect("a shared refresh")
        };
        for other in [pick(&focused), pick(&uncapped)] {
            assert_eq!(other.state, slow.state, "frame {n}");
            let off = channels(&other.pose)
                .into_iter()
                .zip(channels(&slow.pose))
                .fold(0.0_f32, |far, (a, b)| far.max((a - b).abs()));
            assert!(off < 1e-5, "frame {n}: {off} apart");
        }
        compared += 1;
    }
    assert_eq!(compared, 20);
}

#[test]
fn the_drift_clock_runs_on_through_a_task_and_holds_once_a_failure_settles() {
    let at = Instant::now();
    let mut presenter = Presenter::new(Mood::Thinking, 1);
    let mut last = presenter.present(run(Run::Thinking), at, Motion::Full, 0.0);
    for frame in 1..=144_u32 {
        let shown = presenter.present(run(Run::Thinking), at + FRAME_48 * frame, Motion::Full, 0.0);
        assert!(shown.pose.time > last.pose.time, "frame {frame}: no wrap");
        last = shown;
    }
    assert!((last.pose.time - 3.0).abs() < 1e-4, "{}", last.pose.time);

    // A failure first shown a second after it happened: the rain counts from the failure, the
    // drift from the first frame.
    let failed = run(Run::Failed(at));
    let first = at + Duration::from_secs(1);
    let mut presenter = Presenter::new(Mood::Failed, 1);
    let mut shown = presenter.present(failed, first, Motion::Full, 0.0);
    let mut rained = 0;
    let mut frame = 0_u32;
    let moving = loop {
        let now = first + FRAME_48 * frame;
        let age = (now - at).as_secs_f32();
        assert!((shown.pose.time - (age - 1.0)).abs() < 1e-4, "{age}: drift");
        if shown.pose.rain > 0.0 {
            assert!((shown.pose.rain_secs - age).abs() < 1e-6, "{age}: rain");
            rained += 1;
        } else {
            assert_eq!(shown.pose.rain_secs, 0.0, "{age}: dry");
        }
        frame += 1;
        let next = presenter.present(failed, first + FRAME_48 * frame, Motion::Full, 0.0);
        if next.next_wake != Wake::Frame {
            break std::mem::replace(&mut shown, next);
        }
        shown = next;
    };
    assert!(rained > 100, "{rained} frames of rain");
    // The settled frame keeps the drift where the motion left it, one frame on, and holds it.
    let settled = shown;
    assert_eq!(settled.next_wake, Wake::None);
    let gap = FRAME_48.as_secs_f32();
    assert!(
        (settled.pose.time - (moving.pose.time + gap)).abs() < 1e-4,
        "{} after {}",
        settled.pose.time,
        moving.pose.time
    );
    assert!(settled.pose.time > 3.9, "{}", settled.pose.time);
    let later = presenter.present(failed, at + Duration::from_secs(60), Motion::Full, 0.0);
    assert_eq!(later, settled);
}
