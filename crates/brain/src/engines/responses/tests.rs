//! The Responses body as data, and recorded rounds mapped to turn events.

use kumochi_protocol::message::{Effort, ModelChoice, ModelSlug};
use serde_json::{Value, json};

use super::{BodyError, MAX_TEXT_ID, ROUND_BYTES, ROUND_ITEMS, Round, body, wipe_images};
use crate::connections::model::error::{Code, Failure, ProviderError};
use crate::connections::model::sse::Reader;
use crate::context::{BODY_CEILING, BOUND, InputItem, Jpeg, ModelRequest, Role, ToolSchema};
use crate::engines::{CallId, EngineFailure, Finish, Opaque, ToolName, TurnEvent};

const TOOL_ROUND: &[u8] = include_bytes!("../../../fixtures/responses/tool_round.sse");
const FAILED: &[u8] = include_bytes!("../../../fixtures/responses/failed_usage_limit.sse");

fn call_id(id: &str) -> CallId {
    CallId::new(id).expect("short ASCII")
}

fn request(instructions: &str, input: Vec<InputItem>) -> ModelRequest {
    ModelRequest {
        choice: Some(ModelChoice {
            model: ModelSlug::new("gpt-fixture").expect("slug"),
            effort: Effort::XHigh,
            connection: kumochi_protocol::message::ConnectionKind::ChatGpt,
        }),
        instructions: instructions.to_owned(),
        input,
        tools: vec![ToolSchema {
            name: "draw",
            description: "Draws on the overlay.",
            parameters: json!({ "type": "object" }),
        }],
    }
}

#[test]
fn the_body_is_the_request_as_data() {
    let reasoning = br#"{"type":"reasoning","id":"rs_1","encrypted_content":"e30="}"#;
    let input = vec![
        InputItem::Message {
            role: Role::Developer,
            text: "Ground rules".to_owned(),
        },
        InputItem::Message {
            role: Role::User,
            text: "Draw \"a\"".to_owned(),
        },
        InputItem::Native(Opaque::new(reasoning.to_vec()).expect("small")),
        InputItem::FunctionCall {
            call: call_id("call_1"),
            name: "draw".to_owned(),
            arguments: "{}".to_owned(),
        },
        InputItem::FunctionOutput {
            call: call_id("call_1"),
            output: "drawn".to_owned(),
        },
        InputItem::Message {
            role: Role::Assistant,
            text: "Done.".to_owned(),
        },
    ];
    let expected = json!({
        "model": "gpt-fixture",
        "instructions": "Be brief.",
        "input": [
            { "type": "message", "role": "developer", "content": "Ground rules" },
            { "type": "message", "role": "user", "content": "Draw \"a\"" },
            { "type": "reasoning", "id": "rs_1", "encrypted_content": "e30=" },
            { "type": "function_call", "call_id": "call_1", "name": "draw", "arguments": "{}" },
            { "type": "function_call_output", "call_id": "call_1", "output": "drawn" },
            { "type": "message", "role": "assistant", "content": "Done." },
        ],
        "tools": [{
            "type": "function",
            "name": "draw",
            "description": "Draws on the overlay.",
            "parameters": { "type": "object" },
            "strict": false,
        }],
        "reasoning": { "effort": "xhigh" },
        "include": ["reasoning.encrypted_content"],
        "store": false,
        "stream": true,
    });
    assert_eq!(body(&request("Be brief.", input)), Ok(expected));
}

