use std::path::Path;

use serde_json::Value;

use super::*;

#[test]
fn a_pictured_seed_echo_fails_closed_and_oversized_output_stays_bounded() {
    let echo = br#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"look"},{"type":"image","source":{"data":"test-only-marker"}}]}}"#;
    let tool = br#"{"type":"user","message":{"content":[{"type":"tool_result","content":"{\"type\":\"image\"}"}]}}"#;
    let mut mapper = StreamMapper::default();
    assert_eq!(mapper.line(echo), Ok(Mapped::Ignored));
    mapper.refuse_picture_echo();
    assert_eq!(mapper.line(tool), Ok(Mapped::Ignored));
    let error = mapper.line(echo).unwrap_err();
    assert_eq!(error, ClaudeStreamFailure::PictureEcho);
    assert_eq!(format!("{error:?}"), "PictureEcho");
    assert_eq!(mapper.line(tool), Ok(Mapped::Ignored));
    assert_eq!(mapper.finish(), None);

    let mut framer = LineFramer::default();
    framer
        .push(&vec![b'x'; MAX_LINE + 1])
        .expect("within the stdout budget");
    assert_eq!(framer.next_line(), Err(ClaudeStreamFailure::LineTooLong));
}

const TEXT: &[u8] = include_bytes!("../../../../fixtures/claude-code/text.jsonl");
const RETRY: &[u8] = include_bytes!("../../../../fixtures/claude-code/retry.jsonl");
const TURNS: &[u8] = include_bytes!("../../../../fixtures/claude-code/turns.jsonl");
const TEXT_AROUND_TOOL: &[u8] =
    include_bytes!("../../../../fixtures/claude-code/synthetic-text-around-tool.jsonl");

/// Feeds `chunks` through one framer and one mapper, keeping everything but `Ignored`.
fn map(chunks: &[&[u8]]) -> (Result<Vec<Mapped>, ClaudeStreamFailure>, StreamMapper) {
    let mut framer = LineFramer::default();
    let mut mapper = armed();
    let mut out = Vec::new();
    let mut run = || -> Result<(), ClaudeStreamFailure> {
        for chunk in chunks {
            framer.push(chunk)?;
            while let Some(line) = framer.next_line()? {
                match mapper.line(line)? {
                    Mapped::Ignored => {}
                    other => out.push(other),
                }
            }
        }
        Ok(())
    };
    let result = run().map(|()| out);
    (result, mapper)
}

fn text(delta: &str) -> Mapped {
    Mapped::Event(TurnEvent::TextDelta(delta.to_owned()))
}

const ANSWER: Tokens = Tokens {
    input: 12,
    output: 7,
    cache_read: 4,
    cache_write: 3,
};

fn answered() -> Vec<Mapped> {
    vec![
        text("Hello from "),
        text("the fake. Caf\u{e9} \u{2713}"),
        Mapped::Closed(None),
        Mapped::End {
            usage: Some(Usage {
                whole: ANSWER,
                first_request: Some(ANSWER),
            }),
            finish: Finish::Completed,
        },
    ]
}

/// Drops the leading `Init`, checking it's there.
fn after_init(mut mapped: Vec<Mapped>) -> Vec<Mapped> {
    assert!(
        matches!(mapped.first(), Some(Mapped::Init(_))),
        "{mapped:?}"
    );
    mapped.remove(0);
    mapped
}

#[test]
fn a_recorded_answer_yields_its_text_once_then_its_usage_and_end() {
    let (out, mapper) = map(&[TEXT]);
    assert_eq!(after_init(out.expect("maps")), answered());
    assert!(!mapper.policy_broken());
}

#[test]
fn a_text_block_s_stop_closes_its_text_and_a_tool_block_s_stop_does_not() {
    let (out, _) = map(&[TEXT_AROUND_TOOL]);
    let text_events: Vec<Mapped> = out
        .expect("maps")
        .into_iter()
        .filter(|mapped| matches!(mapped, Mapped::Event(_) | Mapped::Closed(_)))
        .collect();
    assert_eq!(
        text_events,
        [
            text("I'll draw a sunset over the sea "),
            text("with a cliff in the foreground."),
            Mapped::Closed(None),
            text("The sunset drawing is on screen."),
            Mapped::Closed(None),
        ]
    );
}

#[test]
fn a_fragmented_long_line_searches_each_new_byte_once_even_after_compaction() {
    const LENGTH: usize = 64 * 1024;
    let mut framer = LineFramer::default();
    framer.push(b"head\r\nx").unwrap();
    assert_eq!(framer.next_line().unwrap(), Some(b"head".as_slice()));
    assert_eq!(framer.next_line().unwrap(), None);
    for len in 2..=LENGTH {
        framer.push(b"x").unwrap();
        assert_eq!(framer.next_line().unwrap(), None);
        assert_eq!(framer.scanned, b"head\r\n".len() + len);
    }
    assert_eq!(framer.next_line().unwrap(), None);
    assert_eq!(framer.scanned, b"head\r\n".len() + LENGTH);
    framer.push(b"\r\nnext\n").unwrap();
    assert_eq!(
        framer.next_line().unwrap(),
        Some(vec![b'x'; LENGTH].as_slice())
    );
    assert_eq!(framer.next_line().unwrap(), Some(b"next".as_slice()));
    assert_eq!(framer.next_line().unwrap(), None);
    assert_eq!(framer.scanned, b"head\r\n\r\nnext\n".len() + LENGTH);
    assert!(!framer.has_partial());
}

