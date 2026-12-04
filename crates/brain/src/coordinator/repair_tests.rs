use kumochi_protocol::message::{
    ConnectionKind, DataToShell, DeliveryProof, ErrorKey, HistoryFailure, HistoryFailureCause,
    OutputGeneration, SegmentId,
};

use super::*;
use crate::engines::EngineFailure;
use crate::store::EventKind;
use crate::voice::reply::{Reply, ReportMode};

fn event(core: &mut Coordinator, event: TurnEvent) -> Vec<Effect> {
    core.handle(engine(super::super::engine_key(core, R), event))
        .expect("active stream")
}

fn phrase(core: &mut Coordinator, phrase: &str) -> Vec<Effect> {
    let mut effects = event(core, TurnEvent::TextDelta(phrase.to_owned()));
    effects.extend(event(core, TurnEvent::TextClosed));
    effects
}

fn synthesised(core: &mut Coordinator, segment: u32) -> Vec<Effect> {
    core.handle(Input::Tts {
        run: R,
        segment: SegmentId(segment),
        made: crate::coordinator::Synthesized::Done,
    })
    .expect("fake synthesis completed")
}

fn output(effects: &[Effect]) -> (String, Vec<&str>) {
    let shown = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Data(DataToShell::AssistantText { delta, .. }) => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    let said = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Speak { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    (shown, said)
}

fn round(effects: &[Effect]) -> &RoundItems {
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Store(StoreOp::RoundItems(round)) => Some(round),
            _ => None,
        })
        .expect("round write")
}

fn next_offering(core: &mut Coordinator, round: u32, sources: &[ThreadId]) {
    let effects = core
        .handle(Input::RoundStored { run: R, round })
        .expect("round ack");
    let [Effect::Store(StoreOp::BuildContext(build))] = effects.as_slice() else {
        panic!("build next round");
    };
    assert!(starts_round(
        &core.handle(offering(build.key, sources)).expect("build"),
        round + 1
    ));
}

