//! The context builder's read: one read transaction over a thread's conversation and every
//! source its history results name, so all of it comes from the same snapshot.

use std::fmt;

#[cfg(test)]
use kumochi_protocol::message::ModelChoice;
use kumochi_protocol::message::{ChoiceRead, ChoiceRev, EventId, RunId, ThreadId, ThreadKind};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use super::choice::StoredChoice;
use super::threads::{kind_of, local_tag};
use super::{Generation, StoreError, rounds, row_id, sql_id};
use crate::config::tuning::ContextTuning;
use crate::context::{Body, ConnectionTag, Item, Summary};
use crate::engines::CallId;

/// A thread as a reference finds it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Source {
    pub(crate) kind: ThreadKind,
    /// False while it's being deleted.
    pub(crate) live: bool,
    pub(crate) title: String,
    /// A local task: its saved route is the local server, so no other route reads it.
    pub(crate) local: bool,
}

impl fmt::Debug for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Source")
            .field("kind", &self.kind)
            .field("live", &self.live)
            .field("title_bytes", &self.title.len())
            .field("local", &self.local)
            .finish()
    }
}

/// Who wrote a stored message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Speaker {
    User,
    Assistant,
}

/// One stored message of a thread's conversation.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Said {
    pub(crate) id: EventId,
    pub(crate) run: RunId,
    pub(crate) speaker: Speaker,
    pub(crate) text: String,
}

impl fmt::Debug for Said {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Said")
            .field("id", &self.id)
            .field("run", &self.run)
            .field("speaker", &self.speaker)
            .field("text_bytes", &self.text.len())
            .finish()
    }
}

/// What a range re-read found under its cap. Each event is one `speaker: text` line; the lines
/// that fit whole are kept, and an event that alone is over the cap keeps its longest prefix
/// that ends on a character boundary.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Excerpt {
    pub(crate) text: String,
    /// The first and last events shown, the last perhaps cut; `None` when none was.
    pub(crate) shown: Option<(EventId, EventId)>,
    /// The last event shown was cut.
    pub(crate) cut: bool,
    /// The first event in the range not shown at all.
    pub(crate) more: Option<EventId>,
}

impl fmt::Debug for Excerpt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Excerpt")
            .field("text_bytes", &self.text.len())
            .field("shown", &self.shown)
            .field("cut", &self.cut)
            .field("more", &self.more)
            .finish()
    }
}

/// A task's first ask, for its title job, and the deletion generation it was read in.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct FirstAsk {
    pub(crate) generation: Generation,
    pub(crate) text: String,
}

impl fmt::Debug for FirstAsk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FirstAsk")
            .field("generation", &self.generation)
            .field("text_bytes", &self.text.len())
            .finish()
    }
}

/// Kumo's note that a task was deleted, at the local time to the minute. It holds no title, so a
/// deleted task's name leaves the files with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Note {
    pub(crate) id: EventId,
    pub(crate) when: String,
}

/// One run of a thread that no summary covers yet, for compaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Uncovered {
    pub(crate) run: RunId,
    pub(crate) first: EventId,
    pub(crate) last: EventId,
    /// The byte length of its events' text and bodies.
    pub(crate) bytes: u64,
}

/// A read transaction, taken when it begins. It never writes.
#[derive(Debug)]
pub(crate) struct Snapshot<'a>(
    pub(super) Transaction<'a>,
    pub(super) Option<crate::recall::control::ReadScope>,
    ContextTuning,
);

impl<'a> Snapshot<'a> {
    /// Begins the transaction and takes its snapshot at once, before anything else is read.
    ///
    /// # Errors
    /// Fails when SQLite fails.
    pub(crate) fn begin(conn: &'a Connection) -> Result<Self, StoreError> {
        let tx = conn.unchecked_transaction()?;
        // A deferred transaction's snapshot starts at its first read, so this read starts it.
        tx.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))?;
        Ok(Self(tx, None, ContextTuning::default()))
    }

    pub(crate) fn controlled(mut self, control: crate::recall::control::ReadScope) -> Self {
        self.1 = Some(control);
        self
    }

    pub(crate) fn with_tuning(mut self, tuning: ContextTuning) -> Self {
        self.2 = tuning;
        self
    }

    pub(crate) fn tuning(&self) -> ContextTuning {
        self.2
    }

    /// Fails once the read this snapshot belongs to is cancelled or past its deadline.
    ///
    /// # Errors
    /// [`StoreError::Closed`] after a cancel, [`StoreError::RecallBudget`] past the deadline.
    pub(crate) fn check(&self) -> Result<(), StoreError> {
        self.1
            .as_ref()
            .map_or(Ok(()), |scope| scope.check().map_err(StoreError::from))
    }
}

