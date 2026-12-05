use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use async_channel::Receiver;
use kumochi_protocol::message::{ControlToBrain, DataToShell, Incarnation, RunId, SceneId};
use kumochi_render::fixture::{self, Asked, Stage};
use kumochi_render::{Failure, Outcome, Stager};
use kumochi_scene::deferred::Deferred;
use kumochi_scene::layout::SurfaceGeometry;
use kumochi_scene::text::Bounded;
use kumochi_scene::theme::Theme;
use kumochi_shell_core::presenter::Effect;
use kumochi_shell_core::presenter::fixture::{
    Charged, RUN, Shaper, commit_frame, header, rect, step,
};

use super::*;
use crate::platform::shell::NativeEvent;

const A: SceneId = SceneId(1);
const B: SceneId = SceneId(2);

/// A presenter on generation 1 staged by the renderer's own stager, so its frames can be painted.
pub(crate) fn staged() -> Presenter {
    kumochi_scene::deferred::start().expect("the dropper starts");
    let surface = SurfaceGeometry::Overlay {
        default_canvas: [1920.0, 1080.0],
    };
    let mut presenter =
        Presenter::new(surface, Arc::new(Theme::default()), Box::new(Stager::new()));
    presenter.connected(1);
    presenter
}

/// Preparations the owner asked for, held until the test runs them.
pub(crate) type Jobs = Rc<RefCell<Vec<Work>>>;

/// A spawn that queues each preparation in `jobs`.
pub(crate) fn queued(jobs: &Jobs) -> Spawn {
    let jobs = Rc::clone(jobs);
    Box::new(move |work| jobs.borrow_mut().push(work))
}

/// The reducer's link, session and settings, and the drawing state, as the port borrows them,
/// over a fake stage.
struct Rig {
    link: LinkHandle,
    heard: Option<Receiver<ControlToBrain>>,
    session: Option<Session>,
    prefs: Settings,
    drawings: Drawings,
    stage: Option<Stage>,
    jobs: Jobs,
}

impl Rig {
    /// Connected on generation 1 over a link that records every control.
    fn new() -> Self {
        let mut link = LinkHandle::detached();
        let heard = Some(link.record_controls());
        let (painter, stage) = fixture::painter();
        Self::connected(link, heard, painter, Some(stage))
    }

    /// The same over a link that refuses every control.
    fn refusing() -> Self {
        let (painter, stage) = fixture::painter();
        Self::connected(LinkHandle::detached(), None, painter, Some(stage))
    }

    /// The same as `new`, over a presenter whose caches aren't the renderer's, so none records.
    fn unrecordable() -> Self {
        let mut rig = Self::new();
        let mut presenter = Presenter::new(
            SurfaceGeometry::Overlay {
                default_canvas: [1920.0, 1080.0],
            },
            Arc::new(Theme::default()),
            Box::new(Charged(0)),
        );
        presenter.connected(1);
        rig.drawings.presenter = presenter;
        rig.driver().described(1, &Bounded::default());
        rig
    }

    /// Connected on generation 1, with no v1 scene described, so live frames apply at once.
    fn connected(
        link: LinkHandle,
        heard: Option<Receiver<ControlToBrain>>,
        painter: Painter,
        stage: Option<Stage>,
    ) -> Self {
        let jobs = Jobs::default();
        let mut rig = Self {
            link,
            heard,
            session: Some(Session::detached(1, Incarnation(1))),
            prefs: Settings::default(),
            drawings: Drawings::new(staged(), painter, queued(&jobs)),
            stage,
            jobs,
        };
        rig.driver().connected();
        rig.driver().described(1, &Bounded::default());
        rig
    }

