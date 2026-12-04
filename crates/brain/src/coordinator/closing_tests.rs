//! A clean draw-only round ends its run without a closing request; any other round keeps it.

use kumochi_protocol::message::{RunId, SceneFailure, SceneId};
use kumochi_scene::StopCut;
use kumochi_scene::text::Bounded;

use super::*;
use crate::coordinator::Stale;
use crate::drawing::Input as DrawInput;
use crate::engines::ToolName;
use crate::store::{Failure, Interruption, RunEnd};

const OTHER: &str = r#"{"records":[{"begin":{"v":1,"scene":"other","surface":"overlay","alt":"other"}},{"step":{"id":"t1","put":[{"shape":{"id":"c","kind":"rect","box":[40,0,10,10]}}]}},{"end":{}}]}"#;
const EMPTY: &str = r#"{"records":[{"begin":{"v":1,"scene":"empty","surface":"overlay","alt":"empty"}},{"end":{}}]}"#;
const CONTINUED: &str = r#"{"records":[{"begin":{"v":1,"scene":"diagram","surface":"overlay","alt":"diagram"}},{"step":{"id":"s3","put":[{"shape":{"id":"d","kind":"rect","box":[60,0,10,10]}}]}},{"end":{}}]}"#;

fn two_steps() -> String {
    String::from_utf8(args(None)).expect("JSON fixture")
}

fn on(core: &mut Coordinator, run: RunId, event: TurnEvent) -> Vec<Effect> {
    let key = super::super::super::engine_key(core, run);
    core.handle(Input::Engine { key, event })
        .expect("current provider event")
}

/// Streams `run`'s provider draw `name` of `bytes`, writing each step as the shell prepares it.
fn stream(
    core: &mut Coordinator,
    store: &mut Store,
    run_name: (RunId, &str),
    bytes: &str,
) -> Vec<Effect> {
    let effects = streamed(core, run_name, bytes);
    drain(core, store, effects)
}

/// Streams `run`'s provider draw `name` of `bytes`, up to its first step write.
fn streamed(core: &mut Coordinator, (run, name): (RunId, &str), bytes: &str) -> Vec<Effect> {
    let call = id(name);
    let mut effects = on(
        core,
        run,
        TurnEvent::ToolCallStarted {
            call: call.clone(),
            name: ToolName::Draw,
        },
    );
    effects.extend(on(
        core,
        run,
        TurnEvent::ToolArgsDelta {
            call: call.clone(),
            delta: bytes.into(),
        },
    ));
    effects.extend(on(
        core,
        run,
        TurnEvent::ToolCallReady {
            call,
            args: bytes.into(),
        },
    ));
    effects
}

/// An unknown tool call of `run`, answered with an error once its round ends.
fn lookup(core: &mut Coordinator, run: RunId) {
    for event in [
        TurnEvent::ToolCallStarted {
            call: id("lookup"),
            name: ToolName::Unknown,
        },
        TurnEvent::ToolCallReady {
            call: id("lookup"),
            args: "{}".into(),
        },
    ] {
        assert_eq!(on(core, run, event), Vec::new());
    }
}

/// Stores each draw result in `effects` and acknowledges it.
fn commit(core: &mut Coordinator, store: &mut Store, effects: &[Effect]) -> Vec<Effect> {
    let mut out = Vec::new();
    for effect in effects {
        if let Effect::Store(StoreOp::CommitCall(call)) = effect {
            let outcome = store.commit_call(call).expect("durable result");
            out.extend(
                core.handle(Input::CallCommitted {
                    key: call.key.clone(),
                    outcome,
                    then: None,
                })
                .expect("result acknowledgement"),
            );
        }
    }
    out
}

/// Ends `run`'s round and stores its results: every effect since `effects`.
fn finish(
    core: &mut Coordinator,
    store: &mut Store,
    run: RunId,
    mut effects: Vec<Effect>,
) -> Vec<Effect> {
    effects.extend(on(core, run, TurnEvent::Finished(Finish::Completed)));
    let committed = commit(core, store, &effects);
    effects.extend(committed);
    effects
}

fn written(effects: &[Effect]) -> Vec<&crate::coordinator::RoundItems> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Store(StoreOp::RoundItems(round)) => Some(round),
            _ => None,
        })
        .collect()
}

