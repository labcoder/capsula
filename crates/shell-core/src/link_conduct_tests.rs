//! Several promised steps of one conducted run, through an attended pair and its scripted peer.

use std::cell::Cell;
use std::io::Write as _;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use kumochi_protocol::frame::{self, Pipe};
use kumochi_protocol::message::{
    ControlToBrain, ControlToShell, DataToBrain, DataToShell, OutputGeneration, Phase, RunId,
    RunOrigin, SceneId, ScreenChoice, SegmentId, SegmentStart, SpeechDecision, SpeechDispatch,
    SpeechPcm, SpeechPromise, StepRef, ThreadId,
};

use super::fixture::{Attended, PATIENCE, attended_queued_shared, next, patient};
use super::tests::queued_named_run;
use super::{LinkEvent, Session, Shared};
use crate::presenter::{DrawKey, Effect, Presenter, fixture};
use crate::speaker::conductor::{Assignment, View};
use crate::speaker::queued::{FixturePlayback, hold_fake_opens, serialize_playback};

struct Pair {
    link: Attended,
    events: mpsc::Receiver<LinkEvent>,
    session: Session,
    output: OutputGeneration,
    run: RunId,
    presenter: Presenter,
    woken: Cell<bool>,
    playback: mpsc::Receiver<FixturePlayback>,
    _device: std::sync::MutexGuard<'static, ()>,
}

impl Pair {
    fn new(label: &str) -> Self {
        let serial = serialize_playback();
        let (device, playback) = mpsc::sync_channel(1);
        let link = attended_queued_shared(
            label,
            Arc::new(Shared {
                narrated: true,
                fake_playback: Some(device),
                ..Shared::default()
            }),
        );
        let events = patient(link.events.clone());
        let (session, output) = queued_named_run(&link, &events);
        let mut presenter = fixture::presenter();
        presenter.connected(session.generation());
        let effects = presenter
            .described(
                session.generation(),
                &kumochi_scene::text::Bounded::default(),
                Instant::now(),
            )
            .unwrap();
        let mut pair = Self {
            link,
            events,
            session,
            output,
            run: RunId(7),
            presenter,
            woken: Cell::new(false),
            playback,
            _device: serial,
        };
        pair.settle(effects);
        pair.session.attach_narration(&mut pair.presenter);
        pair
    }

    fn assignment(&self, scene: SceneId, segment: u32) -> Assignment {
        Assignment {
            session: self.session.generation(),
            output: self.output,
            run: self.run,
            segment: SegmentId(segment),
            step: StepRef { scene, index: 0 },
        }
    }

    fn send(&self, message: &DataToShell) {
        let encoded = frame::encode(message, Pipe::Data).unwrap();
        (&*self.link.data).write_all(&encoded).unwrap();
    }

    fn reply(&self, message: &ControlToShell) {
        frame::write(&mut &self.link.control, message, Pipe::Control).unwrap();
    }

    fn settle(&mut self, mut effects: Vec<Effect>) {
        let generation = self.session.generation();
        loop {
            let now = Instant::now();
            while let Some(effect) = effects.pop() {
                let more = match effect {
                    Effect::Admit(job) => self.presenter.completed(job.run(), now),
                    Effect::Prepare(job) => {
                        self.presenter.completed(job.run(&mut fixture::Shaper), now)
                    }
                    Effect::Recover(job) => {
                        self.presenter.completed(job.run(&mut fixture::Shaper), now)
                    }
                    Effect::ConsumptionReady { scene, index } => self
                        .presenter
                        .consumption_ready(generation, scene, index, now),
                    Effect::Credit(_) | Effect::Control(_) => continue,
                };
                effects.extend(more.unwrap());
            }
            effects = self.presenter.advance(generation, now).unwrap();
            if effects.is_empty() {
                return;
            }
        }
    }

    /// The next event other than a narration wake, which it takes for the next `wake`.
    fn event(&self) -> LinkEvent {
        loop {
            match next(&self.events) {
                LinkEvent::NarrationReady(wake) => {
                    if self.session.accepts_narration(wake) {
                        self.woken.set(true);
                    }
                }
                event => return event,
            }
        }
    }

