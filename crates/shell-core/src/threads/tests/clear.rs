use super::{event, full_issue, issue_page, reply, request_id};
use crate::threads::{HistoryAnchor, MainHistoryInvalidation::UnconfirmedClear, Threads};
use kumochi_protocol::message::{
    ActionState, DataToBrain, DataToShell, DraftId, EventId, IssueCardsStatus, PageEvent,
    PageEventKind, PageOf, RunId, ThreadId,
};
use std::cell::Cell;
use std::rc::Rc;

fn issue_card(request: u32, thread: ThreadId, draft: DraftId) -> DataToShell {
    let DataToShell::IssueCardRead { request, mut card } =
        full_issue(request, 1, ActionState::Draft)
    else {
        panic!("card fixture");
    };
    card.thread = thread;
    card.draft = draft;
    DataToShell::IssueCardRead { request, card }
}

#[test]
fn clear_keeps_main_identity_and_discards_the_old_window_cards_and_pending_page() {
    let (mut tasks, mut chat) = Threads::bounded_pair();
    let main = ThreadId(2);
    let task = ThreadId(3);
    chat.connected();
    chat.show_for(Some(main));
    let requested = chat.requests();
    chat.apply(reply(request_id(&requested[0]), &[2, 3], None));
    chat.apply(issue_page(request_id(&requested[1]), main.0));
    let cards = request_id(&chat.requests()[0]);
    chat.apply(issue_card(cards, main, DraftId(9)));
    let live = Rc::new(Cell::new(true));
    chat.begin_issue_confirmation(DraftId(9), &live);
    assert_eq!(
        chat.issue(DraftId(9)).unwrap().state(),
        Some(&ActionState::Draft)
    );
    chat.before = Some(EventId(9));
    chat.window.as_mut().unwrap().after = Some(EventId(10));
    chat.proven = Some(RunId(4));
    chat.settled(main, RunId(4));
    chat.older_events();
    let stale = request_id(&chat.requests()[0]);
    let anchor = HistoryAnchor {
        event: EventId(9),
        offset: 12.0,
    };
    assert_eq!(chat.history_anchor(anchor), Some(anchor));
    assert!(chat.has_newer_events());
    let revision = chat.history_revision();

    tasks.connected();
    tasks.show_for(Some(task));
    let task_requests = tasks.requests();
    chat.invalidate_main_history(main, UnconfirmedClear);
    tasks.invalidate_main_history(main, UnconfirmedClear);
    assert!(chat.owns_request(stale));
    assert!(chat.owns_request(cards));
    tasks.apply(DataToShell::Page {
        request: request_id(&task_requests[1]),
        thread: task,
        events: vec![event(15)],
        next: Some(EventId(15)),
    });

    assert_eq!(chat.open, Some(main));
    assert_eq!(chat.history_revision(), revision + 1);
    assert_eq!(chat.history_anchor(anchor), None);
    assert!(!chat.has_newer_events());
    assert_eq!(chat.before, None);
    assert_eq!(chat.proven, None);
    assert_eq!(chat.settled, None);
    assert!(!chat.loaded);
    assert!(!live.get());
    assert!(chat.issue(DraftId(9)).is_none());
    assert_eq!(tasks.events, vec![event(15)]);
    assert_eq!(tasks.before, Some(EventId(15)));
    assert_eq!(
        chat.requests(),
        [DataToBrain::PageRequest {
            request: 7,
            page: PageOf::Events {
                thread: main,
                before: None
            },
        }]
    );
    assert_eq!(chat.receive(issue_page(stale, main.0), 39), 39);
    assert!(!chat.owns_request(stale));
    assert_eq!(chat.events.len(), 0);
    assert!(chat.owns_request(7));
    chat.apply(DataToShell::IssueCardsDone {
        request: cards,
        status: IssueCardsStatus::Complete,
    });
    assert!(!chat.owns_request(cards));
    assert!(chat.issue(DraftId(9)).is_none());
}