#[test]
fn repair_turn_speaks_and_shows_the_reply_and_stores_the_repair_as_a_note() {
    let mut core = probing(&[T]);
    core.current.as_mut().expect("run").reply = Some(Reply::new(
        R,
        24_000,
        OutputGeneration(1),
        ReportMode::Legacy,
    ));
    let first = phrase(&mut core, "I will check it.");
    assert_eq!(
        output(&first),
        ("I will check it.".into(), vec!["I will check it."])
    );
    assert_eq!(output(&synthesised(&mut core, 0)).1.len(), 0);
    play(&mut core, probe(1, r#"{"word":"a"}"#));
    let ack = commits(&mut core);
    core.handle(ack).expect("stored");
    next_offering(&mut core, 1, &[T]);

    let clean = phrase(&mut core, "The first check worked.");
    assert_eq!(
        output(&clean),
        (
            "\n\nThe first check worked.".into(),
            vec!["\n\nThe first check worked."]
        )
    );
    assert_eq!(output(&synthesised(&mut core, 1)).1.len(), 0);
    play(&mut core, called(2));
    play(&mut core, probe(3, r#"{"word":"b"}"#));
    let ack = commits(&mut core);
    let mixed = core.handle(ack).expect("stored mixed results");
    assert_eq!(
        round(&mixed).calls,
        [
            (id(2), ToolOutput::Error(ToolError::Unknown)),
            (id(3), probed("b")),
        ]
    );
    next_offering(&mut core, 2, &[T]);

    assert_eq!(phrase(&mut core, "I need to fix it."), Vec::new());
    play(&mut core, probe(4, r#"{"word":"c"}"#));
    assert_eq!(phrase(&mut core, "I'll check again."), Vec::new());
    let ack = commits(&mut core);
    let retry = core.handle(ack).expect("stored retry");
    assert_eq!(output(&retry), (String::new(), Vec::new()));
    let note = round(&retry).text.as_ref().expect("stored note");
    assert_eq!(&**note, "");
    let notes = note.events();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].kind, EventKind::Note);
    assert_eq!(
        notes[0].text,
        Some("I need to fix it.\n\nI'll check again.")
    );
    next_offering(&mut core, 3, &[T]);

    let closing = phrase(&mut core, "The deadline is Friday.");
    assert_eq!(
        output(&closing),
        (
            "\n\nThe deadline is Friday.".into(),
            vec!["\n\nThe deadline is Friday."]
        )
    );
}

fn after_error(mut core: Coordinator) -> Coordinator {
    play(&mut core, called(1));
    assert_eq!(
        round(&core.handle(completed(&core)).expect("failed tool")).calls,
        [(id(1), ToolOutput::Error(ToolError::Unknown))]
    );
    next(&mut core, 1);
    core
}

#[test]
fn no_retry_releases_answers_with_their_paragraphs_and_speech() {
    let marks = crate::test_support::Captured::default();
    let _capturing = marks.install();
    let mut core = after_error(probing(&[T]));
    core.current.as_mut().expect("run").reply = Some(Reply::new(
        R,
        24_000,
        OutputGeneration(1),
        ReportMode::Legacy,
    ));
    assert_eq!(phrase(&mut core, "The file is locked."), Vec::new());
    assert_eq!(phrase(&mut core, "Ask the owner."), Vec::new());
    let mut effects = core.handle(completed(&core)).expect("final response");
    effects.extend(synthesised(&mut core, 0));
    assert_eq!(
        output(&effects),
        (
            "The file is locked.\n\nAsk the owner.".into(),
            vec!["The file is locked.", "\n\nAsk the owner."],
        )
    );
    assert_eq!(marks.text().matches(r#"kind="text""#).count(), 1);
}

#[test]
fn a_leading_close_in_a_held_reply_finishes_the_earlier_speech_tail() {
    let mut core = probing(&[T]);
    core.current.as_mut().expect("run").reply = Some(Reply::new(
        R,
        24_000,
        OutputGeneration(1),
        ReportMode::Legacy,
    ));
    assert_eq!(
        output(&event(
            &mut core,
            TurnEvent::TextDelta("Earlier reply".into())
        )),
        ("Earlier reply".into(), Vec::new())
    );
    let mut core = after_error(core);
    assert_eq!(event(&mut core, TurnEvent::TextClosed).len(), 0);
    assert_eq!(phrase(&mut core, "The closing answer.").len(), 0);

    let mut effects = core.handle(completed(&core)).expect("final response");
    effects.extend(synthesised(&mut core, 0));
    assert_eq!(
        output(&effects),
        (
            "\n\nThe closing answer.".into(),
            vec!["Earlier reply", "\n\nThe closing answer."]
        )
    );
}

#[test]
fn a_draw_say_alone_does_not_make_a_rejection_a_partial_answer() {
    for stored in [false, true] {
        let mut core = probing(&[T]);
        core.current
            .as_mut()
            .expect("run")
            .unstored
            .narrate("I'll mark it.", Some("draw"));
        if stored {
            core = after_error(core);
        }
        let key = crate::coordinator::SendKey::Build(super::super::engine_key(&core, R));
        core.handle(Input::SendReady { key, hold: None })
            .expect("grant");
        let effects = event(
            &mut core,
            TurnEvent::Finished(Finish::Failed(EngineFailure::Access(Some(
                ErrorKey::SessionEnded.into(),
            )))),
        );
        let (text, end) = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Store(StoreOp::EndRun { text, end, .. }) => Some((text, end)),
                _ => None,
            })
            .expect("stored failure");
        assert_eq!(*end, RunEnd::Failed(Failure::Engine));
        assert_eq!(text.as_deref(), (!stored).then_some("I'll mark it."));
    }
}

#[test]
fn a_voided_final_response_drops_held_text_and_its_replacement_still_holds() {
    let mut core = probing(&[T]);
    play(&mut core, called(1));
    core.handle(completed(&core)).expect("store the error");
    next_offering(&mut core, 1, &[T, B]);
    assert_eq!(phrase(&mut core, "Withdrawn answer.").len(), 0);
    core.handle(Input::Delete {
        thread: B,
        after_turns: 1,
        resend: false,
    })
    .expect("delete");
    assert_eq!(
        core.handle(completed(&core))
            .expect("withheld before rebuild"),
        [Effect::CancelEngine { run: R }],
    );
    let effects = core
        .handle(Input::Deleted {
            thread: B,
            outcome: Deleted::Hidden,
            last_run: None,
        })
        .expect("delete stored");
    let Some(Effect::Store(StoreOp::BuildContext(build))) = effects.first() else {
        panic!("replacement build");
    };
    assert_eq!(build.key.round, 2);
    core.handle(offering(build.key, &[T]))
        .expect("replacement admitted");
    assert_eq!(phrase(&mut core, "Replacement answer.").len(), 0);
    let clear = core
        .handle(completed(&core))
        .expect("replacement completed");
    assert_eq!(output(&clear).0, "Replacement answer.");
    assert!(clear.contains(&end_run(Some("Replacement answer."), None, RunEnd::Done)));
}

#[test]
fn inline_compaction_does_not_consume_or_leak_the_repair_hold() {
    use crate::coordinator::{CompactBuilt, JobAsk, SendKey, Unbuilt};
    use crate::store::Generation;
    use kumochi_protocol::message::EventId;

    let mut core = probing(&[T]);
    play(&mut core, called(1));
    core.handle(completed(&core)).expect("store the error");
    let effects = core
        .handle(Input::RoundStored { run: R, round: 1 })
        .expect("round stored");
    let [Effect::Store(StoreOp::BuildContext(build))] = effects.as_slice() else {
        panic!("round two");
    };
    let effects = core
        .handle(Input::ContextBuilt(ContextBuilt {
            key: build.key,
            snapshot: None,
            result: Err(Unbuilt::TooLarge { room: Some(500) }),
        }))
        .expect("build requires compaction");
    let [Effect::Store(StoreOp::CompactContext(compaction))] = effects.as_slice() else {
        panic!("compaction build");
    };
    let key = compaction.key;
    core.handle(Input::CompactBuilt(CompactBuilt {
        key,
        result: Ok(Some((
            JobAsk {
                generation: Generation(1),
                built: Built {
                    request: request(),
                    sources: vec![T],
                },
                covers: Some((EventId(1), EventId(2))),
            },
            100,
        ))),
    }))
    .expect("compaction admitted");
    assert_eq!(
        event(&mut core, TurnEvent::TextDelta("A private summary.".into())).len(),
        0
    );
    let effects = core.handle(completed(&core)).expect("compaction completed");
    assert!(matches!(
        effects.as_slice(),
        [Effect::Store(StoreOp::StoreSummary { .. })]
    ));
    let effects = core
        .handle(Input::SummaryStored {
            owner: SendKey::Build(key),
            applied: true,
        })
        .expect("summary stored");
    let [Effect::Store(StoreOp::BuildContext(build))] = effects.as_slice() else {
        panic!("new answer attempt");
    };
    core.handle(offering(build.key, &[T]))
        .expect("answer admitted");
    assert_eq!(phrase(&mut core, "The closing answer.").len(), 0);
    let effects = core.handle(completed(&core)).expect("answer completed");
    assert_eq!(output(&effects).0, "The closing answer.");
}

#[test]
fn after_an_error_interruption_drops_held_text_but_failures_keep_it_without_speech() {
    const PARTIAL: &str = "Part of the answer.";
    let want = |cause| {
        RunEnd::Failed(Failure::Connection(HistoryFailure {
            cause,
            delivery: DeliveryProof::PartialAnswer,
        }))
    };
    for (exit, expected, note_only) in [
        ("stop", RunEnd::Interrupted(Interruption::Stop), false),
        ("engine", RunEnd::Failed(Failure::Engine), false),
        (
            "stream-auth",
            want(HistoryFailureCause::ChatGptSignIn),
            false,
        ),
        ("session", want(HistoryFailureCause::ChatGptSignIn), false),
        (
            "key",
            want(HistoryFailureCause::AnthropicKeyRejected),
            false,
        ),
        ("session", RunEnd::Failed(Failure::Engine), true),
    ] {
        let core = if exit == "key" {
            admitted_key_round(vec![T])
        } else {
            probing(&[T])
        };
        let mut core = after_error(core);
        core.current.as_mut().expect("run").reply = Some(Reply::new(
            R,
            24_000,
            OutputGeneration(1),
            ReportMode::Legacy,
        ));
        let lease_key = crate::coordinator::SendKey::Build(super::super::engine_key(&core, R));
        core.handle(Input::SendReady {
            key: lease_key,
            hold: None,
        })
        .expect("grant");
        assert_eq!(phrase(&mut core, PARTIAL), Vec::new());
        if note_only {
            play(&mut core, called(2));
        }
        let effects = match exit {
            "stop" => core
                .handle(Input::Stop {
                    run: R,
                    revealed: Vec::new(),
                })
                .expect("stop"),
            "engine" => event(
                &mut core,
                TurnEvent::Finished(Finish::Failed(EngineFailure::Stream(
                    crate::connections::model::error::Failure::Transport,
                ))),
            ),
            "stream-auth" => event(
                &mut core,
                TurnEvent::Finished(Finish::Failed(EngineFailure::Access(Some(
                    ErrorKey::SessionEnded.into(),
                )))),
            ),
            "session" => core
                .handle(Input::Engines(
                    ConnectionKind::ChatGpt,
                    crate::coordinator::Availability::Unavailable(ErrorKey::SessionEnded.into()),
                ))
                .expect("session ended"),
            "key" => core
                .handle(Input::KeyRefused(crate::coordinator::RefusedKey(
                    ConnectionTag(41),
                    Some(lease_key),
                )))
                .expect("key rejected"),
            _ => unreachable!(),
        };
        let retained = if exit == "stop" || note_only {
            ""
        } else {
            PARTIAL
        };
        assert_eq!(output(&effects), (retained.into(), Vec::new()));
        let (stored, end) = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Store(StoreOp::EndRun { text, end, .. }) => Some((text, end)),
                _ => None,
            })
            .expect("outcome write");
        assert_eq!(*end, expected, "{exit}");
        assert_eq!(stored.as_deref().unwrap_or(""), retained, "{exit}");
    }
}

#[test]
fn held_text_consumes_the_existing_run_budget_without_escaping_to_speech() {
    let mut core = after_error(probing(&[T]));
    let limit = crate::coordinator::MAX_TEXT;
    assert_eq!(
        event(&mut core, TurnEvent::TextDelta("x".repeat(limit))),
        Vec::new()
    );
    let exceeded = event(&mut core, TurnEvent::TextDelta("y".into()));
    assert!(exceeded.iter().any(|effect| matches!(
        effect, Effect::Store(StoreOp::EndRun { end: RunEnd::Failed(Failure::Budget), text: Some(text), .. })
            if text.len() == limit && text.as_bytes()[limit - 1] == b'x'
    )));
    assert_eq!(output(&exceeded).1.len(), 0);
}
