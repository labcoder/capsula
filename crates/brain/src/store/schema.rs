//! The schema, as forward-only migrations numbered by `PRAGMA user_version`.

use rusqlite::Connection;

use super::StoreError;

/// Each entry moves the schema up one version; append, never edit.
pub(super) const MIGRATIONS: &[&str] = &[
    V1, V2, V3, V4, V5, V6, V7, V8, V9, V10, V11, V12, V13, V14, V15, V16, V17,
];
const ORDINARY_VERSION: usize = MIGRATIONS.len();
/// The newest version a build from before the profile's writer lock knows.
const PRE_LOCK_NEWEST: usize = 12;
const _: () = assert!(
    ORDINARY_VERSION > PRE_LOCK_NEWEST,
    "builds that write history without the writer lock must refuse the current store"
);

/// Threads, their append-only events with full-text search, and runs. Foreign keys have no
/// cascade, so deletion names every table and fails loudly if one is missed.
const V1: &str = "
-- AUTOINCREMENT keeps the highest id ever issued, so a deleted thread's id, its runs' ids and
-- its events' ids never come back for new ones that late work could be mistaken for.
CREATE TABLE threads (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    title TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'live' CHECK (state IN ('live', 'deleting')),
    deletion_generation INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    thread INTEGER NOT NULL REFERENCES threads (id),
    state TEXT NOT NULL CHECK (state IN ('active', 'done', 'interrupted', 'failed')),
    reason TEXT,
    started_ms INTEGER NOT NULL,
    ended_ms INTEGER
) STRICT;
CREATE INDEX runs_thread ON runs (thread);
CREATE UNIQUE INDEX runs_id_thread ON runs (id, thread);
CREATE INDEX runs_active ON runs (state) WHERE state = 'active';

CREATE TABLE events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    thread INTEGER NOT NULL REFERENCES threads (id),
    run INTEGER,
    kind TEXT NOT NULL,
    text TEXT,
    body TEXT,
    created_ms INTEGER NOT NULL,
    -- An event's run belongs to the same thread, or deleting that run's thread would fail.
    FOREIGN KEY (run, thread) REFERENCES runs (id, thread)
) STRICT;
CREATE INDEX events_thread ON events (thread, id);
CREATE INDEX events_run ON events (run);

CREATE VIRTUAL TABLE events_fts USING fts5 (text, content = 'events', content_rowid = 'id');
-- Deleted rows leave the index at once instead of lingering in old segments until a merge.
INSERT INTO events_fts (events_fts, rank) VALUES ('secure-delete', 1);
-- An update would leave the external-content index holding the old text past a deletion.
-- Only plain INSERT may write events: INSERT OR REPLACE deletes without firing events_fts_delete.
CREATE TRIGGER events_append_only BEFORE UPDATE ON events BEGIN
    SELECT RAISE(ABORT, 'events are append-only');
