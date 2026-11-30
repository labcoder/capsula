use std::{
    cell::RefCell,
    collections::VecDeque,
    time::{Duration, Instant},
};

use kumochi_protocol::message::{ControlToBrain, MaxFrameRate, RunId};
use kumochi_scene::display::TextMeasure;

use super::{
    Port, ack_paint, completed, draw_changed, end_scene_connection, forget_scene_connection,
    frame_at, line_changed, overdue, scene_effects_at, stop_run, watchdog_fired,
};
use crate::escape::stop_drawing;
use crate::presence::frame_rate::FrameLoop;
use crate::presenter::fixture::{
    GENERATION, LIVE, RUN, Shaper, begin, commit, commit_as, live, only_job, preparing, presenter,
    rect, step,
};
use crate::presenter::{Completion, Effect, Presenter, Sample};

#[derive(Debug, PartialEq)]
enum Event {
    Sent(ControlToBrain),
    Told(ControlToBrain),
    Work,
    Place,
    Ended,
    Synced,
    Arm(Option<Instant>),
    Runs,
    Cut,
    Retired,
}

/// A shell that records what the sequences do to it.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches a test flips"
)]
struct Fake {
    presenter: Presenter,
    frames: FrameLoop,
    /// The session's generation as each read sees it; the last one stays.
    generations: RefCell<VecDeque<Option<u64>>>,
    armed: Option<Instant>,
    refuse_narration: bool,
    repaints: bool,
    runs: Result<(), &'static str>,
    overdue: bool,
    refuse_stop: bool,
    log: Vec<Event>,
}

impl Fake {
    fn new(presenter: Presenter) -> Self {
        Self {
            presenter,
            frames: FrameLoop::default(),
            generations: RefCell::new(VecDeque::from([Some(GENERATION)])),
            armed: None,
            refuse_narration: false,
            repaints: false,
            runs: Ok(()),
            overdue: false,
            refuse_stop: false,
            log: Vec::new(),
        }
    }

    fn connected(&self) -> bool {
        self.generations
            .borrow()
            .front()
            .copied()
            .flatten()
            .is_some()
    }

    fn count(&self, event: &Event) -> usize {
        self.log.iter().filter(|logged| *logged == event).count()
    }
}

impl Port for Fake {
    type Error = &'static str;

    fn presenter(&mut self) -> &mut Presenter {
        &mut self.presenter
    }

    fn frames(&mut self) -> &mut FrameLoop {
        &mut self.frames
    }

    fn max_frame_rate(&mut self) -> MaxFrameRate {
        MaxFrameRate::AUTOMATIC
    }

    fn generation(&self) -> Option<u64> {
        let mut generations = self.generations.borrow_mut();
        if generations.len() > 1 {
            generations.pop_front().flatten()
        } else {
            generations.front().copied().flatten()
        }
    }

    fn counted(&self) -> bool {
        true
    }

    fn armed(&self) -> Option<Instant> {
        self.armed
    }

    fn send_control(&mut self, control: ControlToBrain) -> bool {
        self.log.push(Event::Sent(control));
        true
    }

    fn send_stop(&mut self, message: ControlToBrain) -> bool {
        self.log.push(Event::Sent(message));
        !self.refuse_stop
    }

    fn tell(&mut self, message: ControlToBrain) {
        self.log.push(Event::Told(message));
    }

    fn grant(&mut self, _: u32) {}

    fn work(&mut self, _: impl FnOnce(&mut dyn TextMeasure) -> Completion + Send + 'static) {
        self.log.push(Event::Work);
    }

    fn place(&mut self) {
        self.log.push(Event::Place);
    }

    fn publish_plain_escape(&mut self) {}

    fn narration_refused(&mut self, _: Instant) -> bool {
        self.refuse_narration && self.connected()
    }

    fn retry_narration(&mut self) {}

    fn follow_drawn(&mut self) {}

    fn sync(&mut self, _: Sample) -> Result<(), &'static str> {
        self.log.push(Event::Synced);
        Ok(())
    }

    fn repaint_line(&mut self) -> bool {
        self.repaints
    }

    fn arm_frame(&mut self) -> bool {
        true
    }

    fn activity_changed(&mut self, _: Instant) -> bool {
        true
    }

    fn end_connection(&mut self) {
        self.log.push(Event::Ended);
    }

    fn forget_connection(&mut self) {
        *self.generations.borrow_mut() = VecDeque::from([None]);
    }

    fn runs_changed(&mut self) -> Result<(), &'static str> {
        self.log.push(Event::Runs);
        self.runs
    }

    fn runs_changed_at(&mut self, _: Instant) -> Result<(), &'static str> {
        self.log.push(Event::Runs);
        self.runs
    }

    fn arm(&mut self, deadline: Option<Instant>) {
        self.log.push(Event::Arm(deadline));
        self.armed = deadline;
    }

    fn cut(&mut self) {
        self.log.push(Event::Cut);
    }

    fn host_overdue(&mut self, _: Instant) -> bool {
        if self.overdue {
            self.log.push(Event::Retired);
        }
        self.overdue
    }
}

