use super::*;
use crate::threads::MainHistoryInvalidation::{CommittedClear, UnconfirmedClear};
use kumochi_protocol::message::{
    DataToBrain, DataToShell, HeldScreen, HistoryFailure, PageOf, ThreadKind, ThreadRow,
};

const MAIN: ThreadId = ThreadId(2);
const DAY_MS: i64 = 86_400_000;

fn open() -> Threads {
    let (_, mut chat) = Threads::bounded_pair();
    chat.connected();
    chat.show_for(Some(MAIN));
    chat
}

fn request(threads: &mut Threads) -> (u32, PageOf) {
    let mut history = None;
    for message in threads.requests() {
        let DataToBrain::PageRequest { request, page } = message else {
            panic!("only thread and event reads in this fixture");
        };
        if matches!(page, PageOf::Threads { .. }) {
            threads.apply(DataToShell::ThreadList {
                request,
                threads: vec![ThreadRow {
                    id: MAIN,
                    title: String::new(),
                    updated_ms: 0,
                    kind: ThreadKind::Main,
                    choice: None,
                    task: None,
                }],
                next: None,
            });
        } else {
            assert_eq!(history.replace((request, page)), None);
        }
    }
    history.expect("one outstanding history request")
}

fn event(id: u64, bytes: usize) -> PageEvent {
    PageEvent {
        id: EventId(id),
        created_ms: DAY_MS,
        run: None,
        kind: PageEventKind::User,
        text: "x".repeat(bytes),
        cut: false,
    }
}

fn events(ids: std::ops::RangeInclusive<u64>) -> Vec<PageEvent> {
    ids.rev().map(|id| event(id, 1)).collect()
}

fn page(threads: &mut Threads, request: u32, events: Vec<PageEvent>, next: Option<u64>) {
    threads.apply(DataToShell::Page {
        request,
        thread: MAIN,
        events,
        next: next.map(EventId),
    });
}

fn update(chat: &mut ChatRows, threads: &Threads) {
    assert_eq!(
        chat.update(threads, RunPreview::default(), day, |_| MineFacts::default(
        )),
        None
    );
}

fn day(ms: i64) -> Day {
    Day(ms.div_euclid(DAY_MS))
}

fn keys(chat: &ChatRows) -> Vec<RowKey> {
    chat.rows().iter().map(|(key, _)| *key).collect()
}

fn message_keys(chat: &ChatRows) -> Vec<EventId> {
    keys(chat)
        .into_iter()
        .filter_map(|key| match key {
            RowKey::Event(event) => Some(event),
            _ => None,
        })
        .collect()
}

fn anchor(event: u64) -> HistoryAnchor {
    HistoryAnchor {
        event: EventId(event),
        offset: 16.0,
    }
}

