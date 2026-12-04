use std::sync::Arc;

use kumochi_protocol::message::{
    ActionState, ApprovalRev, ChoiceRead, ChoiceRev, ConnectionKind, DraftId, Effort, EventId,
    ModelChoice, ModelSlug, RunId, SavedChoice, SceneId, SegmentId, ThreadId,
};
use kumochi_scene::text::Bounded;

use super::super::actions_tests::{
    A, body, opened, posting, repo, reviewed, seed, thread, title, user,
};
use super::super::context::Snapshot;
use super::super::tests::raw_bytes;
use super::super::{
    Cancel, EventKind, Generation, Interruption, NewEvent, RunEnd, Store, StoreError, Swap,
};
use crate::coordinator::{Cards, PageKey};
use crate::drawing::{Reply, Target, Write};
use crate::issues::Stage;
use crate::test_support::Scratch;
use crate::voice::reply::Heard;

const MAIN: ThreadId = ThreadId(1);
const TASK: ThreadId = ThreadId(2);
const OLD_MAIN: RunId = RunId(3);
const MAIN_MARK: &str = "oldmainprivatezkb";
const TASK_MARK: &str = "kepttaskprivateklz";

#[test]
fn clear_refuses_main_work_but_leaves_an_active_task_and_its_send_alone() {
    let scratch = Scratch::new("clear-main-busy");
    let mut store = opened(&scratch);
    let task = thread(&mut store);
    let main_run = RunId(2);
    store.begin_turn(MAIN, None, main_run, "old main").unwrap();
    let task_run = RunId(3);
    store.begin_turn(task, None, task_run, "kept task").unwrap();

    assert!(matches!(store.clear_main(task), Err(StoreError::NoThread)));
    assert!(matches!(store.clear_main(MAIN), Err(StoreError::ClearBusy)));
    store.end_run(MAIN, main_run, &[], RunEnd::Done).unwrap();

    for stage in [
        r#"{"kind":"preflight","unresolved":null}"#.to_owned(),
        posting(A),
    ] {
        let draft = reviewed(&mut store, MAIN).draft;
        seed(&store, draft, &stage, 0);
        assert!(matches!(store.clear_main(MAIN), Err(StoreError::ClearBusy)));
        store.recover_sends().unwrap();
    }

    assert!(!store.purge_pending());
    let read = Snapshot::begin(&store.conn).unwrap();
    assert_eq!(read.generation(MAIN).unwrap(), Some(Generation(0)));
    assert_eq!(read.conversation(MAIN, None, 1024).unwrap().len(), 1);
    read.end().unwrap();

    let task_draft = reviewed(&mut store, task).draft;
    seed(&store, task_draft, &posting(A), 0);
    assert_eq!(
        store.clear_main(MAIN).unwrap(),
        (Generation(1), Some(main_run))
    );
    assert!(matches!(
        store.action(task_draft).unwrap().unwrap().stage,
        Stage::Posting { .. }
    ));
    store.end_run(task, task_run, &[], RunEnd::Done).unwrap();
}

#[test]
fn a_poisoned_card_registry_fails_clear_without_committing() {
    let scratch = Scratch::new("clear-main-card-registry");
    let mut store = opened(&scratch);
    let side = store.side();
    let panic = std::panic::catch_unwind(|| {
        let _registry = side.cards.lock().unwrap();
        std::panic::resume_unwind(Box::new(()));
    });
    assert!(panic.is_err());

    assert!(matches!(store.clear_main(MAIN), Err(StoreError::Issue)));
    assert!(!store.purge_pending());
    let read = Snapshot::begin(&store.conn).unwrap();
    assert_eq!(read.generation(MAIN).unwrap(), Some(Generation(0)));
}

