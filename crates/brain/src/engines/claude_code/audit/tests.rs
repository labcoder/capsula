use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::super::stream::{ControlResponse, LineFramer, Mapped, StreamMapper};
use super::*;

const TURNS: &[u8] = include_bytes!("../../../../fixtures/claude-code/turns.jsonl");

/// An edit to the recorded init.
type Edit = fn(&mut Value);

fn tools() -> BTreeSet<String> {
    ["mcp__kumochi__ping".to_owned()].into()
}

/// P0's recorded `system:init`, with `edit` applied, through C6's framer and mapper.
fn init(edit: impl FnOnce(&mut Value)) -> InitFacts {
    let mut line = std::str::from_utf8(TURNS)
        .expect("utf-8")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("json"))
        .find(|line| line["type"] == "system" && line["subtype"] == "init")
        .expect("the fixture's init");
    edit(&mut line);
    let mut framer = LineFramer::default();
    framer
        .push(format!("{line}\n").as_bytes())
        .expect("under budget");
    let line = framer.next_line().expect("a line").expect("complete");
    match StreamMapper::default().line(line).expect("maps") {
        Mapped::Init(facts) => facts,
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_recorded_init_starts() {
    assert!(started(&init(|_| {}), &tools()));
}

#[test]
fn whatever_else_init_reports_never_refuses_a_start() {
    let changed = init(|line| {
        line["claude_code_version"] = json!("9.9.999");
        line["agents"] = json!(["claude", "an-agent-a-later-version-adds"]);
        line["plugins"] = json!([{"name": "a-later-plugin", "path": "elsewhere"}]);
        line["skills"] = json!(["a-skill"]);
        line["slash_commands"] = json!(["a-command"]);
        line["apiKeySource"] = json!("none");
        line["analytics_disabled"] = json!(false);
    });
    assert!(started(&changed, &tools()));
}

#[test]
fn a_server_that_isnt_connected_or_a_missing_tool_refuses_the_start() {
    let cases: [(&str, Edit); 6] = [
        ("failed", |line| {
            line["mcp_servers"][0]["status"] = json!("failed");
        }),
        ("pending", |line| {
            line["mcp_servers"][0]["status"] = json!("pending");
        }),
        ("another server", |line| {
            line["mcp_servers"][0]["name"] = json!("other");
        }),
        ("no server", |line| line["mcp_servers"] = json!([])),
        ("no tool", |line| line["tools"] = json!([])),
        ("another tool", |line| {
            line["tools"] = json!(["mcp__kumochi__see"]);
        }),
    ];
    for (case, edit) in cases {
        assert!(!started(&init(edit), &tools()), "{case}");
    }
}

#[test]
fn every_allowed_tool_must_be_listed() {
    let wider: BTreeSet<String> = ["mcp__kumochi__ping", "mcp__kumochi__see"]
        .map(String::from)
        .into();
    assert!(!started(&init(|_| {}), &wider));
    assert!(
        !started(&init(|_| {}), &BTreeSet::new()),
        "a tool the launch doesn't allow"
    );
}

#[test]
fn init_must_list_exactly_the_allowed_tools_and_only_connected_kumochi_entries() {
    let cases: [(&str, Edit); 9] = [
        ("a failed duplicate of kumochi", |line| {
            line["mcp_servers"]
                .as_array_mut()
                .expect("servers")
                .push(json!({"name": "kumochi", "status": "failed"}));
        }),
        ("Kumochi", |line| {
            line["mcp_servers"][0]["name"] = json!("Kumochi");
        }),
        ("a trailing space", |line| {
            line["mcp_servers"][0]["name"] = json!("kumochi ");
        }),
        ("a built-in tool", |line| {
            line["tools"]
                .as_array_mut()
                .expect("tools")
                .push(json!("Bash"));
        }),
        ("an unknown kumochi tool", |line| {
            line["tools"]
                .as_array_mut()
                .expect("tools")
                .push(json!("mcp__kumochi__see"));
        }),
        ("another server's tool", |line| {
            line["tools"]
                .as_array_mut()
                .expect("tools")
                .push(json!("mcp__other__ping"));
        }),
        ("no tools", |line| {
            line.as_object_mut().expect("init").remove("tools");
        }),
        ("no servers", |line| {
            line.as_object_mut().expect("init").remove("mcp_servers");
        }),
        ("a server without its status", |line| {
            line["mcp_servers"][0]
                .as_object_mut()
                .expect("server")
                .remove("status");
        }),
    ];
    for (case, edit) in cases {
        assert!(!started(&init(edit), &tools()), "{case}");
    }
    let another_server = init(|line| {
        line["mcp_servers"]
            .as_array_mut()
            .expect("servers")
            .push(json!({"name": "other", "status": "failed"}));
    });
    assert!(
        started(&another_server, &tools()),
        "another server is its own"
    );
}

/// One `control_response` line, through C6's mapper.
fn control(line: &Value) -> ControlResponse {
    match StreamMapper::default()
        .line(line.to_string().as_bytes())
        .expect("maps")
    {
        Mapped::Control(response) => response,
        other => panic!("{other:?}"),
    }
}

fn answer(id: &str, servers: &Value) -> ControlResponse {
    control(&json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": id, "response": {"mcpServers": servers}},
    }))
}

