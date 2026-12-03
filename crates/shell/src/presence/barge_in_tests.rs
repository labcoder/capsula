//! A recognized hold or a submitted question stops the speaking run, then goes on once its
//! quiet is proved: through the real raw callback, composer, link and paired Brain, with the
//! fake speaker and microphone.

use std::cell::Cell;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use gpui_kit::{Entity, TestAppContext};
use kumochi_protocol::message::{
    ControlToBrain, GestureId, HoldStatus, PartState, Phase, RunId, RunOrigin, SettingsOp,
    VoiceView,
};
use kumochi_shell_core::link::output::TurnBlock;

use super::super::Presence;
use super::super::run_fence_tests::submit_draft;
use super::tests::{after, chord, native, source, until};
use crate::input::{Edge, Event};
use crate::link::fixture::{self, Authenticated, FixturePlayback};
use crate::link::{Batch, LinkEvent, Session};
use crate::strings::Text;

const WAIT: Duration = Duration::from_secs(4);
const TONE: f32 = 15_430.0 / 32_768.0;
/// The waiter's recheck period: GPUI's clock follows the wall clock in these steps.
const RECHECK: Duration = Duration::from_millis(25);
/// The reply's first sentence speaks while its run still answers.
const LIVE: &str = "0 text Distinct sound. More\n5000 text Never.";

struct Speaking {
    owner: Entity<Presence>,
    pipe: Authenticated,
    events: Receiver<LinkEvent>,
    probe: std::sync::Arc<kumochi_brain::ipc::AudioProbe>,
    brain: thread::JoinHandle<bool>,
    session: Session,
    run: RunId,
    playback: FixturePlayback,
    /// Wall time since the reply spoke, and how far GPUI's clock has followed it.
    since: Instant,
    advanced: Cell<Duration>,
}

fn apply(owner: &Entity<Presence>, event: LinkEvent, cx: &mut TestAppContext) {
    owner.update(cx, |owner, cx| {
        owner
            .link_events(Batch::Plain(vec![event]), cx)
            .expect("Presence applies every link event");
    });
}

/// A typed turn whose live reply is audible, with Presence holding its speech lease.
fn speaking(cx: &mut TestAppContext) -> Speaking {
    speaking_on(cx, crate::runs::Target::Kumo)
}

fn speaking_on(cx: &mut TestAppContext, target: crate::runs::Target) -> Speaking {
    crate::presence::test_fixture::without_desktop(cx);
    // The pipe's output wakes the dispatcher from its own threads.
    cx.background_executor.allow_parking();
    let (id, hello, probe, brain) = kumochi_brain::ipc::offline_speaking_hold_peer(LIVE.into(), 8);
    probe.release_ack();
    probe.release_run();
    probe.allow_data_credit();
    let pipe = fixture::authenticated_primed(id, hello);
    let events = fixture::patient(pipe.events.clone());
    let owner = crate::presence::test_fixture::presence(cx);
    // The fixture's dispatcher follows the output it was built with: follow the pipe's instead.
    owner.update(cx, |owner, cx| {
        owner.link = pipe.handle.clone();
        owner.forward_changes(cx);
    });
    let session = fixture::connected(fixture::next(&events));
    apply(&owner, LinkEvent::Connected(session.clone()), cx);
    loop {
        let event = fixture::next(&events);
        let ready = matches!(
            &event,
            LinkEvent::Voice {
                view: VoiceView {
                    speech_input: PartState::Ready,
                    ..
                },
                ..
            }
        );
        apply(&owner, event, cx);
        if ready {
            break;
        }
    }
    until(cx, |_| pipe.handle.admits_text(Some(&session)));
    if target == crate::runs::Target::New {
        owner.update(cx, |owner, _| {
            assert!(owner.runs.select_thread(None), "new task is selectable");
        });
    }
    submit_draft(&owner, "the spoken turn", cx);
    let deadline = Instant::now() + WAIT;
    let (mut run, mut answering, mut toned, mut presented) = (None, false, false, 0);
    let mut playback = None::<FixturePlayback>;
    let mut samples = [0.0; 48];
    loop {
        assert!(
            Instant::now() < deadline,
            "the reply speaks: run={run:?} answering={answering} toned={toned} opened={} \
             presented={presented}",
            playback.is_some()
        );
        for event in events.try_iter() {
            match &event {
                LinkEvent::RunState {
                    run: named,
                    phase: Phase::Thinking,
                    origin: Some(RunOrigin::Typed { turn: 1 }),
                    ..
                } => run = Some(*named),
                LinkEvent::RunState {
                    run: named,
                    phase: Phase::Answering,
                    ..
                } if Some(*named) == run => answering = true,
                _ => {}
            }
            apply(&owner, event, cx);
        }
        if playback.is_none() {
            playback = pipe.playback.try_recv().ok();
        }
        if let (Some(run), true, Some(device)) = (run, answering, playback.as_mut()) {
            device.render(&mut samples);
            toned |= samples.contains(&TONE);
            presented = device.presented_prefix();
            cx.run_until_parked();
            let leased = owner.read_with(cx, |owner, _| {
                owner.speech.get().is_some_and(|(pair, spoken, until)| {
                    pair == session.generation() && spoken == run && until > Instant::now()
                })
            });
            if toned && leased {
                owner.read_with(cx, |owner, _| {
                    assert_eq!(owner.runs.stoppable(), Some(run), "the reply still answers");
                });
                return Speaking {
                    owner,
                    pipe,
                    events,
                    probe,
                    brain,
                    session,
                    run,
                    playback: playback.expect("the device opened"),
                    since: Instant::now(),
                    advanced: Cell::default(),
                };
            }
        }
        thread::sleep(Duration::from_millis(2));
    }
}