impl Snapshot<'_> {
    /// A thread by id; `None` once it's removed.
    ///
    /// # Errors
    /// Fails when SQLite fails or the stored kind is unknown.
    pub(crate) fn source(&self, thread: ThreadId) -> Result<Option<Source>, StoreError> {
        let Ok(id) = sql_id(thread.0, StoreError::NoThread) else {
            return Ok(None);
        };
        let found = self
            .0
            .query_row(
                "SELECT kind, state = 'live', title, connection IS 'local_chat' FROM threads
                 WHERE id = ?1",
                params![id],
                |row| {
                    Ok(Source {
                        kind: kind_of(row.get_ref(0)?.as_str()?)?,
                        live: row.get(1)?,
                        title: row.get(2)?,
                        local: row.get(3)?,
                    })
                },
            )
            .optional()?;
        Ok(found)
    }

    /// The thread's conversation after `after`, oldest first: its messages and its stored rounds'
    /// items and results. It reads newest first and stops at the first run boundary past
    /// `budget` bytes, since older runs couldn't fit the request.
    ///
    /// # Errors
    /// Fails when SQLite fails or a stored row is malformed or over its bound.
    pub(crate) fn conversation(
        &self,
        thread: ThreadId,
        after: Option<EventId>,
        budget: usize,
    ) -> Result<Vec<Item>, StoreError> {
        let thread = sql_id(thread.0, StoreError::NoThread)?;
        let after = after.map_or(Ok(0), |id| sql_id(id.0, StoreError::Read))?;
        let mut statement = self.0.prepare(
            "SELECT id, run, kind, coalesce(text, ''), coalesce(body, '') FROM events
             WHERE thread = ?1 AND id > ?2 AND run IS NOT NULL
             AND kind IN ('user', 'assistant_text', 'note', 'output_item', 'tool_result')
             ORDER BY id DESC",
        )?;
        let mut rows = statement.query(params![thread, after])?;
        let mut items: Vec<Item> = Vec::new();
        let mut bytes = 0_usize;
        while let Some(row) = rows.next()? {
            let run = RunId(row_id(row.get(1)?));
            if bytes > budget && items.last().is_some_and(|last| last.run != run) {
                break;
            }
            let kind: String = row.get(2)?;
            let text: String = row.get(3)?;
            let stored: String = row.get(4)?;
            bytes = bytes.saturating_add(text.len() + stored.len());
            let body = match kind.as_str() {
                "user" => Body::User(text),
                "assistant_text" => match draw_call(&stored) {
                    Some(call) => Body::Narration { text, call },
                    None => Body::Assistant(text),
                },
                "note" => Body::Note(text),
                "output_item" => rounds::native(&stored)?,
                _ => rounds::result(&stored)?,
            };
            items.push(Item {
                id: EventId(row_id(row.get(0)?)),
                run,
                body,
            });
        }
        items.reverse();
        Ok(items)
    }

    /// A local task's newest runs within about `budget` bytes, oldest first, or `None` when any
    /// of them holds more than plain text: a repair note, call, result, native item, or text with
    /// stored metadata, however malformed or empty.
    ///
    /// # Errors
    /// Fails when SQLite fails.
    pub(crate) fn plain_conversation(
        &self,
        thread: ThreadId,
        budget: usize,
    ) -> Result<Option<Vec<Item>>, StoreError> {
        let thread = sql_id(thread.0, StoreError::NoThread)?;
        let mut statement = self.0.prepare(
            "SELECT id, run, kind, coalesce(text, ''), body IS NULL FROM events
             WHERE thread = ?1 AND run IS NOT NULL
             AND kind IN ('user', 'assistant_text', 'note', 'output_item', 'tool_result')
             ORDER BY id DESC",
        )?;
        let mut rows = statement.query(params![thread])?;
        let mut items: Vec<Item> = Vec::new();
        let mut bytes = 0_usize;
        while let Some(row) = rows.next()? {
            let run = RunId(row_id(row.get(1)?));
            if bytes > budget && items.last().is_some_and(|last| last.run != run) {
                break;
            }
            let kind: String = row.get(2)?;
            let text: String = row.get(3)?;
            let plain: bool = row.get(4)?;
            bytes = bytes.saturating_add(text.len());
            let body = match kind.as_str() {
                "user" if plain => Body::User(text),
                "assistant_text" if plain => Body::Assistant(text),
                _ => return Ok(None),
            };
            items.push(Item {
                id: EventId(row_id(row.get(0)?)),
                run,
                body,
            });
        }
        items.reverse();
        Ok(Some(items))
    }

    /// The thread's newest `max` deletion notes after `after`, oldest first.
    ///
    /// # Errors
    /// Fails when SQLite fails.
    pub(crate) fn notes(
        &self,
        thread: ThreadId,
        after: Option<EventId>,
        max: usize,
    ) -> Result<Vec<Note>, StoreError> {
        let thread = sql_id(thread.0, StoreError::NoThread)?;
        let after = after.map_or(Ok(0), |id| sql_id(id.0, StoreError::Read))?;
        let max = i64::try_from(max).map_err(|_| StoreError::Read)?;
        let mut statement = self.0.prepare(
            "SELECT id, strftime('%Y-%m-%d %H:%M', created_ms / 1000, 'unixepoch', 'localtime')
             FROM events WHERE thread = ?1 AND id > ?2 AND kind = 'task_deleted'
             ORDER BY id DESC LIMIT ?3",
        )?;
        let rows = statement.query_map(params![thread, after, max], |row| {
            Ok(Note {
                id: EventId(row_id(row.get(0)?)),
                when: row.get(1)?,
            })
        })?;
        let mut notes = rows.collect::<Result<Vec<_>, _>>()?;
        notes.reverse();
        Ok(notes)
    }

    /// A live thread's deletion generation; `None` once it's being deleted or gone.
    ///
    /// # Errors
    /// Fails when SQLite fails.
    pub(crate) fn generation(&self, thread: ThreadId) -> Result<Option<Generation>, StoreError> {
        let Ok(id) = sql_id(thread.0, StoreError::NoThread) else {
            return Ok(None);
        };
        let found = self
            .0
            .query_row(
                "SELECT deletion_generation FROM threads WHERE id = ?1 AND state = 'live'",
                params![id],
                |row| Ok(Generation(row.get(0)?)),
            )
            .optional()?;
        Ok(found)
    }

    /// The thread's newest summary.
    ///
    /// # Errors
    /// Fails when SQLite fails.
    pub(crate) fn summary(&self, thread: ThreadId) -> Result<Option<Summary>, StoreError> {
        let Ok(id) = sql_id(thread.0, StoreError::NoThread) else {
            return Ok(None);
        };
        let found = self
            .0
            .query_row(
                "SELECT first_event, last_event, text FROM summaries
                 WHERE thread = ?1 ORDER BY id DESC LIMIT 1",
                params![id],
                |row| {
                    Ok(Summary {
                        first: EventId(row_id(row.get(0)?)),
                        last: EventId(row_id(row.get(1)?)),
                        text: row.get(2)?,
                    })
                },
            )
            .optional()?;
        Ok(found)
    }

    /// The thread's ended runs with events after `after`, oldest first, each with its size.
    ///
    /// # Errors
    /// Fails when SQLite fails.
    pub(crate) fn uncovered(
        &self,
        thread: ThreadId,
        after: Option<EventId>,
    ) -> Result<Vec<Uncovered>, StoreError> {
        let thread = sql_id(thread.0, StoreError::NoThread)?;
        let after = after.map_or(Ok(0), |id| sql_id(id.0, StoreError::Read))?;
        let mut statement = self.0.prepare(
            "SELECT events.run, min(events.id), max(events.id),
                    sum(length(CAST(coalesce(events.text, '') AS BLOB))
                        + length(CAST(coalesce(events.body, '') AS BLOB)))
             FROM events JOIN runs ON runs.id = events.run
             WHERE events.thread = ?1 AND events.id > ?2 AND runs.state <> 'active'
             GROUP BY events.run ORDER BY min(events.id)",
        )?;
        let rows = statement.query_map(params![thread, after], |row| {
            Ok(Uncovered {
                run: RunId(row_id(row.get(0)?)),
                first: EventId(row_id(row.get(1)?)),
                last: EventId(row_id(row.get(2)?)),
                bytes: row.get::<_, i64>(3)?.try_into().unwrap_or(0),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The thread's messages after `after` through `through`, oldest first. It stops at the
    /// first run boundary past `budget` bytes, since later runs couldn't fit the request, and
    /// then also returns the first event it didn't read.
    ///
    /// # Errors
    /// Fails when SQLite fails or a stored row is malformed.
    pub(crate) fn span(
        &self,
        thread: ThreadId,
        after: Option<EventId>,
        through: EventId,
        budget: usize,
    ) -> Result<(Vec<Said>, Option<EventId>), StoreError> {
        let thread = sql_id(thread.0, StoreError::NoThread)?;
        let after = after.map_or(Ok(0), |id| sql_id(id.0, StoreError::Read))?;
        let through = sql_id(through.0, StoreError::Read)?;
        let mut statement = self.0.prepare(
            "SELECT id, run, kind, coalesce(text, '') FROM events
             WHERE thread = ?1 AND id > ?2 AND id <= ?3 AND run IS NOT NULL
             AND kind IN ('user', 'assistant_text') ORDER BY id",
        )?;
        let mut rows = statement.query(params![thread, after, through])?;
        let mut said: Vec<Said> = Vec::new();
        let mut bytes = 0_usize;
        while let Some(row) = rows.next()? {
            let id = EventId(row_id(row.get(0)?));
            let run = RunId(row_id(row.get(1)?));
            if bytes > budget && said.last().is_some_and(|last| last.run != run) {
                return Ok((said, Some(id)));
            }
            let kind: String = row.get(2)?;
            let text: String = row.get(3)?;
            bytes = bytes.saturating_add(text.len());
            said.push(Said {
                id,
                run,
                speaker: if kind == "user" {
                    Speaker::User
                } else {
                    Speaker::Assistant
                },
                text,
            });
        }
        Ok((said, None))
    }

    /// The messages of `thread` from `first` through `last`, under `cap` bytes. A live thread with
    /// nothing in the range gives an empty excerpt; liveness is [`Snapshot::source`]'s question.
    ///
    /// # Errors
    /// Fails when SQLite fails.
    pub(crate) fn excerpt(
        &self,
        thread: ThreadId,
        first: EventId,
        last: EventId,
        cap: usize,
    ) -> Result<Excerpt, StoreError> {
        let mut excerpt = Excerpt::default();
        let (Ok(thread), Ok(first), Ok(last)) = (
            sql_id(thread.0, StoreError::Read),
            sql_id(first.0, StoreError::Read),
            sql_id(last.0, StoreError::Read),
        ) else {
            return Ok(excerpt);
        };
        let mut statement = self.0.prepare(
            "SELECT id, kind, coalesce(text, '') FROM events
             WHERE thread = ?1 AND id BETWEEN ?2 AND ?3
             AND kind IN ('user', 'assistant_text') ORDER BY id",
        )?;
        let mut rows = statement.query(params![thread, first, last])?;
        while let Some(row) = rows.next()? {
            let id = EventId(row_id(row.get(0)?));
            if excerpt.cut {
                excerpt.more = Some(id);
                break;
            }
            let kind: String = row.get(1)?;
            let text: String = row.get(2)?;
            let speaker = if kind == "user" { "user" } else { "assistant" };
            let line = format!("{speaker}: {text}");
            let start = excerpt.shown.map_or(id, |(start, _)| start);
            let separator = usize::from(!excerpt.text.is_empty());
            if excerpt.text.len() + separator + line.len() <= cap {
                if separator == 1 {
                    excerpt.text.push('\n');
                }
                excerpt.text.push_str(&line);
            } else if excerpt.text.is_empty() {
                excerpt.text.push_str(prefix(&line, cap));
                excerpt.cut = true;
            } else {
                excerpt.more = Some(id);
                break;
            }
            excerpt.shown = Some((start, id));
        }
        Ok(excerpt)
    }

    /// A live task's first ask, while its title is still its first words; `None` for the main
    /// thread, a task being deleted or gone, or one the user or a model titled.
    ///
    /// # Errors
    /// Fails when SQLite fails.
    pub(crate) fn first_ask(&self, thread: ThreadId) -> Result<Option<FirstAsk>, StoreError> {
        let Ok(id) = sql_id(thread.0, StoreError::NoThread) else {
            return Ok(None);
        };
        let found = self
            .0
            .query_row(
                "SELECT threads.deletion_generation, coalesce(events.text, '')
                 FROM threads JOIN events ON events.thread = threads.id
                 WHERE threads.id = ?1 AND threads.state = 'live' AND threads.kind = 'thread'
                 AND threads.title_source = 'words' AND events.kind = 'user'
                 ORDER BY events.id LIMIT 1",
                params![id],
                |row| {
                    Ok(FirstAsk {
                        generation: Generation(row.get(0)?),
                        text: row.get(1)?,
                    })
                },
            )
            .optional()?;
        Ok(found)
    }

    /// A live thread's stored model choice.
    ///
    /// # Errors
    /// Fails when SQLite fails or the stored model isn't a slug.
    #[cfg(test)]
    pub(crate) fn choice(&self, thread: ThreadId) -> Result<Option<ModelChoice>, StoreError> {
        self.stored_choice(thread)?.display().map_err(Into::into)
    }

    /// `thread`'s committed model choice and its revision, by id; `Missing` unless it's live.
    ///
    /// # Errors
    /// Fails when SQLite fails or the stored revision is negative.
    pub(crate) fn model_choice(&self, thread: ThreadId) -> Result<ChoiceRead, StoreError> {
        let Ok(id) = sql_id(thread.0, StoreError::NoThread) else {
            return Ok(ChoiceRead::Missing);
        };
        let found = self
            .0
            .query_row(
                "SELECT model, effort, connection, model_choice_rev FROM threads
                 WHERE id = ?1 AND state = 'live'",
                params![id],
                |row| {
                    Ok((
                        StoredChoice::decode(
                            row.get_ref(0)?.as_str_or_null()?,
                            row.get_ref(1)?.as_str_or_null()?,
                            row.get_ref(2)?.as_str_or_null()?,
                        ),
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((choice, revision)) = found else {
            return Ok(ChoiceRead::Missing);
        };
        Ok(ChoiceRead::Found {
            choice: choice.saved(),
            revision: ChoiceRev(u64::try_from(revision).map_err(|_| StoreError::Read)?),
        })
    }

    pub(crate) fn stored_choice(&self, thread: ThreadId) -> Result<StoredChoice, StoreError> {
        let Ok(id) = sql_id(thread.0, StoreError::NoThread) else {
            return Err(StoreError::NoThread);
        };
        let choice = self
            .0
            .query_row(
                "SELECT model, effort, connection FROM threads WHERE id = ?1 AND state = 'live'",
                params![id],
                |row| {
                    Ok(StoredChoice::decode(
                        row.get_ref(0)?.as_str_or_null()?,
                        row.get_ref(1)?.as_str_or_null()?,
                        row.get_ref(2)?.as_str_or_null()?,
                    ))
                },
            )
            .optional()?;
        choice.ok_or(StoreError::NoThread)
    }

    /// Whether live task `thread` is bound to the local server `tag` names; false for an
    /// unbound task and for the zero tag.
    ///
    /// # Errors
    /// Fails when SQLite fails.
    pub(crate) fn bound_to(
        &self,
        thread: ThreadId,
        tag: ConnectionTag,
    ) -> Result<bool, StoreError> {
        let (Ok(id), Some(tag)) = (sql_id(thread.0, StoreError::NoThread), local_tag(tag)) else {
            return Ok(false);
        };
        let bound = self
            .0
            .query_row(
                "SELECT 1 FROM threads WHERE id = ?1 AND state = 'live' AND local_tag = ?2",
                params![id, tag],
                |_| Ok(()),
            )
            .optional()?;
        Ok(bound.is_some())
    }

    /// The local date and time to the minute when `run` started, from the system's time zone, so
    /// every round of the run reads the same.
    ///
    /// # Errors
    /// `NoRun` when the run isn't stored; fails when SQLite fails.
    pub(crate) fn local_time(&self, run: RunId) -> Result<String, StoreError> {
        let run = sql_id(run.0, StoreError::NoRun)?;
        let time = self
            .0
            .query_row(
                "SELECT strftime('%Y-%m-%d %H:%M', started_ms / 1000, 'unixepoch', 'localtime')
                 FROM runs WHERE id = ?1",
                [run],
                |row| row.get(0),
            )
            .optional()?;
        time.ok_or(StoreError::NoRun)
    }

    /// Ends the transaction.
    ///
    /// # Errors
    /// Fails when SQLite fails.
    pub(crate) fn end(self) -> Result<(), StoreError> {
        self.0.commit()?;
        Ok(())
    }
}

fn draw_call(body: &str) -> Option<CallId> {
    if body.is_empty() {
        return None;
    }
    let body: serde_json::Value = serde_json::from_str(body).ok()?;
    CallId::new(body["draw_call"].as_str()?).ok()
}

/// The longest prefix of `text` within `cap` bytes that ends on a character boundary.
fn prefix(text: &str, cap: usize) -> &str {
    let mut end = cap.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
