//! The presenter's clock: what an instant shows depends on the time since a change, not on the
//! frames the cap let through.

use std::time::{Duration, Instant};

use super::{
    DONE, Facts, FrameState, Mood, Motion, Presentation, Presenter, Run, Told, Voice, Wake,
};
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
        let shown = presenter.present(Told::only(from), at, Motion::Full, 0.0);
        assert!((channel(&shown.pose) - before).abs() < 1e-6, "{what}");
        let first = presenter.present(Told::only(to), change, Motion::Full, 0.0);
        assert_eq!(
            (channel(&first.pose), first.next_wake),
            (channel(&shown.pose), Wake::Frame),
            "{what}: the change starts from the pose on screen and moves"
        );
        let second = presenter.present(Told::only(to), change + FRAME_48, Motion::Full, 0.0);
        let moved = channel(&second.pose);
        assert!(
            before.min(after) < moved && moved < before.max(after),
            "{what}: on its way after one frame, {moved}"
        );
        let mut last = second;
        for frame in 2..=67_u32 {
            last = presenter.present(Told::only(to), change + FRAME_48 * frame, Motion::Full, 0.0);
        }
        assert!(
            (channel(&last.pose) - after).abs() < 1e-6,
            "{what}: lands on {after}, not {}",
            channel(&last.pose)
        );
        assert_eq!(last.next_wake, rest, "{what}");
        if rest == Wake::None {
            let later = presenter.present(
                Told::only(to),
                change + Duration::from_secs(5),
                Motion::Full,
                0.0,
            );
            assert_eq!(
                later, last,
                "{what}: a landed still state draws nothing new"
            );
        }
    }
    // One frame of an ease with nothing timed on top: 1 - e^(-7 s) of the way, 7 a second.
    let mut presenter = Presenter::new(Mood::Ready, 1);
    presenter.present(Told::only(ready), at, Motion::Full, 0.0);
    presenter.present(Told::only(offline), change, Motion::Full, 0.0);
    let one = presenter.present(Told::only(offline), change + FRAME_48, Motion::Full, 0.0);
    let left = (-7.0 * FRAME_48.as_secs_f32()).exp();
    assert!((one.pose.opacity - (0.5 + 0.5 * left)).abs() < 1e-6);
}

/// A 144 Hz display's first `refreshes` frames after a start, presented as the view does: when
/// the facts change, and on the frames `rate` admits in `focus` while the presenter asks for
/// frames. `told` gives the facts for the start and each refresh's number. Returns each presented
/// refresh's number and presentation.
fn paced(
    rate: KumoRate,
    focus: Focus,
    first: Mood,
    refreshes: u32,
    told: impl Fn(Instant, u32) -> Told,
) -> Vec<(u32, Presentation)> {
    let start = Instant::now();
    let mut presenter = Presenter::new(first, 1);
    let mut shown = vec![(
        0,
        presenter.present(told(start, 0), start, Motion::Full, 0.0),
    )];
    for n in 1..=refreshes {
        let at = start + REFRESH * n;
        let asked = shown.last().map(|(_, last)| last.next_wake);
        let facts = told(start, n);
        // What's newly told presents at once, as the view's effect does; otherwise only asked
        // frames.
        let changed = facts != told(start, n - 1);
        if changed || asked == Some(Wake::Frame) && presenter.admits(rate, focus, at, Some(REFRESH))
        {
            shown.push((n, presenter.present(facts, at, Motion::Full, 0.0)));
        }
    }
    shown
}

/// The channels only the states' accents and the motion clock set, not the face.
fn accented(f: &FrameState) -> Vec<f32> {
    let [left, right] = f.eyes;
    vec![
        f.body_lift,
        f.time,
        f.opacity,
        f.saturation,
        f.mouth,
        f.rain,
        f.rain_secs,
        left.smile,
        left.droop,
        right.lid - left.lid,
    ]
}

type Picked = fn(&FrameState) -> Vec<f32>;

/// The largest difference between two presentations' `picked` channels.
fn apart(a: &Presentation, b: &Presentation, picked: Picked) -> f32 {
    picked(&a.pose)
        .into_iter()
        .zip(picked(&b.pose))
        .fold(0.0_f32, |far, (a, b)| far.max((a - b).abs()))
}