#[test]
fn row_limit_evicts_either_edge_and_latest_rereads_the_real_tail() {
    let mut threads = open();
    let mut chat = ChatRows::default();
    for start in [202, 152, 102, 52] {
        let (id, read) = request(&mut threads);
        assert_eq!(
            read,
            PageOf::Events {
                thread: MAIN,
                before: (start != 202).then_some(EventId(start + 50)),
            }
        );
        page(&mut threads, id, events(start..=start + 49), Some(start));
        if start != 52 {
            threads.older_events();
        }
    }
    update(&mut chat, &threads);
    assert_eq!(chat.rows().len(), 201);
    assert_eq!(
        message_keys(&chat),
        (52..=251).map(EventId).collect::<Vec<_>>()
    );
    let reading = Reading::At(anchor(150));
    assert_eq!(threads.chat_tail(), Tail::Newest);
    assert!(threads.chat_tail().follows(Reading::Following));
    assert!(!threads.chat_tail().follows(reading));

    assert!(threads.chat_scrolled(reading, HistoryEdge::Older));
    let (id, _) = request(&mut threads);
    page(&mut threads, id, events(51..=51), Some(51));
    update(&mut chat, &threads);
    assert_eq!(
        message_keys(&chat),
        (51..=250).map(EventId).collect::<Vec<_>>()
    );
    assert_eq!(threads.history_anchor(anchor(251)), None);
    assert_eq!(threads.history_anchor(anchor(150)), Some(anchor(150)));
    assert_eq!(threads.chat_tail(), Tail::Evicted);
    assert!(!threads.chat_tail().follows(Reading::Following));

    assert!(threads.chat_scrolled(reading, HistoryEdge::Newer));
    let (id, read) = request(&mut threads);
    assert_eq!(
        read,
        PageOf::EventsAfter {
            thread: MAIN,
            after: EventId(250)
        }
    );
    page(&mut threads, id, events(251..=251), None);
    update(&mut chat, &threads);
    assert_eq!(
        message_keys(&chat),
        (52..=251).map(EventId).collect::<Vec<_>>()
    );
    assert_eq!(threads.history_anchor(anchor(51)), None);
    assert!(!threads.chat_tail().follows(reading));

    assert!(!threads.chat_scrolled(Reading::At(anchor(52)), HistoryEdge::Newer));
    threads.run_state(MAIN);
    let (id, _) = request(&mut threads);
    page(&mut threads, id, events(252..=252), None);
    update(&mut chat, &threads);
    assert_eq!(
        message_keys(&chat),
        (52..=251).map(EventId).collect::<Vec<_>>()
    );
    assert_eq!(threads.chat_tail(), Tail::Evicted);

    assert!(threads.chat_scrolled(reading, HistoryEdge::Older));
    let (id, _) = request(&mut threads);
    page(&mut threads, id, events(51..=51), Some(51));
    assert_eq!(threads.chat_tail(), Tail::Evicted);
    assert!(threads.chat_scrolled(reading, HistoryEdge::Older));
    let (stale, _) = request(&mut threads);
    threads.latest_chat();
    let (id, read) = request(&mut threads);
    assert_eq!(
        read,
        PageOf::Events {
            thread: MAIN,
            before: None
        }
    );
    assert!(!threads.chat_scrolled(Reading::Following, HistoryEdge::Inside));
    page(&mut threads, id, events(203..=252), Some(203));
    page(&mut threads, stale, events(1..=50), Some(1));
    update(&mut chat, &threads);
    assert_eq!(
        message_keys(&chat),
        (203..=252).map(EventId).collect::<Vec<_>>()
    );
    assert_eq!(threads.history_anchor(anchor(150)), None);
    assert_eq!(threads.chat_tail(), Tail::Newest);
    assert!(threads.chat_tail().follows(Reading::Following));
    threads.run_state(MAIN);
    let (id, _) = request(&mut threads);
    page(&mut threads, id, events(253..=302), Some(253));
    update(&mut chat, &threads);
    assert_eq!(
        message_keys(&chat),
        (253..=302).map(EventId).collect::<Vec<_>>()
    );
}

#[test]
fn byte_limit_keeps_exactly_128_kib_and_one_more_byte_evicts_the_opposite_row() {
    let mut threads = open();
    let mut chat = ChatRows::default();
    for input in [
        vec![event(7, 1), event(6, 25_999)],
        vec![event(5, 26_000)],
        vec![event(4, 26_000)],
        vec![event(3, 26_000)],
        vec![event(2, 27_072)],
    ] {
        let (id, _) = request(&mut threads);
        let cursor = input.last().unwrap().id.0;
        page(&mut threads, id, input, Some(cursor));
        threads.older_events();
    }
    update(&mut chat, &threads);
    assert_eq!(
        threads
            .events
            .iter()
            .map(|event| event.text.len())
            .sum::<usize>(),
        131_072
    );
    assert_eq!(message_keys(&chat), [2, 3, 4, 5, 6, 7].map(EventId));

    let (id, _) = request(&mut threads);
    page(&mut threads, id, vec![event(1, 1)], None);
    update(&mut chat, &threads);
    assert_eq!(
        threads
            .events
            .iter()
            .map(|event| event.text.len())
            .sum::<usize>(),
        131_072
    );
    assert_eq!(message_keys(&chat), [1, 2, 3, 4, 5, 6].map(EventId));
    assert_eq!(threads.chat_tail(), Tail::Evicted);
    assert_eq!(chat.rows().len(), 7);
}