impl Speaking {
    /// Applies every event that came, after showing each to `seen`.
    fn pump(&self, cx: &mut TestAppContext, seen: impl FnMut(&LinkEvent)) {
        self.apply_events(cx, seen);
        // A pending timer fires on GPUI's clock, which never runs ahead of the wall clock.
        if self.advanced.get() + RECHECK <= self.since.elapsed() {
            self.advanced.set(self.advanced.get() + RECHECK);
            cx.background_executor.advance_clock(RECHECK);
            cx.run_until_parked();
        }
    }

    /// Applies every event that came, after showing each to `seen`, and the work they woke,
    /// without moving GPUI's clock: no scheduled timer fires.
    fn apply_events(&self, cx: &mut TestAppContext, mut seen: impl FnMut(&LinkEvent)) {
        for event in self.events.try_iter() {
            seen(&event);
            apply(&self.owner, event, cx);
        }
        cx.run_until_parked();
    }

    /// What a wait that timed out saw, without content.
    fn context(&self, cx: &mut TestAppContext) -> String {
        let (status, lease) = self.owner.read_with(cx, |owner, _| {
            (owner.voice.state.status, owner.speech.get())
        });
        format!(
            "quiet={:?} admits_voice={} status={status:?} lease={:?}",
            self.probe.quiet(),
            self.pipe.handle.admits_voice(self.session.generation()),
            lease.map(|(pair, run, _)| (pair, run))
        )
    }

    /// Waits for the brain's Stop of the speaking run and its stopped device, then shows that
    /// only the stop's ramp and silence follow: none of the old reply comes back.
    fn stopped(&mut self, cx: &mut TestAppContext) {
        let deadline = Instant::now() + WAIT;
        while self.probe.stop() != self.run || !self.playback.stopped() {
            assert!(Instant::now() < deadline, "the speaking run stops");
            self.pump(cx, |_| {});
            thread::sleep(Duration::from_millis(2));
        }
        let mut samples = [99.0; 128];
        self.playback.render(&mut samples);
        assert!(samples.iter().all(|sample| *sample < TONE), "only the ramp");
        self.playback.render(&mut samples);
        assert_eq!(
            samples.map(f32::to_bits),
            [0; 128],
            "silence after the ramp"
        );
    }

    fn quiet(&mut self) {
        let mut samples = [99.0; 48];
        self.playback.render(&mut samples);
        assert_eq!(samples.map(f32::to_bits), [0; 48], "no old reply returns");
    }

    /// Waits for the brain's Stop of the speaking run and its stopped device, rendering nothing,
    /// so the stop's quiet is still withheld.
    fn stop_sent(&self, cx: &mut TestAppContext) {
        let deadline = Instant::now() + WAIT;
        while self.probe.stop() != self.run || !self.playback.stopped() {
            assert!(Instant::now() < deadline, "the speaking run stops");
            self.pump(cx, |_| {});
            thread::sleep(Duration::from_millis(2));
        }
        assert_ne!(self.probe.quiet(), self.run, "the stop's quiet is withheld");
    }

