use async_channel::Receiver;
use kumochi_protocol::message::{ControlToBrain, DataToShell, Incarnation, SceneId};
use kumochi_scene::deferred::Deferred;
use kumochi_scene::text::Bounded;
use kumochi_shell_core::presenter::Effect;
use kumochi_shell_core::presenter::fixture::{RUN, Shaper, commit_frame, header, presenter, rect};

use super::*;

const A: SceneId = SceneId(1);
const B: SceneId = SceneId(2);

/// The reducer's link, session and settings, and the drawing state, as the port borrows them.
struct Rig {
    link: LinkHandle,
    heard: Option<Receiver<ControlToBrain>>,
    session: Option<Session>,
    prefs: Settings,
    drawings: Drawings,
    acts: Vec<Act>,
}

impl Rig {
    /// Connected on generation 1 over a link that records every control.
    fn new() -> Self {
        let mut link = LinkHandle::detached();
        let heard = Some(link.record_controls());
        Self::connected(link, heard)
    }

    /// The same over a link that refuses every control.
    fn refusing() -> Self {
        Self::connected(LinkHandle::detached(), None)
    }

    /// Connected on generation 1, with no v1 scene described, so live frames apply at once.
    fn connected(link: LinkHandle, heard: Option<Receiver<ControlToBrain>>) -> Self {
        let mut rig = Self {
            link,
            heard,
            session: Some(Session::detached(1, Incarnation(1))),
            prefs: Settings::default(),
            drawings: Drawings::new(presenter()),
            acts: Vec::new(),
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
            acts: &mut self.acts,
        }
    }

    fn frame(&mut self, generation: u64, frame: DataToShell, bytes: u32) {
        self.driver()
            .scene(generation, Deferred::new(frame, 0), bytes);
    }

    /// Runs every queued preparation, and the ones their completions queue: how many ran.
    fn work(&mut self) -> usize {
        let mut ran = 0;
        loop {
            let work = self.drawings.take_work();
            if work.is_empty() {
                return ran;
            }
            for run in work {
                ran += 1;
                let done = run(&mut Shaper);
                let Ok(()) = owner::completed(&mut self.driver(), done);
            }
        }
    }

    fn heard(&self) -> Vec<ControlToBrain> {
        let heard = self.heard.as_ref().expect("a recording link");
        std::iter::from_fn(|| heard.try_recv().ok()).collect()
    }

    /// The generations of the sessions the root was asked to end, in order.
    fn ended(&self) -> Vec<u64> {
        self.acts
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

#[test]
fn a_scene_arrives_prepares_and_shows_through_the_presenter() {
    let mut rig = Rig::new();
    let open = rig.session.clone().expect("a session");
    rig.frame(1, begin(A), 10);
    rig.frame(1, commit_frame(A, 0, rect("a")), 20);
    let ran = rig.work();
    let synced = rig.drawings.sample.map(|sample| sample.visible);
    let ready = rig.heard();
    rig.drawings.host_shown(true);
    let frames = rig.drawings.presenter.frames();
    frames.borrow_mut().shown = true;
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
    let mut rig = Rig::new();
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