#[test]
fn a_day_spans_pages_but_an_old_index_cannot_span_mappings() {
    let mut threads = open();
    let mut chat = ChatRows::default();
    let (id, _) = request(&mut threads);
    page(&mut threads, id, events(3..=4), Some(3));
    update(&mut chat, &threads);
    assert_eq!(
        keys(&chat),
        [
            RowKey::Day(Day(1)),
            RowKey::Event(EventId(3)),
            RowKey::Event(EventId(4))
        ]
    );
    let old = chat.mapping();
    let revision = threads.history_revision();
    assert_eq!(
        chat.measured_anchor(&threads, old, 1, 16.0),
        Some(anchor(3))
    );
    assert_eq!(
        chat.measured_anchor(&threads, old, 0, 16.0),
        Some(HistoryAnchor {
            event: EventId(3),
            offset: 0.0
        })
    );

    threads.older_events();
    let (id, _) = request(&mut threads);
    page(
        &mut threads,
        id,
        vec![
            event(2, 1),
            PageEvent {
                created_ms: -1,
                ..event(1, 1)
            },
        ],
        None,
    );
    update(&mut chat, &threads);
    assert_eq!(threads.history_revision(), revision);
    assert_eq!(chat.mapping(), Mapping(old.0 + 1));
    assert_eq!(
        keys(&chat),
        [
            RowKey::Day(Day(-1)),
            RowKey::Event(EventId(1)),
            RowKey::Day(Day(1)),
            RowKey::Event(EventId(2)),
            RowKey::Event(EventId(3)),
            RowKey::Event(EventId(4)),
        ]
    );
    assert_eq!(chat.measured_anchor(&threads, old, 1, 16.0), None);
    assert_eq!(
        chat.measured_anchor(&threads, chat.mapping(), 4, 16.0),
        Some(anchor(3))
    );
}

#[test]
fn loading_failure_retry_empty_and_unavailable_are_distinct() {
    let mut threads = open();
    let mut chat = ChatRows::default();
    update(&mut chat, &threads);
    assert_eq!(threads.chat_tail(), Tail::Unknown);
    assert!(!threads.chat_tail().follows(Reading::Following));
    assert_eq!(
        chat.rows(),
        [(RowKey::Loading(HistoryEdge::Inside), Row::Loading)]
    );
    let (id, _) = request(&mut threads);
    threads.apply(DataToShell::PageFailed { request: id });
    let failed = (
        RowKey::Notice(Notice::ReadFailed(HistoryEdge::Inside), None),
        Row::Notice,
    );
    update(&mut chat, &threads);
    assert_eq!(chat.rows(), [failed]);

    threads.refresh();
    let requests = threads.requests();
    let [
        DataToBrain::PageRequest {
            request: list_request,
            page: PageOf::Threads { .. },
        },
    ] = requests.as_slice()
    else {
        panic!("one task-list refresh");
    };
    threads.apply(DataToShell::ThreadList {
        request: *list_request,
        threads: vec![],
        next: None,
    });
    update(&mut chat, &threads);
    assert_eq!(chat.rows(), [failed]);
    threads.retry_chat_history();
    let (id, read) = request(&mut threads);
    assert_eq!(
        read,
        PageOf::Events {
            thread: MAIN,
            before: None
        }
    );
    update(&mut chat, &threads);
    assert_eq!(
        chat.rows(),
        [(RowKey::Loading(HistoryEdge::Inside), Row::Loading)]
    );
    page(&mut threads, id, vec![], None);
    update(&mut chat, &threads);
    assert_eq!(threads.chat_tail(), Tail::Newest);
    assert_eq!(chat.rows(), [(RowKey::Greeting, Row::Greeting)]);

    threads.disconnected();
    update(&mut chat, &threads);
    assert_eq!(threads.chat_tail(), Tail::Unknown);
    assert_eq!(
        chat.rows(),
        [(RowKey::Notice(Notice::Unavailable, None), Row::Notice)]
    );
    threads.connected();
    update(&mut chat, &threads);
    assert_eq!(
        chat.rows(),
        [(RowKey::Loading(HistoryEdge::Inside), Row::Loading)]
    );
    let missing = ThreadId(404);
    threads.select(Some(missing));
    let (id, read) = request(&mut threads);
    assert_eq!(
        read,
        PageOf::Events {
            thread: missing,
            before: None
        }
    );
    threads.apply(DataToShell::Page {
        request: id,
        thread: missing,
        events: vec![],
        next: None,
    });
    update(&mut chat, &threads);
    assert_eq!(
        chat.rows(),
        [(RowKey::Notice(Notice::Unavailable, None), Row::Notice)]
    );
    assert_eq!(threads.chat_tail(), Tail::Unknown);
}