#[test]
fn a_retried_request_yields_one_native_turn_and_the_answer_once() {
    // Recorded with the first stream cut mid-message: Claude Code retried it and streamed only
    // the second attempt, announced by `system:api_retry`.
    let (out, mapper) = map(&[RETRY]);
    assert_eq!(after_init(out.expect("maps")), answered());
    assert!(!mapper.policy_broken());
}

#[test]
fn eight_turns_end_at_the_cap_without_breaking_the_policy() {
    let (out, mapper) = map(&[TURNS]);
    assert_eq!(
        after_init(out.expect("maps")),
        vec![Mapped::End {
            usage: Some(Usage {
                whole: Tokens {
                    input: 80,
                    output: 40,
                    cache_read: 0,
                    cache_write: 0,
                },
                first_request: Some(Tokens {
                    input: 10,
                    output: 5,
                    cache_read: 0,
                    cache_write: 0,
                }),
            }),
            finish: Finish::Failed(EngineFailure::TurnCap),
        }]
    );
    assert!(!mapper.policy_broken(), "the cap held");
}

#[test]
fn init_carries_the_start_check_facts() {
    let (out, _) = map(&[TURNS]);
    let Some(Mapped::Init(init)) = out.expect("maps").into_iter().next() else {
        panic!("init first");
    };
    assert_eq!(
        init,
        InitFacts {
            tools: vec!["mcp__kumochi__ping".to_owned()],
            mcp_servers: vec![McpServer {
                name: "kumochi".to_owned(),
                status: "connected".to_owned()
            }],
        }
    );
}

const MARKER: &str = "pictured-payload-marker";

