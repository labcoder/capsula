use std::collections::BTreeSet;

use kumochi_protocol::message::ConnectionKind;

use super::*;
use crate::dispatch::ToolOutput;
use crate::engines::anthropic::encode::ToolUse;
use crate::recall::{Query, Selection};

const NOTE: &str = "repaironlyzqx";

#[test]
fn repair_note_instructions_only_go_to_routes_that_classify_repairs() {
    let mut world = world("repair-instructions");
    let main = world.main;
    let (_, turn) = world.run(Some(main), "ask", None);
    for (kind, has_contract) in [
        (ConnectionKind::ChatGpt, true),
        (ConnectionKind::AnthropicKey, true),
        (ConnectionKind::ClaudeCode, false),
    ] {
        let mut run = snapshot(Origin::Kumo, None);
        run.choice.as_mut().expect("choice").connection = kind;
        let built = world
            .build(&run, (main, turn), Supplied::default(), BOUND)
            .expect("request");
        assert!(built.request.tools.iter().any(|tool| tool.name == "draw"));
        assert_eq!(
            built.request.instructions.contains("is a working note"),
            has_contract,
            "{kind:?}"
        );
    }
}

fn row(kind: EventKind, text: &str) -> NewEvent<'_> {
    NewEvent {
        kind,
        text: Some(text),
        body: None,
    }
}

#[test]
fn responses_replays_the_native_note_once_and_fallback_keeps_three_text_items() {
    let mut world = world("notes-responses");
    let ids = first_round(&mut world);
    let native = said("assistant", NOTE);
    let items: Vec<_> = [&native, &call_item("retry")]
        .into_iter()
        .map(|item| Opaque::new(serde_json::to_vec(item).expect("JSON")).expect("item"))
        .collect();
    world
        .store
        .append_round_events(
            ids,
            Route::chatgpt(7),
            &[row(EventKind::Note, NOTE)],
            &items,
            &[(call("retry"), ToolOutput::Text("repaired".into()))],
            None,
        )
        .expect("note round");
    world
        .store
        .end_run(
            ids.0,
            ids.1,
            &[row(EventKind::AssistantText, "\n\nFound it.")],
            RunEnd::Done,
        )
        .expect("end");
    let (_, next) = world.run(Some(ids.0), "next", None);
    let mut expected = first_round_input();
    expected.extend([
        native,
        call_item("retry"),
        json!({"type":"function_call_output","call_id":"retry","output":"repaired"}),
        said("assistant", "\n\nFound it."),
        next_ask(),
    ]);
    assert_eq!(next_input(&world, next, 7), expected);
    assert_eq!(
        next_input(&world, next, 8),
        [
            said("user", "ask"),
            said("assistant", "Looking.\n\n"),
            said("assistant", NOTE),
            said("assistant", "\n\nFound it."),
            next_ask(),
        ]
    );
}