#[test]
fn failed_older_page_replaces_its_loading_row_without_hiding_history() {
    let mut threads = open();
    let mut chat = ChatRows::default();
    let (id, _) = request(&mut threads);
    page(&mut threads, id, events(4..=4), Some(4));
    threads.older_events();
    let (id, _) = request(&mut threads);
    update(&mut chat, &threads);
    assert_eq!(
        keys(&chat),
        [
            RowKey::Loading(HistoryEdge::Older),
            RowKey::Day(Day(1)),
            RowKey::Event(EventId(4))
        ]
    );
    threads.apply(DataToShell::PageFailed { request: id });
    update(&mut chat, &threads);
    assert_eq!(
        keys(&chat),
        [
            RowKey::Notice(Notice::ReadFailed(HistoryEdge::Older), None),
            RowKey::Day(Day(1)),
            RowKey::Event(EventId(4))
        ]
    );
    threads.retry_chat_history();
    let (_, read) = request(&mut threads);
    assert_eq!(
        read,
        PageOf::Events {
            thread: MAIN,
            before: Some(EventId(4))
        }
    );
}

#[test]
fn a_successful_repair_replaces_a_failed_first_read() {
    let mut threads = open();
    let (id, _) = request(&mut threads);
    threads.apply(DataToShell::PageFailed { request: id });
    threads.run_state(MAIN);
    let (id, _) = request(&mut threads);
    page(&mut threads, id, events(1..=1), None);
    let mut chat = ChatRows::default();
    update(&mut chat, &threads);
    assert_eq!(
        keys(&chat),
        [RowKey::Day(Day(1)), RowKey::Event(EventId(1))]
    );
}

#[test]
fn clear_commit_confirms_empty_and_retires_the_old_page_and_measurement() {
    for (reason, expected) in [
        (CommittedClear, (RowKey::Greeting, Row::Greeting)),
        (
            UnconfirmedClear,
            (RowKey::Loading(HistoryEdge::Inside), Row::Loading),
        ),
    ] {
        let mut threads = open();
        let mut chat = ChatRows::default();
        let (id, _) = request(&mut threads);
        page(&mut threads, id, events(5..=5), Some(5));
        update(&mut chat, &threads);
        let old = chat.mapping();
        threads.older_events();
        let (stale, _) = request(&mut threads);
        threads.invalidate_main_history(MAIN, reason);
        assert_eq!(chat.measured_anchor(&threads, old, 1, 16.0), None);
        update(&mut chat, &threads);
        assert_eq!(chat.rows(), [expected]);
        let cleared = chat.mapping();
        let (fresh, read) = request(&mut threads);
        assert_eq!(
            read,
            PageOf::Events {
                thread: MAIN,
                before: None
            }
        );
        page(&mut threads, stale, events(4..=4), None);
        update(&mut chat, &threads);
        assert_eq!(chat.rows(), [expected]);
        assert_eq!(chat.mapping(), cleared);
        page(&mut threads, fresh, vec![], None);
        update(&mut chat, &threads);
        assert_eq!(chat.rows(), [(RowKey::Greeting, Row::Greeting)]);
    }
}

#[test]
fn a_hidden_chat_reopens_confirmed_empty_only_after_clear_commits() {
    let mut threads = open();
    let (id, _) = request(&mut threads);
    page(&mut threads, id, vec![], None);
    let mut chat = ChatRows::default();
    assert_eq!(
        chat.update(
            &threads,
            RunPreview {
                answer: None,
                clearing: Some(MAIN)
            },
            day,
            |_| MineFacts::default(),
        ),
        None
    );
    assert_eq!(
        chat.rows(),
        [(RowKey::Loading(HistoryEdge::Inside), Row::Loading)]
    );

    threads.hide();
    threads.invalidate_main_history(MAIN, CommittedClear);
    threads.show_for(Some(MAIN));
    update(&mut chat, &threads);
    assert_eq!(chat.rows(), [(RowKey::Greeting, Row::Greeting)]);

    threads.hide();
    threads.events_changed(MAIN);
    threads.show_for(Some(MAIN));
    update(&mut chat, &threads);
    assert_eq!(
        chat.rows(),
        [(RowKey::Loading(HistoryEdge::Inside), Row::Loading)]
    );
}