    fn driver(&mut self) -> Driver<'_> {
        Driver {
            link: &self.link,
            session: &mut self.session,
            prefs: &self.prefs,
            drawings: &mut self.drawings,
        }
    }

    fn stage(&self) -> &Stage {
        self.stage.as_ref().expect("a fake stage")
    }

    fn frame(&mut self, generation: u64, frame: DataToShell, bytes: u32) {
        self.driver()
            .scene(generation, Deferred::new(frame, 0), bytes);
    }

    /// Runs every queued preparation, and the ones their completions queue: how many ran.
    fn work(&mut self) -> usize {
        let mut ran = 0;
        loop {
            let work = std::mem::take(&mut *self.jobs.borrow_mut());
            if work.is_empty() {
                return ran;
            }
            for run in work {
                ran += 1;
                let done = run(&mut Shaper);
                self.driver().prepared(done);
            }
        }
    }

    /// Opens the host, settles its receipt and confirms its show, as the host's receipts will.
    fn show(&mut self) {
        self.drawings.open();
        let opens = self.stage().controls().into_iter();
        let mut opens = opens.filter_map(|asked| match asked {
            Asked::Open { host, request, .. } => Some((host, request)),
            _ => None,
        });
        let (Some((host, request)), None) = (opens.next(), opens.next()) else {
            panic!("one open is sent");
        };
        let opened = self.stage().opened(host, request);
        self.driver().stage(opened);
    }

    /// Answers every queued frame with `outcome`, settling after each: how many there were.
    fn answer(&mut self, outcome: Outcome) -> usize {
        let mut answered = 0;
        while let Some(event) = self.stage().answer(outcome, None) {
            answered += 1;
            self.driver().stage(event);
            self.driver().settle();
        }
        answered
    }

    /// Takes every barrier the painter sent as cleared, settling after each: how many there were.
    fn clear(&mut self) -> usize {
        let mut cleared = 0;
        loop {
            let asked = self.stage().controls().into_iter();
            let barriers: Vec<_> = asked
                .filter_map(|asked| match asked {
                    Asked::Barrier { request } => Some(request),
                    _ => None,
                })
                .collect();
            if barriers.is_empty() {
                return cleared;
            }
            for request in barriers {
                cleared += 1;
                let event = self.stage().cleared(request);
                self.driver().stage(event);
                self.driver().settle();
            }
        }
    }

    /// A shown host with A's first step committed, prepared and painted, its frame answered.
    fn drawn() -> Self {
        let mut rig = Self::new();
        rig.show();
        rig.frame(1, begin(A), 10);
        rig.frame(1, commit_frame(A, 0, rect("a")), 20);
        rig.work();
        rig.driver().settle();
        rig
    }

    fn heard(&self) -> Vec<ControlToBrain> {
        let heard = self.heard.as_ref().expect("a recording link");
        std::iter::from_fn(|| heard.try_recv().ok()).collect()
    }

    /// The generations of the sessions the root was asked to end, in order.
    fn ended(&self) -> Vec<u64> {
        self.drawings
            .acts
            .iter()
            .map(|act| match act {
                Act::End(_, session) => session.generation(),
                act => panic!("only ends: {act:?}"),
            })
            .collect()
    }
}

fn begin(scene: SceneId) -> DataToShell {
    DataToShell::SceneBegin {
        scene,
        header: header(),
    }
}

fn shown(scene: SceneId, index: u32) -> ControlToBrain {
    ControlToBrain::StepShown {
        run: RUN,
        scene,
        index,
    }
}

fn failure(control: &ControlToBrain) -> bool {
    matches!(
        control,
        ControlToBrain::SceneFailed { .. } | ControlToBrain::StepFailed { .. }
    )
}

#[test]
fn a_scene_arrives_prepares_and_shows_through_the_presenter() {
    let mut rig = Rig::new();
    let open = rig.session.clone().expect("a session");
    rig.frame(1, begin(A), 10);
    rig.frame(1, commit_frame(A, 0, rect("a")), 20);
    let ran = rig.work();
    let synced = rig.drawings.sample.map(|sample| sample.visible);
    let ready = rig.heard();
    rig.show();
    let frames = rig.drawings.presenter.frames();
    assert!(!frames.borrow().paint(|_, _| Ok::<_, ()>(())));
    let Ok(()) = owner::ack_paint(&mut rig.driver(), false);
    let step = (RUN, A, 0);
    assert_eq!(
        (ran, synced, ready, rig.heard(), open.granted()),
        (
            2,
            Some(true),
            vec![ControlToBrain::StepReady {
                run: step.0,
                scene: step.1,
                index: step.2
            }],
            vec![ControlToBrain::StepShown {
                run: step.0,
                scene: step.1,
                index: step.2
            }],
            30
        )
    );
}

#[test]
fn a_paint_before_the_host_is_shown_shows_no_step() {
    let mut rig = Rig::new();
    rig.frame(1, begin(A), 10);
    rig.frame(1, commit_frame(A, 0, rect("a")), 20);
    rig.work();
    rig.heard();
    let frames = rig.drawings.presenter.frames();
    frames.borrow_mut().shown = true;
    assert!(!frames.borrow().paint(|_, _| Ok::<_, ()>(())));
    let Ok(()) = owner::ack_paint(&mut rig.driver(), false);
    assert_eq!(rig.heard(), []);
}

#[test]
fn stale_generation_frames_earn_nothing() {
    let mut rig = Rig::new();
    let open = rig.session.clone().expect("a session");
    rig.frame(0, begin(A), 10);
    rig.frame(2, begin(B), 20);
    rig.work();
    let stale = open.granted();
    rig.frame(1, begin(A), 40);
    rig.work();
    assert_eq!((stale, open.granted()), (0, 40));
}