fn initialized() -> ControlResponse {
    control(&json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": "k-initialize",
            "response": {"account": {"email": "someone@example.com"}, "commands": []},
        },
    }))
}

fn kumochi(status: &str) -> Value {
    json!([{"name": "kumochi", "status": status}])
}

#[test]
fn the_wait_is_ready_once_both_answered_and_kumochi_connected_in_either_order() {
    let mut wait = ServerWait::default();
    assert_eq!(wait.answer(&initialized()), Some(Waiting::Answer));
    assert_eq!(
        wait.answer(&answer("k-mcp-status", &kumochi("connected"))),
        Some(Waiting::Ready)
    );
    let mut wait = ServerWait::default();
    assert_eq!(
        wait.answer(&answer("k-mcp-status", &kumochi("connected"))),
        Some(Waiting::Answer)
    );
    assert_eq!(wait.answer(&initialized()), Some(Waiting::Ready));
}

#[test]
fn a_pending_server_is_asked_again_with_a_fresh_id_and_only_its_answer_counts() {
    let mut wait = ServerWait::default();
    assert_eq!(wait.answer(&initialized()), Some(Waiting::Answer));
    let Some(Waiting::AskAgain(line)) = wait.answer(&answer("k-mcp-status", &kumochi("pending")))
    else {
        panic!("asked again");
    };
    assert_eq!(
        line,
        b"{\"type\":\"control_request\",\"request_id\":\"k-mcp-status-1\",\"request\":{\"subtype\":\"mcp_status\"}}\n"
    );
    assert!(matches!(
        wait.answer(&answer("k-mcp-status-1", &kumochi("pending"))),
        Some(Waiting::AskAgain(_))
    ));
    assert_eq!(
        wait.answer(&answer("k-mcp-status-1", &kumochi("connected"))),
        None,
        "an answer to an earlier ask"
    );
    let mut wait = ServerWait::default();
    wait.answer(&answer("k-mcp-status", &kumochi("pending")));
    wait.answer(&initialized());
    assert_eq!(
        wait.answer(&answer("k-mcp-status-1", &kumochi("connected"))),
        Some(Waiting::Ready)
    );
}

#[test]
fn an_error_a_failed_or_missing_server_or_a_repeat_ends_the_wait() {
    let error = control(&json!({
        "type": "control_response",
        "response": {"subtype": "error", "request_id": "k-initialize", "error": "no"},
    }));
    for (case, response) in [
        ("an error", error),
        ("failed", answer("k-mcp-status", &kumochi("failed"))),
        ("no kumochi", answer("k-mcp-status", &json!([]))),
        (
            "Kumochi",
            answer(
                "k-mcp-status",
                &json!([{"name": "Kumochi", "status": "connected"}]),
            ),
        ),
        (
            "a failed duplicate",
            answer(
                "k-mcp-status",
                &json!([{"name": "kumochi", "status": "connected"}, {"name": "kumochi", "status": "failed"}]),
            ),
        ),
        ("an unknown id", answer("k-other", &kumochi("connected"))),
    ] {
        assert_eq!(ServerWait::default().answer(&response), None, "{case}");
    }
    let mut wait = ServerWait::default();
    wait.answer(&initialized());
    assert_eq!(wait.answer(&initialized()), None, "a repeat");
}

#[test]
fn a_control_answer_keeps_no_account_text() {
    let debug = format!("{:?}", initialized());
    assert!(!debug.contains("someone"), "{debug}");
}

#[test]
fn the_gate_starts_pending_and_failure_is_final() {
    let gate = AuditGate::new();
    let listener = gate.clone();
    assert!(!listener.may_call(), "pending");
    gate.pass();
    assert!(listener.may_call(), "passed");
    gate.fail();
    assert!(!listener.may_call(), "revoked");
    gate.pass();
    assert!(!listener.may_call(), "a pass after failure loses");
    let early = AuditGate::new();
    early.fail();
    early.pass();
    assert!(!early.may_call(), "a pass that lost the race to a failure");
    assert_eq!(format!("{early:?}"), "AuditGate(\"Failed\")");
}