/// A text-only body is pinned byte for byte, so image input can't change what text turns send.
/// The workspace build turns on `serde_json`'s `preserve_order` (keys as written) and a lone brain
/// build doesn't (keys sorted), so each key order has its own exact bytes.
#[test]
fn a_text_only_body_keeps_its_exact_bytes() {
    let written = json!({ "b": 0, "a": 0 }).to_string().starts_with(r#"{"b""#);
    let input = vec![
        InputItem::Message {
            role: Role::User,
            text: "Hi \"you\"".to_owned(),
        },
        InputItem::Message {
            role: Role::Assistant,
            text: "Hello.".to_owned(),
        },
    ];
    let mut request = request("Be brief.", input);
    request.tools.clear();
    let expected = if written {
        concat!(
            r#"{"model":"gpt-fixture","instructions":"Be brief.","#,
            r#""input":[{"type":"message","role":"user","content":"Hi \"you\""},"#,
            r#"{"type":"message","role":"assistant","content":"Hello."}],"#,
            r#""tools":[],"reasoning":{"effort":"xhigh"},"#,
            r#""include":["reasoning.encrypted_content"],"store":false,"stream":true}"#,
        )
    } else {
        concat!(
            r#"{"include":["reasoning.encrypted_content"],"#,
            r#""input":[{"content":"Hi \"you\"","role":"user","type":"message"},"#,
            r#"{"content":"Hello.","role":"assistant","type":"message"}],"#,
            r#""instructions":"Be brief.","model":"gpt-fixture","reasoning":{"effort":"xhigh"},"#,
            r#""store":false,"stream":true,"tools":[]}"#,
        )
    };
    assert_eq!(body(&request).expect("small").to_string(), expected);
}

#[test]
fn the_offered_draw_schema_is_serialized_non_strict_without_changing_other_tools() {
    let mut request = request("", Vec::new());
    request.tools = crate::context::tools(crate::context::Origin::Kumo);
    request.tools.push(ToolSchema {
        name: "focus",
        description: "focus",
        parameters: json!({"type":"object"}),
    });
    let bytes =
        serde_json::to_vec(&body(&request).expect("bounded actual draw schema")).expect("JSON");
    let sent: Value = serde_json::from_slice(&bytes).expect("request body");
    assert_eq!(sent["tools"][0]["name"], json!("draw"));
    assert_eq!(sent["tools"][0]["strict"], json!(false));
    assert_eq!(
        sent["tools"][0]["parameters"]["additionalProperties"],
        json!(false)
    );
    assert_eq!(sent["tools"][1].get("strict"), None);
}

#[test]
fn each_effort_has_its_wire_name() {
    for (effort, name) in [
        (Effort::Low, "low"),
        (Effort::Medium, "medium"),
        (Effort::High, "high"),
        (Effort::XHigh, "xhigh"),
        (Effort::Max, "max"),
    ] {
        let mut request = request("", Vec::new());
        if let Some(choice) = request.choice.as_mut() {
            choice.effort = effort;
        }
        let sent = body(&request).expect("small");
        assert_eq!(sent["reasoning"], json!({ "effort": name }));
    }
}

#[test]
fn a_body_at_the_bound_is_sent_and_one_byte_over_is_refused() {
    let empty = body(&request("", Vec::new()))
        .expect("small")
        .to_string()
        .len();
    let fits = "a".repeat(BOUND - empty);
    assert_eq!(
        body(&request(&fits, Vec::new())).map(|sent| sent.to_string().len()),
        Ok(BOUND)
    );
    let over = "a".repeat(BOUND - empty + 1);
    assert_eq!(body(&request(&over, Vec::new())), Err(BodyError::TooLarge));
}

/// A JPEG of `len` bytes.
fn jpeg(len: usize) -> Jpeg {
    let mut bytes = vec![0xFF, 0xD8, 0xFF];
    bytes.resize(len, 0x42);
    Jpeg::new(bytes).expect("a JPEG's start")
}

fn asked_with(image: Jpeg) -> Vec<InputItem> {
    vec![
        InputItem::Message {
            role: Role::User,
            text: "What's this?".to_owned(),
        },
        InputItem::Image(image),
    ]
}

#[test]
fn an_image_is_a_high_detail_data_url_in_a_user_message_of_its_own() {
    let sent = body(&request("", asked_with(jpeg(6)))).expect("small");
    assert_eq!(
        sent["input"],
        json!([
            { "type": "message", "role": "user", "content": "What's this?" },
            { "type": "message", "role": "user", "content": [{
                "type": "input_image",
                "image_url": "data:image/jpeg;base64,/9j/QkJC",
                "detail": "high",
            }]},
        ])
    );
}

/// An image's whole item and its comma are charged against the 4 MiB ceiling, not the 512 KiB
/// bound, which still holds everything else exactly.
#[test]
fn with_an_image_the_rest_still_fits_the_bound_exactly() {
    let plain = vec![InputItem::Message {
        role: Role::User,
        text: "What's this?".to_owned(),
    }];
    let empty = body(&request("", plain))
        .expect("text-only body")
        .to_string()
        .len();
    let fits = "a".repeat(BOUND - empty);
    let over = format!("{fits}a");
    for (len, base64) in [
        (3, "/9j/".to_owned()),
        (4, "/9j/Qg==".to_owned()),
        (5, "/9j/QkI=".to_owned()),
        (6, "/9j/QkJC".to_owned()),
        (1_000, format!("/9j/{}Qg==", "QkJC".repeat(332))),
    ] {
        let sent = body(&request(&fits, asked_with(jpeg(len)))).expect("body at the bound");
        let image = json!({
            "type": "message", "role": "user", "content": [{
                "type": "input_image", "image_url": format!("data:image/jpeg;base64,{base64}"),
                "detail": "high",
            }],
        });
        assert_eq!(sent["input"][1], image);
        assert_eq!(sent.to_string().len(), BOUND + 1 + image.to_string().len());
        assert_eq!(
            body(&request(&over, asked_with(jpeg(len)))),
            Err(BodyError::TooLarge)
        );
    }
}

#[test]
fn a_body_with_images_at_the_ceiling_is_sent_and_one_byte_over_is_refused() {
    let image = jpeg((BODY_CEILING - 4096) / 4 * 3);
    let empty = body(&request("", asked_with(image.clone())))
        .expect("under the ceiling")
        .to_string()
        .len();
    let fits = "a".repeat(BODY_CEILING - empty);
    assert_eq!(
        body(&request(&fits, asked_with(image.clone()))).map(|sent| sent.to_string().len()),
        Ok(BODY_CEILING)
    );
    let over = "a".repeat(BODY_CEILING - empty + 1);
    assert_eq!(
        body(&request(&over, asked_with(image))),
        Err(BodyError::TooLarge)
    );
}

#[test]
fn wiping_a_body_zeroes_its_image_urls_and_nothing_else() {
    let mut sent = body(&request("", asked_with(jpeg(6)))).expect("small");
    wipe_images(&mut sent);
    assert_eq!(sent["input"][1]["content"][0]["image_url"], "");
    assert_eq!(sent["input"][0]["content"], "What's this?");
    assert_eq!(sent["input"][1]["content"][0]["detail"], "high");
}

#[test]
fn a_stored_reasoning_item_that_isnt_json_is_refused() {
    for bad in [&b""[..], b"{\"type\":", b"not json"] {
        let input = vec![InputItem::Native(Opaque::new(bad.to_vec()).expect("small"))];
        assert_eq!(body(&request("", input)), Err(BodyError::Native), "{bad:?}");
    }
}

/// Feeds `stream` in pieces of `chunk` bytes, as a transport would, until the round ends.
fn play(stream: &[u8], chunk: usize) -> Vec<TurnEvent> {
    let mut reader = Reader::default();
    let mut round = Round::default();
    let mut events = Vec::new();
    for bytes in stream.chunks(chunk) {
        let read = reader.feed(bytes, &mut |event| round.event(event));
        events.append(&mut round.take());
        if let Some(end) = round.end(read) {
            events.push(end);
            return events;
        }
    }
    events
}

#[test]
fn wire_synthetic_history_fixture_preserves_the_catalog_call_and_arguments() {
    let stream = include_bytes!("../../../fixtures/responses/history.sse");
    for chunk in [1, 7, 1024] {
        assert_eq!(
            play(stream, chunk),
            vec![
                TurnEvent::ToolCallStarted {
                    call: call_id("history"),
                    name: ToolName::SearchHistory
                },
                TurnEvent::ToolArgsDelta {
                    call: call_id("history"),
                    delta: r#"{"query":"small"}"#.into()
                },
                TurnEvent::ToolCallReady {
                    call: call_id("history"),
                    args: r#"{"query":"small"}"#.into()
                },
                item(
                    0,
                    &json!({"type":"function_call", "id":"fc_history", "call_id":"history", "name":"search_history", "arguments":r#"{"query":"small"}"#})
                ),
                finished(Finish::Completed),
            ]
        );
    }
}

fn item(index: u32, item: &Value) -> TurnEvent {
    TurnEvent::OutputItem {
        index,
        item: Opaque::new(serde_json::to_vec(item).expect("json")).expect("small"),
    }
}

fn text(delta: &str) -> TurnEvent {
    TurnEvent::TextDelta(delta.to_owned())
}

fn finished(finish: Finish) -> TurnEvent {
    TurnEvent::Finished(finish)
}

fn protocol() -> TurnEvent {
    finished(Finish::Failed(EngineFailure::Stream(Failure::Protocol)))
}

#[test]
fn the_fixture_tool_round_maps_in_order_with_the_name_before_any_delta() {
    let call = call_id("call_fixture");
    let expected = vec![
        item(
            0,
            &json!({
                "type": "reasoning",
                "id": "rs_fixture",
                "summary": [],
                "encrypted_content": "ZW5jcnlwdGVkLWZpeHR1cmU=",
            }),
        ),
        TurnEvent::ToolCallStarted {
            call: call.clone(),
            name: ToolName::Draw,
        },
        TurnEvent::ToolArgsDelta {
            call: call.clone(),
            delta: "{\"steps\":".to_owned(),
        },
        TurnEvent::ToolArgsDelta {
            call: call.clone(),
            delta: "[]}".to_owned(),
        },
        TurnEvent::ToolCallReady {
            call,
            args: "{\"steps\":[]}".to_owned(),
        },
        item(
            1,
            &json!({
                "type": "function_call",
                "id": "fc_fixture",
                "call_id": "call_fixture",
                "name": "draw",
                "arguments": "{\"steps\":[]}",
                "status": "completed",
            }),
        ),
        text("Done"),
        text("."),
        TurnEvent::TextClosed,
        item(
            2,
            &json!({
                "type": "message",
                "id": "msg_fixture",
                "role": "assistant",
                "status": "completed",
                "content": [{ "type": "output_text", "text": "Done.", "annotations": [] }],
            }),
        ),
        finished(Finish::Completed),
    ];
    for chunk in [TOOL_ROUND.len(), 1, 7] {
        assert_eq!(play(TOOL_ROUND, chunk), expected, "{chunk}-byte reads");
    }
}

#[test]
fn a_failed_response_after_text_fails_the_round_with_its_code() {
    let refused = ProviderError {
        status: 200,
        code: Some(Code::UsageLimit),
        param: None,
        origin: crate::connections::model::error::RejectionOrigin::Unproven,
    };
    assert_eq!(
        play(FAILED, FAILED.len()),
        [
            text("Partial"),
            finished(Finish::Failed(EngineFailure::Stream(Failure::Provider(
                refused
            ))))
        ]
    );
}

#[test]
fn a_stream_cut_before_its_end_has_no_ending_of_its_own() {
    let cut = TOOL_ROUND.len() - 40;
    let call = call_id("call_fixture");
    assert_eq!(
        play(&TOOL_ROUND[..cut], 7),
        [
            item(
                0,
                &json!({
                    "type":"reasoning", "id":"rs_fixture", "summary":[],
                    "encrypted_content":"ZW5jcnlwdGVkLWZpeHR1cmU="
                })
            ),
            TurnEvent::ToolCallStarted {
                call,
                name: ToolName::Draw
            },
            args_of("call_fixture", r#"{"steps":"#),
            args_of("call_fixture", "[]}"),
            ready("call_fixture", r#"{"steps":[]}"#),
            item(
                1,
                &json!({
                    "type":"function_call", "id":"fc_fixture", "call_id":"call_fixture",
                    "name":"draw", "arguments":r#"{"steps":[]}"#, "status":"completed"
                })
            ),
            text("Done"),
            text("."),
            TurnEvent::TextClosed,
            item(
                2,
                &json!({
                    "type":"message", "id":"msg_fixture", "role":"assistant", "status":"completed",
                    "content":[{"type":"output_text", "text":"Done.", "annotations":[]}]
                })
            ),
        ],
    );
}

/// A stream of `events`, each one `data` line.
fn sse(events: &[Value]) -> Vec<u8> {
    events
        .iter()
        .flat_map(|event| format!("data: {event}\n\n").into_bytes())
        .collect()
}

fn added_as(item: &str, call: &str, name: &str, index: u32) -> Value {
    json!({
        "type": "response.output_item.added",
        "output_index": index,
        "item": {
            "type": "function_call", "id": item, "call_id": call, "name": name, "arguments": "",
        },
    })
}

fn added(item: &str, call: &str) -> Value {
    added_as(item, call, "look", 0)
}

fn args_delta(item: &str, delta: &str) -> Value {
    json!({ "type": "response.function_call_arguments.delta", "item_id": item, "delta": delta })
}

fn args_done(item: &str, arguments: &str) -> Value {
    json!({
        "type": "response.function_call_arguments.done", "item_id": item, "arguments": arguments,
    })
}

fn call_done_as(item: &str, call: &str, name: &str, arguments: &str, index: u32) -> Value {
    json!({
        "type": "response.output_item.done",
        "output_index": index,
        "item": {
            "type": "function_call", "id": item, "call_id": call, "name": name,
            "arguments": arguments,
        },
    })
}

fn call_done(item: &str, call: &str, arguments: &str) -> Value {
    call_done_as(item, call, "look", arguments, 0)
}

fn ready(call: &str, args: &str) -> TurnEvent {
    TurnEvent::ToolCallReady {
        call: call_id(call),
        args: args.to_owned(),
    }
}

fn args_of(call: &str, delta: &str) -> TurnEvent {
    TurnEvent::ToolArgsDelta {
        call: call_id(call),
        delta: delta.to_owned(),
    }
}

fn message_added(id: &str, index: u32) -> Value {
    json!({
        "type": "response.output_item.added",
        "output_index": index,
        "item": { "type": "message", "id": id, "role": "assistant", "content": [] },
    })
}

fn message_item(id: Option<&str>) -> Value {
    let mut item = json!({ "type": "message", "role": "assistant", "content": [] });
    if let Some(id) = id {
        item["id"] = json!(id);
    }
    item
}

fn message_done(id: Option<&str>, index: u32) -> Value {
    json!({ "type": "response.output_item.done", "output_index": index, "item": message_item(id) })
}

fn text_of(id: Option<&str>, delta: &str) -> Value {
    let mut event = json!({ "type": "response.output_text.delta", "delta": delta });
    if let Some(id) = id {
        event["item_id"] = json!(id);
    }
    event
}

/// Each case's round, completed, maps to its expected events and then its completion.
fn plays_as(cases: Vec<(&str, Vec<Value>, Vec<TurnEvent>)>) {
    for (case, mut events, mut expected) in cases {
        events.push(completed());
        expected.push(finished(Finish::Completed));
        assert_eq!(play(&sse(&events), usize::MAX), expected, "{case}");
    }
}

fn message(id: &str, index: u32) -> TurnEvent {
    item(index, &message_item(Some(id)))
}

#[test]
fn text_closes_only_when_every_announced_message_item_is_done() {
    plays_as(vec![
        (
            "a tool between a message's deltas",
            vec![
                message_added("msg_1", 0),
                text_of(Some("msg_1"), "3."),
                added_as("fc_1", "call_1", "look", 1),
                text_of(Some("msg_1"), "5"),
                call_done_as("fc_1", "call_1", "look", "", 1),
                message_done(Some("msg_1"), 0),
            ],
            vec![
                text("3."),
                started("call_1"),
                text("5"),
                ready("call_1", ""),
                item(
                    1,
                    &json!({"type":"function_call", "id":"fc_1", "call_id":"call_1", "name":"look", "arguments":""}),
                ),
                TurnEvent::TextClosed,
                message("msg_1", 0),
            ],
        ),
        (
            "two open messages",
            vec![
                message_added("msg_1", 0),
                message_added("msg_2", 1),
                text_of(Some("msg_1"), "a"),
                text_of(Some("msg_2"), "b"),
                message_done(Some("msg_1"), 0),
                message_done(Some("msg_2"), 1),
            ],
            vec![
                text("a"),
                text("b"),
                message("msg_1", 0),
                TurnEvent::TextClosed,
                message("msg_2", 1),
            ],
        ),
        (
            "a done for a message never announced",
            vec![
                message_added("msg_1", 0),
                text_of(Some("msg_1"), "a"),
                message_done(Some("msg_9"), 1),
                message_done(Some("msg_1"), 0),
            ],
            vec![
                text("a"),
                message("msg_9", 1),
                TurnEvent::TextClosed,
                message("msg_1", 0),
            ],
        ),
    ]);
}

#[test]
fn text_no_open_message_item_accounts_for_never_closes() {
    plays_as(vec![
        (
            "a delta before its message is announced",
            vec![
                text_of(Some("msg_1"), "a"),
                message_added("msg_1", 0),
                message_done(Some("msg_1"), 0),
            ],
            vec![text("a"), message("msg_1", 0)],
        ),
        (
            "a delta for an item that isn't open",
            vec![
                message_added("msg_1", 0),
                text_of(Some("msg_9"), "a"),
                message_done(Some("msg_1"), 0),
            ],
            vec![text("a"), message("msg_1", 0)],
        ),
        (
            "a delta with no item id",
            vec![
                message_added("msg_1", 0),
                text_of(None, "a"),
                message_done(Some("msg_1"), 0),
            ],
            vec![text("a"), message("msg_1", 0)],
        ),
        (
            "a message done with no id",
            vec![
                message_added("msg_1", 0),
                text_of(Some("msg_1"), "a"),
                message_done(None, 1),
                message_done(Some("msg_1"), 0),
            ],
            vec![text("a"), item(1, &message_item(None)), message("msg_1", 0)],
        ),
    ]);
}

#[test]
fn text_closes_only_for_a_message_id_within_its_bounds() {
    let (fits, over) = ("m".repeat(MAX_TEXT_ID), "m".repeat(MAX_TEXT_ID + 1));
    let no_id =
        json!({"type":"response.output_item.added", "output_index":0, "item":message_item(None)});
    let number_id = json!({"type":"response.output_item.added", "output_index":0, "item":{"type":"message", "id":7, "role":"assistant", "content":[]}});
    plays_as(vec![
        (
            "an id at the length bound",
            vec![
                message_added(&fits, 0),
                text_of(Some(&fits), "a"),
                message_done(Some(&fits), 0),
            ],
            vec![text("a"), TurnEvent::TextClosed, message(&fits, 0)],
        ),
        (
            "an id one byte over it",
            vec![
                message_added(&over, 0),
                text_of(Some(&over), "a"),
                message_done(Some(&over), 0),
            ],
            vec![text("a"), message(&over, 0)],
        ),
        (
            "an id announced twice",
            vec![
                message_added("msg_1", 0),
                message_added("msg_1", 1),
                text_of(Some("msg_1"), "a"),
                message_done(Some("msg_1"), 0),
                message_done(Some("msg_1"), 1),
            ],
            vec![text("a"), message("msg_1", 0), message("msg_1", 1)],
        ),
        (
            "a message announced with no id",
            vec![
                no_id,
                message_added("msg_1", 1),
                text_of(Some("msg_1"), "a"),
                message_done(Some("msg_1"), 1),
            ],
            vec![text("a"), message("msg_1", 1)],
        ),
        (
            "a message announced with an id that isn't a string",
            vec![
                number_id.clone(),
                message_added("msg_1", 1),
                text_of(Some("msg_1"), "a"),
                message_done(Some("msg_1"), 1),
            ],
            vec![text("a"), message("msg_1", 1)],
        ),
    ]);
    let mut round = Round::default();
    Reader::default()
        .feed(&sse(&[number_id]), &mut |event| round.event(event))
        .expect("reads");
    assert_eq!((round.texts.len(), round.loose), (0, true));
}

#[test]
fn text_closes_for_at_most_round_items_open_messages() {
    let ids: Vec<(String, u32)> = (0..=ROUND_ITEMS)
        .map(|i| (format!("msg_{i}"), u32::try_from(i).expect("small")))
        .collect();
    let added: Vec<Value> = ids.iter().map(|(id, i)| message_added(id, *i)).collect();
    let done = ids[..ROUND_ITEMS]
        .iter()
        .map(|(id, i)| message_done(Some(id), *i));
    let items: Vec<TurnEvent> = ids[..ROUND_ITEMS]
        .iter()
        .map(|(id, i)| message(id, *i))
        .collect();
    let mut closed = items.clone();
    closed.insert(ROUND_ITEMS - 1, TurnEvent::TextClosed);
    plays_as(vec![
        (
            "every open message done",
            [&added[..ROUND_ITEMS], &done.clone().collect::<Vec<_>>()].concat(),
            closed,
        ),
        (
            "one message past the bound",
            [&added[..], &done.collect::<Vec<_>>()].concat(),
            items,
        ),
    ]);
    let mut round = Round::default();
    Reader::default()
        .feed(&sse(&added), &mut |event| round.event(event))
        .expect("reads");
    assert_eq!((round.texts.len(), round.loose), (ROUND_ITEMS, true));
}

fn completed() -> Value {
    json!({ "type": "response.completed", "response": { "status": "completed" } })
}

fn started(call: &str) -> TurnEvent {
    TurnEvent::ToolCallStarted {
        call: call_id(call),
        name: ToolName::Unknown,
    }
}

#[test]
fn calls_that_break_the_stream_rules_fail_the_round() {
    let longest = "c".repeat(CallId::MAX);
    let too_long = "c".repeat(CallId::MAX + 1);
    let cases: Vec<(&str, Vec<Value>, Vec<TurnEvent>)> = vec![
        (
            "a delta for an item never started",
            vec![args_delta("fc_9", "{}")],
            vec![],
        ),
        (
            "an item id started twice",
            vec![added("fc_1", "call_1"), added("fc_1", "call_2")],
            vec![started("call_1")],
        ),
        (
            "a call id started twice",
            vec![added("fc_1", "call_1"), added("fc_2", "call_1")],
            vec![started("call_1")],
        ),
        (
            "a call id one byte over the limit",
            vec![added("fc_1", &too_long)],
            vec![],
        ),
        (
            "arguments done that differ from the deltas",
            vec![
                added("fc_1", &longest),
                args_delta("fc_1", "{}"),
                args_done("fc_1", "{ }"),
            ],
            vec![
                started(&longest),
                TurnEvent::ToolArgsDelta {
                    call: call_id(&longest),
                    delta: "{}".to_owned(),
                },
            ],
        ),
        (
            "a done call naming another call id",
            vec![added("fc_1", "call_1"), call_done("fc_1", "call_2", "")],
            vec![started("call_1")],
        ),
        (
            "a call done twice",
            vec![
                added("fc_1", "call_1"),
                call_done("fc_1", "call_1", ""),
                call_done("fc_1", "call_1", ""),
            ],
            vec![
                started("call_1"),
                TurnEvent::ToolCallReady {
                    call: call_id("call_1"),
                    args: String::new(),
                },
                item(0, &call_done("fc_1", "call_1", "")["item"]),
            ],
        ),
        (
            "a delta after the call was done",
            vec![
                added("fc_1", "call_1"),
                call_done("fc_1", "call_1", ""),
                args_delta("fc_1", "{}"),
            ],
            vec![
                started("call_1"),
                TurnEvent::ToolCallReady {
                    call: call_id("call_1"),
                    args: String::new(),
                },
                item(0, &call_done("fc_1", "call_1", "")["item"]),
            ],
        ),
        (
            "a completed response with a call still open",
            vec![added("fc_1", "call_1"), completed()],
            vec![started("call_1")],
        ),
        (
            "a done item with no output index",
            vec![json!({ "type": "response.output_item.done", "item": { "type": "reasoning" } })],
            vec![],
        ),
        (
            "a delta that isn't text",
            vec![json!({ "type": "response.output_text.delta", "delta": 7 })],
            vec![],
        ),
    ];
    for (case, events, mut expected) in cases {
        let mut stream = sse(&events);
        stream.extend(sse(&[completed()]));
        expected.push(protocol());
        assert_eq!(play(&stream, stream.len()), expected, "{case}");
    }
}

fn reasoning_done(index: u32) -> Value {
    json!({
        "type": "response.output_item.done",
        "output_index": index,
        "item": { "type": "reasoning", "id": "rs" },
    })
}

#[test]
fn a_round_holds_at_most_its_byte_budget() {
    let first = "a".repeat(524_288);
    let last = "b".repeat(524_288 - "fc_1call_1look".len());
    let after = json!({"type":"response.output_text.delta", "delta":"after the boundary"});

    let at = sse(&[
        added("fc_1", "call_1"),
        args_delta("fc_1", &first),
        args_delta("fc_1", &last),
        after.clone(),
    ]);
    assert_eq!(
        play(&at, usize::MAX),
        [
            started("call_1"),
            args_of("call_1", &first),
            args_of("call_1", &last),
            text("after the boundary"),
        ]
    );

    let over = sse(&[
        added("fc_1", "call_1"),
        args_delta("fc_1", &first),
        args_delta("fc_1", &format!("{last}b")),
        after,
        completed(),
    ]);
    assert_eq!(
        play(&over, usize::MAX),
        [started("call_1"), args_of("call_1", &first), protocol()]
    );
}

#[test]
fn interleaved_calls_keep_their_own_arguments_and_indexes() {
    let stream = sse(&[
        added_as("fc_a", "call_a", "draw", 0),
        added_as("fc_b", "call_b", "look", 1),
        args_delta("fc_a", "{\"x\":"),
        args_delta("fc_b", "[1"),
        args_delta("fc_a", "1}"),
        args_delta("fc_b", "]"),
        args_done("fc_a", "{\"x\":1}"),
        args_done("fc_b", "[1]"),
        call_done_as("fc_b", "call_b", "look", "[1]", 1),
        call_done_as("fc_a", "call_a", "draw", "{\"x\":1}", 0),
        completed(),
    ]);
    let expected = vec![
        TurnEvent::ToolCallStarted {
            call: call_id("call_a"),
            name: ToolName::Draw,
        },
        started("call_b"),
        args_of("call_a", "{\"x\":"),
        args_of("call_b", "[1"),
        args_of("call_a", "1}"),
        args_of("call_b", "]"),
        ready("call_b", "[1]"),
        item(
            1,
            &json!({
                "type": "function_call", "id": "fc_b", "call_id": "call_b", "name": "look",
                "arguments": "[1]",
            }),
        ),
        ready("call_a", "{\"x\":1}"),
        item(
            0,
            &json!({
                "type": "function_call", "id": "fc_a", "call_id": "call_a", "name": "draw",
                "arguments": "{\"x\":1}",
            }),
        ),
        finished(Finish::Completed),
    ];
    for chunk in [stream.len(), 1, 5] {
        assert_eq!(play(&stream, chunk), expected, "{chunk}-byte reads");
    }
}

#[test]
fn a_call_done_under_another_name_is_refused_before_it_is_ready() {
    let stream = sse(&[
        added_as("fc_1", "call_1", "draw", 0),
        call_done_as("fc_1", "call_1", "look", "", 0),
        completed(),
    ]);
    assert_eq!(
        play(&stream, stream.len()),
        [
            TurnEvent::ToolCallStarted {
                call: call_id("call_1"),
                name: ToolName::Draw,
            },
            protocol()
        ]
    );
}

#[test]
fn a_done_item_that_isnt_a_typed_object_fails_the_round() {
    let shapes = [
        None,
        Some(Value::Null),
        Some(json!(7)),
        Some(json!("reasoning")),
        Some(json!([])),
        Some(json!({})),
        Some(json!({ "type": 5 })),
    ];
    for shape in shapes {
        let mut done = json!({ "type": "response.output_item.done", "output_index": 0 });
        if let Some(item) = shape.clone() {
            done["item"] = item;
        }
        let stream = sse(&[done, completed()]);
        assert_eq!(play(&stream, stream.len()), [protocol()], "{shape:?}");
    }
}

/// `item`'s done event with a `pad` field sized so the item serialises to exactly `size` bytes.
fn padded(mut done: Value, size: usize) -> Value {
    done["item"]["pad"] = json!("");
    let base = serde_json::to_vec(&done["item"]).expect("json").len();
    done["item"]["pad"] = json!("a".repeat(size - base));
    assert_eq!(serde_json::to_vec(&done["item"]).expect("json").len(), size);
    done
}

#[test]
fn a_call_done_item_at_the_item_cap_is_ready_and_one_byte_over_is_refused_whole() {
    let fits = padded(call_done("fc_1", "call_1", ""), Opaque::MAX);
    let stream = sse(&[added("fc_1", "call_1"), fits.clone(), completed()]);
    assert_eq!(
        play(&stream, usize::MAX),
        [
            started("call_1"),
            ready("call_1", ""),
            item(0, &fits["item"]),
            finished(Finish::Completed)
        ]
    );
    let over = padded(call_done("fc_1", "call_1", ""), Opaque::MAX + 1);
    let stream = sse(&[added("fc_1", "call_1"), over, completed()]);
    assert_eq!(play(&stream, usize::MAX), [started("call_1"), protocol()]);

    let oversized = json!({
        "type": "response.output_item.done",
        "output_index": 0,
        "item": { "type": "reasoning", "encrypted_content": "a".repeat(Opaque::MAX) },
    });
    assert_eq!(
        play(&sse(&[oversized, completed()]), usize::MAX),
        [protocol()],
    );
}

#[test]
fn a_call_done_item_is_refused_whole_once_the_round_has_no_item_left() {
    for (others, fits) in [(ROUND_ITEMS - 2, true), (ROUND_ITEMS - 1, false)] {
        let mut events = vec![added("fc_1", "call_1")];
        let mut expected = vec![started("call_1")];
        for index in 1..=u32::try_from(others).expect("small") {
            events.push(reasoning_done(index));
            expected.push(item(index, &reasoning_done(index)["item"]));
        }
        events.push(call_done("fc_1", "call_1", ""));
        events.push(completed());
        if fits {
            expected.push(ready("call_1", ""));
            expected.push(item(0, &call_done("fc_1", "call_1", "")["item"]));
            expected.push(finished(Finish::Completed));
        } else {
            expected.push(protocol());
        }
        assert_eq!(
            play(&sse(&events), usize::MAX),
            expected,
            "{others} other items"
        );
    }

    for extra in [0, 1] {
        let mut events = (0..64 + extra).map(reasoning_done).collect::<Vec<_>>();
        let mut expected = events
            .iter()
            .take(64)
            .enumerate()
            .map(|(index, done)| item(u32::try_from(index).unwrap(), &done["item"]))
            .collect::<Vec<_>>();
        events.push(completed());
        expected.push(if extra == 0 {
            finished(Finish::Completed)
        } else {
            protocol()
        });
        assert_eq!(play(&sse(&events), usize::MAX), expected);
    }
}

#[test]
fn a_call_done_item_is_refused_whole_once_it_would_pass_the_byte_budget() {
    // What the start keeps: "fc_1", "call_1" and "look".
    let started_bytes = 14;
    let call_bytes = serde_json::to_vec(&call_done("fc_1", "call_1", "")["item"])
        .expect("json")
        .len();
    let fill = ROUND_BYTES - started_bytes - call_bytes;
    for (extra, fits) in [(0, true), (1, false)] {
        let mut events = vec![added("fc_1", "call_1")];
        let mut expected = vec![started("call_1")];
        for index in 1..=5 {
            let size = fill / 5 + if index == 5 { fill % 5 + extra } else { 0 };
            let done = padded(reasoning_done(index), size);
            expected.push(item(index, &done["item"]));
            events.push(done);
        }
        events.push(call_done("fc_1", "call_1", ""));
        events.push(completed());
        if fits {
            expected.push(ready("call_1", ""));
            expected.push(item(0, &call_done("fc_1", "call_1", "")["item"]));
            expected.push(finished(Finish::Completed));
        } else {
            expected.push(protocol());
        }
        assert_eq!(play(&sse(&events), usize::MAX), expected, "{extra} over");
    }
}

/// Before and after: `cargo test --release -p kumochi-brain --lib measure_ -- --ignored
/// --nocapture`, on a quiet Rez under the lock, runs `measure_anthropic_stream`,
/// `measure_responses_stream` and `measure_claude_stream`.
#[test]
#[ignore = "a measurement, run by hand"]
fn measure_responses_stream() {
    let item = json!({"type":"message", "id":"msg_1", "role":"assistant", "content":[]});
    let delta = format!(
        "data: {}\n\n",
        json!({"type":"response.output_text.delta", "item_id":"msg_1", "output_index":0, "content_index":0, "delta":"word "})
    );
    let mut bytes =
        sse(&[json!({"type":"response.output_item.added", "output_index":0, "item":item})]);
    while bytes.len() < 1 << 20 {
        bytes.extend_from_slice(delta.as_bytes());
    }
    bytes.extend(sse(&[
        json!({"type":"response.output_item.done", "output_index":0, "item":item}),
        completed(),
    ]));
    let mut times = Vec::new();
    for _ in 0..200 {
        let started = std::time::Instant::now();
        let mut reader = Reader::default();
        let mut round = Round::default();
        let mut deltas = 0;
        for chunk in bytes.chunks(16 * 1024) {
            reader
                .feed(chunk, &mut |event| round.event(event))
                .expect("reads");
            deltas += round
                .take()
                .iter()
                .filter(|event| matches!(event, TurnEvent::TextDelta(_)))
                .count();
        }
        times.push(started.elapsed());
        assert!(deltas > 1_000);
    }
    times.sort();
    println!(
        "responses stream: {} bytes, median {:?}, p95 {:?}",
        bytes.len(),
        times[times.len() / 2],
        times[times.len() * 95 / 100]
    );
}