    /// Applies events for a few rechecks, showing each to `seen`.
    fn settle(&self, cx: &mut TestAppContext, mut seen: impl FnMut(&LinkEvent)) {
        let until = Instant::now() + RECHECK * 8;
        while Instant::now() < until {
            self.pump(cx, &mut seen);
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// Renders the stopped reply's quiet until the question is sent as typed turn 2, then shows
    /// nothing refuses or repeats it.
    fn sent_once(&mut self, cx: &mut TestAppContext) -> RunId {
        let deadline = Instant::now() + WAIT;
        let mut next = None;
        while next.is_none() {
            assert!(
                Instant::now() < deadline,
                "the question is sent: {}",
                self.context(cx)
            );
            self.quiet();
            self.pump(cx, |event| next = next.or(typed_turn(event, 2)));
            thread::sleep(Duration::from_millis(2));
        }
        self.settle(cx, |event| {
            assert_eq!(typed_turn(event, 2), None, "the question is sent once");
        });
        assert_eq!(draft(self, cx), "", "the sent question leaves the composer");
        self.owner.read_with(cx, |owner, _| {
            assert_eq!(owner.refusal, None, "nothing refuses the sent question");
        });
        next.expect("the question named its run")
    }

    fn end(self, cx: &mut TestAppContext) {
        self.pipe.handle.end(&self.session);
        assert!(
            self.pipe.link.join().expect("the link thread ends"),
            "the link ends cleanly"
        );
        assert!(
            self.brain.join().expect("the brain thread ends"),
            "the brain ends cleanly"
        );
        drop(self.owner);
        cx.run_until_parked();
    }
}

fn status(owner: &Entity<Presence>, cx: &mut TestAppContext) -> Option<Text> {
    owner.read_with(cx, |owner, _| owner.voice.state.status)
}

#[gpui::test]
fn a_held_chord_stops_the_live_reply_and_listens_only_once_it_is_quiet(cx: &mut TestAppContext) {
    let _device = fixture::serialize_playback();
    let mut reply = speaking(cx);
    let (open, finish, started, samples) = source(&reply.owner, cx, None);
    let deliver = native(&reply.owner, cx);
    let at = Instant::now();
    chord(&deliver, Edge::Down, at);
    deliver(Event::Deadline, after(at, 301));
    cx.run_until_parked();
    assert_eq!(
        status(&reply.owner, cx),
        Some(Text::HoldPreparing),
        "the recognized hold waits for the reply it stops"
    );
    reply.stopped(cx);
    reply.owner.read_with(cx, |owner, _| {
        assert_eq!(owner.runs.stoppable(), None, "the reply's run is fenced");
    });
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(
            Instant::now() < deadline,
            "the hold is admitted: {}",
            reply.context(cx)
        );
        reply.quiet();
        assert_eq!(
            started.try_recv(),
            Err(mpsc::TryRecvError::Empty),
            "no microphone before admission"
        );
        let mut admitted = false;
        reply.pump(cx, |event| {
            admitted |= matches!(
                event,
                LinkEvent::VoiceHold {
                    gesture: GestureId(1),
                    status: HoldStatus::Admitted,
                    ..
                }
            );
        });
        if admitted {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        reply.probe.quiet(),
        reply.run,
        "the brain had the stopped reply's quiet before the hold"
    );
    assert_eq!(
        reply.probe.key_down(),
        GestureId(1),
        "the brain had the hold's warm hint before the hold"
    );
    started.recv_timeout(Duration::from_secs(3)).unwrap();
    open.send(()).unwrap();
    until(cx, |cx| {
        status(&reply.owner, cx) == Some(Text::HoldListening)
    });
    samples.recv_timeout(Duration::from_secs(3)).unwrap();
    chord(&deliver, Edge::Up, at + Duration::from_secs(2));
    finish.send(()).unwrap();
    let deadline = Instant::now() + WAIT;
    while reply.probe.received_mic() != 1 {
        assert!(
            Instant::now() < deadline,
            "the held question reaches the brain: {}",
            reply.context(cx)
        );
        reply.pump(cx, |_| {});
        thread::sleep(Duration::from_millis(2));
    }
    reply.quiet();
    reply.end(cx);
}

/// Shows the reply still answering, unstopped, and no hold of the chord anywhere.
fn uncut(reply: &Speaking, started: &Receiver<()>, cx: &mut TestAppContext) {
    reply.settle(cx, |event| {
        assert!(
            !matches!(event, LinkEvent::VoiceHold { .. }),
            "no hold reaches the brain"
        );
    });
    assert_ne!(reply.probe.stop(), reply.run, "nothing stops the reply");
    assert_ne!(
        status(&reply.owner, cx),
        Some(Text::HoldPreparing),
        "no hold waits on the reply"
    );
    assert_eq!(
        started.try_recv(),
        Err(mpsc::TryRecvError::Empty),
        "no microphone opens"
    );
    reply.owner.read_with(cx, |owner, _| {
        assert_eq!(
            owner.runs.stoppable(),
            Some(reply.run),
            "the reply still answers"
        );
    });
}

#[gpui::test]
fn enter_and_hold_on_kumo_leave_another_task_speaking(cx: &mut TestAppContext) {
    let _device = fixture::serialize_playback();
    let reply = speaking_on(cx, crate::runs::Target::New);
    let (_open, _finish, started, _samples) = source(&reply.owner, cx, None);
    reply.owner.update(cx, Presence::back_to_kumo);
    assert_eq!(reply.session.speaking(), Some(reply.run));

    ask(&reply, cx);
    reply.owner.read_with(cx, |owner, _| {
        assert_eq!(owner.refusal, Some(Text::AnotherTaskWorking));
        assert_eq!(owner.runs.newest_submission(), 1);
    });
    assert_eq!(draft(&reply, cx), QUESTION);

    let deliver = native(&reply.owner, cx);
    let at = Instant::now();
    chord(&deliver, Edge::Down, at);
    deliver(Event::Deadline, after(at, 301));
    uncut(&reply, &started, cx);
    assert_eq!(status(&reply.owner, cx), Some(Text::AnotherTaskWorking));
    assert!(!reply.playback.stopped(), "the device still plays the task");
    assert_eq!(draft(&reply, cx), QUESTION);
    chord(&deliver, Edge::Up, at + Duration::from_millis(350));
    reply.end(cx);
}

#[gpui::test]
fn a_held_chord_once_hold_to_talk_is_off_stops_nothing(cx: &mut TestAppContext) {
    let _device = fixture::serialize_playback();
    let reply = speaking(cx);
    let (_open, _finish, started, _samples) = source(&reply.owner, cx, None);
    let deliver = native(&reply.owner, cx);
    let off = ControlToBrain::Settings(SettingsOp::SetHoldToTalk(false));
    assert!(reply.pipe.handle.send_control(&reply.session, off));
    // Presence shows the reply speaking, and its speech is all that keeps a hold out.
    let cuts = |reply: &Speaking, cx: &mut TestAppContext| {
        let generation = reply.session.generation();
        reply
            .owner
            .read_with(cx, |owner, _| owner.voice.gates.presenting(generation))
            == Some(reply.run)
            && matches!(
                reply.pipe.handle.hold_block(generation, reply.run),
                Ok(TurnBlock::Speech)
            )
    };
    // The pair answers the change before the chord goes down, under the new choice.
    let deadline = Instant::now() + WAIT;
    while reply.owner.read_with(cx, |owner, cx| {
        owner.settings.read(cx).hold_to_talk_notice()
    }) != Some(Text::HoldDisabled)
        || !cuts(&reply, cx)
    {
        assert!(
            Instant::now() < deadline,
            "hold-to-talk turns off: {}",
            reply.context(cx)
        );
        reply.apply_events(cx, |_| {});
        thread::sleep(Duration::from_millis(2));
    }
    let at = Instant::now();
    chord(&deliver, Edge::Down, at);
    cx.run_until_parked();
    assert!(cuts(&reply, cx), "the reply still speaks at recognition");
    deliver(Event::Deadline, after(at, 301));
    uncut(&reply, &started, cx);
    assert_eq!(
        status(&reply.owner, cx),
        Some(Text::HoldDisabled),
        "the hold is refused the ordinary way"
    );
    chord(&deliver, Edge::Up, at + Duration::from_millis(400));
    reply.end(cx);
}

#[gpui::test]
fn a_chord_in_a_taps_window_cuts_only_speech_its_own_key_down_saw(cx: &mut TestAppContext) {
    let _device = fixture::serialize_playback();
    let reply = speaking(cx);
    let (_open, _finish, started, _samples) = source(&reply.owner, cx, None);
    let deliver = native(&reply.owner, cx);
    let at = Instant::now();
    chord(&deliver, Edge::Down, at);
    chord(&deliver, Edge::Up, at + Duration::from_millis(100));
    cx.run_until_parked();
    // Inside the tap's window the worker no longer presents the reply's speech: the next chord's
    // key-down sees a pair that is neither speaking nor ready.
    reply
        .owner
        .update(cx, |owner, _| owner.voice.gates.present(None));
    let again = at + Duration::from_millis(200);
    chord(&deliver, Edge::Down, again);
    deliver(Event::Deadline, after(again, 301));
    uncut(&reply, &started, cx);
    chord(&deliver, Edge::Up, again + Duration::from_millis(400));
    reply.end(cx);
}

#[gpui::test]
fn an_esc_that_ends_a_waiting_cut_hold_is_that_holds_alone(cx: &mut TestAppContext) {
    let _device = fixture::serialize_playback();
    let reply = speaking(cx);
    let (_open, _finish, started, _samples) = source(&reply.owner, cx, None);
    let deliver = native(&reply.owner, cx);
    // The canary: an ordinary Esc with nothing working or speaking dismisses the open composer.
    reply.owner.update(cx, |owner, _| {
        owner
            .text
            .as_mut()
            .expect("the typing panel exists")
            .typing
            .open();
    });
    let at = Instant::now();
    chord(&deliver, Edge::Down, at);
    deliver(Event::Deadline, after(at, 301));
    cx.run_until_parked();
    assert_eq!(status(&reply.owner, cx), Some(Text::HoldPreparing));
    reply.stop_sent(cx);
    // The stopped run ends while its quiet is still withheld, so the hold still waits.
    let deadline = Instant::now() + WAIT;
    while reply.owner.read_with(cx, |owner, _| owner.runs.working()) {
        assert!(
            Instant::now() < deadline,
            "the stopped run ends: {}",
            reply.context(cx)
        );
        reply.apply_events(cx, |_| {});
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(status(&reply.owner, cx), Some(Text::HoldPreparing));
    // The press's own capture finds no speech: the presentation is already cleared.
    reply.owner.update(cx, |owner, _| owner.speech.set(None));
    deliver(Event::Escape, after(at, 500));
    cx.run_until_parked();
    assert_eq!(status(&reply.owner, cx), Some(Text::HoldCancelled));
    reply.owner.read_with(cx, |owner, _| {
        assert!(
            owner
                .text
                .as_ref()
                .expect("the typing panel exists")
                .typing
                .visible,
            "the press ended the hold and did nothing else"
        );
    });
    assert_eq!(started.try_recv(), Err(mpsc::TryRecvError::Empty));
    chord(&deliver, Edge::Up, at + Duration::from_millis(600));
    reply.end(cx);
}

#[gpui::test]
fn a_hold_let_go_before_the_reply_is_quiet_never_opens_the_microphone(cx: &mut TestAppContext) {
    let _device = fixture::serialize_playback();
    let mut reply = speaking(cx);
    let (_open, _finish, started, _samples) = source(&reply.owner, cx, None);
    let deliver = native(&reply.owner, cx);
    let at = Instant::now();
    chord(&deliver, Edge::Down, at);
    deliver(Event::Deadline, after(at, 301));
    cx.run_until_parked();
    assert_eq!(status(&reply.owner, cx), Some(Text::HoldPreparing));
    chord(&deliver, Edge::Up, at + Duration::from_millis(400));
    cx.run_until_parked();
    assert_ne!(status(&reply.owner, cx), Some(Text::HoldPreparing));
    reply.stopped(cx);
    let deadline = Instant::now() + WAIT;
    let mut held = 0;
    let mut count =
        |event: &LinkEvent| held += usize::from(matches!(event, LinkEvent::VoiceHold { .. }));
    // The pair's own quiet and the brain's read of its receipt can land in either order.
    while !reply.pipe.handle.admits_voice(reply.session.generation())
        || reply.probe.quiet() != reply.run
    {
        assert!(
            Instant::now() < deadline,
            "the stopped reply goes quiet: {}",
            reply.context(cx)
        );
        reply.quiet();
        reply.pump(cx, &mut count);
        thread::sleep(Duration::from_millis(2));
    }
    // Wakes that follow the quiet find nothing to resume.
    thread::sleep(Duration::from_millis(50));
    reply.pump(cx, &mut count);
    assert_eq!(held, 0, "the released hold was never recognized");
    assert_eq!(started.try_recv(), Err(mpsc::TryRecvError::Empty));
    assert!(!matches!(
        status(&reply.owner, cx),
        Some(Text::HoldPreparing | Text::HoldListening)
    ));
    reply.quiet();
    reply.end(cx);
}

#[gpui::test]
fn a_held_chord_cuts_speech_presence_has_not_leased_yet(cx: &mut TestAppContext) {
    let _device = fixture::serialize_playback();
    let mut reply = speaking(cx);
    let (_open, _finish, started, _samples) = source(&reply.owner, cx, None);
    let deliver = native(&reply.owner, cx);
    // Only the worker names the run: the dispatcher hasn't carried its first sample to the lease.
    reply.owner.update(cx, |owner, _| owner.speech.set(None));
    assert_eq!(reply.session.speaking(), Some(reply.run));
    let at = Instant::now();
    chord(&deliver, Edge::Down, at);
    deliver(Event::Deadline, after(at, 301));
    cx.run_until_parked();
    assert_eq!(
        status(&reply.owner, cx),
        Some(Text::HoldPreparing),
        "the chord cuts the speech its key-down saw presented"
    );
    reply.stopped(cx);
    chord(&deliver, Edge::Up, at + Duration::from_millis(400));
    let deadline = Instant::now() + WAIT;
    while !reply.pipe.handle.admits_voice(reply.session.generation())
        || reply.probe.quiet() != reply.run
    {
        assert!(
            Instant::now() < deadline,
            "the stopped reply goes quiet: {}",
            reply.context(cx)
        );
        reply.quiet();
        reply.pump(cx, |_| {});
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        started.try_recv(),
        Err(mpsc::TryRecvError::Empty),
        "the hold let go before the quiet never opens the microphone"
    );
    reply.end(cx);
}

#[gpui::test]
fn a_held_chord_whose_reply_ends_before_recognition_listens_without_a_stop(
    cx: &mut TestAppContext,
) {
    let _device = fixture::serialize_playback();
    let mut reply = speaking(cx);
    let (open, finish, started, samples) = source(&reply.owner, cx, None);
    let deliver = native(&reply.owner, cx);
    assert_eq!(reply.session.speaking(), Some(reply.run));
    let at = Instant::now();
    chord(&deliver, Edge::Down, at);
    cx.run_until_parked();
    // The reply plays out and its run ends while the chord is still unrecognized: GPUI's clock
    // stays put, so the chord's own threshold can't recognize it first.
    let generation = reply.session.generation();
    let deadline = Instant::now() + WAIT * 3;
    let mut rest = [0.0; 48];
    while !reply.pipe.handle.can_start_voice_gesture(generation) {
        assert!(
            Instant::now() < deadline,
            "the reply ends on its own: {}",
            reply.context(cx)
        );
        reply.playback.render(&mut rest);
        reply.apply_events(cx, |_| {});
        thread::sleep(Duration::from_millis(2));
    }
    assert_ne!(
        reply.probe.stop(),
        reply.run,
        "nothing stopped the reply before the chord was recognized"
    );
    deliver(Event::Deadline, after(at, 301));
    let deadline = Instant::now() + WAIT;
    let mut admitted = false;
    while !admitted {
        assert!(
            Instant::now() < deadline,
            "the hold is admitted: {}",
            reply.context(cx)
        );
        reply.pump(cx, |event| {
            admitted |= matches!(
                event,
                LinkEvent::VoiceHold {
                    gesture: GestureId(1),
                    status: HoldStatus::Admitted,
                    ..
                }
            );
        });
        thread::sleep(Duration::from_millis(2));
    }
    assert_ne!(
        reply.probe.stop(),
        reply.run,
        "nothing stops a reply that already ended"
    );
    started.recv_timeout(Duration::from_secs(3)).unwrap();
    open.send(()).unwrap();
    until(cx, |cx| {
        status(&reply.owner, cx) == Some(Text::HoldListening)
    });
    samples.recv_timeout(Duration::from_secs(3)).unwrap();
    chord(&deliver, Edge::Up, at + Duration::from_secs(2));
    finish.send(()).unwrap();
    let deadline = Instant::now() + WAIT;
    while reply.probe.received_mic() != 1 {
        assert!(
            Instant::now() < deadline,
            "the held question reaches the brain: {}",
            reply.context(cx)
        );
        reply.pump(cx, |_| {});
        thread::sleep(Duration::from_millis(2));
    }
    reply.end(cx);
}

#[gpui::test]
fn a_submitted_question_stops_the_live_reply_and_is_sent_once_it_is_quiet(cx: &mut TestAppContext) {
    let _device = fixture::serialize_playback();
    let mut reply = speaking(cx);
    let draft = |reply: &Speaking, cx: &mut TestAppContext| {
        reply.owner.read_with(cx, |owner, cx| {
            owner
                .text
                .as_ref()
                .unwrap()
                .input
                .read(cx)
                .value()
                .to_string()
        })
    };
    reply.owner.update(cx, |owner, _| {
        owner.text.as_mut().unwrap().typing.open();
    });
    submit_draft(&reply.owner, "the next question", cx);
    reply.owner.read_with(cx, |owner, _| {
        assert_eq!(
            owner.refusal, None,
            "the question waits instead of being refused"
        );
    });
    assert_eq!(draft(&reply, cx), "the next question");
    reply.stopped(cx);
    assert_eq!(
        draft(&reply, cx),
        "the next question",
        "the draft stays until it is sent"
    );
    let deadline = Instant::now() + WAIT;
    let next = loop {
        assert!(
            Instant::now() < deadline,
            "the question is sent: {}",
            reply.context(cx)
        );
        reply.quiet();
        let mut named = None;
        reply.pump(cx, |event| {
            if let LinkEvent::RunState {
                run,
                phase: Phase::Thinking,
                origin: Some(RunOrigin::Typed { turn: 2 }),
                ..
            } = event
            {
                named = Some(*run);
            }
        });
        if let Some(run) = named {
            break run;
        }
        thread::sleep(Duration::from_millis(2));
    };
    assert!(next > reply.run);
    assert_eq!(
        reply.probe.quiet(),
        reply.run,
        "the brain had the stopped reply's quiet before the question"
    );
    assert_eq!(draft(&reply, cx), "");
    reply.end(cx);
}

/// The run a typed `turn` named as it started, if `event` is that.
fn typed_turn(event: &LinkEvent, turn: u32) -> Option<RunId> {
    match event {
        LinkEvent::RunState {
            run,
            phase: Phase::Thinking,
            origin: Some(RunOrigin::Typed { turn: typed }),
            ..
        } if *typed == turn => Some(*run),
        _ => None,
    }
}

fn draft(reply: &Speaking, cx: &mut TestAppContext) -> String {
    reply.owner.read_with(cx, |owner, cx| {
        owner
            .text
            .as_ref()
            .expect("the typing panel exists")
            .input
            .read(cx)
            .value()
            .to_string()
    })
}

/// Opens the composer and submits `QUESTION` while the reply speaks.
fn ask(reply: &Speaking, cx: &mut TestAppContext) {
    reply.owner.update(cx, |owner, _| {
        owner
            .text
            .as_mut()
            .expect("the typing panel exists")
            .typing
            .open();
    });
    submit_draft(&reply.owner, QUESTION, cx);
}

const QUESTION: &str = "the next question";

/// Edits the composer through its input and back to the same words: each edit is a change.
fn edit_back(reply: &Speaking, cx: &mut TestAppContext) {
    reply.owner.update(cx, |owner, cx| {
        let text = owner.text.as_ref().expect("the typing panel exists");
        text.window
            .update(cx, |_, window, cx| {
                text.input.update(cx, |input, cx| {
                    input.insert("!", window, cx);
                    input.replace_all(QUESTION, window, cx);
                });
            })
            .expect("the typing window is open");
    });
    assert_eq!(
        draft(reply, cx),
        QUESTION,
        "the draft is edited back to the question"
    );
}

#[gpui::test]
fn a_question_cuts_speech_presence_has_not_leased_yet(cx: &mut TestAppContext) {
    let _device = fixture::serialize_playback();
    let mut reply = speaking(cx);
    // Only the worker names the run: the dispatcher hasn't carried its first sample to the lease.
    reply.owner.update(cx, |owner, _| owner.speech.set(None));
    assert_eq!(reply.session.speaking(), Some(reply.run));
    ask(&reply, cx);
    reply.owner.read_with(cx, |owner, _| {
        assert_eq!(
            owner.refusal, None,
            "the question waits instead of being refused"
        );
    });
    reply.stopped(cx);
    assert!(reply.sent_once(cx) > reply.run);
    assert_eq!(reply.probe.quiet(), reply.run);
    reply.end(cx);
}

#[gpui::test]
fn a_stale_lease_without_presented_speech_cuts_nothing(cx: &mut TestAppContext) {
    let _device = fixture::serialize_playback();
    let reply = speaking(cx);
    // Nothing renders, so the worker's evidence lapses while the reply still answers.
    let deadline = Instant::now() + WAIT;
    while reply.session.speaking().is_some() {
        assert!(Instant::now() < deadline, "the worker's evidence lapses");
        thread::sleep(Duration::from_millis(2));
    }
    let pair = reply.session.generation();
    reply.owner.update(cx, |owner, _| {
        owner
            .speech
            .set(Some((pair, reply.run, Instant::now() + WAIT)));
    });
    ask(&reply, cx);
    reply.settle(cx, |_| {});
    reply.owner.read_with(cx, |owner, _| {
        assert_eq!(
            owner.refusal,
            Some(Text::TurnBusy),
            "the pair refuses the question"
        );
        assert_eq!(
            owner.runs.stoppable(),
            Some(reply.run),
            "the reply still answers"
        );
    });
    assert_ne!(reply.probe.stop(), reply.run, "nothing stops the reply");
    assert_eq!(draft(&reply, cx), QUESTION);
    reply.end(cx);
}

#[gpui::test]
fn a_question_edited_while_it_waits_is_not_sent_by_the_quiet(cx: &mut TestAppContext) {
    let _device = fixture::serialize_playback();
    let mut reply = speaking(cx);
    ask(&reply, cx);
    reply.stop_sent(cx);
    edit_back(&reply, cx);
    reply.stopped(cx);
    let deadline = Instant::now() + WAIT;
    let unsent = |event: &LinkEvent| {
        assert_eq!(typed_turn(event, 2), None, "the edited question isn't sent");
    };
    while reply.probe.quiet() != reply.run {
        assert!(Instant::now() < deadline, "the stopped reply is quiet");
        reply.quiet();
        reply.pump(cx, unsent);
        thread::sleep(Duration::from_millis(2));
    }
    reply.settle(cx, unsent);
    assert_eq!(draft(&reply, cx), QUESTION);
    reply
        .owner
        .read_with(cx, |owner, _| assert_eq!(owner.refusal, None));
    // A fresh Enter on the quiet pair sends it the ordinary way.
    submit_draft(&reply.owner, QUESTION, cx);
    assert!(reply.sent_once(cx) > reply.run);
    reply.end(cx);
}

#[gpui::test]
fn a_fresh_enter_after_an_edit_waits_on_the_same_stop(cx: &mut TestAppContext) {
    let _device = fixture::serialize_playback();
    let mut reply = speaking(cx);
    ask(&reply, cx);
    reply.stop_sent(cx);
    edit_back(&reply, cx);
    submit_draft(&reply.owner, QUESTION, cx);
    reply.owner.read_with(cx, |owner, _| {
        assert_eq!(owner.refusal, None, "the fresh Enter waits on the drain");
    });
    reply.stopped(cx);
    assert!(reply.sent_once(cx) > reply.run);
    assert_eq!(
        reply.probe.stop(),
        reply.run,
        "only the cut reply was stopped"
    );
    reply.end(cx);
}