    /// The next event, which must be the reader delivering `message`.
    fn delivered(&self, message: &DataToShell) -> LinkEvent {
        let event = self.event();
        assert!(
            matches!(&event, LinkEvent::SceneData { frame, .. } if **frame == *message)
                || matches!(&event, LinkEvent::Data { message: seen, .. } if seen == message),
            "the reader delivers {message:?}, got {event:?}"
        );
        event
    }

    /// A scene frame the presenter takes as it arrives.
    fn scene(&mut self, message: &DataToShell) {
        self.send(message);
        let LinkEvent::SceneData { frame, bytes, .. } = self.delivered(message) else {
            unreachable!()
        };
        let effects = self
            .presenter
            .data(self.session.generation(), frame, bytes, Instant::now())
            .unwrap();
        self.settle(effects);
    }

    fn begin(&mut self, scene: SceneId) {
        self.scene(&DataToShell::SceneBegin {
            scene,
            header: fixture::header(),
        });
    }

    fn commit(a: Assignment) -> DataToShell {
        DataToShell::SceneStepCommit {
            run: a.run,
            scene: a.step.scene,
            index: a.step.index,
            step: fixture::step(
                r#"{"step":{"id":"s","start":"speech","say":"words","put":[{"shape":{"id":"r","kind":"rect","box":[0,0,10,10],"enter":"none"}}]}}"#,
            ),
            speech: Some(SpeechPromise {
                output_generation: a.output,
                segment: a.segment,
            }),
        }
    }

    fn announce(&self, a: Assignment) {
        self.send(&DataToShell::SegmentQueued {
            run: a.run,
            segment: a.segment,
            step: Some(a.step),
            start: SegmentStart::Speech,
            output_generation: a.output,
        });
    }

    /// The commit and announcement of a speech-start step, taken by the presenter.
    fn promise(&mut self, a: Assignment) {
        self.scene(&Self::commit(a));
        self.announce(a);
    }

    fn pcm(&self, segment: u32, samples: usize) {
        self.sound(segment, vec![9; samples]);
    }

    fn sound(&self, segment: u32, samples: Vec<i16>) {
        let last = Some(u32::try_from(samples.len()).unwrap());
        self.send(&DataToShell::SpeechPcm(SpeechPcm {
            run: self.run,
            segment: SegmentId(segment),
            output_generation: self.output,
            seq: 0,
            samples,
            last,
        }));
    }