#[test]
fn anthropic_key_replays_the_note_before_its_call_and_keeps_narration() {
    const CALL: &str = r#"{"type":"tool_use","id":"draw_1","name":"draw","input":{}}"#;
    let mut world = world("notes-key");
    let ids = (world.main, RunId(1));
    world
        .store
        .begin_turn(ids.0, None, ids.1, "ask")
        .expect("turn");
    world
        .store
        .append_key_round_events(
            ids,
            ConnectionTag(7),
            &[
                row(EventKind::Note, NOTE),
                NewEvent {
                    body: Some(r#"{"draw_call":"draw_1"}"#),
                    ..row(EventKind::AssistantText, "Here is the box.")
                },
            ],
            &[ToolUse::stored(CALL.as_bytes()).expect("call")],
            &[(call("draw_1"), ToolOutput::Text("drawn".into()))],
            None,
        )
        .expect("note round");
    let mut run = snapshot(Origin::Kumo, None);
    let choice = run.choice.as_mut().expect("choice");
    choice.connection = ConnectionKind::AnthropicKey;
    choice.model = ModelSlug::new("claude-sonnet-5-5").expect("slug");
    let built = world
        .build(&run, ids, Supplied::default(), BOUND)
        .expect("built");
    assert_eq!(
        built.request.input[1..],
        [
            message(Role::Assistant, NOTE),
            message(Role::Assistant, "Here is the box."),
            InputItem::Native(Opaque::new(CALL.as_bytes().to_vec()).expect("item")),
            InputItem::FunctionOutput {
                call: call("draw_1"),
                output: "drawn".into(),
            },
        ]
    );
    crate::test_support::assert_no_preview(&format!("{built:?}"), NOTE);
}

#[test]
fn a_reopened_note_is_not_a_reply_search_hit_recall_event_or_summary_input() {
    let mut world = world("notes-readers");
    let (thread, run) = (ThreadId(2), RunId(1));
    world
        .store
        .begin_turn(thread, Some("Task"), run, "Ask")
        .expect("turn");
    world
        .store
        .end_run(
            thread,
            run,
            &[
                row(EventKind::AssistantText, "Opening."),
                row(EventKind::Note, NOTE),
                row(EventKind::AssistantText, "Answer."),
            ],
            RunEnd::Done,
        )
        .expect("end");
    world.store = Store::open(&world.scratch.db()).expect("reopened");
    let [ask, opening, note, answer] = world.events(thread)[..] else {
        panic!("four stored rows");
    };
    let pages = world.store.pages();
    let (page, next) = pages.events_page(thread, None, 3).expect("page");
    assert_eq!(next, None);
    assert_eq!(
        page.iter()
            .map(|event| (event.kind, event.text.as_str()))
            .collect::<Vec<_>>(),
        [
            (PageEventKind::AssistantText, "Answer."),
            (PageEventKind::AssistantText, "Opening."),
            (PageEventKind::User, "Ask"),
        ]
    );
    assert_eq!(pages.search_ids(NOTE).expect("search"), []);
    assert_eq!(pages.search_ids("Opening").expect("search"), [thread]);
    let snapshot = Snapshot::begin(world.store.conn_for_tests()).expect("snapshot");
    let items = snapshot
        .conversation(thread, None, BOUND)
        .expect("conversation");
    assert_eq!(items[2].id, note);
    assert_eq!(items[2].body, Body::Note(NOTE.to_owned()));
    crate::test_support::assert_no_preview(&format!("{items:?}"), NOTE);
    assert_eq!(
        snapshot
            .select_recall(
                Origin::Kumo,
                &Query::Search {
                    query: NOTE.into(),
                    task: None
                }
            )
            .expect("recall search"),
        Selection::Search {
            query: NOTE.into(),
            hits: Vec::new(),
            more: false
        }
    );
    let selected = snapshot
        .select_recall(
            Origin::Kumo,
            &Query::Read {
                task: thread.0,
                from: ask.0,
                to: answer.0,
            },
        )
        .expect("recall range");
    let read: Value = serde_json::from_str(
        &snapshot
            .render_recall(Origin::Kumo, &selected, &mut BTreeSet::new())
            .expect("recall"),
    )
    .expect("JSON");
    assert_eq!(
        read["quoted_history"][0]["events"],
        json!([
            {"event":ask.0,"speaker":"user","text":"Ask"},
            {"event":opening.0,"speaker":"assistant","text":"Opening."},
            {"event":answer.0,"speaker":"assistant","text":"Answer."}
        ])
    );
    let (span, next) = snapshot
        .span(thread, None, answer, BOUND)
        .expect("compaction span");
    assert_eq!(next, None);
    assert_eq!(
        span.iter().map(|said| said.id).collect::<Vec<_>>(),
        [ask, opening, answer]
    );
    let uncovered = snapshot.uncovered(thread, None).expect("uncovered");
    assert_eq!(uncovered.len(), 1);
    assert_eq!(
        uncovered[0].bytes,
        3 + 8 + 7 + u64::try_from(NOTE.len()).expect("fixture size")
    );
}