#[test]
fn a_clear_that_cannot_record_purge_owed_rolls_back_and_does_not_retire_cards() {
    let scratch = Scratch::new("clear-main-rollback");
    let mut store = opened(&scratch);
    let run = RunId(1);
    store.begin_turn(MAIN, None, run, "old main").unwrap();
    store.end_run(MAIN, run, &[], RunEnd::Done).unwrap();
    let main_draft = store
        .create_draft(MAIN, &title("main"), &body("old body"), None, None)
        .unwrap()
        .draft;
    let task = thread(&mut store);
    let task_draft = reviewed(&mut store, task).draft;
    let cards = Arc::new(Cards::new(
        PageKey::for_tests(1, 1),
        &Bounded::new(vec![main_draft, task_draft]).unwrap(),
    ));
    store.side.register_cards(&cards).unwrap();
    let read = Snapshot::begin(&store.conn).unwrap();
    let rows = read.cards(&cards).unwrap();
    read.end().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(crate::coordinator::CardRead::live));

    store
        .conn
        .execute_batch(
            "CREATE TRIGGER refuse_clear BEFORE INSERT ON purge_pending BEGIN
             SELECT RAISE(ABORT, 'fixture refuses purge marker'); END;",
        )
        .unwrap();
    assert!(matches!(store.clear_main(MAIN), Err(StoreError::Sql(_))));
    assert!(!store.purge_pending());
    assert!(rows.iter().all(crate::coordinator::CardRead::live));
    drop(store);

    let mut store = opened(&scratch);
    let read = Snapshot::begin(&store.conn).unwrap();
    assert_eq!(read.generation(MAIN).unwrap(), Some(Generation(0)));
    assert_eq!(read.conversation(MAIN, None, 1024).unwrap().len(), 1);
    read.end().unwrap();
    assert_eq!(
        store.action(main_draft).unwrap().unwrap().state(),
        ActionState::Draft
    );
    assert!(!store.purge_pending());
    store
        .conn
        .execute_batch("DROP TRIGGER refuse_clear")
        .unwrap();
    store.side.register_cards(&cards).unwrap();
    assert_eq!(store.clear_main(MAIN).unwrap(), (Generation(1), Some(run)));
    assert!(!rows[0].live());
    assert!(rows[1].live());
    assert!(store.action(main_draft).unwrap().is_none());
}