/// The builds and run ends among `effects`.
fn after(effects: &[Effect]) -> (usize, Vec<RunEnd>) {
    let builds = effects
        .iter()
        .filter(|effect| matches!(effect, Effect::Store(StoreOp::BuildContext(_))))
        .count();
    let ends = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Store(StoreOp::EndRun { end, .. }) => Some(*end),
            _ => None,
        })
        .collect();
    (builds, ends)
}

fn acked(core: &mut Coordinator, run: RunId, round: u32) -> (usize, Vec<RunEnd>) {
    after(
        &core
            .handle(Input::RoundStored { run, round })
            .expect("the round's write"),
    )
}

/// The closing round is built.
fn closing() -> (usize, Vec<RunEnd>) {
    (1, Vec::new())
}

/// The run ends with no further request.
fn done() -> (usize, Vec<RunEnd>) {
    (0, vec![RunEnd::Done])
}

/// Acknowledges `run`'s round `round` and admits the next round it builds.
fn next_round(core: &mut Coordinator, run: RunId, round: u32) {
    let effects = core
        .handle(Input::RoundStored { run, round })
        .expect("the round's write");
    assert_eq!(after(&effects), closing());
    admitted_request(core, &effects, vec![T]);
}

/// The scene of the first step committed among `effects`.
fn committed_scene(effects: &[Effect]) -> SceneId {
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Data(DataToShell::SceneStepCommit { scene, .. }) => Some(*scene),
            _ => None,
        })
        .expect("a committed step")
}

/// Run R's round of one clean two-step draw, written but not acknowledged; returns its scene.
fn clean_round(core: &mut Coordinator, store: &mut Store) -> SceneId {
    let streamed = stream(core, store, (R, "d1"), &two_steps());
    let scene = committed_scene(&streamed);
    let stored = finish(core, store, R, streamed);
    assert_eq!(written(&stored).len(), 1);
    assert_eq!(after(&stored), (0, Vec::new()));
    scene
}

#[test]
fn repair_gate_distinguishes_a_draw_error_from_missing_confirmation_or_shell_refusal() {
    for (draw, refused, held) in [
        (EMPTY, false, false),
        (OTHER, true, false),
        (
            r#"{"records":[{"begin":{"scene":"broken","surface":"overlay","alt":"broken"}},{"step":{"id":"bad","remove":["absent"]}},{"end":{}}]}"#,
            false,
            true,
        ),
    ] {
        let scratch = Scratch::new("repair-draw-error");
        let mut store = store(&scratch);
        let mut core = offered(vec![T]);
        let streamed = stream(&mut core, &mut store, (R, "first"), draw);
        let scene = refused.then(|| committed_scene(&streamed));
        let done = finish(&mut core, &mut store, R, streamed);
        assert_eq!(written(&done).len(), 1);
        if let Some(scene) = scene {
            core.handle(Input::Drawing(DrawInput::SceneFailed { scene }))
                .expect("shell refused its scene");
        }
        next_round(&mut core, R, 1);
        let reply = on(&mut core, R, TurnEvent::TextDelta("The answer.".into()));
        assert_eq!(reply.iter().any(|effect| matches!(
            effect, Effect::Data(DataToShell::AssistantText { delta, .. }) if delta.as_str() == "The answer."
        )), !held);
        let end = on(&mut core, R, TurnEvent::Finished(Finish::Completed));
        assert_eq!(end.iter().any(|effect| matches!(
            effect, Effect::Data(DataToShell::AssistantText { delta, .. }) if delta.as_str() == "The answer."
        )), held);
    }
}

#[test]
fn a_clean_draw_only_round_ends_without_a_closing_round() {
    let scratch = Scratch::new("closing-clean");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    clean_round(&mut core, &mut store);
    assert_eq!(acked(&mut core, R, 1), done());
}

#[test]
fn a_clean_key_draw_only_round_ends_without_a_closing_round() {
    let scratch = Scratch::new("closing-clean-key");
    let mut store = store(&scratch);
    let mut core = key_offered();
    let result = key_draw(&mut core, &mut store, (R, "d1"), &two_steps(), false);
    let stored = commit(
        &mut core,
        &mut store,
        &[Effect::Store(StoreOp::CommitCall(result))],
    );
    assert_eq!(written(&stored).len(), 1);
    assert_eq!(acked(&mut core, R, 1), done());
}