#[test]
fn a_data_frame_earns_its_bytes_on_its_own_connection_only() {
    let mut rig = Rig::new();
    let open = rig.session.clone().expect("a session");
    rig.driver().data(0, 5);
    rig.driver().data(2, 7);
    rig.driver().data(1, 11);
    assert_eq!(open.granted(), 11);
}

#[test]
fn a_refused_control_seals_the_session_once() {
    let mut rig = Rig::refusing();
    let open = rig.session.clone().expect("a session");
    rig.frame(1, begin(A), 50);
    rig.frame(1, commit_frame(A, 0, rect("a")), 60);
    rig.work();
    let sealed = (
        rig.ended(),
        open.open(),
        open.granted(),
        rig.session.is_none(),
    );
    rig.frame(1, begin(B), 70);
    rig.frame(1, commit_frame(A, 1, rect("b")), 70);
    rig.work();
    assert_eq!(sealed, (vec![1], false, 110, true));
    assert_eq!(
        (rig.ended(), open.granted()),
        (vec![1], 110),
        "nothing more is credited or ended on it"
    );
}

#[test]
fn a_seal_ends_the_connection_once() {
    let mut rig = Rig::refusing();
    let failed = || {
        Ok(vec![Effect::Control(ControlToBrain::SceneFailed {
            scene: A,
        })])
    };
    let now = Instant::now();
    owner::scene_effects_at(&mut rig.driver(), failed(), now);
    owner::scene_effects_at(&mut rig.driver(), failed(), now);
    assert_eq!((rig.ended(), rig.session.is_none()), (vec![1], true));
}

#[test]
fn a_refused_stop_seals_the_session_once() {
    let mut rig = Rig::refusing();
    let open = rig.session.clone().expect("a session");
    let stop = || ControlToBrain::Stop {
        run: RUN,
        revealed: Vec::new(),
    };
    owner::stop_run(&mut rig.driver(), stop());
    owner::stop_run(&mut rig.driver(), stop());
    assert_eq!((rig.ended(), open.open()), (vec![1], false));
}

#[test]
fn a_broken_stream_ends_the_connection_once() {
    let mut rig = Rig::new();
    rig.frame(1, begin(A), 10);
    rig.frame(1, begin(A), 10);
    let ended = (rig.ended(), rig.session.is_none());
    rig.frame(1, begin(A), 10);
    assert_eq!(ended, (vec![1], true));
    assert_eq!(rig.ended(), vec![1], "a later frame ends nothing more");
}

#[test]
fn a_told_run_stop_keeps_the_connection() {
    let mut rig = Rig::new();
    let stop = || ControlToBrain::Stop {
        run: RUN,
        revealed: Vec::new(),
    };
    let effects = Ok(vec![Effect::Control(stop())]);
    owner::scene_effects_at(&mut rig.driver(), effects, Instant::now());
    assert_eq!(
        (rig.heard(), rig.session.is_some(), rig.ended()),
        (vec![stop()], true, Vec::new())
    );
}

#[test]
fn a_frame_the_port_cannot_arm_leaves_the_loop_idle() {
    let mut link = LinkHandle::detached();
    let heard = Some(link.record_controls());
    let mut rig = Rig::connected(link, heard, fixture::closed(), None);
    owner::want_frames(&mut rig.driver());
    assert!(rig.drawings.frames.want(Instant::now()));
}

#[test]
fn a_watchdog_firing_at_its_armed_deadline_disarms_it() {
    let mut rig = Rig::new();
    let deadline = Instant::now();
    rig.driver().arm(Some(deadline));
    let Ok(()) = owner::watchdog_fired(&mut rig.driver(), deadline, Some(1));
    assert_eq!(rig.drawings.watchdog(), None);
}

#[test]
fn two_cuts_before_the_painter_takes_one_owe_one() {
    let mut rig = Rig::new();
    let failed = vec![Effect::Control(ControlToBrain::SceneFailed { scene: A })];
    owner::scene_effects_at(&mut rig.driver(), Ok(failed), Instant::now());
    rig.driver().ended();
    let owed = [rig.drawings.take_cut(), rig.drawings.take_cut()];
    assert_eq!(owed, [true, false]);
}

#[test]
fn a_connection_the_link_left_is_forgotten_disarmed_with_a_cut_and_not_ended() {
    let mut rig = Rig::new();
    let deadline = Instant::now();
    rig.driver().arm(Some(deadline));
    let armed = rig.drawings.watchdog();
    rig.driver().ended();
    assert_eq!(
        (armed, rig.drawings.watchdog()),
        (
            Some(Watchdog {
                deadline,
                generation: Some(1)
            }),
            None
        )
    );
    assert_eq!(
        (rig.session.is_none(), rig.drawings.take_cut(), rig.ended()),
        (true, true, Vec::new())
    );
}