END;
CREATE TRIGGER events_fts_insert AFTER INSERT ON events WHEN new.text IS NOT NULL BEGIN
    INSERT INTO events_fts (rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER events_fts_delete AFTER DELETE ON events WHEN old.text IS NOT NULL BEGIN
    INSERT INTO events_fts (events_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;
";

/// The purge a deletion still owes: one row from its second transaction until a clean copy
/// replaces the file.
const V2: &str = "
CREATE TABLE purge_pending (id INTEGER PRIMARY KEY CHECK (id = 1)) STRICT;
";

/// Each thread's kind, where its title came from, and the model it runs on. `kind` keeps these two
/// values for good: changing a `CHECK` rebuilds the table, so later facts get their own columns.
/// `model` and `effort` are free text, checked against the catalog per run, so a catalog change
/// never needs a migration; a column `CHECK` may name an earlier column, so the pair rule needs no
/// rebuild either.
const V3: &str = "
ALTER TABLE threads ADD COLUMN kind TEXT NOT NULL DEFAULT 'thread'
    CHECK (kind IN ('main', 'thread'));
ALTER TABLE threads ADD COLUMN title_source TEXT NOT NULL DEFAULT 'words'
    CHECK (title_source IN ('words', 'model', 'user'));
ALTER TABLE threads ADD COLUMN model TEXT;
ALTER TABLE threads ADD COLUMN effort TEXT CHECK ((model IS NULL) = (effort IS NULL));
CREATE UNIQUE INDEX threads_main ON threads (kind) WHERE kind = 'main';
";

/// Summaries of a thread's oldest events, which compaction writes and the context builder reads
/// in place of the events they cover. They're derived, so they have no full-text index: search
/// finds the raw events, which stay. A thread's summaries are deleted with it. `model` is NULL
/// when the engine took no model, as the fixture does.
const V4: &str = "
CREATE TABLE summaries (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    thread INTEGER NOT NULL REFERENCES threads (id),
    first_event INTEGER NOT NULL,
    last_event INTEGER NOT NULL CHECK (last_event >= first_event),
    text TEXT NOT NULL,
    model TEXT,
    created_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX summaries_thread ON summaries (thread, id);
";

/// The tool-call ledger (docs/development/tools.md): one row per committed call, written in the
/// transaction that applies the call's write. Results are tagged JSON, and a history result holds
/// references only, so no task's text is copied here; nothing is indexed. `route` is `model`, or
/// `mcp:` and the launch id in 32 hex digits. A thread's rows are deleted with it.
const V5: &str = "
CREATE TABLE tool_calls (
    run INTEGER NOT NULL,
    thread INTEGER NOT NULL,
    route TEXT NOT NULL CHECK (route = 'model' OR (route GLOB 'mcp:*' AND length(route) = 36)),
    call TEXT NOT NULL CHECK (length(call) BETWEEN 1 AND 64),
    tool TEXT NOT NULL,
    hash BLOB NOT NULL CHECK (length(hash) = 32),
    result TEXT NOT NULL CHECK (length(CAST(result AS BLOB)) <= 65536),
    created_ms INTEGER NOT NULL,
    PRIMARY KEY (run, route, call),
    FOREIGN KEY (run, thread) REFERENCES runs (id, thread)
) STRICT;
CREATE INDEX tool_calls_thread ON tool_calls (thread);
";

/// How far the user heard a spoken run (docs/development/voice.md): the segment, its samples
/// played, and the byte offset in the run's answer text where heard speech ends. All three are
/// NULL, which is unknown and every older run, or all three are set; a column `CHECK` may name
/// earlier columns, so the rule needs no table rebuild.
const V6: &str = "
ALTER TABLE runs ADD COLUMN heard_segment INTEGER CHECK (heard_segment >= 0);
ALTER TABLE runs ADD COLUMN heard_sample INTEGER CHECK (heard_sample >= 0);
ALTER TABLE runs ADD COLUMN heard_text INTEGER CHECK (heard_text >= 0
    AND (heard_segment IS NULL) = (heard_sample IS NULL)
    AND (heard_sample IS NULL) = (heard_text IS NULL));
";

/// Issue actions (docs/development/issues.md): one row per draft with its stage as JSON tagged by
/// `kind`, and the high-water mark of approval revisions, which deletion and purges keep so no
/// revision is issued twice. GitHub's account ids are unsigned 64-bit, so one is canonical
/// decimal text. Draft and Failed never hold an attempt that may have created an issue.
const V7: &str = "
CREATE TABLE actions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    thread INTEGER NOT NULL REFERENCES threads (id),
    version INTEGER NOT NULL CHECK (version >= 1),
    -- A missing or null kind makes IN answer NULL, which a CHECK would let pass.
    stage TEXT NOT NULL CHECK (json_valid(stage) AND coalesce(json_extract(stage, '$.kind') IN
        ('draft', 'preflight', 'posting', 'filed', 'failed', 'unknown', 'discarded'), 0)),
    repo TEXT,
    account_id TEXT CHECK (account_id IS NULL OR (length(account_id) BETWEEN 1 AND 20
        AND account_id GLOB '[1-9]*' AND account_id NOT GLOB '*[^0-9]*')),
    account_login TEXT CHECK ((account_id IS NULL) = (account_login IS NULL)),
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    approval INTEGER CHECK (approval >= 1),
    consumed INTEGER CHECK (consumed >= 1),
    uncertain INTEGER NOT NULL DEFAULT 0 CHECK (uncertain BETWEEN 0 AND 4294967295),
    created_ms INTEGER NOT NULL,
    CHECK (json_extract(stage, '$.kind') IN ('draft', 'failed', 'discarded')
        OR (repo IS NOT NULL AND account_id IS NOT NULL)),
    CHECK (uncertain = 0 OR json_extract(stage, '$.kind') NOT IN ('draft', 'failed'))
) STRICT;
CREATE INDEX actions_thread ON actions (thread);

CREATE TABLE approval_mark (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    last INTEGER NOT NULL CHECK (last >= 0)
) STRICT;
INSERT INTO approval_mark (id, last) VALUES (1, 0);
";

/// What a screen hold carried into its run's turn (docs/development/store.md): `attached` for the
/// window's image, `screen` for the screen's picture, or the class saying why it wasn't included.
/// Written with the turn, before any request exists, so it never says the image left the machine.
/// NULL for every other run and every older one. Never image bytes. No `CHECK`, so a later class
/// needs no table rebuild; a value a build doesn't know reads as none.
const V8: &str = "
ALTER TABLE runs ADD COLUMN screen TEXT;
";

/// A thread's saved model choice names its connection. Older choices were all `ChatGPT`'s.
const V9: &str = "
ALTER TABLE threads ADD COLUMN connection TEXT;
UPDATE threads SET connection = 'chatgpt' WHERE model IS NOT NULL;
";

/// Whether a run's scene steps carried protected material: 1 once one did, 0 while all were
/// public, NULL for a run that wrote none and every older run.
const V10: &str = "
ALTER TABLE runs ADD COLUMN protected INTEGER CHECK (protected IN (0, 1));
";

/// An issue attempt keeps GitHub's numeric id for its repository, so a rename or a new
/// repository under the same name is told apart. Older rows have none.
const V11: &str = "
ALTER TABLE actions ADD COLUMN repo_id INTEGER CHECK (repo_id IS NULL OR repo_id >= 1);
";

/// The `ChatGPT` recovery cutoffs, ordinary from here on. A file the recovery operation took to
/// version 12 already has the table, with its rows, so it never runs this.
const V12: &str = "
CREATE TABLE chatgpt_recovery_context (
    tag BLOB PRIMARY KEY CHECK (length(tag) = 8),
    last_thread INTEGER NOT NULL CHECK (last_thread > 0),
    last_run INTEGER NOT NULL CHECK (last_run >= 0)
) STRICT;
";

/// No schema change. Builds from before the profile's writer lock know at most version 12, so
/// they refuse this file rather than write history without the lock.
const V13: &str = "";

/// Each committed Set or Clear of a thread's model choice advances its revision, so the shell can
/// order answers that cross. Older rows read as 0 with their saved choice unchanged.
const V14: &str = "
ALTER TABLE threads ADD COLUMN model_choice_rev INTEGER NOT NULL DEFAULT 0
    CHECK (model_choice_rev >= 0);
";

/// A local task is bound to the local server its first stored turn arrived under, by that
/// server's eight-byte tag, so its history never reaches another server. Older rows have none,
/// and builds that know V14 refuse this file rather than store a local turn unbound.
const V15: &str = "
ALTER TABLE threads ADD COLUMN local_tag BLOB
    CHECK (local_tag IS NULL OR (length(local_tag) = 8 AND local_tag != zeroblob(8)));
";

/// No schema change. Older builds refuse stores that can contain repair notes.
const V16: &str = "";

/// An exact Done acknowledgement and a sparse index over the saved facts that can reach the bar.
const V17: &str = "
ALTER TABLE threads ADD COLUMN opened_done_run INTEGER CHECK (opened_done_run > 0);

CREATE INDEX actions_filing_review ON actions (thread)
    WHERE approval IS NOT NULL AND json_extract(stage, '$.kind') IN ('draft', 'failed');

CREATE VIEW task_facts AS
    SELECT t.id AS thread, t.title, t.updated_ms, t.kind, t.model, t.effort, t.connection,
           r.id AS run, r.state AS outcome,
           max(t.updated_ms, coalesce(r.started_ms, t.updated_ms),
               coalesce(CASE WHEN r.reason IS NOT 'crash' THEN r.ended_ms END, t.updated_ms))
               AS activity_ms,
           CASE
               WHEN r.state IN ('failed', 'interrupted') OR EXISTS (
                   SELECT 1 FROM actions INDEXED BY actions_filing_review WHERE thread = t.id
                   AND approval IS NOT NULL AND json_extract(stage, '$.kind') IN ('draft', 'failed')
               ) THEN 2
               WHEN r.state = 'done' AND r.id IS NOT t.opened_done_run THEN 1
               ELSE 0
           END AS priority
    FROM threads AS t LEFT JOIN runs AS r ON r.id = (
        SELECT id FROM runs WHERE thread = t.id ORDER BY id DESC LIMIT 1
    )
    WHERE t.kind = 'thread' AND t.state = 'live';

CREATE TABLE task_attention (
    thread INTEGER PRIMARY KEY REFERENCES threads (id),
    priority INTEGER NOT NULL CHECK (priority IN (1, 2)),
    activity_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX task_attention_order ON task_attention (priority, activity_ms DESC, thread DESC);
INSERT INTO task_attention (thread, priority, activity_ms)
    SELECT thread, priority, activity_ms FROM task_facts WHERE priority > 0;

CREATE VIEW refresh_task_attention AS SELECT thread FROM task_attention;
CREATE TRIGGER refresh_task_attention_insert INSTEAD OF INSERT ON refresh_task_attention BEGIN
    DELETE FROM task_attention WHERE thread = new.thread;
    INSERT INTO task_attention (thread, priority, activity_ms)
        SELECT thread, priority, activity_ms FROM task_facts
        WHERE thread = new.thread AND priority > 0;
END;
CREATE TRIGGER threads_task_attention AFTER UPDATE OF state, kind, opened_done_run
    ON threads BEGIN
    INSERT INTO refresh_task_attention (thread) VALUES (new.id);
END;
CREATE TRIGGER threads_task_attention_activity AFTER UPDATE OF updated_ms ON threads
    WHEN new.kind = 'thread' AND new.state = 'live' AND new.updated_ms IS NOT old.updated_ms BEGIN
    UPDATE task_attention SET activity_ms = (
        SELECT activity_ms FROM task_facts WHERE thread = new.id
    ) WHERE thread = new.id;
END;
CREATE TRIGGER runs_task_attention_insert AFTER INSERT ON runs BEGIN
    INSERT INTO refresh_task_attention (thread) VALUES (new.thread);
END;
CREATE TRIGGER runs_task_attention_update AFTER UPDATE OF state, started_ms, ended_ms, reason
    ON runs BEGIN
    INSERT INTO refresh_task_attention (thread) VALUES (new.thread);
END;
CREATE TRIGGER actions_task_attention_insert AFTER INSERT ON actions BEGIN
    INSERT INTO refresh_task_attention (thread) VALUES (new.thread);
END;
CREATE TRIGGER actions_task_attention_update AFTER UPDATE OF stage, approval ON actions BEGIN
    INSERT INTO refresh_task_attention (thread) VALUES (new.thread);
END;
";

/// Brings the schema up to date.
pub(super) fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    migrate_to(conn, ORDINARY_VERSION)
}

/// Applies ordinary migrations up to `target` in one transaction, so a crash leaves the file at
/// the version it had; tests build older files.
pub(super) fn migrate_to(conn: &mut Connection, target: usize) -> Result<(), StoreError> {
    let applied = version(conn)?;
    debug_assert!(
        target <= ORDINARY_VERSION,
        "no ordinary migration past the known ones"
    );
    if applied >= target {
        return Ok(());
    }
    let tx = conn.transaction()?;
    for sql in &MIGRATIONS[applied..target] {
        tx.execute_batch(sql)?;
    }
    tx.pragma_update(
        None,
        "user_version",
        i64::try_from(target).expect("the schema version fits SQLite"),
    )?;
    tx.commit()?;
    Ok(())
}

fn version(conn: &Connection) -> Result<usize, StoreError> {
    let found: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let known = ORDINARY_VERSION;
    usize::try_from(found)
        .ok()
        .filter(|&applied| applied <= known)
        .ok_or(StoreError::NewerSchema { found, known })
}
