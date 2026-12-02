//! A submitted question stops the speaking run, then goes on once its quiet is proved: through
//! the real composer, link and paired Brain, with the fake speaker.

use std::cell::Cell;
use std::sync::mpsc::Receiver;
use std::thread;
use std::time::{Duration, Instant};

use gpui_kit::{Entity, TestAppContext};
use kumochi_protocol::message::{PartState, Phase, RunId, RunOrigin, VoiceView};

use super::super::Presence;
use super::super::run_fence_tests::submit_draft;
use super::tests::until;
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
    fn pump(&self, cx: &mut TestAppContext, mut seen: impl FnMut(&LinkEvent)) {
        for event in self.events.try_iter() {
            seen(&event);
            apply(&self.owner, event, cx);
        }
        cx.run_until_parked();
        // A pending timer fires on GPUI's clock, which never runs ahead of the wall clock.
        if self.advanced.get() + RECHECK <= self.since.elapsed() {
            self.advanced.set(self.advanced.get() + RECHECK);
            cx.background_executor.advance_clock(RECHECK);
            cx.run_until_parked();
        }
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