#[test]
fn a_committed_step_is_painted_and_shown_once_through_the_stage() {
    let mut rig = Rig::drawn();
    rig.heard();
    let answered = rig.answer(Outcome::Presented);
    let heard = rig.heard();
    assert!(answered >= 1, "the step's frame went to the stage");
    assert_eq!(heard, [shown(A, 0)]);
}

#[test]
fn a_change_synced_before_an_unchanged_sample_is_still_painted() {
    let mut rig = Rig::new();
    rig.show();
    rig.driver().settle();
    rig.answer(Outcome::Presented);
    let changed = Sample {
        visible: true,
        changed: true,
    };
    let Ok(()) = rig.driver().sync(changed);
    let Ok(()) = rig.driver().sync(Sample {
        changed: false,
        ..changed
    });
    rig.driver().settle();
    assert_eq!(rig.answer(Outcome::Presented), 1);
    rig.driver().settle();
    assert_eq!(rig.answer(Outcome::Presented), 0, "nothing new to paint");
}

#[test]
fn the_cut_reaches_the_stage_before_the_next_paint() {
    let mut rig = Rig::new();
    rig.show();
    rig.driver().settle();
    rig.answer(Outcome::Presented);
    rig.driver().ended();
    rig.drawings.dirty = true;
    rig.driver().settle();
    let asked = rig.stage().controls();
    assert!(
        matches!(asked[..], [Asked::Retire { .. }, Asked::Barrier { .. }]),
        "the empty host retires, then the cut: {asked:?}"
    );
    assert_eq!(
        rig.answer(Outcome::Presented),
        0,
        "nothing is painted behind it"
    );
}

#[test]
fn two_cuts_in_one_event_send_one_barrier() {
    let mut rig = Rig::new();
    rig.show();
    rig.driver().settle();
    rig.answer(Outcome::Presented);
    let failed = vec![Effect::Control(ControlToBrain::SceneFailed { scene: A })];
    owner::scene_effects_at(&mut rig.driver(), Ok(failed), Instant::now());
    rig.driver().ended();
    rig.driver().settle();
    let mut barriers = rig
        .stage()
        .controls()
        .into_iter()
        .filter_map(|asked| match asked {
            Asked::Barrier { request } => Some(request),
            _ => None,
        });
    let (Some(request), None) = (barriers.next(), barriers.next()) else {
        panic!("one barrier");
    };
    let cleared = rig.stage().cleared(request);
    rig.driver().stage(cleared);
    rig.driver().settle();
    let barriers = rig.stage().controls().into_iter();
    let barriers = barriers.filter(|asked| matches!(asked, Asked::Barrier { .. }));
    assert_eq!(barriers.count(), 0, "no second barrier waited behind it");
}

#[test]
fn a_tick_at_rest_asks_for_no_other_and_idles_the_loop() {
    let mut rig = Rig::new();
    assert!(rig.drawings.frames.want(Instant::now()));
    let tick = rig.stage().tick(None);
    rig.driver().stage(tick);
    assert_eq!(rig.stage().controls(), []);
    assert!(
        rig.drawings.frames.want(Instant::now()),
        "the loop went idle"
    );
}

#[test]
fn a_tick_while_the_drawing_moves_asks_for_the_next() {
    let mut rig = Rig::drawn();
    let asked = rig.stage().controls();
    let tick = rig.stage().tick(None);
    rig.driver().stage(tick);
    assert_eq!(
        (asked, rig.stage().controls()),
        (vec![Asked::Tick], vec![Asked::Tick])
    );
}

#[test]
fn the_deadline_is_the_watchdogs_or_the_painters_and_a_spent_due_is_not_woken_for_again() {
    let mut rig = Rig::new();
    let watchdog = Instant::now() + Duration::from_secs(60);
    rig.driver().arm(Some(watchdog));
    let armed = rig.driver().settle();
    rig.driver().due(watchdog);
    let fired = (rig.drawings.watchdog(), rig.driver().settle());
    rig.drawings
        .painter
        .open(Instant::now())
        .expect("an open is sent");
    let opening = rig.drawings.painter.next_due().expect("an open is due");
    let first = rig.driver().settle();
    rig.driver().due(opening);
    let spent = rig.driver().settle();
    let later = opening + Duration::from_secs(1);
    rig.driver().arm(Some(later));
    assert_eq!(
        (armed, fired, first, spent, rig.driver().settle()),
        (
            Some(watchdog),
            (None, None),
            Some(opening),
            None,
            Some(later)
        )
    );
}

#[test]
fn a_late_answer_after_a_new_connection_shows_nothing_and_owes_nothing() {
    let mut rig = Rig::drawn();
    rig.driver().ended();
    rig.session = Some(Session::detached(2, Incarnation(2)));
    rig.driver().connected();
    rig.driver().described(2, &Bounded::default());
    rig.heard();
    let late = rig
        .stage()
        .answer(Outcome::Dropped, None)
        .expect("the old frame");
    rig.driver().stage(late);
    rig.driver().settle();
    let painted = rig.answer(Outcome::Presented);
    assert_eq!((rig.heard(), painted), (Vec::new(), 0));
}

