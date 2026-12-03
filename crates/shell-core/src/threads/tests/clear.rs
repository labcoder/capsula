use super::{event, full_issue, issue_page, reply, request_id};
use crate::threads::{HistoryAnchor, Threads};
use kumochi_protocol::message::{
    ActionState, DataToBrain, DataToShell, DraftId, EventId, IssueCardsStatus, PageOf, RunId,
    ThreadId,
};
use std::cell::Cell;
use std::rc::Rc;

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
    let DataToShell::IssueCardRead { request, mut card } = full_issue(cards, 1, ActionState::Draft)
    else {
        panic!("card fixture")
    };
    card.thread = main;
    chat.apply(DataToShell::IssueCardRead { request, card });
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
    chat.invalidate_main_history(main);
    tasks.invalidate_main_history(main);
    assert!(!chat.owns_request(stale));
    assert!(!chat.owns_request(cards));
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
    assert!(chat.events.is_empty());
    assert!(chat.owns_request(7));
    chat.apply(DataToShell::IssueCardsDone {
        request: cards,
        status: IssueCardsStatus::Complete,
    });
    assert!(chat.issue(DraftId(9)).is_none());
}

#[test]
fn clearing_the_abandoned_main_read_unblocks_the_selected_task() {
    let mut threads = Threads::default();
    let main = ThreadId(2);
    let task = ThreadId(3);
    threads.connected();
    threads.show_for(Some(main));
    let requested = threads.requests();
    let stale = request_id(&requested[1]);
    threads.select(Some(task));
    let revision = threads.history_revision();

    threads.invalidate_main_history(main);

    assert_eq!(threads.open, Some(task));
    assert_eq!(threads.history_revision(), revision);
    assert!(!threads.owns_request(stale));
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
}