#[test]
fn a_provisional_draw_is_not_done_before_its_ack() {
    let scratch = Scratch::new("closing-provisional");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    clean_round(&mut core, &mut store);
    let current = core.current.as_ref().expect("the run waits for its ack");
    assert_eq!(current.id, R);
    assert!(!current.finishing);
    assert_eq!(acked(&mut core, R, 1), done());
}

/// Round one's unknown call earns round two, the last that the cap of two allows.
fn at_the_cap(core: &mut Coordinator, store: &mut Store) {
    core.tuning.rounds = 2;
    lookup(core, R);
    let stored = finish(core, store, R, Vec::new());
    assert_eq!(written(&stored).len(), 1);
    next_round(core, R, 1);
}

#[test]
fn a_lookup_then_clean_draw_at_the_round_cap_ends_done() {
    let scratch = Scratch::new("closing-cap-draw");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    at_the_cap(&mut core, &mut store);
    let streamed = stream(&mut core, &mut store, (R, "d1"), &two_steps());
    let stored = finish(&mut core, &mut store, R, streamed);
    assert_eq!(written(&stored).len(), 1);
    assert_eq!(acked(&mut core, R, 2), done());
}

#[test]
fn a_lookup_then_stopped_draw_at_the_cap_fails_budget_without_a_third_request() {
    let scratch = Scratch::new("closing-cap-stopped");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    at_the_cap(&mut core, &mut store);
    let bytes = String::from_utf8(args(Some(json!({"id":"s3","remove":["missing"]}))))
        .expect("JSON fixture");
    let streamed = stream(&mut core, &mut store, (R, "d1"), &bytes);
    let stored = finish(&mut core, &mut store, R, streamed);
    assert_eq!(written(&stored).len(), 0);
    assert_eq!(after(&stored), (0, vec![RunEnd::Failed(Failure::Budget)]));
}

#[test]
fn a_scene_failed_before_the_ack_at_the_cap_fails_budget() {
    let scratch = Scratch::new("closing-cap-scene-failed");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    at_the_cap(&mut core, &mut store);
    let scene = clean_round(&mut core, &mut store);
    core.handle(Input::Drawing(DrawInput::SceneFailed { scene }))
        .expect("a held scene");
    assert_eq!(
        acked(&mut core, R, 2),
        (0, vec![RunEnd::Failed(Failure::Budget)])
    );
}

#[test]
fn a_draw_beside_a_lookup_at_the_cap_fails_budget_before_the_lookup_runs() {
    let scratch = Scratch::new("closing-cap-mixed");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    at_the_cap(&mut core, &mut store);
    let mut effects = stream(&mut core, &mut store, (R, "d1"), &two_steps());
    for event in [
        TurnEvent::ToolCallStarted {
            call: id("late"),
            name: ToolName::Unknown,
        },
        TurnEvent::ToolCallReady {
            call: id("late"),
            args: "{}".into(),
        },
        TurnEvent::Finished(Finish::Completed),
    ] {
        effects.extend(on(&mut core, R, event));
    }
    assert_eq!(written(&effects).len(), 0);
    assert_eq!(after(&effects), (0, vec![RunEnd::Failed(Failure::Budget)]));
    let late = crate::dispatch::LedgerKey {
        run: R,
        route: crate::dispatch::Route::Model,
        call: "late".into(),
    };
    let ending = core.find(R).expect("the ending run");
    assert!(!ending.ledger.has(&late));
}