#[test]
fn a_preview_keeps_its_key_until_proven_storage_hands_it_to_one_event() {
    let mut threads = open();
    let mut chat = ChatRows::default();
    let (id, _) = request(&mut threads);
    page(&mut threads, id, events(1..=1), None);
    let run = RunId(9);
    let mut live = LiveAnswer {
        thread: MAIN,
        run,
        created_ms: DAY_MS,
        answer: Answer::Writing,
    };
    let facts = |_| MineFacts::default();
    let preview = |answer| RunPreview {
        answer,
        clearing: None,
    };
    assert_eq!(chat.update(&threads, preview(Some(live)), day, facts), None);
    let writing = chat.mapping();
    let reading = Reading::At(anchor(1));
    assert!(!threads.chat_scrolled(reading, HistoryEdge::Inside));
    let answer = |id| PageEvent {
        kind: PageEventKind::AssistantText,
        run: Some(run),
        ..event(id, 1)
    };
    threads.run_state(MAIN);
    let (early, _) = request(&mut threads);
    threads.settled(MAIN, run);
    page(&mut threads, early, vec![answer(2)], None);
    live.answer = Answer::Done;
    assert_eq!(chat.update(&threads, preview(Some(live)), day, facts), None);
    assert_eq!(chat.mapping(), writing);
    assert_eq!(threads.chat_tail(), Tail::Newest);
    assert!(!threads.chat_tail().follows(reading));
    assert_eq!(
        keys(&chat),
        [
            RowKey::Day(Day(1)),
            RowKey::Event(EventId(1)),
            RowKey::Answer(run)
        ]
    );
    assert_eq!(
        chat.rows()[2],
        (RowKey::Answer(run), Row::Kumo(Answer::Done))
    );

    threads.run_state(MAIN);
    let (proving, _) = request(&mut threads);
    page(&mut threads, proving, vec![answer(3), answer(2)], None);
    assert_eq!(
        chat.update(&threads, preview(None), day, facts),
        Some(AnswerHandoff {
            run,
            event: EventId(3)
        })
    );
    assert_eq!(
        keys(&chat),
        [
            RowKey::Day(Day(1)),
            RowKey::Event(EventId(1)),
            RowKey::Event(EventId(2)),
            RowKey::Event(EventId(3))
        ]
    );
    assert_eq!(chat.mapping(), Mapping(writing.0 + 1));
    assert_eq!(threads.chat_tail(), Tail::Newest);
    assert_eq!(threads.history_anchor(anchor(1)), Some(anchor(1)));
    assert_eq!(chat.update(&threads, preview(Some(live)), day, facts), None);
}

#[test]
fn the_first_answer_after_clear_looks_like_the_first_answer_on_a_new_profile() {
    for cleared in [false, true] {
        let mut threads = open();
        let (id, _) = request(&mut threads);
        page(&mut threads, id, vec![], None);
        if cleared {
            threads.invalidate_main_history(MAIN, CommittedClear);
            let (id, _) = request(&mut threads);
            page(&mut threads, id, vec![], None);
        }
        threads.run_state(MAIN);
        let mut chat = ChatRows::default();
        let answer = LiveAnswer {
            thread: MAIN,
            run: RunId(9),
            created_ms: DAY_MS,
            answer: Answer::Writing,
        };
        assert_eq!(
            chat.update(
                &threads,
                RunPreview {
                    answer: Some(answer),
                    clearing: None
                },
                day,
                |_| MineFacts::default(),
            ),
            None
        );
        assert_eq!(
            chat.rows(),
            [
                (RowKey::Day(Day(1)), Row::Day),
                (RowKey::Answer(RunId(9)), Row::Kumo(Answer::Writing))
            ]
        );
    }
}