#[test]
fn an_old_connections_late_answer_owes_no_paint_with_no_cut_pending() {
    let mut rig = Rig::drawn();
    rig.session = Some(Session::detached(2, Incarnation(2)));
    rig.driver().connected();
    rig.driver().described(2, &Bounded::default());
    rig.frame(2, begin(B), 10);
    rig.frame(2, commit_frame(B, 0, rect("b")), 20);
    rig.work();
    rig.driver().settle();
    rig.heard();
    let late = rig
        .stage()
        .answer(Outcome::Dropped, None)
        .expect("the old frame");
    rig.driver().stage(late);
    rig.driver().settle();
    let painted = rig.answer(Outcome::Presented);
    assert_eq!(
        (rig.heard(), painted),
        (vec![shown(B, 0)], 1),
        "only the new connection's own frame"
    );
}

#[test]
fn a_prepared_drawing_on_the_native_route_prints_none_of_its_content() {
    const MARK: &str = "zq-sentinel-7";
    let mut rig = Rig::new();
    let text = format!(
        r#"{{"step":{{"id":"t","say":"{MARK}","put":[{{"text":{{"id":"t","at":[0,0],"text":"{MARK}"}}}}]}}}}"#
    );
    rig.frame(1, begin(A), 10);
    rig.frame(1, commit_frame(A, 0, step(&text)), 20);
    let mut printed = Vec::new();
    loop {
        let Some(work) = rig.jobs.borrow_mut().pop() else {
            break;
        };
        let event = NativeEvent::Prepared(Box::new(work(&mut Shaper)));
        printed.push(format!("{event:?}"));
        let NativeEvent::Prepared(done) = event else {
            unreachable!("built as a preparation");
        };
        rig.driver().prepared(*done);
    }
    let printed = printed.join("\n");
    let bytes = format!("{:?}", MARK.as_bytes());
    let bytes = bytes.trim_matches(['[', ']']);
    assert!(
        printed.contains("Prepared(Prepared {"),
        "the step's layout was printed: {printed}"
    );
    assert!(!printed.contains(MARK), "{printed}");
    assert!(!printed.contains(bytes), "{printed}");
}

#[test]
fn a_stopped_runs_late_commit_is_credited_and_never_shown() {
    let mut rig = Rig::new();
    let open = rig.session.clone().expect("a session");
    rig.show();
    rig.frame(1, begin(A), 10);
    let stop = ControlToBrain::Stop {
        run: RUN,
        revealed: Vec::new(),
    };
    owner::stop_run(&mut rig.driver(), stop);
    rig.driver().settle();
    rig.clear();
    rig.frame(1, commit_frame(A, 0, rect("a")), 20);
    rig.work();
    rig.driver().settle();
    rig.answer(Outcome::Presented);
    let steps = rig.heard().into_iter().filter(|control| {
        matches!(
            control,
            ControlToBrain::StepReady { .. } | ControlToBrain::StepShown { .. }
        )
    });
    assert_eq!((steps.count(), open.granted()), (0, 30));
}

#[test]
fn a_picture_whose_build_failed_is_refused_once() {
    let mut rig = Rig::drawn();
    rig.heard();
    rig.answer(Outcome::Failed(Failure::Build));
    let refused = rig.heard().into_iter().filter(failure).count();
    rig.frame(1, commit_frame(A, 1, rect("b")), 20);
    rig.work();
    rig.driver().settle();
    rig.answer(Outcome::Presented);
    let more = rig.heard();
    assert_eq!(refused, 1);
    assert!(
        !more
            .iter()
            .any(|control| failure(control) || *control == shown(A, 1)),
        "the failed scene stays failed: {more:?}"
    );
}

#[test]
fn a_picture_that_cannot_be_recorded_is_refused_once() {
    let mut rig = Rig::unrecordable();
    rig.show();
    rig.frame(1, begin(A), 10);
    rig.frame(1, commit_frame(A, 0, rect("a")), 20);
    rig.work();
    rig.heard();
    rig.driver().settle();
    let refused = rig.heard();
    rig.driver().settle();
    assert_eq!(
        refused.iter().filter(|control| failure(control)).count(),
        1,
        "{refused:?}"
    );
    rig.answer(Outcome::Presented);
    let more = rig.heard();
    assert!(
        !more
            .iter()
            .any(|control| failure(control) || *control == shown(A, 0)),
        "refused once, and never shown: {more:?}"
    );
}

