use super::*;
use crate::store::Interruption;
use crate::test_support::{Scratch, custody};
use kumochi_protocol::message::{Deleted, TaskState};

use super::super::{Schedule, StoreThread};
use crate::config::DefaultIntent;

#[test]
fn an_open_before_the_attention_watch_acknowledges_the_exact_done_run() {
    let scratch = Scratch::new("ack-before-watch");
    let mut store = Store::open(&scratch.db()).expect("store");
    let (thread, run, session) = (ThreadId(1), RunId(1), 1);
    store
        .begin_turn(thread, Some("Task"), run, "hi")
        .expect("turn");
    store.end_run(thread, run, &[], RunEnd::Done).expect("end");
    let (acks, mut replies) = tokio::sync::mpsc::unbounded_channel();
    let custody = custody(&store);
    let store = StoreThread::spawn(store, custody, acks, Schedule::default()).expect("thread");
    assert!(store.send(StoreOp::AcknowledgeTaskDone {
        session,
        thread,
        run,
    }));
    assert!(store.send(StoreOp::WatchTaskAttention {
        session: Some(session),
    }));
    store.close().blocking_recv().expect("closed");
    assert_eq!(
        replies.try_recv(),
        Ok(Input::TaskDoneAcknowledged { session })
    );
    assert_eq!(
        replies.try_recv(),
        Ok(Input::TaskAttentionRead {
            session,
            task: None,
            completed: None,
        })
    );
}

#[test]
fn failed_attention_read_clears_once_and_retries_until_the_same_row_is_read() {
    use tokio::sync::mpsc::error::TryRecvError;

    let scratch = Scratch::new("attention-read-retry");
    let mut store = Store::open(&scratch.db()).expect("store");
    let (thread, run, session) = (ThreadId(1), RunId(1), 1);
    store
        .begin_turn(thread, Some("Task"), run, "hi")
        .expect("turn");
    store.end_run(thread, run, &[], RunEnd::Done).expect("end");
    let mut attention = Attention::new();
    let (acks, mut replies) = tokio::sync::mpsc::unbounded_channel();
    let mut purger = Purger::new(Schedule::default(), &store);
    let mut repairs = BTreeMap::new();
    attention.serve(
        &mut store,
        &mut purger,
        &acks,
        &mut repairs,
        StoreOp::WatchTaskAttention {
            session: Some(session),
        },
    );
    let first = replies.try_recv().expect("first snapshot");
    assert!(matches!(
        &first,
        Input::TaskAttentionRead { task: Some(row), completed: None, .. } if row.id == thread
    ));
    let expiry = attention.refresh_at.expect("awake task expiry");
    assert!(attention.take_refresh(expiry));
    store
        .conn_for_tests()
        .execute_batch("ALTER TABLE task_attention RENAME TO attention_unreadable")
        .expect("break the read");
    let before = Instant::now();
    attention.publish(&mut store, &acks, Some((thread, run)));
    assert_eq!(
        replies.try_recv(),
        Ok(Input::TaskAttentionRead {
            session,
            task: None,
            completed: None,
        })
    );
    let retry = attention.refresh_at.expect("retry after the read error");
    assert!(retry >= before + Duration::from_secs(1));
    assert!(!attention.take_refresh(retry.checked_sub(Duration::from_millis(1)).unwrap()));
    assert!(attention.take_refresh(retry));
    attention.publish(&mut store, &acks, None);
    assert_eq!(replies.try_recv(), Err(TryRecvError::Empty));

    store
        .conn_for_tests()
        .execute_batch("ALTER TABLE attention_unreadable RENAME TO task_attention")
        .expect("restore the read");
    assert!(attention.take_refresh(attention.refresh_at.expect("retry remains armed")));
    attention.publish(&mut store, &acks, None);
    assert_eq!(replies.try_recv(), Ok(first));
    attention.serve(
        &mut store,
        &mut purger,
        &acks,
        &mut repairs,
        StoreOp::WatchTaskAttention { session: None },
    );
    assert_eq!(attention.refresh_at, None);
    assert_eq!(replies.try_recv(), Err(TryRecvError::Empty));
}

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
        published: Published::Unsent,
        refresh_at: None,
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
    assert!(!attention.take_refresh(base + Duration::from_millis(1)));
    assert!(attention.take_refresh(base + Duration::from_millis(2)));
    refresh(&mut attention, 2);
    assert_eq!(selected(), Some(done));
    assert!(attention.take_refresh(base + Duration::from_millis(3)));
    refresh(&mut attention, 3);
    assert_eq!(selected(), None);
    assert_eq!(attention.refresh_at, None);
}
