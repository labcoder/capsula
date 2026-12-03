use kumochi_protocol::message::{
    FailReason, RunId, TaskFact, TaskRunOutcome, TaskState, ThreadId, ThreadTitle,
};
use rusqlite::params;

use super::{TASK_ATTENTION_ROW, ThreadRow, bounded_id};
use crate::issues::Stage;
use crate::store::actions_tests::{body, opened, title};
use crate::store::{Interruption, RunEnd, Store, TitleSource, schema};
use crate::test_support::Scratch;

fn candidate(store: &Store, now: i64) -> Option<ThreadRow> {
    store.task_attention_at(now).unwrap()
}

#[test]
fn only_the_live_tasks_latest_done_run_can_be_acknowledged() {
    let scratch = Scratch::new("acknowledge-done");
    let mut store = opened(&scratch);
    let main = store.main_thread().unwrap();
    let task = ThreadId(main.0 + 1);
    let other = ThreadId(main.0 + 2);
    let first = RunId(2);
    let latest = RunId(3);
    store.begin_turn(main, None, RunId(1), "chat").unwrap();
    store.end_run(main, RunId(1), &[], RunEnd::Done).unwrap();
    store.begin_turn(task, Some("task"), first, "one").unwrap();
    store.end_run(task, first, &[], RunEnd::Done).unwrap();
    store.begin_turn(task, None, latest, "two").unwrap();
    assert!(!store.acknowledge_task_done(task, latest).unwrap());
    store.end_run(task, latest, &[], RunEnd::Done).unwrap();
    assert!(!store.acknowledge_task_done(task, first).unwrap());
    assert!(!store.acknowledge_task_done(other, latest).unwrap());
    assert!(!store.acknowledge_task_done(main, RunId(1)).unwrap());
    assert!(!store.acknowledge_task_done(task, RunId(u64::MAX)).unwrap());
    let row = store.task_attention().unwrap().unwrap();
    assert_eq!(row.id, task);
    assert_eq!(row.task.unwrap().latest_run.unwrap().id, latest);

    assert!(store.acknowledge_task_done(task, latest).unwrap());
    assert!(!store.acknowledge_task_done(task, latest).unwrap());
    drop(store);
    let mut store = opened(&scratch);
    assert_eq!(store.task_attention().unwrap(), None);
    let page = super::tests::task_rows(&store, None, row.task.unwrap().last_activity_ms);
    let fact = page[1].task.unwrap();
    assert_eq!(fact.state, TaskState::Earlier);
    assert_eq!(fact.latest_run.unwrap().outcome, TaskRunOutcome::Done);
    assert_eq!(fact.last_activity_ms, row.task.unwrap().last_activity_ms);

    let next = RunId(4);
    store.begin_turn(task, None, next, "three").unwrap();
    store.end_run(task, next, &[], RunEnd::Done).unwrap();
    assert!(!store.acknowledge_task_done(task, latest).unwrap());
    let newer = store.task_attention().unwrap().unwrap().task.unwrap();
    assert_eq!(newer.latest_run.unwrap().id, next);
    store.begin_delete(task).unwrap();
    assert!(!store.acknowledge_task_done(task, next).unwrap());
    assert_eq!(store.task_attention().unwrap(), None);
    store.finish_delete(task).unwrap();
    assert!(!store.acknowledge_task_done(task, next).unwrap());
}

#[test]
fn a_fresh_completion_can_take_the_bar_only_for_the_exact_current_done_run() {
    let scratch = Scratch::new("attention-exact-completion");
    let mut store = opened(&scratch);
    let waiting = ThreadId(2);
    let task = ThreadId(3);
    let older = RunId(2);
    let latest = RunId(3);
    store
        .begin_turn(waiting, Some("waiting"), RunId(1), "work")
        .unwrap();
    store
        .end_run(
            waiting,
            RunId(1),
            &[],
            RunEnd::Interrupted(Interruption::Stop),
        )
        .unwrap();
    store.begin_turn(task, Some("task"), older, "one").unwrap();
    store.end_run(task, older, &[], RunEnd::Done).unwrap();
    store.begin_turn(task, None, latest, "two").unwrap();
    assert_eq!(store.completed_task(task, older).unwrap(), None);
    assert_eq!(store.completed_task(task, latest).unwrap(), None);
    assert_eq!(store.completed_task(waiting, RunId(1)).unwrap(), None);

    store.end_run(task, latest, &[], RunEnd::Done).unwrap();
    let renamed = ThreadTitle::try_from("new title".to_owned()).unwrap();
    assert!(store.set_title(task, &renamed, TitleSource::User).unwrap());
    assert_eq!(store.task_attention().unwrap().unwrap().id, waiting);
    assert_eq!(store.completed_task(waiting, latest).unwrap(), None);
    let done = store.completed_task(task, latest).unwrap().unwrap();
    assert_eq!((done.id, done.title.as_str()), (task, "new title"));
    let fact = done.task.unwrap();
    assert_eq!(
        (fact.state, fact.latest_run.unwrap().id),
        (TaskState::Done, latest)
    );
    let cutoff = fact.last_activity_ms + TaskFact::QUIET_MS;
    let exact = Some((task, latest));
    assert_eq!(store.task_attention_row(cutoff, exact).unwrap(), Some(done));
    assert_eq!(store.task_attention_row(cutoff + 1, exact).unwrap(), None);

    let draft = store
        .create_draft(task, &title("review"), &body("body"), None, None)
        .unwrap();
    assert_eq!(store.completed_task(task, latest).unwrap(), None);
    store.discard_draft(draft.draft).unwrap();
    assert!(store.acknowledge_task_done(task, latest).unwrap());
    assert_eq!(store.completed_task(task, latest).unwrap(), None);

    let newest = RunId(4);
    store.begin_turn(task, None, newest, "three").unwrap();
    store.end_run(task, newest, &[], RunEnd::Done).unwrap();
    store.begin_delete(task).unwrap();
    assert_eq!(store.completed_task(task, newest).unwrap(), None);
}