/// Presents `told` at 28.8, 48 and 144 a second and checks that every refresh all three present
/// shows the same `picked` channels, and returns how many refreshes were compared, how many each
/// pace presented and the last presentation of each.
fn same_at_every_cap(
    first: Mood,
    refreshes: u32,
    picked: Picked,
    told: impl Fn(Instant, u32) -> Told + Copy,
) -> (u32, [usize; 3], [Presentation; 3]) {
    let paces = [
        paced(KumoRate::Balanced, Focus::Ambient, first, refreshes, told),
        paced(KumoRate::Balanced, Focus::Main, first, refreshes, told),
        paced(KumoRate::Uncapped, Focus::Main, first, refreshes, told),
    ];
    // The start and every fifteenth refresh from the first are ones all three present.
    let mut compared = 0;
    for (n, slow) in &paces[0] {
        let shared: Vec<_> = paces[1..]
            .iter()
            .filter_map(|run| run.iter().find(|(m, _)| m == n).map(|(_, shown)| *shown))
            .collect();
        if shared.len() < 2 {
            continue;
        }
        for other in shared {
            assert_eq!(other.state, slow.state, "{first:?}, refresh {n}");
            let off = apart(&other, slow, picked);
            assert!(off < 1e-5, "{first:?}, refresh {n}: {off} apart");
        }
        compared += 1;
    }
    (
        compared,
        paces.each_ref().map(Vec::len),
        paces
            .each_ref()
            .map(|run| run.last().expect("a first frame").1),
    )
}

/// Checks that every pace came to rest on the same pose.
fn rest_alike(lasts: &[Presentation; 3]) {
    for last in lasts {
        assert_ne!(
            last.next_wake,
            Wake::Frame,
            "{:?} comes to rest",
            last.state
        );
        let off = apart(last, &lasts[0], channels);
        assert!(off < 1e-5, "{:?}: rests {off} apart", last.state);
    }
}

#[test]
fn a_change_shows_the_same_pose_at_the_same_instant_at_every_cap() {
    // Thinking turns Working on refresh 33, between the 48 and 28.8 a second paces' frames. The
    // caps fit 144 Hz at every fifth and third refresh; the first after the start always draws.
    let task = |_, n| Told::only(run(if n < 33 { Run::Thinking } else { Run::Working }));
    let (compared, presented, _) = same_at_every_cap(Mood::Thinking, 288, channels, task);
    assert_eq!((compared, presented), (22, [2 + 58, 2 + 96, 1 + 288]));
    // Events 10 ms after the start, so their deadlines fall on refresh 217.44, between refreshes,
    // and each pace first presents after one on a different refresh.
    let off_grid = |start: Instant| start + Duration::from_millis(10);
    let done = |start| run(Run::Done(off_grid(start)));
    // A hop that runs out into Ready.
    let hop = move |start, _| Told::only(done(start));
    let (compared, _, rests) = same_at_every_cap(Mood::Done, 432, channels, hop);
    assert_eq!(compared, 25);
    rest_alike(&rests);
    // A hop told what follows it.
    let followed = move |start| Told {
        facts: done(start),
        then: Some((off_grid(start) + DONE, run(Run::NeedsYou(off_grid(start))))),
    };
    let (compared, _, rests) =
        same_at_every_cap(Mood::Done, 864, channels, move |start, _| followed(start));
    assert_eq!(compared, 40);
    rest_alike(&rests);
    // Work told on refresh 220, after the hop ran out but before the 48 and 28.8 a second paces
    // have shown that: it starts when it's told, after Ready had its 17.8 ms. The face eases from
    // the pose last drawn, which only the fastest pace drew as Ready, so only the rest compares.
    let new_work = move |start, n| {
        Told::only(if n < 220 {
            done(start)
        } else {
            run(Run::Working)
        })
    };
    let (compared, _, _) = same_at_every_cap(Mood::Done, 432, accented, new_work);
    assert_eq!(compared, 32);
    // A failure whose motion ends.
    let failure = move |start, _| Told::only(run(Run::Failed(off_grid(start))));
    let (compared, _, rests) = same_at_every_cap(Mood::Failed, 864, channels, failure);
    assert_eq!(compared, 50);
    rest_alike(&rests);
}