#[test]
fn clear_survives_restart_and_purge_without_touching_task_rows() {
    let scratch = Scratch::new("clear-main-restart");
    let mut store = opened(&scratch);
    let (protected, unknown, removed, pin) = plant(&mut store);
    let marks = sequences(&store);
    assert_eq!(
        hits(&store, MAIN_MARK),
        3,
        "user, assistant and draft title"
    );
    assert_eq!(hits(&store, TASK_MARK), 1);
    assert!(contains(&raw_bytes(&scratch.db()), MAIN_MARK));
    assert_eq!(
        store.clear_main(MAIN).unwrap(),
        (Generation(1), Some(OLD_MAIN))
    );
    drop(store);

    let mut store = opened(&scratch);
    assert!(store.purge_pending());
    assert_eq!(hits(&store, MAIN_MARK), 0);
    assert_eq!(hits(&store, TASK_MARK), 1);
    let copied = store
        .owed()
        .unwrap()
        .unwrap()
        .copy(&Arc::new(Cancel::default()))
        .unwrap()
        .unwrap();
    assert_eq!(store.swap(&copied).unwrap(), Swap::Done);
    drop(store);

    let mut store = opened(&scratch);
    assert!(!store.purge_pending(), "the clean copy is installed");
    let leftovers = store.leftovers();
    assert!(
        leftovers.exist(),
        "the old copy still owes removal after restart"
    );
    let old = super::super::purge::old(&scratch.db());
    assert_eq!(
        leftovers
            .remove_with(|path| {
                if path == old {
                    return Err(std::io::ErrorKind::PermissionDenied.into());
                }
                std::fs::remove_file(path)
            })
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert!(leftovers.exist());
    leftovers.remove().unwrap();
    assert!(!leftovers.exist());
    let bytes = raw_bytes(&scratch.db());
    assert!(!contains(&bytes, MAIN_MARK));
    assert!(contains(&bytes, TASK_MARK));
    assert_eq!(marks, sequences(&store));
    assert_eq!(store.high_water().unwrap(), (TASK, OLD_MAIN));
    assert_eq!(store.main_thread().unwrap(), MAIN);
    let recovery = store.drawing_scenes().unwrap();
    assert_eq!(
        recovery
            .scenes
            .iter()
            .map(|scene| (scene.scene, scene.thread, scene.public))
            .collect::<Vec<_>>(),
        [(protected, TASK, false), (unknown, TASK, false)]
    );
    assert_eq!(store.action(DraftId(1)).unwrap().unwrap().thread, TASK);
    assert!(store.action(DraftId(2)).unwrap().is_none());
    let read = Snapshot::begin(&store.conn).unwrap();
    assert_eq!(read.generation(MAIN).unwrap(), Some(Generation(1)));
    assert_eq!(read.generation(TASK).unwrap(), Some(Generation(0)));
    assert_eq!(read.model_choice(MAIN).unwrap(), pin);
    assert_eq!(read.summary(MAIN).unwrap(), None);
    assert_eq!(read.conversation(MAIN, None, 1024).unwrap().len(), 0);
    let authors = store
        .conn
        .prepare("SELECT id, protected, heard_sample FROM runs ORDER BY id")
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(authors, [(1, Some(1), Some(19)), (2, None, None)]);
    read.end().unwrap();

    assert_late_writes_stay_gone(&mut store, removed);
}

fn assert_late_writes_stay_gone(store: &mut Store, removed: SceneId) {
    assert!(matches!(
        store.begin_turn(MAIN, None, OLD_MAIN, "late retry"),
        Err(StoreError::StaleId)
    ));
    assert!(matches!(
        write_scene(store, MAIN, OLD_MAIN, MAIN_MARK, true),
        Err(StoreError::NoRun)
    ));
    store.clear_scenes(&[removed]).unwrap();
    store.heard(OLD_MAIN, heard()).unwrap();
    assert!(
        !store
            .store_summary(
                MAIN,
                Generation(0),
                (EventId(1), EventId(1)),
                MAIN_MARK,
                None
            )
            .unwrap()
    );
    let fresh_draft = store
        .create_draft(MAIN, &title("new"), &body("new"), None, None)
        .unwrap();
    assert_eq!(
        (fresh_draft.draft, fresh_draft.approval),
        (DraftId(3), Some(ApprovalRev(3)))
    );

    store
        .begin_turn(MAIN, None, RunId(4), "fresh main input")
        .unwrap();
}

fn plant(store: &mut Store) -> (SceneId, SceneId, SceneId, ChoiceRead) {
    store
        .begin_turn(TASK, Some("keep task"), RunId(1), TASK_MARK)
        .unwrap();
    let protected = write_scene(store, TASK, RunId(1), "protected_task", true).unwrap();
    store.end_run(TASK, RunId(1), &[], RunEnd::Done).unwrap();
    store.heard(RunId(1), heard()).unwrap();
    store
        .begin_turn(TASK, None, RunId(2), "older task turn")
        .unwrap();
    let unknown = write_scene(store, TASK, RunId(2), "unknown_task", false).unwrap();
    store.end_run(TASK, RunId(2), &[], RunEnd::Done).unwrap();
    store
        .conn
        .execute("UPDATE runs SET protected = NULL WHERE id = 2", [])
        .unwrap();
    assert_eq!(reviewed(store, TASK).draft, DraftId(1));

    let pin = store.set_model(MAIN, Some(&choice())).unwrap();
    assert_eq!(
        pin,
        ChoiceRead::Found {
            choice: SavedChoice::Chosen(choice()),
            revision: ChoiceRev(1),
        }
    );
    store.begin_turn(MAIN, None, OLD_MAIN, MAIN_MARK).unwrap();
    let removed = write_scene(store, MAIN, OLD_MAIN, MAIN_MARK, true).unwrap();
    store
        .end_run(
            MAIN,
            OLD_MAIN,
            &[NewEvent {
                kind: EventKind::AssistantText,
                text: Some(MAIN_MARK),
                body: None,
            }],
            RunEnd::Interrupted(Interruption::Stop),
        )
        .unwrap();
    store.heard(OLD_MAIN, heard()).unwrap();
    let covered = store
        .conn
        .query_row("SELECT min(id) FROM events WHERE thread = 1", [], |row| {
            Ok(EventId(super::super::row_id(row.get(0)?)))
        })
        .unwrap();
    assert!(
        store
            .store_summary(MAIN, Generation(0), (covered, covered), MAIN_MARK, None)
            .unwrap()
    );
    store
        .conn
        .execute(
            "INSERT INTO tool_calls (run, thread, route, call, tool, hash, result, created_ms)
         VALUES (3, 1, 'model', 'old-call', 'draw', zeroblob(32), ?1, 4)",
            [MAIN_MARK],
        )
        .unwrap();
    let filed = store
        .create_draft(
            MAIN,
            &title(MAIN_MARK),
            &body(MAIN_MARK),
            Some(&repo()),
            Some(&user(7)),
        )
        .unwrap()
        .draft;
    seed(
        store,
        filed,
        r#"{"kind":"filed","number":7,"confirmed":true}"#,
        0,
    );
    assert_eq!(filed, DraftId(2));
    (protected, unknown, removed, pin)
}

#[expect(
    clippy::fn_params_excessive_bools,
    reason = "the fixture supplies the stored protection bit"
)]
fn write_scene(
    store: &mut Store,
    thread: ThreadId,
    run: RunId,
    name: &str,
    protected: bool,
) -> Result<SceneId, StoreError> {
    let Reply::Step(scene) = store.drawing_write(&Write::Step {
        thread,
        run,
        target: Target::New(
            serde_json::from_value(serde_json::json!({
                "begin": {"v":1,"scene":name,"surface":"overlay","alt":"clear fixture"},
                "layout_version":2
            }))
            .unwrap(),
        ),
        clear: Vec::new(),
        revision: 1,
        layout_version: 2,
        step: Arc::new(
            serde_json::from_value(serde_json::json!({
                "id":"first","say":"scene step",
                "put":[{"shape":{"id":"box","kind":"rect","box":[0,0,10,10]}}]
            }))
            .unwrap(),
        ),
        protected,
    })?
    else {
        return Err(StoreError::Drawing);
    };
    Ok(scene)
}