    /// The opened device and the first sound its callback plays.
    fn first_sound(&self) -> (FixturePlayback, f32) {
        let mut device = self
            .playback
            .recv_timeout(PATIENCE)
            .expect("the device opens");
        let deadline = Instant::now() + PATIENCE;
        loop {
            assert!(Instant::now() < deadline, "the callback plays sound");
            let mut out = [0.0; 240];
            device.render(&mut out);
            if let Some(&sample) = out.iter().find(|sample| **sample != 0.0) {
                return (device, sample);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn update(&mut self) {
        assert!(self.session.update_narration(
            &self.link.handle,
            &mut self.presenter,
            Instant::now()
        ));
    }

    /// Takes the next narration wake and reconciles it.
    fn wake(&mut self) {
        while !self.woken.replace(false) {
            match next(&self.events) {
                LinkEvent::NarrationReady(wake) => {
                    self.woken.set(self.session.accepts_narration(wake));
                }
                event => panic!("a narration wake, got {event:?}"),
            }
        }
        self.update();
    }

    fn bound(&mut self) -> Option<(Assignment, View)> {
        self.presenter
            .conductor_view(Instant::now())
            .map(|level| (level.binding.assignment, level.view))
    }

    /// Every speech decision the Shell queued before the answer to a fresh Ping.
    fn decisions(&self) -> Vec<ControlToBrain> {
        self.reply(&ControlToShell::Ping);
        let mut decisions = Vec::new();
        loop {
            match self.link.next_control() {
                ControlToBrain::Pong => return decisions,
                decision @ ControlToBrain::SpeechDecision(..) => decisions.push(decision),
                _ => {}
            }
        }
    }

    fn decision(a: Assignment, decision: SpeechDecision) -> ControlToBrain {
        ControlToBrain::SpeechDecision(dispatch(a), decision)
    }

    fn taken(&self, a: Assignment) {
        self.reply(&ControlToShell::SpeechDecisionTaken(dispatch(a)));
    }

    /// The decisions the next passes send once the reader has taken a receipt.
    fn decided(&mut self) -> Vec<ControlToBrain> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            self.update();
            let decisions = self.decisions();
            if !decisions.is_empty() || Instant::now() > deadline {
                return decisions;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Esc on the current run, through the worker's quiet receipt.
    fn esc(&mut self) {
        let effects = self.presenter.stop(self.run, Instant::now()).unwrap();
        self.settle(effects);
        assert_eq!(
            self.link
                .handle
                .output()
                .stop(self.session.generation(), self.run),
            Ok(())
        );
        loop {
            match self.link.next_control() {
                ControlToBrain::SpeechStopped { run, .. } if run == self.run => return,
                ControlToBrain::SpeechDecision(..) => panic!("Esc sends no decision"),
                _ => {}
            }
        }
    }

    fn run_end(&self) {
        let end = DataToShell::RunEnd { run: self.run };
        self.send(&end);
        self.delivered(&end);
    }

    /// The data frame the Shell wrote, past the credit it returned for metadata.
    fn data(&self) -> Option<DataToBrain> {
        loop {
            match frame::read::<DataToBrain>(&mut &*self.link.data, Pipe::Data).unwrap() {
                Some(DataToBrain::Credit { .. }) => {}
                other => return other,
            }
        }
    }

    /// The pair ended on its own and closed both pipes.
    fn closed(self) {
        assert_eq!(self.data(), None);
        while let Some(control) =
            frame::read::<ControlToBrain>(&mut &self.link.control, Pipe::Control).unwrap()
        {
            assert!(!matches!(control, ControlToBrain::SpeechDecision(..)));
        }
        assert!(!self.session.open());
        assert!(self.link.link.join().unwrap());
    }

    /// The next typed turn, named as the next run.
    fn next_run(&mut self, turn: u32) {
        let text = DataToBrain::TextSubmit {
            turn,
            thread: Some(ThreadId(1)),
            screen: ScreenChoice::None,
            text: "next".into(),
        };
        assert!(self.link.handle.send_data(&self.session, text.clone()));
        assert_eq!(self.data(), Some(text));
        self.run = RunId(self.run.0 + 1);
        self.reply(&ControlToShell::RunState {
            origin: Some(RunOrigin::Typed { turn }),
            run: self.run,
            thread: ThreadId(1),
            phase: Phase::Thinking,
            error: None,
        });
        loop {
            match self.event() {
                LinkEvent::RunState { run, .. } if run == self.run => return,
                LinkEvent::Settings { .. } => {}
                event => panic!("the next run is named, got {event:?}"),
            }
        }
    }

    fn hold_ready(&self) -> bool {
        let deadline = Instant::now() + PATIENCE;
        while !self
            .link
            .handle
            .shared
            .output
            .queued_hold_ready(self.session.generation())
        {
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        true
    }

    /// Paints once and returns the steps whose first paint it accepted.
    fn paint(&mut self) -> Vec<DrawKey> {
        let now = Instant::now();
        self.update();
        let (_, effects) = self.presenter.sample_at(now).unwrap();
        self.settle(effects);
        let frames = self.presenter.frames();
        frames.borrow_mut().shown = true;
        assert!(!frames.borrow().paint(|_, _| Ok::<_, ()>(())));
        self.presenter.begin_painted(now);
        self.presenter
            .take_shown(self.session.generation())
            .into_iter()
            .flatten()
            .map(|shown| DrawKey {
                run: shown.run,
                scene: shown.scene,
                index: shown.index,
            })
            .collect()
    }

    fn steps(&self) -> Vec<(Assignment, bool, bool)> {
        self.session.io.narrated.as_ref().unwrap().steps()
    }

    fn applied(&self, a: Assignment) -> bool {
        self.session.io.narrated.as_ref().unwrap().applied(a)
    }
}

fn dispatch(a: Assignment) -> SpeechDispatch {
    SpeechDispatch {
        run: a.run,
        output: a.output,
        segment: a.segment,
    }
}

fn key(a: Assignment) -> DrawKey {
    DrawKey {
        run: a.run,
        scene: a.step.scene,
        index: a.step.index,
    }
}

/// Both commits reach the presenter before it advances, and scene 1 holds the later step B, so
/// the presenter meets B before A.
fn two_scenes(label: &str) -> (Pair, Assignment, Assignment) {
    let mut pair = Pair::new(label);
    let (a, b) = (
        pair.assignment(SceneId(2), 0),
        pair.assignment(SceneId(1), 1),
    );
    pair.begin(b.step.scene);
    pair.begin(a.step.scene);
    let commits = [Pair::commit(a), Pair::commit(b)];
    for (commit, step) in commits.iter().zip([a, b]) {
        pair.send(commit);
        pair.announce(step);
    }
    let mut effects = Vec::new();
    for commit in &commits {
        let LinkEvent::SceneData { frame, bytes, .. } = pair.delivered(commit) else {
            unreachable!()
        };
        effects.extend(
            pair.presenter
                .data(pair.session.generation(), frame, bytes, Instant::now())
                .unwrap(),
        );
    }
    pair.settle(effects);
    pair.wake();
    (pair, a, b)
}

/// Takes the head from its first binding to its sent Allow.
fn allow(pair: &mut Pair, a: Assignment) {
    let deadline = Instant::now() + PATIENCE;
    let allowed = Pair::decision(a, SpeechDecision::Allow);
    loop {
        assert!(Instant::now() < deadline, "the head's Allow is sent");
        if pair.bound() != Some((a, View::Eligible)) {
            pair.wake();
            continue;
        }
        let decisions = pair.decisions();
        if decisions == [allowed.clone()] {
            return;
        }
        assert!(decisions.is_empty(), "only the head's Allow: {decisions:?}");
        pair.wake();
    }
}

#[test]
fn two_scenes_bind_only_the_lowest_announced_step() {
    let (mut pair, a, b) = two_scenes("conduct-two-scenes");
    assert_eq!(pair.bound().map(|(bound, _)| bound), Some(a));
    allow(&mut pair, a);
    assert_eq!(pair.bound(), Some((a, View::Eligible)));
    assert_ne!(pair.bound().map(|(bound, _)| bound), Some(b));
    assert!(pair.decisions().is_empty(), "B waits for A's receipt");
    assert!(pair.session.open());
}

#[test]
fn a_removed_unnarrated_step_is_discarded_in_turn_without_fencing_the_head() {
    let (mut pair, a, b) = two_scenes("conduct-removed-second");
    allow(&mut pair, a);
    pair.scene(&DataToShell::ScenesRemoved {
        scenes: vec![b.step.scene],
    });
    pair.update();
    assert!(
        pair.decisions().is_empty(),
        "B's Discard waits for A's receipt"
    );
    pair.taken(a);
    assert_eq!(pair.decided(), [Pair::decision(b, SpeechDecision::Discard)]);
    assert!(pair.decisions().is_empty(), "exactly one Discard");
    assert_eq!(pair.bound(), Some((a, View::Eligible)));
    assert_eq!(
        pair.steps(),
        [(a, true, false), (b, false, false)],
        "B was never narrated and A was never fenced"
    );
    assert!(pair.session.open());
}

#[test]
fn esc_with_withheld_credit_drains_both_commits_and_releases_without_a_frame() {
    let mut pair = Pair::new("conduct-esc-withheld");
    let (a, b) = (
        pair.assignment(SceneId(1), 0),
        pair.assignment(SceneId(2), 1),
    );
    let first = Pair::commit(a);
    pair.send(&first);
    pair.delivered(&first);
    pair.esc();
    let second = Pair::commit(b);
    pair.send(&second);
    pair.delivered(&second);
    pair.run_end();
    assert!(
        pair.hold_ready(),
        "the exact RunEnd released the stopped run with no UI pass"
    );
    assert!(pair.session.open());
}

#[test]
fn a_run_wide_tts_failure_settles_the_unbound_step_and_shows_it_once() {
    let (mut pair, a, b) = two_scenes("conduct-tts-failure");
    allow(&mut pair, a);
    pair.taken(a);
    pair.pcm(0, 0);
    pair.pcm(1, 0);
    pair.run_end();
    let deadline = Instant::now() + PATIENCE;
    let mut shown = Vec::new();
    while !shown.contains(&key(b)) {
        assert!(Instant::now() < deadline, "B shows on its authored timing");
        shown.extend(pair.paint());
        std::thread::sleep(Duration::from_millis(2));
    }
    for _ in 0..3 {
        shown.extend(pair.paint());
    }
    assert_eq!(shown.iter().filter(|&&seen| seen == key(b)).count(), 1);
    assert!(pair.decisions().is_empty(), "B's decision was never sent");
    assert!(pair.hold_ready(), "a fresh speaking Hold is admitted");
    assert!(pair.session.open());
}

#[test]
fn two_interrupted_runs_keep_one_receipt_until_its_late_exact_ack() {
    let mut pair = Pair::new("conduct-late-receipt");
    let a = pair.assignment(SceneId(1), 0);
    pair.begin(a.step.scene);
    pair.promise(a);
    pair.wake();
    allow(&mut pair, a);
    pair.esc();
    pair.run_end();
    pair.next_run(2);
    let c = pair.assignment(SceneId(2), 0);
    pair.begin(c.step.scene);
    pair.promise(c);
    pair.wake();
    let deadline = Instant::now() + PATIENCE;
    while pair.bound() != Some((c, View::Eligible)) || !pair.applied(c) {
        assert!(
            Instant::now() < deadline,
            "C binds and the worker applies it"
        );
        pair.update();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        pair.decisions().is_empty(),
        "A's receipt is outstanding, so C's Allow waits"
    );
    pair.esc();
    pair.run_end();
    pair.next_run(3);
    let d = pair.assignment(SceneId(3), 0);
    pair.begin(d.step.scene);
    pair.promise(d);
    pair.taken(a);
    assert!(pair.decisions().is_empty());
    assert!(pair.session.open(), "the late exact receipt is accepted");
    pair.taken(a);
    pair.closed();
}

#[test]
fn only_allowed_speech_takes_sound_while_empty_finals_plain_and_draining_pass() {
    for case in ["unallowed", "empty", "plain", "draining"] {
        let mut pair = Pair::new(&format!("conduct-pcm-{case}"));
        let a = pair.assignment(SceneId(1), 0);
        pair.begin(a.step.scene);
        match case {
            "plain" => pair.send(&DataToShell::SegmentQueued {
                run: pair.run,
                segment: a.segment,
                step: None,
                start: SegmentStart::Plain,
                output_generation: pair.output,
            }),
            _ => pair.promise(a),
        }
        if case == "draining" {
            pair.esc();
        }
        pair.pcm(0, usize::from(case != "empty") * 480);
        if case == "unallowed" {
            pair.closed();
            continue;
        }
        assert!(pair.decisions().is_empty());
        assert!(pair.session.open(), "{case} PCM keeps the pair");
    }
}

/// A line whose first sample, 0.5, is the only one at that level.
fn marked_line(samples: usize) -> Vec<i16> {
    let mut line = vec![9; samples];
    line[0] = 16_384;
    line
}

#[test]
fn a_slow_first_open_keeps_a_plain_reply_s_first_sample() {
    let pair = Pair::new("conduct-slow-open-plain");
    let opening = hold_fake_opens();
    pair.send(&DataToShell::SegmentQueued {
        run: pair.run,
        segment: SegmentId(0),
        step: None,
        start: SegmentStart::Plain,
        output_generation: pair.output,
    });
    pair.sound(0, marked_line(2_400));
    std::thread::sleep(Duration::from_millis(300));
    drop(opening);
    let (_device, first) = pair.first_sound();
    assert_eq!(
        first.to_bits(),
        0.5f32.to_bits(),
        "the reply starts at its first sample"
    );
    assert!(pair.session.open());
}

#[test]
fn an_eligible_step_keeps_its_first_sample_through_a_slow_first_open() {
    let mut pair = Pair::new("conduct-slow-open-step");
    let a = pair.assignment(SceneId(1), 0);
    pair.begin(a.step.scene);
    pair.promise(a);
    pair.wake();
    allow(&mut pair, a);
    pair.taken(a);
    let opening = hold_fake_opens();
    pair.sound(0, marked_line(2_400));
    std::thread::sleep(Duration::from_millis(300));
    drop(opening);
    let (mut device, first) = pair.first_sound();
    assert_eq!(
        first.to_bits(),
        0.5f32.to_bits(),
        "the step's line starts at its first sample"
    );
    let deadline = Instant::now() + PATIENCE;
    let mut shown = Vec::new();
    while !shown.contains(&key(a)) {
        assert!(Instant::now() < deadline, "A shows on its keyed onset");
        device.render(&mut [0.0; 240]);
        shown.extend(pair.paint());
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(shown, [key(a)], "A's first paint is accepted once");
    assert!(pair.session.open());
}