#[test]
fn saved_attention_seeks_awake_marks_in_priority_order_and_reads_the_current_title() {
    let scratch = Scratch::new("saved-attention");
    let mut store = opened(&scratch);
    let done = ThreadId(2);
    let needs_you = ThreadId(4);
    for (thread, end, activity) in [
        (done, RunEnd::Done, 101),
        (ThreadId(3), RunEnd::Interrupted(Interruption::Stop), 100),
        (needs_you, RunEnd::Interrupted(Interruption::Stop), 100),
        (ThreadId(5), RunEnd::Interrupted(Interruption::Stop), 99),
    ] {
        let run = RunId(thread.0);
        store
            .begin_turn(thread, Some("original"), run, "work")
            .unwrap();
        store.end_run(thread, run, &[], end).unwrap();
        store
            .conn
            .execute(
                "UPDATE threads SET updated_ms = ?2 WHERE id = ?1",
                params![bounded_id(thread.0), activity],
            )
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE runs SET started_ms = ?2, ended_ms = ?2 WHERE id = ?1",
                params![bounded_id(run.0), activity],
            )
            .unwrap();
    }
    let now = 100 + TaskFact::QUIET_MS;
    assert_eq!(candidate(&store, now - 1).unwrap().id, needs_you);
    let row = candidate(&store, now).unwrap();
    assert_eq!(
        (row.id, row.task.unwrap().state),
        (needs_you, TaskState::NeedsYou)
    );
    assert!(!store.acknowledge_task_done(needs_you, RunId(4)).unwrap());
    let renamed = ThreadTitle::try_from("renamed".to_owned()).unwrap();
    assert!(
        store
            .set_title(needs_you, &renamed, TitleSource::User)
            .unwrap()
    );
    assert_eq!(candidate(&store, now).unwrap().title, "renamed");
    let row = candidate(&store, now + 1).unwrap();
    assert_eq!((row.id, row.task.unwrap().state), (done, TaskState::Done));
    assert_eq!(candidate(&store, now + 2), None);

    let exact_title = "界".repeat(80);
    store
        .conn
        .execute("UPDATE threads SET title = ?1 WHERE id = 2", [&exact_title])
        .unwrap();
    assert_eq!(candidate(&store, now + 1).unwrap().title, exact_title);
    store
        .conn
        .execute("UPDATE threads SET title = title || '界' WHERE id = 2", [])
        .unwrap();
    assert_eq!(candidate(&store, now + 1).unwrap().title, exact_title);
}

#[test]
fn migration_and_action_changes_project_only_approval_bearing_filing_reviews() {
    let scratch = Scratch::new("filing-review-attention");
    std::fs::create_dir_all(scratch.dir()).unwrap();
    let mut conn = rusqlite::Connection::open(scratch.db()).unwrap();
    schema::migrate_to(&mut conn, 16).unwrap();
    conn.execute_batch(
        "INSERT INTO threads (id, title, created_ms, updated_ms) VALUES (2, 'task', 100, 100);
         INSERT INTO runs (id, thread, state, started_ms, ended_ms) VALUES (1, 2, 'done', 100, 110);
         INSERT INTO actions (thread, version, stage, title, body, approval, created_ms)
         VALUES (2, 1, '{\"kind\":\"draft\"}', 'draft', 'body', 1, 200);
         UPDATE approval_mark SET last = 1;",
    )
    .unwrap();
    drop(conn);
    let mut store = opened(&scratch);
    let task = ThreadId(2);
    let now = 110 + TaskFact::QUIET_MS;
    let row = candidate(&store, now).unwrap();
    let fact = row.task.unwrap();
    assert_eq!(
        (row.id, fact.state, fact.last_activity_ms),
        (task, TaskState::NeedsYou, 110)
    );
    assert_eq!(candidate(&store, now + 1), None);
    assert!(store.acknowledge_task_done(task, RunId(1)).unwrap());
    let state = |store: &Store| candidate(store, now).map(|row| row.task.unwrap().state);
    assert_eq!(state(&store), Some(TaskState::NeedsYou));

    let second = store
        .create_draft(task, &title("draft"), &body("body"), None, None)
        .unwrap();
    store
        .conn
        .execute("UPDATE actions SET approval = NULL WHERE id = 1", [])
        .unwrap();
    assert_eq!(state(&store), Some(TaskState::NeedsYou));
    let failed = serde_json::to_string(&Stage::Failed {
        reason: FailReason::Interrupted,
    })
    .unwrap();
    store
        .conn
        .execute(
            "UPDATE actions SET stage = ?2 WHERE id = ?1",
            params![bounded_id(second.draft.0), failed],
        )
        .unwrap();
    assert_eq!(state(&store), Some(TaskState::NeedsYou));
    store.discard_draft(second.draft).unwrap();
    assert_eq!(state(&store), None);
    let page = super::tests::task_rows(&store, None, now);
    assert_eq!(page[1].task.unwrap().state, TaskState::Earlier);
}