#[test]
fn a_hop_ends_at_its_deadline_without_a_flash_and_work_told_after_it_starts_when_told() {
    let at = Instant::now();
    let done = run(Run::Done(at));
    let mut presenter = Presenter::new(Mood::Done, 1);
    let mut light = f32::INFINITY;
    for frame in 0..=120_u32 {
        let now = at + FRAME_48 * frame;
        let shown = presenter.present(Told::only(done), now, Motion::Full, 0.0);
        assert!(
            shown.pose.glow_k <= light + 1e-6,
            "frame {frame}: the light came back, {} after {light}",
            shown.pose.glow_k
        );
        light = shown.pose.glow_k;
        // The 73rd frame is the first past the hop's end, 20.8 ms after it.
        if frame == 73 {
            let after = (now - at).as_secs_f32() - DONE.as_secs_f32();
            assert_eq!(shown.state, Mood::Ready);
            let smile = shown.pose.eyes[0].smile;
            assert!(
                (smile - (-7.0 * after).exp()).abs() < 1e-5,
                "{smile} {after} s after the deadline"
            );
        }
    }
    assert_eq!(light, 0.0);

    // Work told 20 ms after the hop ran out, before any frame showed that: it starts when told,
    // from the lids on screen.
    let mut presenter = Presenter::new(Mood::Done, 1);
    presenter.present(
        Told::only(done),
        at + Duration::from_millis(1490),
        Motion::Full,
        0.0,
    );
    let told = at + Duration::from_millis(1520);
    let working = Told::only(run(Run::Working));
    let first = presenter.present(working, told, Motion::Full, 0.0);
    assert_eq!((first.state, first.pose.eyes[0].lid), (Mood::Working, 0.0));
    let next = presenter.present(working, told + FRAME_48, Motion::Full, 0.0);
    let lid = next.pose.eyes[0].lid;
    assert!(
        (lid - 0.5 * (1.0 - (-7.0 * FRAME_48.as_secs_f32()).exp())).abs() < 1e-6,
        "{lid}"
    );
}

#[test]
fn the_drift_clock_runs_on_through_a_task_and_holds_once_a_failure_settles() {
    let at = Instant::now();
    let mut presenter = Presenter::new(Mood::Thinking, 1);
    let mut last = presenter.present(Told::only(run(Run::Thinking)), at, Motion::Full, 0.0);
    for frame in 1..=144_u32 {
        let shown = presenter.present(
            Told::only(run(Run::Thinking)),
            at + FRAME_48 * frame,
            Motion::Full,
            0.0,
        );
        assert!(shown.pose.time > last.pose.time, "frame {frame}: no wrap");
        last = shown;
    }
    assert!((last.pose.time - 3.0).abs() < 1e-4, "{}", last.pose.time);

    // A failure first shown a second after it happened: the rain counts from the failure, the
    // drift from the first frame, and the drift stops where the failure's motion ends.
    let failed = run(Run::Failed(at));
    let first = at + Duration::from_secs(1);
    let mut presenter = Presenter::new(Mood::Failed, 1);
    let mut shown = presenter.present(Told::only(failed), first, Motion::Full, 0.0);
    let mut rained = 0;
    let mut frame = 0_u32;
    while shown.next_wake == Wake::Frame {
        let age = (first + FRAME_48 * frame - at).as_secs_f32();
        assert!((shown.pose.time - (age - 1.0)).abs() < 1e-4, "{age}: drift");
        if shown.pose.rain > 0.0 {
            assert!((shown.pose.rain_secs - age).abs() < 1e-6, "{age}: rain");
            rained += 1;
        } else {
            assert_eq!(shown.pose.rain_secs, 0.0, "{age}: dry");
        }
        frame += 1;
        assert!(frame <= 300, "still moving {age} s after the failure");
        shown = presenter.present(
            Told::only(failed),
            first + FRAME_48 * frame,
            Motion::Full,
            0.0,
        );
    }
    assert!(rained > 100, "{rained} frames of rain");
    assert_eq!(shown.next_wake, Wake::None);
    assert!((shown.pose.time - 4.0).abs() < 1e-4, "{}", shown.pose.time);
    let later = presenter.present(
        Told::only(failed),
        at + Duration::from_secs(60),
        Motion::Full,
        0.0,
    );
    assert_eq!(later, shown);
}