#[test]
fn clearing_card_content_holds_read_capacity_until_the_cards_terminal() {
    let (mut tasks, mut chat) = Threads::pair();
    let main = ThreadId(2);
    let task = ThreadId(3);
    let main_draft = DraftId(9);
    let task_draft = DraftId(10);
    tasks.connected();
    tasks.show_for(Some(task));
    let requested = tasks.requests();
    tasks.apply(reply(request_id(&requested[0]), &[2, 3], None));
    tasks.apply(DataToShell::Page {
        request: request_id(&requested[1]),
        thread: task,
        events: vec![PageEvent {
            kind: PageEventKind::Issue { draft: task_draft },
            ..event(10)
        }],
        next: None,
    });
    let task_cards = request_id(&tasks.requests()[0]);
    tasks.apply(issue_card(task_cards, task, task_draft));

    chat.connected();
    chat.show_for(Some(main));
    let requested = chat.requests();
    chat.apply(issue_page(request_id(&requested[1]), main.0));
    let main_cards = request_id(&chat.requests()[0]);
    chat.apply(issue_card(main_cards, main, main_draft));
    tasks.events_changed(task);
    assert_eq!(
        tasks.requests().iter().map(request_id).collect::<Vec<_>>(),
        [7]
    );

    chat.invalidate_main_history(main, UnconfirmedClear);
    tasks.invalidate_main_history(main, UnconfirmedClear);
    assert!(chat.issue(main_draft).is_none());
    assert_eq!(
        tasks.issue(task_draft).unwrap().state(),
        Some(&ActionState::Draft)
    );
    assert!(tasks.owns_request(task_cards));
    assert_eq!(chat.requests().len(), 0);
    assert_eq!(
        chat.receive(issue_card(main_cards, main, main_draft), 42),
        42
    );
    assert!(chat.issue(main_draft).is_none());
    assert_eq!(chat.requests().len(), 0);

    chat.apply(DataToShell::IssueCardsDone {
        request: main_cards,
        status: IssueCardsStatus::Failed,
    });
    assert!(!chat.owns_request(main_cards));
    assert_eq!(
        chat.requests(),
        [DataToBrain::PageRequest {
            request: 8,
            page: PageOf::Events {
                thread: main,
                before: None
            },
        }]
    );
}

#[test]
fn clearing_the_abandoned_main_read_drops_its_intent_but_not_its_slot() {
    let mut threads = Threads::default();
    let main = ThreadId(2);
    let task = ThreadId(3);
    threads.connected();
    threads.show_for(Some(main));
    let requested = threads.requests();
    let stale = request_id(&requested[1]);
    threads.select(Some(task));
    let revision = threads.history_revision();

    threads.invalidate_main_history(main, UnconfirmedClear);

    assert_eq!(threads.open, Some(task));
    assert_eq!(threads.history_revision(), revision);
    assert!(threads.owns_request(stale));
    assert_eq!(
        threads.requests(),
        [DataToBrain::PageRequest {
            request: 3,
            page: PageOf::Events {
                thread: task,
                before: None
            },
        }]
    );
    threads.apply(DataToShell::PageFailed { request: stale });
    assert!(!threads.owns_request(stale));
    assert!(threads.owns_request(3));
    assert_eq!(threads.history_revision(), revision);
    assert!(!threads.failed);
}

#[test]
fn a_retired_main_page_holds_read_capacity_until_a_matching_terminal() {
    for failed in [false, true] {
        let (mut tasks, mut chat) = Threads::pair();
        let main = ThreadId(2);
        chat.connected();
        chat.show_for(Some(main));
        let requested = chat.requests();
        let stale = request_id(&requested[1]);
        tasks.connected();
        tasks.show_for(Some(ThreadId(3)));
        assert_eq!(
            tasks.requests().iter().map(request_id).collect::<Vec<_>>(),
            [3, 4]
        );

        chat.invalidate_main_history(main, UnconfirmedClear);
        let revision = chat.history_revision();
        chat.apply(reply(stale, &[3], None));
        assert!(chat.owns_request(stale));
        assert_eq!(chat.requests().len(), 0);
        let terminal = if failed {
            DataToShell::PageFailed { request: stale }
        } else {
            issue_page(stale, main.0)
        };
        assert_eq!(chat.receive(terminal, 31), 31);
        assert!(!chat.owns_request(stale));
        assert_eq!(chat.history_revision(), revision);
        assert!(!chat.failed);
        assert_eq!(chat.events.len(), 0);
        assert_eq!(
            chat.requests(),
            [DataToBrain::PageRequest {
                request: 5,
                page: PageOf::Events {
                    thread: main,
                    before: None
                },
            }]
        );
    }
}