#[test]
fn a_filing_review_can_need_attention_before_the_tasks_first_run() {
    let scratch = Scratch::new("filing-without-run");
    let mut store = opened(&scratch);
    let task = ThreadId(2);
    store
        .conn
        .execute(
            "INSERT INTO threads (id, title, created_ms, updated_ms) VALUES (2, 'task', 100, 100)",
            [],
        )
        .unwrap();
    assert_eq!(candidate(&store, 100), None);
    store
        .create_draft(task, &title("review me"), &body("body"), None, None)
        .unwrap();
    let row = candidate(&store, 100).unwrap();
    let fact = row.task.unwrap();
    assert_eq!(
        (row.id, fact.state, fact.latest_run),
        (task, TaskState::NeedsYou, None)
    );
}

#[test]
fn saved_attention_uses_two_activity_range_seeks_and_one_latest_run_lookup() {
    let scratch = Scratch::new("attention-terminal-review-history");
    let store = opened(&scratch);
    store
        .conn
        .execute_batch(
            "PRAGMA trusted_schema = OFF;
             INSERT INTO threads (id, title, created_ms, updated_ms) VALUES
                 (2, 'remaining', 100, 100), (3, 'opened', 120, 120);
             INSERT INTO runs (id, thread, state, started_ms, ended_ms) VALUES
                 (1, 2, 'done', 100, 110), (2, 3, 'done', 120, 130);
             WITH RECURSIVE history(n) AS (
                 VALUES (1) UNION ALL SELECT n + 1 FROM history WHERE n < 1024
             )
             INSERT INTO actions (thread, version, stage, repo, account_id, account_login,
                                  title, body, created_ms)
             SELECT 2, 1, CASE n % 2 WHEN 0 THEN '{\"kind\":\"filed\",\"number\":1,\"confirmed\":false}'
                          ELSE '{\"kind\":\"discarded\"}' END,
                    'octo/repo', '1', 'octo', 'issue', 'body', 105 FROM history;
             INSERT INTO actions (id, thread, version, stage, approval, title, body, created_ms)
             VALUES (1025, 2, 1, '{\"kind\":\"draft\"}', 1, 'review', 'body', 105);",
        )
        .unwrap();
    assert!(store.acknowledge_task_done(ThreadId(3), RunId(2)).unwrap());

    let now = 140;
    let row = candidate(&store, now).unwrap();
    assert_eq!(
        (row.id, row.task.unwrap().state),
        (ThreadId(2), TaskState::NeedsYou)
    );
    store
        .conn
        .execute(
            "UPDATE actions SET stage = '{\"kind\":\"discarded\"}', approval = NULL WHERE id = 1025",
            [],
        )
        .unwrap();
    let page = super::tests::task_rows(&store, None, now);
    let row = candidate(&store, now).unwrap();
    assert_eq!(row.id, ThreadId(2));
    assert_eq!(row.task.unwrap().state, TaskState::Done);
    assert_eq!(row, page[2]);
    assert_eq!(page[1].task.unwrap().state, TaskState::Earlier);

    let plan: Vec<String> = store
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {TASK_ATTENTION_ROW}"))
        .unwrap()
        .query_map(params![0, 80, None::<i64>, None::<i64>], |row| row.get(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        plan.iter()
            .filter(|step| step.contains("task_attention_order (priority=? AND activity_ms>?)"))
            .count(),
        2,
        "{plan:?}"
    );
    assert!(
        plan.iter()
            .any(|step| step.contains("runs_thread (thread=?)")),
        "{plan:?}"
    );
    assert!(
        plan.iter()
            .any(|step| step.contains("actions_filing_review (thread=?)")),
        "{plan:?}"
    );
    assert!(
        !plan
            .iter()
            .any(|step| step.contains("SCAN ") || step.contains("TEMP B-TREE")),
        "{plan:?}"
    );
}