#[test]
fn a_lookup_then_a_text_answer_at_the_cap_ends_done() {
    let scratch = Scratch::new("closing-cap-text");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    at_the_cap(&mut core, &mut store);
    let message = crate::engines::Opaque::new(br#"{"type":"message","id":"answer"}"#.to_vec())
        .expect("small native item");
    let mut effects = on(&mut core, R, TurnEvent::TextDelta("Done.".into()));
    effects.extend(on(
        &mut core,
        R,
        TurnEvent::OutputItem {
            index: 0,
            item: message,
        },
    ));
    let stored = finish(&mut core, &mut store, R, effects);
    assert_eq!(written(&stored).len(), 1);
    assert_eq!(acked(&mut core, R, 2), done());
}

#[test]
fn a_real_and_an_empty_draw_keep_the_closing_round() {
    let scratch = Scratch::new("closing-empty-sibling");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    let mut effects = stream(&mut core, &mut store, (R, "d1"), &two_steps());
    effects.extend(stream(&mut core, &mut store, (R, "d2"), EMPTY));
    let stored = finish(&mut core, &mut store, R, effects);
    assert_eq!(
        written(&stored)[0].calls,
        [
            (id("d1"), ToolOutput::Text("drawn: [s1, s2]; complete: drawn lists step ids, not object ids; every object those steps put was accepted for drawing; don't add an unsolicited recap of the drawing, and still answer anything else the user asked".into())),
            (id("d2"), ToolOutput::Text("drawn: []; complete: drawn lists step ids, not object ids; every object those steps put was accepted for drawing; don't add an unsolicited recap of the drawing, and still answer anything else the user asked".into())),
        ]
    );
    assert_eq!(acked(&mut core, R, 1), closing());
}

#[test]
fn two_real_draws_end_the_run() {
    let scratch = Scratch::new("closing-two-draws");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    let mut effects = stream(&mut core, &mut store, (R, "d1"), &two_steps());
    effects.extend(stream(&mut core, &mut store, (R, "d2"), OTHER));
    let stored = finish(&mut core, &mut store, R, effects);
    assert_eq!(
        written(&stored)[0].calls,
        [
            (id("d1"), ToolOutput::Text("drawn: [s1, s2]; complete: drawn lists step ids, not object ids; every object those steps put was accepted for drawing; don't add an unsolicited recap of the drawing, and still answer anything else the user asked".into())),
            (id("d2"), ToolOutput::Text("drawn: [t1]; complete: drawn lists step ids, not object ids; every object those steps put was accepted for drawing; don't add an unsolicited recap of the drawing, and still answer anything else the user asked".into())),
        ]
    );
    assert_eq!(acked(&mut core, R, 1), done());
}

#[test]
fn a_draw_with_text_after_its_records_keeps_the_closing_round() {
    let scratch = Scratch::new("closing-after-records");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    let bytes = format!(
        r#"{},"after":true}}"#,
        OTHER.strip_suffix('}').expect("an object")
    );
    let streamed = stream(&mut core, &mut store, (R, "d1"), &bytes);
    let stored = finish(&mut core, &mut store, R, streamed);
    assert_eq!(
        written(&stored)[0].calls,
        [(
            id("d1"),
            ToolOutput::Text("drawn: [t1]; text after the records array was ignored; complete: drawn lists step ids, not object ids; every object those steps put was accepted for drawing; don't add an unsolicited recap of the drawing, and still answer anything else the user asked".into())
        )]
    );
    assert_eq!(acked(&mut core, R, 1), closing());
}

#[test]
fn an_unconfirmed_release_keeps_the_closing_round() {
    let scratch = Scratch::new("closing-unconfirmed");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    let mut effects = streamed(&mut core, (R, "d1"), &two_steps());
    let mut all = Vec::new();
    while let Some((serial, write)) = pending(&effects) {
        let reply = store.drawing_write(&write).expect("durable write");
        let written = core
            .handle(Input::DrawingWritten {
                serial,
                reply: Ok(reply),
            })
            .expect("an unprepared step");
        all.append(&mut effects);
        effects = written;
    }
    effects.extend(all);
    effects.extend(on(&mut core, R, TurnEvent::Finished(Finish::Completed)));
    for _ in 0..2 {
        effects.extend(core.handle(Input::ReadyWait).expect("a ready-wait tick"));
    }
    let stored = commit(&mut core, &mut store, &effects);
    assert_eq!(
        written(&stored)[0].calls,
        [(id("d1"), ToolOutput::Text("drawn: [s1, s2]; complete: drawn lists step ids, not object ids; every object those steps put was accepted for drawing; don't add an unsolicited recap of the drawing, and still answer anything else the user asked".into()))]
    );
    assert_eq!(acked(&mut core, R, 1), closing());
}

fn step_failed(run: RunId, scene: SceneId, index: u32, activated: u32) -> Input {
    Input::Drawing(DrawInput::StepFailed {
        run,
        scene,
        index,
        reason: SceneFailure::PaintWork,
        cut: StopCut {
            activated,
            revealed: Bounded::default(),
        },
    })
}

#[test]
fn a_late_refusal_before_the_ack_builds_the_closing_round() {
    let scratch = Scratch::new("closing-late-refusal");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    let scene = clean_round(&mut core, &mut store);
    core.handle(step_failed(R, scene, 1, 1))
        .expect("a committed step");
    assert_eq!(acked(&mut core, R, 1), closing());
}

/// Run R drew steps s1 and s2 of the scene and ended; run `next` drew s3 into it, and its clean
/// round is written but not acknowledged.
fn continued(core: &mut Coordinator, store: &mut Store) -> (SceneId, RunId) {
    let scene = clean_round(core, store);
    assert_eq!(acked(core, R, 1), done());
    store.end_run(T, R, &[], RunEnd::Done).expect("ended");
    core.handle(Input::RunStored { run: R })
        .expect("stored end");
    let next = RunId(R.0 + 1);
    core.handle(Input::Turn {
        turn: 2,
        thread: Some(T),
        text: "more".into(),
    })
    .expect("turn");
    store.begin_turn(T, None, next, "more").expect("turn row");
    let building = core
        .handle(Input::TurnStored { run: next })
        .expect("stored turn");
    let key = building
        .iter()
        .find_map(|effect| match effect {
            Effect::Store(StoreOp::BuildContext(build)) => Some(build.key),
            _ => None,
        })
        .expect("the turn's build");
    // The scene's digest needs a picture model, so the follow-up chooses the offered one.
    let crate::coordinator::Availability::Ready(ready) =
        &mut core.availability[ConnectionKind::ChatGpt]
    else {
        panic!("ready");
    };
    ready.models.push(kumochi_protocol::message::ModelInfo {
        slug: kumochi_protocol::message::ModelSlug::new("gpt-fixture").expect("slug"),
        display_name: kumochi_protocol::message::ModelName::new("Fixture").expect("name"),
        supported_efforts: kumochi_protocol::message::EffortSet::new([
            kumochi_protocol::message::Effort::Low,
        ]),
    });
    let mut admitting = built(key, vec![T]);
    if let Input::ContextBuilt(ContextBuilt {
        snapshot: Some(snapshot),
        ..
    }) = &mut admitting
    {
        snapshot.choice = Some(super::super::super::routes::choice(
            ConnectionKind::ChatGpt,
            "gpt-fixture",
        ));
    }
    let admitted = core.handle(admitting).expect("admitted");
    assert!(
        admitted
            .iter()
            .any(|effect| matches!(effect, Effect::StartEngine { .. }))
    );
    let streamed = stream(core, store, (next, "d3"), CONTINUED);
    let stored = finish(core, store, next, streamed);
    assert_eq!(
        written(&stored)[0].calls,
        [(id("d3"), ToolOutput::Text("drawn: [s3]; complete: drawn lists step ids, not object ids; every object those steps put was accepted for drawing; don't add an unsolicited recap of the drawing, and still answer anything else the user asked".into()))]
    );
    (scene, next)
}

#[test]
fn a_cut_queued_behind_a_write_still_latches_at_receipt() {
    let scratch = Scratch::new("closing-queued-cut");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    let (scene, next) = continued(&mut core, &mut store);
    let held = core
        .handle(Input::Drawing(DrawInput::Call {
            thread: T,
            run: next,
            call: id("pending"),
            args: OTHER.into(),
        }))
        .expect("a held write");
    assert!(pending(&held).is_some());
    core.handle(step_failed(R, scene, 1, 2))
        .expect("the older run's step");
    assert!(!core.drawing.shell_refused(R));
    assert_eq!(acked(&mut core, next, 1), closing());
}

#[test]
fn an_oversized_cut_of_an_ended_owner_breaks_without_a_collateral_latch() {
    let scratch = Scratch::new("closing-oversized-cut");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    let (scene, next) = continued(&mut core, &mut store);
    let refused = core
        .handle(step_failed(R, scene, 1, 1000))
        .expect("the older run's step");
    assert!(refused.contains(&Effect::Broken("a scene cut the brain can't apply")));
    assert!(!core.drawing.shell_refused(R));
    assert_eq!(acked(&mut core, next, 1), done());
}

#[test]
fn an_oversized_cut_latches_its_open_reported_owner() {
    let scratch = Scratch::new("closing-oversized-open");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    let (scene, next) = continued(&mut core, &mut store);
    let refused = core
        .handle(step_failed(next, scene, 2, 1000))
        .expect("the open run's step");
    assert!(refused.contains(&Effect::Broken("a scene cut the brain can't apply")));
    assert_eq!(acked(&mut core, next, 1), closing());
}

#[test]
fn a_scene_failed_before_the_ack_builds_the_closing_round() {
    let scratch = Scratch::new("closing-scene-failed");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    let scene = clean_round(&mut core, &mut store);
    core.handle(Input::Drawing(DrawInput::SceneFailed { scene }))
        .expect("a held scene");
    assert_eq!(acked(&mut core, R, 1), closing());
}

#[test]
fn a_skipped_screen_scene_before_the_ack_builds_the_closing_round() {
    const MARKS: &str = r#"{"records":[{"begin":{"v":1,"scene":"marks","surface":"screen","alt":"marks"}},{"step":{"id":"s1","put":[{"highlight":{"id":"d","target":{"box":[186,598,450,78]},"style":"box"}}]}},{"end":{}}]}"#;
    let scratch = Scratch::new("closing-screen-skipped");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    core.screen_marks = crate::drawing::ScreenMarks::On;
    sent_picture(&mut core);
    let streamed = stream(&mut core, &mut store, (R, "d1"), MARKS);
    let scene = committed_scene(&streamed);
    let stored = finish(&mut core, &mut store, R, streamed);
    assert_eq!(
        written(&stored)[0].calls,
        [(
            id("d1"),
            ToolOutput::Text(
                "drawn: [s1]; complete: drawn lists step ids, not object ids; every object those steps put was accepted for drawing; don't add an unsolicited recap of the drawing, and still answer anything else the user asked; the marks' positions are not kept after this turn".into()
            )
        )]
    );
    core.handle(Input::Drawing(DrawInput::SceneSkipped { scene }))
        .expect("a held screen scene");
    assert_eq!(acked(&mut core, R, 1), closing());
}

#[test]
fn a_user_clear_before_the_ack_still_ends_done() {
    let scratch = Scratch::new("closing-user-clear");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    let scene = clean_round(&mut core, &mut store);
    core.handle(Input::Clear {
        scenes: vec![scene],
    })
    .expect("a cleared scene");
    assert_eq!(acked(&mut core, R, 1), done());
}

#[test]
fn the_fallback_build_is_not_ended_by_settlement() {
    let scratch = Scratch::new("closing-fallback");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    let scene = clean_round(&mut core, &mut store);
    core.handle(Input::Drawing(DrawInput::SceneFailed { scene }))
        .expect("a held scene");
    let building = core
        .handle(Input::RoundStored { run: R, round: 1 })
        .expect("the round's write");
    let key = building
        .iter()
        .find_map(|effect| match effect {
            Effect::Store(StoreOp::BuildContext(build)) => Some(build.key),
            _ => None,
        })
        .expect("the closing round's build");
    let mut effects = core.handle(built(key, vec![T])).expect("admitted");
    effects.extend(on(&mut core, R, TurnEvent::TextDelta("Recap.".into())));
    assert_eq!(after(&effects), (0, Vec::new()));
    assert_eq!(core.current.as_ref().map(|run| run.id), Some(R));
}

#[test]
fn a_refused_draw_keeps_the_closing_round() {
    let scratch = Scratch::new("closing-not-here");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    assert_eq!(
        core.restore_drawings(Err(crate::store::StoreError::Closed)),
        Vec::new()
    );
    let streamed = stream(&mut core, &mut store, (R, "d1"), &two_steps());
    let stored = finish(&mut core, &mut store, R, streamed);
    assert_eq!(
        written(&stored)[0].calls,
        [(id("d1"), ToolOutput::Error(ToolError::NotHere))]
    );
    assert_eq!(acked(&mut core, R, 1), closing());
}

#[test]
fn a_draw_beside_another_tool_keeps_the_closing_round() {
    let scratch = Scratch::new("closing-beside");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    let streamed = stream(&mut core, &mut store, (R, "d1"), &two_steps());
    lookup(&mut core, R);
    let stored = finish(&mut core, &mut store, R, streamed);
    assert_eq!(
        written(&stored)[0].calls,
        [
            (id("d1"), ToolOutput::Text("drawn: [s1, s2]; complete: drawn lists step ids, not object ids; every object those steps put was accepted for drawing; don't add an unsolicited recap of the drawing, and still answer anything else the user asked".into())),
            (id("lookup"), ToolOutput::Error(ToolError::Unknown)),
        ]
    );
    assert_eq!(acked(&mut core, R, 1), closing());
}

#[test]
fn a_reused_key_answer_keeps_the_closing_round() {
    let scratch = Scratch::new("closing-reused");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    let streamed = stream(&mut core, &mut store, (R, "d1"), &two_steps());
    lookup(&mut core, R);
    finish(&mut core, &mut store, R, streamed);
    next_round(&mut core, R, 1);
    let streamed = stream(&mut core, &mut store, (R, "d1"), OTHER);
    let stored = finish(&mut core, &mut store, R, streamed);
    assert_eq!(
        written(&stored)[0].calls,
        [(id("d1"), ToolOutput::Error(ToolError::Reused))]
    );
    assert_eq!(acked(&mut core, R, 2), closing());
}

#[test]
fn a_repair_that_succeeds_keeps_its_closing_round() {
    let scratch = Scratch::new("closing-repair");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    let streamed = stream(&mut core, &mut store, (R, "e1"), EMPTY);
    finish(&mut core, &mut store, R, streamed);
    next_round(&mut core, R, 1);
    lookup(&mut core, R);
    finish(&mut core, &mut store, R, Vec::new());
    next_round(&mut core, R, 2);
    let streamed = stream(&mut core, &mut store, (R, "d1"), &two_steps());
    let stored = finish(&mut core, &mut store, R, streamed);
    assert_eq!(written(&stored).len(), 1);
    assert_eq!(acked(&mut core, R, 3), closing());
}

#[test]
fn a_clean_draw_after_a_voided_typed_failure_keeps_the_closing_round() {
    let scratch = Scratch::new("closing-voided-failure");
    let mut store = store(&scratch);
    let source = ThreadId(2);
    let mut core = offered(vec![T, source]);
    let bytes = String::from_utf8(args(Some(json!({"id":"s3","remove":["missing"]}))))
        .expect("JSON fixture");
    let failed = stream(&mut core, &mut store, (R, "same"), &bytes);
    assert_eq!(written(&commit(&mut core, &mut store, &failed)).len(), 0);
    core.handle(Input::Delete {
        thread: source,
        after_turns: 1,
        resend: false,
    })
    .expect("the source voids the attempt");
    let rebuilding = core
        .handle(Input::Deleted {
            thread: source,
            outcome: kumochi_protocol::message::Deleted::Hidden,
            last_run: None,
        })
        .expect("deletion acknowledged");
    let key = rebuilding
        .iter()
        .find_map(|effect| match effect {
            Effect::Store(StoreOp::BuildContext(build)) => Some(build.key),
            _ => None,
        })
        .expect("the rebuilt round");
    core.handle(built(key, vec![T])).expect("admitted");
    let streamed = stream(&mut core, &mut store, (R, "fresh"), OTHER);
    let stored = finish(&mut core, &mut store, R, streamed);
    assert_eq!(
        written(&stored)[0].calls,
        [(id("fresh"), ToolOutput::Text("drawn: [t1]; complete: drawn lists step ids, not object ids; every object those steps put was accepted for drawing; don't add an unsolicited recap of the drawing, and still answer anything else the user asked".into()))]
    );
    assert_eq!(acked(&mut core, R, 1), closing());
}

#[test]
fn stop_before_the_ack_releases_one_interrupted_write() {
    let scratch = Scratch::new("closing-stop");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    clean_round(&mut core, &mut store);
    let mut effects = core
        .handle(Input::Stop {
            run: R,
            revealed: Vec::new(),
        })
        .expect("current");
    effects.extend(
        core.handle(Input::RoundStored { run: R, round: 1 })
            .expect("the round's write"),
    );
    assert_eq!(
        after(&effects),
        (0, vec![RunEnd::Interrupted(Interruption::Stop)])
    );
}

#[test]
fn a_failed_round_write_stays_failed_after_an_ack() {
    let scratch = Scratch::new("closing-write-failed");
    let mut store = store(&scratch);
    let mut core = offered(vec![T]);
    clean_round(&mut core, &mut store);
    let failed = core.handle(Input::StoreFailed { run: R }).expect("current");
    assert_eq!(after(&failed), (0, vec![RunEnd::Failed(Failure::Store)]));
    assert_eq!(
        core.handle(Input::RoundStored { run: R, round: 1 }),
        Err(Stale)
    );
}