/// A live scene, drawn and shown.
fn shown() -> (Presenter, Instant) {
    let (mut shown, now) = live();
    begin(&mut shown, LIVE, now);
    let job = only_job(commit_as(&mut shown, RUN, LIVE, 0, rect("a"), now).expect("commit"));
    shown
        .completed(job.run(&mut Shaper), now)
        .expect("prepared");
    shown.advance(GENERATION, now).expect("activate");
    shown.sample_at(now).expect("a sample");
    shown.frames.borrow_mut().shown = true;
    (shown, now)
}

#[test]
fn a_watchdog_timer_rearmed_since_or_from_another_session_does_nothing() {
    let now = Instant::now();
    let later = now + Duration::from_millis(10);
    let mut fake = Fake::new(presenter());
    fake.armed = Some(later);
    assert_eq!(watchdog_fired(&mut fake, now, Some(GENERATION)), Ok(()));
    assert_eq!(
        watchdog_fired(&mut fake, later, Some(GENERATION + 1)),
        Ok(())
    );
    assert_eq!(fake.log, []);
    assert_eq!(watchdog_fired(&mut fake, later, Some(GENERATION)), Ok(()));
    assert_eq!(fake.log.first(), Some(&Event::Arm(None)));
    assert_eq!(fake.log.last(), Some(&Event::Runs));
}

#[test]
fn a_step_shown_under_a_session_that_changed_mid_acknowledgement_ends_the_connection() {
    let (mut shown, now) = live();
    begin(&mut shown, LIVE, now);
    let job = only_job(commit_as(&mut shown, RUN, LIVE, 0, rect("a"), now).expect("commit"));
    shown
        .completed(job.run(&mut Shaper), now)
        .expect("prepared");
    shown.advance(GENERATION, now).expect("activate");
    shown.sample_at(now).expect("a sample");
    shown.frames.borrow_mut().shown = true;
    assert!(!shown.frames.borrow().paint(|_, _| Ok::<_, ()>(())));
    let mut fake = Fake::new(shown);
    fake.generations = RefCell::new(VecDeque::from([Some(GENERATION), Some(GENERATION + 1)]));
    assert_eq!(ack_paint(&mut fake, false), Ok(()));
    assert!(
        !fake
            .log
            .iter()
            .any(|event| matches!(event, Event::Sent(ControlToBrain::StepShown { .. }))),
        "no step is shown to the new session: {:?}",
        fake.log
    );
    assert_eq!(fake.count(&Event::Ended), 1);
    assert_eq!(fake.generation(), None);
}

#[test]
fn a_consumption_that_ends_the_session_stops_the_dispatch() {
    let mut fake = Fake::new(presenter());
    fake.refuse_narration = true;
    let effects = vec![Effect::ConsumptionReady {
        scene: LIVE,
        index: 0,
    }];
    assert!(!scene_effects_at(&mut fake, Ok(effects), Instant::now()));
    assert_eq!(fake.count(&Event::Ended), 1);
    assert_eq!(
        fake.count(&Event::Synced),
        1,
        "only the nested dispatch drew"
    );
}

#[test]
fn a_completion_applies_the_steps_already_ready_before_its_own_effects() {
    let (presenter, now, first) = preparing();
    let mut fake = Fake::new(presenter);
    commit(&mut fake.presenter, LIVE, 1, rect("b"), now).expect("a matching step");
    assert_eq!(completed(&mut fake, first.run(&mut Shaper)), Ok(()));
    let ready = Event::Sent(ControlToBrain::StepReady {
        run: RUN,
        scene: LIVE,
        index: 0,
    });
    let ready_at = fake.log.iter().position(|event| *event == ready);
    let work_at = fake.log.iter().position(|event| *event == Event::Work);
    assert_eq!(fake.log.first(), Some(&Event::Place));
    assert!(
        matches!((ready_at, work_at), (Some(ready), Some(work)) if ready < work),
        "the step ready goes out before the next step's work: {:?}",
        fake.log
    );
}

#[test]
fn a_stop_without_a_drawing_to_stop_is_told_to_the_brain() {
    let (presenter, _) = live();
    let mut fake = Fake::new(presenter);
    let stop = ControlToBrain::Stop {
        run: RunId(9),
        revealed: vec![1],
    };
    stop_run(&mut fake, stop.clone());
    assert_eq!(fake.log, [Event::Told(stop)]);
}

#[test]
fn a_line_that_only_repaints_draws_nothing() {
    let mut fake = Fake::new(presenter());
    fake.repaints = true;
    line_changed(&mut fake);
    assert_eq!(fake.log, []);
    fake.repaints = false;
    line_changed(&mut fake);
    assert_eq!(fake.count(&Event::Synced), 1);
}

#[test]
fn a_frame_whose_runs_update_fails_returns_the_error() {
    let now = Instant::now();
    let mut fake = Fake::new(presenter());
    fake.runs = Err("refused");
    assert!(fake.frames.want(now));
    assert_eq!(frame_at(&mut fake, now, None), Err("refused"));
    assert_eq!(fake.count(&Event::Runs), 1);
}

