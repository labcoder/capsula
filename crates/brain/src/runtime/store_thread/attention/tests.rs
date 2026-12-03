use super::*;
use crate::store::Interruption;
use crate::test_support::{Scratch, custody};
use kumochi_protocol::message::{Deleted, TaskState};

use super::super::{Schedule, StoreThread};
use crate::config::DefaultIntent;

#[test]
fn attention_follows_committed_run_boundaries_and_disappears_at_delete() {
    let scratch = Scratch::new("run-attention");
    let mut store = Store::open(&scratch.db()).expect("store");
    let (thread, done, working) = (ThreadId(1), RunId(1), RunId(2));
    store
        .begin_turn(thread, Some("Task"), done, "hi")
        .expect("turn");
    store.end_run(thread, done, &[], RunEnd::Done).expect("end");
    let (acks, mut replies) = tokio::sync::mpsc::unbounded_channel();
    let custody = custody(&store);
    let store = StoreThread::spawn(store, custody, acks, Schedule::default()).expect("thread");
    let end = |end| StoreOp::EndRun {
        thread,
        run: working,
        text: None,
        revealed: None,
        clear: None,
        end,
        screen: None,
    };
    for op in [
        StoreOp::WatchTaskAttention { session: Some(1) },
        StoreOp::WatchTaskAttention { session: Some(2) },
        StoreOp::AcknowledgeTaskDone {
            session: 1,
            thread,
            run: done,
        },
        end(RunEnd::Done),
        StoreOp::BeginTurn {
            thread,
            title: None,
            run: working,
            text: "again".into(),
            screen: None,
            local_default: DefaultIntent::Other,
            local: None,
        },
        end(RunEnd::Interrupted(Interruption::Stop)),
        StoreOp::Delete { thread },
    ] {
        assert!(store.send(op));
    }
    store.close().blocking_recv().expect("closed");
    let mut next = || replies.try_recv().expect("ordered reply");
    let attention = |input| {
        let Input::TaskAttentionRead {
            session,
            task,
            completed: None,
        } = input
        else {
            panic!("expected task attention, got {input:?}");
        };
        (
            session,
            task.map(|row| {
                let facts = row.task.expect("task facts");
                (row.id, facts.latest_run.expect("run").id, facts.state)
            }),
        )
    };
    assert_eq!(
        attention(next()),
        (1, Some((thread, done, TaskState::Done)))
    );
    assert_eq!(
        attention(next()),
        (2, Some((thread, done, TaskState::Done)))
    );
    assert_eq!(next(), Input::StoreFailed { run: working });
    assert_eq!(next(), Input::TurnStored { run: working });
    assert_eq!(attention(next()), (2, None));
    assert_eq!(next(), Input::RunStored { run: working });
    assert_eq!(
        attention(next()),
        (2, Some((thread, working, TaskState::NeedsYou)))
    );
    assert_eq!(
        next(),
        Input::Deleted {
            thread,
            outcome: Deleted::Removed,
            last_run: Some(working),
        }
    );
    assert_eq!(attention(next()), (2, None));
    assert_eq!(
        replies.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
    );
}

#[test]
fn another_tasks_done_is_published_once_even_while_needs_you_stays_selected() {
    let scratch = Scratch::new("done-edge");
    let mut store = Store::open(&scratch.db()).expect("store");
    let (needs_you, done) = (ThreadId(1), ThreadId(2));
    let run = RunId(2);
    store
        .begin_turn(needs_you, Some("Stopped"), RunId(1), "hi")
        .expect("turn");
    store
        .end_run(
            needs_you,
            RunId(1),
            &[],
            RunEnd::Interrupted(Interruption::Stop),
        )
        .expect("stopped");
    store
        .begin_turn(done, Some("Finished"), run, "hi")
        .expect("turn");
    let (acks, mut replies) = tokio::sync::mpsc::unbounded_channel();
    let custody = custody(&store);
    let store = StoreThread::spawn(store, custody, acks, Schedule::default()).expect("thread");
    for op in [
        StoreOp::WatchTaskAttention { session: Some(1) },
        StoreOp::EndRun {
            thread: done,
            run,
            text: None,
            revealed: None,
            clear: None,
            end: RunEnd::Done,
            screen: None,
        },
        StoreOp::WatchTaskAttention { session: Some(2) },
    ] {
        assert!(store.send(op));
    }
    store.close().blocking_recv().expect("closed");
    let notice = |input| {
        let Input::TaskAttentionRead {
            session,
            task,
            completed,
        } = input
        else {
            panic!("expected task attention, got {input:?}");
        };
        (
            session,
            task.map(|row| row.id),
            completed.map(|row| (row.id, row.task.expect("task").latest_run.expect("run").id)),
        )
    };
    assert_eq!(
        notice(replies.try_recv().expect("opening")),
        (1, Some(needs_you), None)
    );
    assert_eq!(replies.try_recv(), Ok(Input::RunStored { run }));
    assert_eq!(
        notice(replies.try_recv().expect("completion")),
        (1, Some(needs_you), Some((done, run)))
    );
    assert_eq!(
        notice(replies.try_recv().expect("reconnect")),
        (2, Some(needs_you), None)
    );
    assert_eq!(
        replies.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
    );
}

#[test]
fn selected_attention_ages_out_one_tick_after_five_days_and_reveals_the_next_task() {
    let scratch = Scratch::new("attention-expiry");
    let mut store = Store::open(&scratch.db()).expect("store");
    let (needs_you, done) = (ThreadId(1), ThreadId(2));
    for (thread, end) in [
        (needs_you, RunEnd::Interrupted(Interruption::Stop)),
        (done, RunEnd::Done),
    ] {
        let run = RunId(thread.0);
        store
            .begin_turn(thread, Some("Task"), run, "hi")
            .expect("turn");
        store.end_run(thread, run, &[], end).expect("end");
    }
    store
        .conn_for_tests()
        .execute_batch(
            "UPDATE threads SET updated_ms = 99 + id;
             UPDATE runs SET started_ms = 99 + id, ended_ms = 99 + id;",
        )
        .expect("set task activity");
    let base = Instant::now();
    let wall = 100 + TaskFact::QUIET_MS - 1;
    let (acks, mut replies) = tokio::sync::mpsc::unbounded_channel();
    let mut attention = Attention {
        session: Some(1),
        published: Err(()),
        expires: None,
    };
    let refresh = |attention: &mut Attention, ticks: u32| {
        let wall = wall + i64::from(ticks);
        attention.snapshot(
            1,
            store.task_attention_at(wall).expect("snapshot"),
            None,
            (base + Duration::from_millis(u64::from(ticks)), wall),
            &acks,
        );
    };
    let mut selected = || {
        let Input::TaskAttentionRead {
            session: 1,
            task,
            completed: None,
        } = replies.try_recv().expect("attention")
        else {
            panic!("expected saved attention, not a completion");
        };
        task.map(|row| row.id)
    };

    refresh(&mut attention, 0);
    assert_eq!(selected(), Some(needs_you));
    assert!(!attention.take_expiry(base + Duration::from_millis(1)));
    assert!(attention.take_expiry(base + Duration::from_millis(2)));
    refresh(&mut attention, 2);
    assert_eq!(selected(), Some(done));
    assert!(attention.take_expiry(base + Duration::from_millis(3)));
    refresh(&mut attention, 3);
    assert_eq!(selected(), None);
    assert_eq!(attention.expires, None);
}