#[test]
fn the_route_holds_every_event_the_stage_may_owe_in_order() {
    let (sink, heard) = route();
    let (_painter, stage) = fixture::painter();
    let mut posted = Vec::new();
    for _ in 0..SINK_EVENTS {
        let event = stage.tick(None);
        posted.push(*event.as_report());
        assert!(sink.post(event).is_ok());
    }
    let refused = sink.post(stage.tick(None)).is_err();
    let delivered: Vec<_> = std::iter::from_fn(|| heard.try_recv().ok())
        .map(|event| *event.as_report())
        .collect();
    assert_eq!((delivered, refused), (posted, true));
}

#[test]
fn a_post_wakes_the_waiting_pump_and_the_stages_end_is_heard_after_its_events() {
    struct Woken(std::sync::atomic::AtomicUsize);
    impl std::task::Wake for Woken {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    let (sink, heard) = route();
    let (_painter, stage) = fixture::painter();
    let woken = Arc::new(Woken(std::sync::atomic::AtomicUsize::new(0)));
    let waker = std::task::Waker::from(Arc::clone(&woken));
    let mut cx = Context::from_waker(&waker);
    let waited = heard.poll_recv(&mut cx).is_pending();
    assert!(sink.post(stage.tick(None)).is_ok());
    let after_post = woken.0.load(std::sync::atomic::Ordering::Relaxed);
    drop(sink);
    let taken = matches!(heard.poll_recv(&mut cx), Poll::Ready(Ok(_)));
    let ended = matches!(heard.poll_recv(&mut cx), Poll::Ready(Err(RecvError)));
    assert_eq!((waited, after_post, taken, ended), (true, 1, true, true));
}

#[test]
fn a_new_run_after_a_stopped_one_still_draws() {
    let mut rig = Rig::new();
    rig.show();
    rig.frame(1, begin(A), 10);
    owner::stop_run(
        &mut rig.driver(),
        ControlToBrain::Stop {
            run: RUN,
            revealed: Vec::new(),
        },
    );
    rig.heard();
    let next = RunId(RUN.0 + 1);
    rig.frame(1, begin(B), 10);
    rig.frame(
        1,
        DataToShell::SceneStepCommit {
            run: next,
            scene: B,
            index: 0,
            step: rect("b"),
            speech: None,
        },
        20,
    );
    rig.work();
    rig.driver().settle();
    let cleared = rig.clear();
    rig.answer(Outcome::Presented);
    assert_eq!(cleared, 1, "the stop's cut");
    assert!(rig.heard().contains(&ControlToBrain::StepShown {
        run: next,
        scene: B,
        index: 0
    }));
}

fn opens(asked: &[Asked]) -> Vec<(HostId, RequestId)> {
    let opens = asked.iter().filter_map(|asked| match *asked {
        Asked::Open { host, request, .. } => Some((host, request)),
        _ => None,
    });
    opens.collect()
}

fn restacks(asked: &[Asked]) -> Vec<(RequestId, Option<WindowRef>)> {
    let restacks = asked.iter().filter_map(|asked| match *asked {
        Asked::Restack {
            request, behind, ..
        } => Some((request, behind)),
        _ => None,
    });
    restacks.collect()
}

fn retires(asked: &[Asked]) -> Vec<RequestId> {
    let retires = asked.iter().filter_map(|asked| match *asked {
        Asked::Retire { request, .. } => Some(request),
        _ => None,
    });
    retires.collect()
}

fn failures(heard: &[ControlToBrain]) -> usize {
    heard.iter().filter(|control| failure(control)).count()
}

#[test]
fn the_open_carries_the_last_anchor_and_a_new_placement_restacks_once() {
    let mut rig = Rig::new();
    rig.driver().anchored(Some(Anchor(WindowRef(7))));
    assert_eq!(rig.stage().controls(), [], "no host to place yet");
    rig.drawings.open();
    let asked = rig.stage().controls();
    let [
        Asked::Open {
            host,
            request,
            behind,
        },
    ] = asked[..]
    else {
        panic!("one open: {asked:?}");
    };
    assert_eq!(behind, Some(WindowRef(7)));
    let opened = rig.stage().opened(host, request);
    rig.driver().stage(opened);
    let _asked = rig.stage().controls();
    rig.driver().anchored(Some(Anchor(WindowRef(8))));
    let placed = restacks(&rig.stage().controls());
    assert_eq!(
        placed.iter().map(|(_, behind)| *behind).collect::<Vec<_>>(),
        [Some(WindowRef(8))]
    );
}

#[test]
fn a_wrong_stack_ends_the_host_only_for_the_current_anchors_restack() {
    let mut rig = Rig::drawn();
    let host = rig.drawings.host.tracked().expect("the open host");
    let _asked = rig.stage().controls();
    let wrong = |request| Report::Restacked {
        request,
        host,
        stack: Stack::Wrong,
    };
    rig.driver().anchored(Some(Anchor(WindowRef(7))));
    let [(sent, _)] = restacks(&rig.stage().controls())[..] else {
        panic!("one restack is sent");
    };
    rig.driver().anchored(Some(Anchor(WindowRef(8))));
    rig.driver().anchored(None);
    let answer = rig.stage().report(wrong(sent));
    rig.driver().stage(answer);
    rig.driver().settle();
    let asked = rig.stage().controls();
    let [(queued, _)] = restacks(&asked)[..] else {
        panic!("the waiting restack goes out");
    };
    let answer = rig.stage().report(wrong(queued));
    rig.driver().stage(answer);
    rig.driver().settle();
    let asked = [asked, rig.stage().controls()].concat();
    assert_eq!(
        retires(&asked),
        [],
        "neither answers for the cleared anchor"
    );
    rig.driver().anchored(Some(Anchor(WindowRef(9))));
    let [(current, _)] = restacks(&rig.stage().controls())[..] else {
        panic!("the new anchor's restack is sent");
    };
    let answer = rig.stage().report(wrong(current));
    rig.driver().stage(answer);
    rig.driver().settle();
    assert_eq!(
        retires(&rig.stage().controls()).len(),
        1,
        "the current anchor's answer ends the host"
    );
}

#[test]
fn a_stop_then_the_stage_end_refuse_a_drawing_still_preparing_once() {
    let mut rig = Rig::new();
    rig.frame(1, begin(A), 10);
    rig.frame(1, commit_frame(A, 0, rect("a")), 20);
    rig.driver().settle();
    rig.heard();
    let stopped = rig.stage().report(Report::Stopped {
        host: None,
        gone: false,
    });
    rig.driver().stage(stopped);
    rig.driver().settle();
    assert_eq!(
        failures(&rig.heard()),
        1,
        "the stop refuses in its own turn"
    );
    rig.driver().stage_ended();
    rig.driver().settle();
    assert_eq!(
        failures(&rig.heard()),
        0,
        "the route's end finds nothing more"
    );
}

#[test]
fn the_stage_end_refuses_a_drawing_still_preparing() {
    let mut rig = Rig::new();
    rig.frame(1, begin(A), 10);
    rig.frame(1, commit_frame(A, 0, rect("a")), 20);
    rig.driver().settle();
    rig.heard();
    rig.driver().stage_ended();
    rig.driver().settle();
    assert_eq!(failures(&rig.heard()), 1);
}

#[test]
fn the_stage_end_refuses_the_drawing_once() {
    let mut rig = Rig::drawn();
    rig.answer(Outcome::Presented);
    rig.heard();
    rig.driver().stage_ended();
    rig.driver().settle();
    rig.driver().settle();
    assert_eq!(failures(&rig.heard()), 1);
}

#[test]
fn a_failed_open_refuses_the_drawing_once_at_the_next_settle() {
    let mut rig = Rig::new();
    rig.frame(1, begin(A), 10);
    rig.frame(1, commit_frame(A, 0, rect("a")), 20);
    rig.work();
    rig.driver().settle();
    let [(host, request)] = opens(&rig.stage().controls())[..] else {
        panic!("the visible sample opens the host");
    };
    let result = Err(kumochi_render::OpenFailure {
        kind: kumochi_render::HostFailure::Window,
        gone: true,
    });
    let failed = rig.stage().report(Report::Opened {
        request,
        host,
        result,
    });
    rig.driver().stage(failed);
    assert_eq!(
        failures(&rig.heard()),
        0,
        "the receipt only owes the refusal"
    );
    rig.driver().settle();
    rig.driver().settle();
    assert_eq!(failures(&rig.heard()), 1);
    assert_eq!(
        opens(&rig.stage().controls()),
        [],
        "nothing reopens for what was refused"
    );
}

#[test]
fn an_open_the_painter_refuses_is_refused_in_the_same_settle() {
    let mut link = LinkHandle::detached();
    let heard = Some(link.record_controls());
    let mut rig = Rig::connected(link, heard, fixture::closed(), None);
    rig.frame(1, begin(A), 10);
    rig.frame(1, commit_frame(A, 0, rect("a")), 20);
    rig.work();
    rig.driver().settle();
    assert_eq!(failures(&rig.heard()), 1);
    rig.driver().settle();
    assert_eq!(failures(&rig.heard()), 0, "one refusal");
}

#[test]
fn an_open_past_its_deadline_is_retired_and_its_drawing_refused() {
    let mut rig = Rig::new();
    rig.frame(1, begin(A), 10);
    rig.frame(1, commit_frame(A, 0, rect("a")), 20);
    rig.work();
    rig.driver().settle();
    assert_eq!(opens(&rig.stage().controls()).len(), 1);
    rig.heard();
    rig.driver()
        .due(Instant::now() + kumochi_render::limits::OPEN_DEADLINE);
    assert_eq!(retires(&rig.stage().controls()).len(), 1);
    assert_eq!(failures(&rig.heard()), 1);
}

#[test]
fn a_new_session_retires_the_last_sessions_host_before_its_scenes_arrive() {
    let mut rig = Rig::drawn();
    rig.answer(Outcome::Presented);
    let _asked = rig.stage().controls();
    rig.session = Some(Session::detached(2, Incarnation(2)));
    rig.driver().connected();
    rig.driver().settle();
    assert_eq!(retires(&rig.stage().controls()).len(), 1);
}

#[test]
fn a_forgotten_connection_retires_the_host_and_opens_nothing_after_its_proof() {
    let mut rig = Rig::drawn();
    rig.answer(Outcome::Presented);
    let host = rig.drawings.host.tracked().expect("the open host");
    let _asked = rig.stage().controls();
    rig.driver().ended();
    rig.driver().settle();
    let [request] = retires(&rig.stage().controls())[..] else {
        panic!("the empty host is retired");
    };
    let retired = rig.stage().report(Report::Retired {
        request,
        host,
        gone: true,
    });
    rig.driver().stage(retired);
    rig.driver().settle();
    assert_eq!(opens(&rig.stage().controls()), []);
}

#[test]
fn an_admitted_quit_retires_the_host_before_its_message_arrives() {
    let mut rig = Rig::drawn();
    rig.answer(Outcome::Presented);
    rig.heard();
    let host = rig.drawings.host.tracked().expect("the open host");
    let _asked = rig.stage().controls();
    assert!(rig.link.begin_quit());
    rig.driver().settle();
    let [request] = retires(&rig.stage().controls())[..] else {
        panic!("the quit retires the host");
    };
    let retired = rig.stage().report(Report::Retired {
        request,
        host,
        gone: true,
    });
    rig.driver().stage(retired);
    rig.driver().settle();
    assert_eq!(
        opens(&rig.stage().controls()),
        [],
        "nothing opens after admission"
    );
    let (proved, proof) = async_channel::bounded(1);
    rig.driver().quit(proved);
    assert_eq!(
        proof.try_recv(),
        Err(TryRecvError::Closed),
        "the proof is in already"
    );
}

#[test]
fn the_current_anchors_coalesced_restack_answers_for_it() {
    let mut rig = Rig::drawn();
    let host = rig.drawings.host.tracked().expect("the open host");
    let _asked = rig.stage().controls();
    rig.driver().anchored(Some(Anchor(WindowRef(7))));
    let [(sent, _)] = restacks(&rig.stage().controls())[..] else {
        panic!("one restack is sent");
    };
    rig.driver().anchored(Some(Anchor(WindowRef(8))));
    let behind = rig.stage().report(Report::Restacked {
        request: sent,
        host,
        stack: Stack::Behind,
    });
    rig.driver().stage(behind);
    let [(queued, Some(WindowRef(8)))] = restacks(&rig.stage().controls())[..] else {
        panic!("the waiting restack goes out for the current anchor");
    };
    let wrong = rig.stage().report(Report::Restacked {
        request: queued,
        host,
        stack: Stack::Wrong,
    });
    rig.driver().stage(wrong);
    rig.driver().settle();
    assert_eq!(retires(&rig.stage().controls()).len(), 1);
}

#[test]
fn the_quit_holds_its_proof_until_the_retire_answers_and_opens_nothing_after() {
    let mut rig = Rig::drawn();
    rig.answer(Outcome::Presented);
    rig.heard();
    let host = rig.drawings.host.tracked().expect("the open host");
    let _asked = rig.stage().controls();
    let (proved, proof) = async_channel::bounded(1);
    rig.driver().quit(proved);
    rig.driver().settle();
    let [request] = retires(&rig.stage().controls())[..] else {
        panic!("the quit retires the host");
    };
    assert_eq!(
        failures(&rig.heard()),
        1,
        "refused while the proof is withheld"
    );
    assert_eq!(proof.try_recv(), Err(TryRecvError::Empty));
    let retired = rig.stage().report(Report::Retired {
        request,
        host,
        gone: true,
    });
    rig.driver().stage(retired);
    rig.driver().settle();
    assert_eq!(proof.try_recv(), Err(TryRecvError::Closed));
    rig.frame(1, begin(B), 10);
    rig.frame(1, commit_frame(B, 0, rect("b")), 20);
    rig.work();
    rig.driver().settle();
    assert_eq!(opens(&rig.stage().controls()), []);
    assert_eq!(failures(&rig.heard()), 1, "the new drawing is refused");
}

#[path = "drawing_place_tests.rs"]
mod place;