fn user_line(content: &str) -> String {
    format!(r#"{{"type":"user","message":{{"content":{content}}}}}"#)
}

#[test]
fn a_string_in_a_selected_outer_place_is_mistyped_without_its_text_in_the_error() {
    let text = format!("\"{MARKER}\"");
    let line = user_line(&text);
    let Err(error) = serde_json::from_str::<UserLine>(&line) else {
        panic!("a string content was taken");
    };
    assert_eq!(error.classify(), serde_json::error::Category::Data);
    assert!(
        !error.to_string().contains(MARKER),
        "the string reached a user line's error"
    );
    let mut mapper = StreamMapper::default();
    mapper.refuse_picture_echo();
    assert_eq!(
        mapper.line(line.as_bytes()),
        Err(ClaudeStreamFailure::Mistyped)
    );
}

#[test]
fn a_pictured_user_message_reads_every_block_before_it_judges_an_image() {
    let rows = [
        (
            r#"[{"type":"text"},{"type":"image"}]"#,
            Err(ClaudeStreamFailure::PictureEcho),
        ),
        (
            r#"[{"type":"image"},{"type":5}]"#,
            Err(ClaudeStreamFailure::Mistyped),
        ),
        (
            r#"[{"type":"image"},{}]"#,
            Err(ClaudeStreamFailure::Mistyped),
        ),
        (
            r#"[{"type":"image"},"x"]"#,
            Err(ClaudeStreamFailure::Mistyped),
        ),
        (
            r#"[{"type":"image"},{"type":"text"]"#,
            Err(ClaudeStreamFailure::NotJson),
        ),
        (
            r#"[{"type":"image"},{"type":"\ud800"}]"#,
            Err(ClaudeStreamFailure::NotJson),
        ),
        (
            r#"[{"type":"\u0069mage"}]"#,
            Err(ClaudeStreamFailure::Mistyped),
        ),
        (r#"{"type":"image"}"#, Err(ClaudeStreamFailure::Mistyped)),
        ("null", Err(ClaudeStreamFailure::Mistyped)),
        (r#""\ud800""#, Err(ClaudeStreamFailure::NotJson)),
        ("[]", Ok(Mapped::Ignored)),
        (r#"[{"type":"text","image":true}]"#, Ok(Mapped::Ignored)),
    ];
    for (content, expected) in rows {
        let line = user_line(content);
        let mut mapper = StreamMapper::default();
        mapper.refuse_picture_echo();
        assert_eq!(mapper.line(line.as_bytes()), expected, "{content}");
    }
    let mut mapper = StreamMapper::default();
    mapper.refuse_picture_echo();
    assert_eq!(
        mapper.line(br#"{"type":"user","message":{}}"#),
        Err(ClaudeStreamFailure::Mistyped)
    );
}

#[test]
fn debug_shows_shapes_and_counts_never_stream_content() {
    const SENTINEL: &str = "zqxsentinel";
    let mut framer = LineFramer::default();
    framer
        .push(format!("{{\"type\":\"user\",\"x\":\"{SENTINEL}\"}}").as_bytes())
        .expect("push");
    let init = format!(
        r#"{{"type":"system","subtype":"init","claude_code_version":"{SENTINEL}","tools":["{SENTINEL}"],"mcp_servers":[{{"name":"{SENTINEL}","status":"{SENTINEL}"}}],"plugins":[{{"name":"{SENTINEL}","path":"{SENTINEL}"}}],"skills":["{SENTINEL}"],"slash_commands":["{SENTINEL}"],"apiKeySource":"{SENTINEL}","agents":["{SENTINEL}"],"analytics_disabled":false}}"#
    );
    let mut mapper = StreamMapper::default();
    let init = mapper.line(init.as_bytes()).expect("init");
    let text = mapper
        .line(format!(r#"{{"type":"stream_event","event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"{SENTINEL}"}}}}}}"#).as_bytes())
        .expect("text");
    let output = format!("{framer:?} {init:?} {text:?} {mapper:?}");
    let bytes: Vec<String> = SENTINEL.bytes().map(|byte| byte.to_string()).collect();
    crate::test_support::assert_no_preview(&output, SENTINEL);
    assert!(!output.contains(&bytes.join(", ")), "{output}");
    assert_eq!(
        format!("{framer:?}"),
        "LineFramer { unread: 33, charged: 33, .. }"
    );
    assert_eq!(
        format!("{init:?}"),
        "Init(InitFacts { tools: 1, mcp_servers: [McpServer { name: len=11, status: len=11 }] })"
    );

    let mut mapper = armed();
    assert_eq!(mapper.line(&delta_line("x {\"rec")), Ok(self::text("x ")));
    let output = format!("{mapper:?}");
    assert!(
        !output.contains("rec") && !output.contains("114, 101, 99"),
        "{output}"
    );
    assert!(
        output.contains("held: HeldText { len: 5, armed: true, passed: true }"),
        "{output}"
    );
    let closed = mapper.line(BLOCK_STOP).expect("a stop");
    let output = format!("{closed:?}");
    assert!(
        !output.contains("rec") && !output.contains("114, 101, 99"),
        "{output}"
    );
}

#[test]
fn every_split_point_and_crlf_map_the_same() {
    let whole = answered();
    for at in 0..=TEXT.len() {
        let (out, _) = map(&[&TEXT[..at], &TEXT[at..]]);
        assert_eq!(after_init(out.expect("maps")), whole, "split at {at}");
    }
    let crlf: Vec<u8> = TEXT
        .iter()
        .flat_map(|&byte| {
            if byte == b'\n' {
                vec![b'\r', b'\n']
            } else {
                vec![byte]
            }
        })
        .collect();
    let (out, _) = map(&[&crlf]);
    assert_eq!(after_init(out.expect("maps")), whole);
}

fn start(n: u32) -> String {
    format!(
        r#"{{"type":"stream_event","event":{{"type":"message_start","message":{{"usage":{{"input_tokens":{n}}}}}}}}}"#
    )
}

#[test]
fn a_ninth_native_request_breaks_the_policy() {
    let eight = (1..=8).fold(String::new(), |mut lines, n| {
        lines.push_str(&start(n));
        lines.push('\n');
        lines
    });
    let (out, mapper) = map(&[eight.as_bytes()]);
    assert_eq!(out.expect("maps"), vec![]);
    assert!(!mapper.policy_broken());

    let result = r#"{"type":"result","subtype":"success","usage":{}}"#;
    let nine = format!("{eight}{}\n{result}\n", start(9));
    let (out, mapper) = map(&[nine.as_bytes()]);
    assert_eq!(
        out.expect("maps"),
        vec![Mapped::End {
            usage: None,
            finish: Finish::Failed(EngineFailure::TurnCap)
        }]
    );
    assert!(mapper.policy_broken());
}

#[test]
fn the_first_request_is_counted_apart_from_the_whole_question() {
    let lines = format!(
        "{}\n{}\n{}\n{}\n{}\n",
        start(5),
        r#"{"type":"stream_event","event":{"type":"message_delta","usage":{"output_tokens":2}}}"#,
        start(9),
        r#"{"type":"stream_event","event":{"type":"message_delta","usage":{"output_tokens":4}}}"#,
        r#"{"type":"result","subtype":"success","usage":{"input_tokens":14,"output_tokens":6}}"#,
    );
    let (out, _) = map(&[lines.as_bytes()]);
    assert_eq!(
        out.expect("maps"),
        vec![Mapped::End {
            usage: Some(Usage {
                whole: Tokens {
                    input: 14,
                    output: 6,
                    ..Tokens::default()
                },
                first_request: Some(Tokens {
                    input: 5,
                    output: 2,
                    ..Tokens::default()
                }),
            }),
            finish: Finish::Completed,
        }]
    );
}

#[test]
fn results_map_their_outcome_and_end_the_question() {
    for (line, finish) in [
        (
            r#"{"type":"result","subtype":"success","is_error":false}"#,
            Finish::Completed,
        ),
        (
            r#"{"type":"result","subtype":"success","is_error":true}"#,
            Finish::Failed(EngineFailure::Provider),
        ),
        (
            r#"{"type":"result","subtype":"error_during_execution"}"#,
            Finish::Failed(EngineFailure::Provider),
        ),
        (
            r#"{"type":"result","subtype":"error_max_turns"}"#,
            Finish::Failed(EngineFailure::TurnCap),
        ),
    ] {
        let mut mapper = StreamMapper::default();
        assert_eq!(
            mapper.line(line.as_bytes()),
            Ok(Mapped::End {
                usage: None,
                finish
            }),
            "{line}"
        );
        let late = br#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"late"}}}"#;
        assert_eq!(
            mapper.line(late),
            Ok(Mapped::Ignored),
            "text after the result"
        );
        assert_eq!(
            mapper.line(line.as_bytes()),
            Ok(Mapped::Ignored),
            "a second result"
        );
        assert_eq!(mapper.finish(), None, "no second Finished");
        assert!(!mapper.policy_broken());
    }
}

#[test]
fn bad_lines_fail_and_odd_ones_are_ignored() {
    let mut mapper = StreamMapper::default();
    assert_eq!(mapper.line(b""), Ok(Mapped::Ignored));
    assert_eq!(
        mapper.line(br#"{"type":"rate_limit_event"}"#),
        Ok(Mapped::Ignored)
    );
    assert_eq!(mapper.unknown(), 1);
    assert_eq!(mapper.line(b"not json"), Err(ClaudeStreamFailure::NotJson));
    assert_eq!(
        mapper.line(b"{\"type\":\"user\",\"x\":\"\xff\"}"),
        Err(ClaudeStreamFailure::NotJson)
    );
    assert_eq!(
        mapper.line(br#"{"kind":"user"}"#),
        Err(ClaudeStreamFailure::Mistyped)
    );
    assert_eq!(
        mapper.line(br#"{"type":"result","subtype":"success","usage":{"input_tokens":"many"}}"#),
        Err(ClaudeStreamFailure::Mistyped)
    );
    assert_eq!(
        mapper
            .line(br#"{"type":"result","subtype":"success","usage":{"input_tokens":4294967296}}"#),
        Err(ClaudeStreamFailure::Mistyped)
    );
    assert_eq!(
        mapper.line(br#"{"type":"system","subtype":"init","tools":"draw"}"#),
        Err(ClaudeStreamFailure::Mistyped)
    );
    assert_eq!(
        mapper.line(br#"{"type":"system","subtype":"init","tools":[]}"#),
        Ok(Mapped::Init(InitFacts {
            tools: Vec::new(),
            mcp_servers: Vec::new(),
        })),
        "a missing field is the start check's to refuse"
    );
    for line in [
        br#"{"type":"control_response","response":{"request_id":"k-initialize"}}"#.as_slice(),
        br#"{"type":"control_response","response":{"subtype":"success"}}"#,
        br#"{"type":"control_response","response":{"subtype":"success","request_id":7}}"#,
    ] {
        assert_eq!(mapper.line(line), Err(ClaudeStreamFailure::Mistyped));
    }
}

#[test]
fn eof_without_a_result_is_truncated_once() {
    let mut framer = LineFramer::default();
    framer.push(br#"{"type":"user"}"#).expect("push");
    assert_eq!(framer.next_line(), Ok(None));
    assert!(framer.has_partial(), "cut mid-line");
    let mut mapper = StreamMapper::default();
    assert_eq!(
        mapper.finish(),
        Some(TurnEvent::Finished(Finish::Truncated))
    );
    assert_eq!(mapper.finish(), None);
}

#[test]
fn a_line_of_exactly_the_bound_passes_and_one_more_byte_fails() {
    let mut line = vec![b'a'; MAX_LINE];
    line.push(b'\n');
    let mut framer = LineFramer::default();
    framer.push(&line).expect("push");
    assert_eq!(
        framer.next_line().map(|line| line.map(<[u8]>::len)),
        Ok(Some(MAX_LINE))
    );

    let mut over = vec![b'a'; MAX_LINE + 1];
    let mut framer = LineFramer::default();
    framer.push(&over).expect("push");
    assert_eq!(
        framer.next_line(),
        Err(ClaudeStreamFailure::LineTooLong),
        "fails before its newline"
    );
    over.push(b'\n');
    let mut framer = LineFramer::default();
    framer.push(&over).expect("push");
    assert_eq!(framer.next_line(), Err(ClaudeStreamFailure::LineTooLong));
}

#[test]
fn stdout_of_exactly_the_budget_passes_and_one_more_byte_fails() {
    let line = b"{\"type\":\"user\"}\n";
    let total = usize::try_from(MAX_STDOUT).expect("fits");
    let mut framer = LineFramer::default();
    let mut lines = 0;
    let mut sent = 0;
    while sent < total {
        let chunk = &line[..line.len().min(total - sent)];
        framer.push(chunk).expect("within the budget");
        sent += chunk.len();
        while let Some(_line) = framer.next_line().expect("frames") {
            lines += 1;
        }
    }
    assert_eq!(lines, total / line.len());
    assert_eq!(framer.push(b"x"), Err(ClaudeStreamFailure::Budget));
}

fn count(held: &[u8], marker: &[u8]) -> usize {
    held.windows(marker.len())
        .filter(|at| *at == marker)
        .count()
}

#[test]
fn compaction_keeps_one_copy_of_the_unread_bytes_and_clears_what_it_vacates() {
    let marker = b"vacated-marker";
    let first = [&[b'a'; 100][..], marker, b"\n"].concat();
    // Longer than the consumed line, so the move overlaps itself.
    let partial = [&[b'b'; 200][..], marker].concat();
    let mut framer = LineFramer::default();
    framer.push(&[&first[..], &partial].concat()).expect("push");
    assert_eq!(
        framer.next_line().map(|line| line.map(<[u8]>::len)),
        Ok(Some(114))
    );
    assert_eq!(framer.next_line(), Ok(None));
    assert_eq!(
        count(framer.held(), marker),
        2,
        "the consumed line is still owned"
    );

    framer.push(b"\n").expect("push");
    let held = framer.held();
    assert_eq!(held.len(), 329, "compacted in place");
    assert_eq!(count(held, marker), 1, "only the unread copy is left");
    assert_eq!(held[215..], [0; 114]);
    assert_eq!(framer.next_line(), Ok(Some(&partial[..])));
    assert!(!framer.has_partial());
}

#[test]
fn growth_doubles_from_the_first_read_and_stops_at_a_full_line_and_one_read() {
    let mut framer = LineFramer::default();
    framer.push(&[b'a'; 1000]).expect("push");
    assert_eq!(framer.held().len(), 1000, "sized to the first read");
    framer.push(&[b'a'; 10]).expect("push");
    assert_eq!(framer.held().len(), 2000, "doubled");
    framer.push(b"\n").expect("push");
    assert_eq!(framer.held().len(), 2000, "fits");
    assert_eq!(
        framer.next_line().map(|line| line.map(<[u8]>::len)),
        Ok(Some(1010))
    );

    let mut framer = LineFramer::default();
    for chunk in vec![b'a'; MAX_LINE].chunks(CHUNK) {
        framer.push(chunk).expect("push");
        assert_eq!(framer.next_line(), Ok(None));
    }
    assert_eq!(framer.held().len(), MAX_LINE);
    let read = [&b"\n"[..], &vec![b'b'; CHUNK - 1]].concat();
    framer.push(&read).expect("push");
    assert_eq!(
        framer.held().len(),
        MAX_LINE + CHUNK,
        "the bound, not double"
    );
    assert_eq!(
        framer.next_line().map(|line| line.map(<[u8]>::len)),
        Ok(Some(MAX_LINE))
    );
    assert_eq!(framer.next_line(), Ok(None));
    assert!(framer.has_partial());

    let mut framer = LineFramer::default();
    for chunk in vec![b'a'; MAX_LINE].chunks(CHUNK) {
        framer.push(chunk).expect("push");
        assert_eq!(framer.next_line(), Ok(None));
    }
    framer.push(b"a").expect("push");
    assert_eq!(framer.next_line(), Err(ClaudeStreamFailure::LineTooLong));
}

#[test]
fn ordinary_text_maps_the_same_and_holds_no_more_than_double_its_longest_need() {
    let read = 512;
    let longest = TEXT.split(|&byte| byte == b'\n').map(<[u8]>::len).max();
    let need = longest.expect("lines") + 1 + read;
    let mut framer = LineFramer::default();
    let mut mapper = armed();
    let mut out = Vec::new();
    for chunk in TEXT.chunks(read) {
        framer.push(chunk).expect("within the budget");
        while let Some(line) = framer.next_line().expect("frames") {
            match mapper.line(line).expect("maps") {
                Mapped::Ignored => {}
                other => out.push(other),
            }
        }
    }
    assert_eq!(Ok(out), map(&[TEXT]).0);
    assert!(framer.held().len() <= 2 * need, "{}", framer.held().len());
}

#[test]
fn a_pictured_echo_of_exactly_the_line_bound_fails_closed_and_one_more_byte_is_too_long() {
    let head = br#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"look"},{"type":"image","source":{"data":""#;
    let tail = br#""}}]}}"#;
    let echo = |len: usize| {
        let pad = vec![b'A'; len - head.len() - tail.len()];
        [&head[..], &pad, tail, b"\n"].concat()
    };
    let mut framer = LineFramer::default();
    let mut mapper = StreamMapper::default();
    mapper.refuse_picture_echo();
    let tool = br#"{"type":"user","message":{"content":[{"type":"tool_result","content":"x"}]}}"#;
    framer.push(tool).expect("push");
    framer.push(b"\n").expect("push");
    let mut seen = Vec::new();
    for chunk in echo(MAX_LINE).chunks(CHUNK) {
        framer.push(chunk).expect("push");
        while let Some(line) = framer.next_line().expect("frames") {
            seen.push((line.len(), mapper.line(line)));
        }
    }
    assert_eq!(
        seen,
        [
            (tool.len(), Ok(Mapped::Ignored)),
            (MAX_LINE, Err(ClaudeStreamFailure::PictureEcho))
        ]
    );
    assert!(framer.held().len() <= MAX_LINE + CHUNK);

    let mut framer = LineFramer::default();
    let mut result = Ok(None);
    for chunk in echo(MAX_LINE + 1).chunks(CHUNK) {
        framer.push(chunk).expect("push");
        result = framer.next_line().map(|line| line.map(<[u8]>::len));
        if result.is_err() {
            break;
        }
    }
    assert_eq!(result, Err(ClaudeStreamFailure::LineTooLong));
}

/// Why `text` can't sit in a committed recording: an absolute path in Windows, UNC or POSIX
/// spelling, `Users\`, or a UUID other than the all-zero placeholder. Checked on decoded JSON
/// strings, so escaped spellings count too.
fn leak(text: &str) -> Option<&'static str> {
    let bytes = text.as_bytes();
    for at in 0..bytes.len() {
        let rest = &bytes[at..];
        let before = at.checked_sub(1).map(|i| bytes[i]);
        let starts_token = before.is_none_or(|byte| !byte.is_ascii_alphanumeric());
        if starts_token
            && rest.len() >= 3
            && rest[0].is_ascii_alphabetic()
            && rest[1] == b':'
            && matches!(rest[2], b'\\' | b'/')
        {
            return Some("drive path");
        }
        if rest.starts_with(br"\\") {
            return Some("UNC path");
        }
        if rest.first() == Some(&b'/')
            && before.is_none_or(|byte| byte.is_ascii_whitespace() || b"\"'=(,".contains(&byte))
            && rest.get(1).is_some_and(|byte| !byte.is_ascii_whitespace())
        {
            return Some("rooted path");
        }
        if rest.starts_with(br"Users\") {
            return Some("Users\\");
        }
        let uuid = rest.get(..36).is_some_and(|window| {
            window.iter().enumerate().all(|(i, &byte)| match i {
                8 | 13 | 18 | 23 => byte == b'-',
                _ => byte.is_ascii_hexdigit(),
            })
        });
        if uuid && &rest[..36] != b"00000000-0000-0000-0000-000000000000" {
            return Some("UUID");
        }
    }
    None
}

/// Every string in `value`, object keys included.
fn strings<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => out.push(text),
        Value::Array(items) => items.iter().for_each(|item| strings(item, out)),
        Value::Object(fields) => {
            for (key, item) in fields {
                out.push(key);
                strings(item, out);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// The first leak in a JSON line's decoded strings.
fn line_leak(line: &str) -> Option<&'static str> {
    let value: Value = serde_json::from_str(line).expect("a JSON line");
    let mut found = Vec::new();
    strings(&value, &mut found);
    found.into_iter().find_map(leak)
}

#[test]
fn the_leak_check_catches_paths_and_uuids_in_any_spelling() {
    for bad in [
        r#"{"cwd":"C:\\dev\\x"}"#,
        r#"{"cwd":"see c:/dev/x"}"#,
        r#"{"cwd":"C\u003a\\dev"}"#,
        r#"{"share":"\\\\server\\share"}"#,
        r#"{"home":"/home/example/private"}"#,
        r#"{"home":"\u002fhome\u002fexample"}"#,
        r#"{"args":["--config", "/etc/x"]}"#,
        r#"{"note":"run in /tmp now"}"#,
        r#"{"home":"/é/private"}"#,
        r#"{"home":"\u002f\u00e9\u002fprivate"}"#,
        r#"{"share":"//server/share"}"#,
        r#"{"share":"\u002f\u002fserver\u002fshare"}"#,
        r#"{"x":"Users\\someone"}"#,
        r#"{"session_id":"0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0"}"#,
        r#"{"0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0":1}"#,
    ] {
        assert!(line_leak(bad).is_some(), "{bad}");
    }
    for fine in [
        r#"{"cwd":"<path>","path":"builtin"}"#,
        r#"{"session_id":"00000000-0000-0000-0000-000000000000"}"#,
        r#"{"url":"https://example.invalid/a/b","ratio":"1:2","pair":"a/b"}"#,
        r#"{"kind":"stdio","count":3}"#,
    ] {
        assert_eq!(line_leak(fine), None, "{fine}");
    }
}

#[test]
fn the_recorded_fixtures_hold_no_absolute_path_or_real_uuid() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/claude-code");
    let mut files = 0;
    for entry in std::fs::read_dir(&dir).expect("fixtures") {
        let path = entry.expect("entry").path();
        let text = std::fs::read_to_string(&path).expect("UTF-8 recording");
        files += 1;
        for (number, line) in text
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.is_empty())
        {
            assert_eq!(
                line_leak(line),
                None,
                "{} line {}",
                path.display(),
                number + 1
            );
        }
    }
    assert_eq!(files, 6);
}

/// The recorded text answer with its two text deltas repeated until the stream passes 1 MiB.
/// The same bytes feed `agent-spike`'s parser for the before number. Its text has no brace or
/// backtick, so the measurement also runs a copy whose every delta has both.
fn one_mib_stream() -> Vec<u8> {
    let lines: Vec<&[u8]> = TEXT
        .split(|&byte| byte == b'\n')
        .filter(|l| !l.is_empty())
        .collect();
    let mut out = Vec::new();
    for line in &lines[..4] {
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    while out.len() < 1 << 20 {
        for line in &lines[4..6] {
            out.extend_from_slice(line);
            out.push(b'\n');
        }
    }
    for line in &lines[6..] {
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    out
}

/// Before and after for the PR: `cargo test --release -p kumochi-brain --lib measure_claude_stream
/// -- --ignored --nocapture` on a quiet Rez under the lock.
#[test]
#[ignore = "a measurement, run by hand"]
fn measure_claude_stream() {
    let text = one_mib_stream();
    let braces = String::from_utf8(text.clone())
        .expect("UTF-8")
        .replace("Hello from ", "if x { `y` } ")
        .into_bytes();
    for (name, bytes) in [("text", text), ("braces", braces)] {
        measure(name, &bytes);
    }
}

fn measure(name: &str, bytes: &[u8]) {
    let mut times = Vec::new();
    for _ in 0..200 {
        let started = std::time::Instant::now();
        let mut framer = LineFramer::default();
        let mut mapper = armed();
        let mut deltas = 0_u32;
        for chunk in bytes.chunks(64 * 1024) {
            framer.push(chunk).expect("within the budget");
            while let Some(line) = framer.next_line().expect("frames") {
                if let Mapped::Event(TurnEvent::TextDelta(_)) = mapper.line(line).expect("maps") {
                    deltas += 1;
                }
            }
        }
        times.push(started.elapsed());
        assert!(deltas > 1_000);
    }
    times.sort();
    println!(
        "claude stream {name}: {} bytes, median {:?}, p95 {:?}",
        bytes.len(),
        times[times.len() / 2],
        times[times.len() * 95 / 100]
    );
}

const RECORDS_AS_TEXT: &[u8] =
    include_bytes!("../../../../fixtures/claude-code/records-as-text.jsonl");

/// How a question that wrote records out ends.
fn written_out() -> Finish {
    Finish::Failed(EngineFailure::Claude(ErrorKey::ClaudeCodeDrawAsText.into()))
}

/// The end that comes when nothing before the records is left to show.
fn ended() -> Mapped {
    Mapped::End {
        usage: None,
        finish: written_out(),
    }
}

/// The text before the records and the end, from the line that completed the opener.
fn last(before: &str) -> Mapped {
    Mapped::Last {
        event: TurnEvent::TextDelta(before.to_owned()),
        finish: written_out(),
    }
}

/// A mapper for a launch that offers tools.
fn armed() -> StreamMapper {
    let mut mapper = StreamMapper::default();
    mapper.refuse_written_records();
    mapper
}

/// The text an answer shows and how it ends, whichever deltas carried it.
fn shown(mapped: &[Mapped]) -> (String, Option<&Finish>) {
    let mut text = String::new();
    let mut end = None;
    for item in mapped {
        assert_eq!(end, None, "nothing after the end: {mapped:?}");
        match item {
            Mapped::Event(TurnEvent::TextDelta(delta)) => text.push_str(delta),
            Mapped::Last {
                event: TurnEvent::TextDelta(delta),
                finish,
            } => {
                text.push_str(delta);
                end = Some(finish);
            }
            Mapped::End { finish, .. } => end = Some(finish),
            other => panic!("unexpected {other:?}"),
        }
    }
    (text, end)
}

/// [`RECORDS_AS_TEXT`] with its text deltas replaced by one delta per text.
fn with_texts(texts: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut replaced = false;
    for line in RECORDS_AS_TEXT.split(|&byte| byte == b'\n') {
        let delta = serde_json::from_slice::<Value>(line)
            .is_ok_and(|value| value["event"]["delta"]["type"] == "text_delta");
        if !delta {
            out.extend_from_slice(line);
            out.push(b'\n');
        } else if !std::mem::replace(&mut replaced, true) {
            for text in texts {
                out.extend_from_slice(&delta_line(text));
                out.push(b'\n');
            }
        }
    }
    out
}

fn delta_line(text: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "type": "stream_event",
        "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}},
    }))
    .expect("JSON")
}

const BLOCK_STOP: &[u8] =
    br#"{"type":"stream_event","event":{"type":"content_block_stop","index":0}}"#;

#[test]
fn records_written_as_text_end_the_question_before_any_of_them_is_passed_on() {
    let whole = vec![text("I'll draw the sunset.\n\n"), ended()];
    let (out, mapper) = map(&[RECORDS_AS_TEXT]);
    assert_eq!(after_init(out.expect("maps")), whole);
    assert!(!mapper.policy_broken());
    for at in 0..=RECORDS_AS_TEXT.len() {
        let (out, _) = map(&[&RECORDS_AS_TEXT[..at], &RECORDS_AS_TEXT[at..]]);
        assert_eq!(after_init(out.expect("maps")), whole, "split at {at}");
    }
}

#[test]
fn an_opener_split_across_deltas_anywhere_shows_only_the_text_before_it() {
    let before = "Caf\u{e9} \u{2713} \u{96f2} ";
    let openers = [
        "{\"records\"",
        "```{\"records\"",
        "```\n{\"records\"",
        "```json\n{\n  \"records\"",
        "``` \t{        \"records\"",
    ];
    for opener in openers {
        let whole = format!("{before}{opener}:[{{\"begin\":{{}}}}]}}\n```");
        let chars: Vec<String> = whole.chars().map(String::from).collect();
        let one_per_char: Vec<&str> = chars.iter().map(String::as_str).collect();
        let splits = whole
            .char_indices()
            .map(|(at, _)| at)
            .chain([whole.len()])
            .map(|at| vec![&whole[..at], &whole[at..]]);
        for texts in splits.chain([one_per_char]) {
            let (out, _) = map(&[&with_texts(&texts)]);
            let out = after_init(out.expect("maps"));
            assert_eq!(
                shown(&out),
                (before.to_owned(), Some(&written_out())),
                "{texts:?}"
            );
        }
    }
}

#[test]
fn a_fenced_envelope_is_caught_with_or_without_json() {
    let cases: [(&[&str], &[Mapped]); 3] = [
        (
            &[
                "Here it is:\n```js",
                "on\n{\"records\":[{\"begin\":{}}]}\n```",
                " Done.",
            ],
            &[text("Here it is:\n"), ended()],
        ),
        (&["Sure.\n```\n{\"records\":[]}\n```"], &[last("Sure.\n")]),
        (
            &["Sure. ``` {", "\n    \"records\": []}"],
            &[text("Sure. "), ended()],
        ),
    ];
    for (texts, expected) in cases {
        let (out, _) = map(&[&with_texts(texts)]);
        assert_eq!(after_init(out.expect("maps")), expected, "{texts:?}");
    }
}

#[test]
fn a_reply_that_mentions_records_passes_through_whole() {
    let texts = [
        "The records show three {items}. Use ",
        "`code` and ```rust\nfn x() {}\n```",
        " plus {\"recorded\": true}, { \"name\": 1 } and\n```",
    ];
    let (out, _) = map(&[&with_texts(&texts)]);
    assert_eq!(
        after_init(out.expect("maps")),
        [
            text(texts[0]),
            text("`code` and ```rust\nfn x() {}\n"),
            text("``` plus {\"recorded\": true}, { \"name\": 1 } and\n"),
            Mapped::Closed(Some(TurnEvent::TextDelta("```".to_owned()))),
            Mapped::End {
                usage: Some(Usage {
                    whole: ANSWER,
                    first_request: Some(ANSWER),
                }),
                finish: Finish::Completed,
            },
        ]
    );
}

#[test]
fn a_launch_without_tools_passes_written_records_through() {
    let quoted = "Sure.\n{\"records\":[";
    let mut mapper = StreamMapper::default();
    assert_eq!(mapper.line(&delta_line(quoted)), Ok(text(quoted)));
}

#[test]
fn at_most_the_longest_opener_prefix_is_held_and_a_stop_stays_final() {
    let longest = "```json\n\n{        \"records";
    assert_eq!(longest.len(), MAX_HELD_TEXT);
    let mut mapper = armed();
    assert_eq!(mapper.line(&delta_line(longest)), Ok(Mapped::Ignored));
    assert_eq!(
        mapper.line(BLOCK_STOP),
        Ok(Mapped::Closed(Some(TurnEvent::TextDelta(
            longest.to_owned()
        ))))
    );
    assert_eq!(mapper.line(BLOCK_STOP), Ok(Mapped::Ignored));
    let wider = "{         \"records\"";
    assert_eq!(mapper.line(&delta_line(wider)), Ok(text(wider)));
    for fence in ["```   ", "```json\n\n\n"] {
        let delta = format!("{fence}{{\"rec");
        assert_eq!(mapper.line(&delta_line(&delta)), Ok(text(fence)));
        assert_eq!(
            mapper.line(BLOCK_STOP),
            Ok(Mapped::Closed(Some(TurnEvent::TextDelta(
                "{\"rec".to_owned()
            ))))
        );
    }
    assert_eq!(mapper.line(&delta_line("{\"records\"")), Ok(ended()));
    assert_eq!(mapper.line(&delta_line("more")), Ok(Mapped::Ignored));
    assert_eq!(mapper.finish(), None);
}

#[test]
fn the_text_before_an_opener_and_the_end_come_from_one_line() {
    let mut mapper = armed();
    assert_eq!(
        mapper.line(&delta_line("Sure.\n{\"records\":[")),
        Ok(last("Sure.\n"))
    );
    let success = br#"{"type":"result","subtype":"success","is_error":false}"#;
    assert_eq!(mapper.line(success), Ok(Mapped::Ignored));
    assert_eq!(mapper.finish(), None);
}