#[test]
fn a_full_window_replaces_the_preview_when_the_reader_survives_the_trim() {
    let mut threads = open();
    for start in [151, 101, 51, 1] {
        let (id, _) = request(&mut threads);
        page(
            &mut threads,
            id,
            events(start..=start + 49),
            (start != 1).then_some(start),
        );
        threads.older_events();
    }
    let mut chat = ChatRows::default();
    let run = RunId(9);
    let answer = LiveAnswer {
        thread: MAIN,
        run,
        answer: Answer::Writing,
        created_ms: DAY_MS,
    };
    let preview = RunPreview {
        answer: Some(answer),
        clearing: None,
    };
    let facts = |_| MineFacts::default();
    assert_eq!(chat.update(&threads, preview, day, facts), None);
    assert_eq!(keys(&chat).last(), Some(&RowKey::Answer(run)));

    let reading = Reading::At(anchor(199));
    assert!(!threads.chat_scrolled(reading, HistoryEdge::Inside));
    threads.settled(MAIN, run);
    threads.run_state(MAIN);
    let (id, _) = request(&mut threads);
    page(
        &mut threads,
        id,
        vec![PageEvent {
            run: Some(run),
            kind: PageEventKind::AssistantText,
            ..event(201, 1)
        }],
        None,
    );
    assert_eq!(
        chat.update(&threads, preview, day, facts),
        Some(AnswerHandoff {
            run,
            event: EventId(201)
        })
    );
    assert_eq!(
        message_keys(&chat),
        (2..=201).map(EventId).collect::<Vec<_>>()
    );
    assert_eq!(threads.history_anchor(anchor(199)), Some(anchor(199)));
    assert_eq!(threads.history_anchor(anchor(1)), None);
    assert_eq!(threads.chat_tail(), Tail::Newest);
    assert!(!threads.chat_tail().follows(reading));
}

#[test]
fn delivery_cause_receipt_and_repeat_are_projected_independently_without_text() {
    let mut threads = open();
    let mut chat = ChatRows::default();
    let (id, _) = request(&mut threads);
    let cause = HistoryFailureCause::AnthropicCredit;
    let held = |delivery| PageEventKind::ConnectionFailed {
        failure: HistoryFailure { cause, delivery },
        screen: Some(HeldScreen::Attached),
    };
    let marker = "projection-private-marker";
    let kinds = [
        PageEventKind::FailedUser,
        held(DeliveryProof::NotSent),
        held(DeliveryProof::NotAccepted),
        held(DeliveryProof::NotAccepted),
        held(DeliveryProof::PartialAnswer),
        PageEventKind::HeldTurn {
            screen: HeldScreen::Attached,
        },
    ];
    let events = (1..=6)
        .rev()
        .zip(kinds.into_iter().rev())
        .map(|(id, kind)| PageEvent {
            kind,
            text: marker.into(),
            ..event(id, 0)
        })
        .collect();
    page(&mut threads, id, events, None);
    assert_eq!(
        chat.update(&threads, RunPreview::default(), day, |id| match id.0 {
            2 => MineFacts {
                screenshot_left: false,
                repeat: Repeat::TryAgainWithoutScreenshot
            },
            4 => MineFacts {
                screenshot_left: true,
                repeat: Repeat::None
            },
            5 => MineFacts {
                screenshot_left: false,
                repeat: Repeat::AskAgain
            },
            _ => MineFacts::default(),
        }),
        None
    );
    let mine = |id, delivery, cause, screenshot_left, repeat| {
        (
            RowKey::Event(EventId(id)),
            Row::Mine(Mine {
                delivery,
                cause,
                screenshot_left,
                repeat,
            }),
        )
    };
    assert_eq!(
        chat.rows(),
        [
            (RowKey::Day(Day(1)), Row::Day),
            mine(1, Delivery::Failed(None), None, false, Repeat::None),
            mine(
                2,
                Delivery::Failed(Some(DeliveryProof::NotSent)),
                Some(cause),
                false,
                Repeat::TryAgainWithoutScreenshot
            ),
            mine(
                3,
                Delivery::Failed(Some(DeliveryProof::NotAccepted)),
                Some(cause),
                false,
                Repeat::None
            ),
            mine(
                4,
                Delivery::Failed(Some(DeliveryProof::NotAccepted)),
                Some(cause),
                true,
                Repeat::None
            ),
            mine(
                5,
                Delivery::Failed(Some(DeliveryProof::PartialAnswer)),
                Some(cause),
                false,
                Repeat::AskAgain
            ),
            mine(6, Delivery::Sent, None, false, Repeat::None),
        ]
    );
    let debug = format!("{chat:?}");
    assert!(!debug.contains(marker));
    assert!(!debug.contains(&format!("{:?}", marker.as_bytes())));
}