fn heard() -> Heard {
    Heard {
        segment: SegmentId(1),
        sample: 19,
        text: 3,
    }
}

fn hits(store: &Store, term: &str) -> i64 {
    store
        .conn
        .query_row(
            "SELECT count(*) FROM events_fts WHERE events_fts MATCH ?1",
            [term],
            |row| row.get(0),
        )
        .unwrap()
}

fn sequences(store: &Store) -> Vec<(String, i64)> {
    store
        .conn
        .prepare("SELECT name, seq FROM sqlite_sequence ORDER BY name")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn contains(bytes: &[u8], marker: &str) -> bool {
    bytes
        .windows(marker.len())
        .any(|window| window == marker.as_bytes())
}

fn choice() -> ModelChoice {
    ModelChoice {
        model: ModelSlug::new("gpt-6-luna").unwrap(),
        effort: Effort::High,
        connection: ConnectionKind::ChatGpt,
    }
}

#[test]
fn an_erase_is_refused_by_any_thread_s_active_run_or_filing_send_and_writes_nothing() {
    let scratch = Scratch::new("erase-admits");
    let mut store = opened(&scratch);
    assert!(store.erase_admits().unwrap(), "nothing owns a new profile");
    let task = thread(&mut store);
    let run = RunId(2);
    store.begin_turn(task, None, run, "a task").unwrap();
    let before = store.conn.total_changes();
    assert!(!store.erase_admits().unwrap(), "a task's active run");
    assert_eq!(
        store.conn.total_changes(),
        before,
        "the check writes nothing"
    );
    store.end_run(task, run, &[], RunEnd::Done).unwrap();
    assert!(store.erase_admits().unwrap());

    for stage in [
        r#"{"kind":"preflight","unresolved":null}"#.to_owned(),
        posting(A),
    ] {
        let draft = reviewed(&mut store, task).draft;
        seed(&store, draft, &stage, 0);
        assert!(!store.erase_admits().unwrap(), "a task's filing send");
        store.recover_sends().unwrap();
    }
    assert!(store.erase_admits().unwrap());
}