/// A named path through the owner, run on a fake showing a live scene.
type Case = (&'static str, fn(&mut Fake, Instant));

#[test]
fn every_path_that_clears_stops_or_fails_a_shown_scene_cuts_once() {
    let cases: [Case; 9] = [
        ("stop", |fake, _| {
            let stop = ControlToBrain::Stop {
                run: RUN,
                revealed: Vec::new(),
            };
            stop_run(fake, stop);
        }),
        ("Esc's stop", |fake, now| {
            let effects = stop_drawing(&mut fake.presenter, now).expect("a run to stop");
            scene_effects_at(fake, effects, now);
        }),
        ("clear", |fake, now| {
            let effects = fake.presenter.clear(now);
            scene_effects_at(fake, effects, now);
        }),
        ("refuse all", |fake, now| {
            let effects = fake.presenter.refuse_all(now);
            scene_effects_at(fake, effects, now);
        }),
        ("paint failed", |fake, _| {
            assert!(
                fake.presenter
                    .frames
                    .borrow()
                    .paint(|_, _| Err(std::fmt::Error))
            );
            assert_eq!(ack_paint(fake, true), Ok(()));
        }),
        ("failed step", |fake, now| {
            let failing = step(concat!(
                r#"{"step":{"id":"f","put":[{"text":"#,
                r#"{"id":"f","at":[0,0],"text":"unshapeable"}}]}}"#,
            ));
            let job = commit_as(&mut fake.presenter, RUN, LIVE, 1, failing, now).expect("a step");
            assert_eq!(completed(fake, only_job(job).run(&mut Shaper)), Ok(()));
        }),
        ("refused clear", |fake, now| {
            fake.refuse_stop = true;
            let effects = fake.presenter.clear(now);
            scene_effects_at(fake, effects, now);
        }),
        ("connection ended", |fake, _| end_scene_connection(fake)),
        ("connection forgotten", |fake, _| {
            forget_scene_connection(fake);
        }),
    ];
    for (case, run) in cases {
        let (presenter, now) = shown();
        let mut fake = Fake::new(presenter);
        run(&mut fake, now);
        assert_eq!(fake.count(&Event::Cut), 1, "{case}: {:?}", fake.log);
    }
}

#[test]
fn a_dispatch_that_clears_nothing_does_not_cut() {
    let mut fake = Fake::new(presenter());
    let ready = ControlToBrain::StepReady {
        run: RUN,
        scene: LIVE,
        index: 0,
    };
    let effects = vec![Effect::Control(ready.clone())];
    scene_effects_at(&mut fake, Ok(effects), Instant::now());
    assert_eq!(fake.log.first(), Some(&Event::Sent(ready)));
    assert_eq!(fake.count(&Event::Cut), 0);
}

#[test]
fn a_dispatch_that_fails_and_clears_cuts_once_after_its_controls() {
    let mut fake = Fake::new(presenter());
    let failed = ControlToBrain::SceneFailed { scene: LIVE };
    let cleared = ControlToBrain::ClearDrawing {
        scene_ids: vec![LIVE],
    };
    let effects = vec![
        Effect::Control(failed.clone()),
        Effect::Control(cleared.clone()),
    ];
    scene_effects_at(&mut fake, Ok(effects), Instant::now());
    assert_eq!(
        fake.log[..3],
        [Event::Sent(failed), Event::Sent(cleared), Event::Cut]
    );
    assert_eq!(fake.count(&Event::Cut), 1);
}

#[test]
fn an_overdue_host_is_retired_then_its_drawings_refused() {
    let (presenter, now) = shown();
    let mut fake = Fake::new(presenter);
    fake.overdue = true;
    overdue(&mut fake, now);
    assert_eq!(
        fake.log.get(..3),
        Some(
            &[
                Event::Retired,
                Event::Sent(ControlToBrain::SceneFailed { scene: LIVE }),
                Event::Cut,
            ][..]
        ),
        "the retire comes first: {:?}",
        fake.log
    );
    assert_eq!(fake.count(&Event::Cut), 1);
    let (presenter, now) = shown();
    let mut on_time = Fake::new(presenter);
    overdue(&mut on_time, now);
    assert_eq!(on_time.log, [], "a host on time changes nothing");
}

#[test]
fn the_frame_path_never_cuts() {
    let (presenter, now) = shown();
    let mut fake = Fake::new(presenter);
    assert!(fake.frames.want(now));
    frame_at(&mut fake, now, None).expect("the frame step");
    draw_changed(&mut fake);
    let deadline = now + Duration::from_millis(5);
    fake.armed = Some(deadline);
    assert_eq!(
        watchdog_fired(&mut fake, deadline, Some(GENERATION)),
        Ok(())
    );
    assert_eq!(fake.count(&Event::Synced), 3, "each drew: {:?}", fake.log);
    assert_eq!(fake.count(&Event::Cut), 0);
}
