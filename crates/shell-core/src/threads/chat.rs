//! The bounded history window's chat rows. Text stays with the event or live run that owns it.

use std::collections::HashSet;

use kumochi_protocol::message::{
    DeliveryProof, EventId, HistoryFailureCause, PageEvent, PageEventKind, RunId, ThreadId,
};

use super::{HistoryAnchor, HistoryEdge, Read, Threads, WindowReading};

/// A local calendar day, counted from the Unix epoch in the reader's time zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Day(pub i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKey {
    Event(EventId),
    Answer(RunId),
    Day(Day),
    Greeting,
    Loading(HistoryEdge),
    Notice(Notice, Option<EventId>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mapping(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Mine(Mine),
    Kumo(Answer),
    Day,
    Notice,
    Greeting,
    Loading,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mine {
    pub delivery: Delivery,
    pub cause: Option<HistoryFailureCause>,
    pub screenshot_left: bool,
    pub repeat: Repeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    /// No proof was recorded when the value is `None`.
    Failed(Option<DeliveryProof>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Repeat {
    #[default]
    None,
    TryAgain,
    TryAgainWithoutScreenshot,
    AskAgain,
}

/// Facts supplied by receipt and repeat owners, independent of what the event says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MineFacts {
    pub screenshot_left: bool,
    pub repeat: Repeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Writing,
    Done,
    Stopped,
    BrokeOff,
    /// A saved segment makes no claim about the run's outcome.
    Stored,
}

/// Metadata for the current run preview, from its first word until stored history takes over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveAnswer {
    pub thread: ThreadId,
    pub run: RunId,
    pub created_ms: i64,
    pub answer: Answer,
}

/// Current presentation facts from the run owner, not a second copy of the run state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunPreview {
    pub answer: Option<LiveAnswer>,
    pub clearing: Option<ThreadId>,
}

/// Lets the list rekey the preview in place. Other segments keep their own event keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnswerHandoff {
    pub run: RunId,
    pub event: EventId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    ReadFailed(HistoryEdge),
    Unavailable,
    Drawing,
    Issue,
    TaskDeleted,
    Screen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tail {
    Unknown,
    Newest,
    Evicted,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reading {
    Following,
    At(HistoryAnchor),
}

impl Tail {
    pub fn follows(self, reading: Reading) -> bool {
        self == Self::Newest && reading == Reading::Following
    }
}

/// The current row mapping for one member of a `Threads::bounded_pair()`.
#[derive(Debug, Default)]
pub struct ChatRows {
    rows: Vec<(RowKey, Row)>,
    mapping: u64,
    revision: Option<u64>,
}

impl ChatRows {
    pub fn rows(&self) -> &[(RowKey, Row)] {
        &self.rows
    }

    pub fn mapping(&self) -> Mapping {
        Mapping(self.mapping)
    }

    /// Refresh after a history or preview metadata change, before using list indices.
    /// Text growth alone doesn't require an update. Pass only the current run preview,
    /// after its owner has applied any Clear or connection change.
    /// The day conversion belongs to the caller so it can account for local time and DST.
    pub fn update(
        &mut self,
        threads: &Threads,
        preview: RunPreview,
        day_at: impl Fn(i64) -> Day,
        facts: impl Fn(EventId) -> MineFacts,
    ) -> Option<AnswerHandoff> {
        let same_history = self.revision == Some(threads.history_revision());
        let rows = project(threads, preview, day_at, facts);
        let handoff = threads
            .proven
            .filter(|run| {
                same_history
                    && self
                        .rows
                        .iter()
                        .any(|(key, _)| *key == RowKey::Answer(*run))
            })
            .and_then(|run| {
                let event = threads.events.iter().find(|event| answers(event, run))?.id;
                rows.iter()
                    .any(|(key, _)| *key == RowKey::Event(event))
                    .then_some(AnswerHandoff { run, event })
            });
        if !same_history
            || self
                .rows
                .iter()
                .map(|(key, _)| key)
                .ne(rows.iter().map(|(key, _)| key))
        {
            self.mapping = self.mapping.wrapping_add(1);
        }
        self.revision = Some(threads.history_revision());
        self.rows = rows;
        handoff
    }

    /// Resolve a current measurement to the nearest stored message. For a decoration or a
    /// live-only row, snap to that message's start rather than carrying another row's offset.
    pub fn measured_anchor(
        &self,
        threads: &Threads,
        mapping: Mapping,
        index: usize,
        offset: f32,
    ) -> Option<HistoryAnchor> {
        if mapping != self.mapping()
            || self.revision != Some(threads.history_revision())
            || index >= self.rows.len()
            || !offset.is_finite()
            || offset < 0.0
        {
            return None;
        }
        let (at, event) = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(at, (key, row))| match (key, row) {
                (RowKey::Event(event), Row::Mine(_) | Row::Kumo(_)) => Some((at, *event)),
                _ => None,
            })
            .min_by_key(|(at, _)| (at.abs_diff(index), *at < index))?;
        threads.history_anchor(HistoryAnchor {
            event,
            offset: if at == index { offset } else { 0.0 },
        })
    }
}

impl Threads {
    pub fn chat_tail(&self) -> Tail {
        if !self.loaded
            || self.chat_window().is_none()
            || (self.events.is_empty() && self.before.is_none() && !self.known_chat_thread())
        {
            Tail::Unknown
        } else if self.has_newer_events() {
            Tail::Evicted
        } else {
            Tail::Newest
        }
    }

    /// The reader's intent is separate from the edge the list can currently reach.
    pub fn chat_scrolled(&mut self, reading: Reading, edge: HistoryEdge) -> bool {
        if let Reading::At(anchor) = reading
            && self.history_anchor(anchor).is_none()
        {
            return false;
        }
        let Some(window) = &mut self.window else {
            return false;
        };
        window.reading = match reading {
            Reading::Following => WindowReading::Following,
            Reading::At(anchor) => WindowReading::Anchored(anchor.event),
        };
        self.page_at(edge)
    }

    /// Jump straight to the newest page, not one page forward through an evicted tail.
    pub fn latest_chat(&mut self) {
        if self.chat_window().is_none() {
            return;
        }
        self.discard_event_page();
        if let Some(window) = &mut self.window {
            window.reading = WindowReading::Following;
            window.refresh = None;
            if let Some(note) = &mut window.note {
                note.request = None;
            }
        }
        self.event_needed = Some(Read::First);
    }

    /// Retry the failed history page, not a failed message or a task-list request.
    pub fn retry_chat_history(&mut self) {
        if !self.reading() {
            self.event_needed = self.chat_window().and_then(|window| window.failed);
        }
    }

    fn chat_window(&self) -> Option<&super::HistoryWindow> {
        let thread = self.open?;
        self.window
            .as_ref()
            .filter(|_| self.online() && !self.deleting.contains(&thread) && !self.exhausted())
    }

    fn known_chat_thread(&self) -> bool {
        self.open.is_some_and(|thread| {
            self.cleared_main == Some(thread)
                || self
                    .settings
                    .as_ref()
                    .is_some_and(|settings| settings.main_thread == thread)
                || self.fresh_row(thread).is_some()
        })
    }
}

fn current_read(threads: &Threads) -> Option<Read> {
    threads
        .event_pending
        .filter(|pending| pending.revision == threads.history_revision())
        .map(|pending| pending.read)
        .or(threads.event_needed)
}

fn read_status(threads: &Threads, failed: Option<Read>) -> Option<(RowKey, Row)> {
    let edge = |read| match read {
        Read::More => HistoryEdge::Older,
        Read::Newer => HistoryEdge::Newer,
        Read::First if threads.has_newer_events() => HistoryEdge::Newer,
        _ => HistoryEdge::Inside,
    };
    if let Some(read) = current_read(threads)
        && (!threads.loaded || edge(read) != HistoryEdge::Inside || failed == Some(read))
    {
        return Some((RowKey::Loading(edge(read)), Row::Loading));
    }
    if let Some(read) = failed {
        return Some((
            RowKey::Notice(Notice::ReadFailed(edge(read)), None),
            Row::Notice,
        ));
    }
    (!threads.loaded).then_some((RowKey::Loading(HistoryEdge::Inside), Row::Loading))
}

fn answers(event: &PageEvent, run: RunId) -> bool {
    event.kind == PageEventKind::AssistantText && event.run == Some(run)
}

fn project(
    threads: &Threads,
    run: RunPreview,
    day_at: impl Fn(i64) -> Day,
    facts: impl Fn(EventId) -> MineFacts,
) -> Vec<(RowKey, Row)> {
    let Some(window) = threads.chat_window() else {
        return vec![(RowKey::Notice(Notice::Unavailable, None), Row::Notice)];
    };
    let (newer, leading) = match read_status(threads, window.failed) {
        Some(
            row @ (
                RowKey::Loading(HistoryEdge::Newer)
                | RowKey::Notice(Notice::ReadFailed(HistoryEdge::Newer), None),
                _,
            ),
        ) => (Some(row), None),
        row => (None, row),
    };
    let mut rows: Vec<_> = leading.into_iter().collect();
    if !threads.loaded {
        rows.extend(newer);
        return rows;
    }

    let preview = run.answer.filter(|answer| {
        Some(answer.thread) == threads.open
            && threads.chat_tail() == Tail::Newest
            && (threads.proven != Some(answer.run)
                || !threads
                    .events
                    .iter()
                    .any(|event| answers(event, answer.run)))
    });
    let note = threads.visible_screen_note();
    let mut days = HashSet::new();
    for event in threads.history_rows() {
        if preview.is_none_or(|answer| !answers(event, answer.run)) {
            let day = day_at(event.created_ms);
            if days.insert(day) {
                rows.push((RowKey::Day(day), Row::Day));
            }
            rows.push(project_event(event, &facts));
        }
        if note.is_some_and(|note| note.after == Some(event.id)) {
            rows.push((RowKey::Notice(Notice::Screen, Some(event.id)), Row::Notice));
        }
    }
    if let Some(answer) = preview {
        let day = day_at(answer.created_ms);
        if days.insert(day) {
            rows.push((RowKey::Day(day), Row::Day));
        }
        rows.push((RowKey::Answer(answer.run), Row::Kumo(answer.answer)));
    }
    rows.extend(newer);
    if rows.is_empty() && threads.before.is_none() && !threads.has_newer_events() {
        rows.push(if !threads.known_chat_thread() {
            (RowKey::Notice(Notice::Unavailable, None), Row::Notice)
        } else if run.clearing == threads.open
            || matches!(
                (current_read(threads), threads.event_needed),
                (Some(Read::Repair | Read::Refresh), _) | (_, Some(Read::Repair | Read::Refresh))
            )
        {
            (RowKey::Loading(HistoryEdge::Inside), Row::Loading)
        } else {
            (RowKey::Greeting, Row::Greeting)
        });
    }
    rows
}

fn project_event(event: &PageEvent, facts: &impl Fn(EventId) -> MineFacts) -> (RowKey, Row) {
    let (delivery, cause) = match event.kind {
        PageEventKind::User | PageEventKind::HeldTurn { .. } => (Delivery::Sent, None),
        PageEventKind::FailedUser | PageEventKind::FailedHeldTurn { .. } => {
            (Delivery::Failed(None), None)
        }
        PageEventKind::ConnectionFailed { failure, .. } => (
            Delivery::Failed(Some(failure.delivery)),
            Some(failure.cause),
        ),
        PageEventKind::AssistantText => {
            return (RowKey::Event(event.id), Row::Kumo(Answer::Stored));
        }
        PageEventKind::SceneStep | PageEventKind::NoVisual { .. } => {
            return (RowKey::Notice(Notice::Drawing, Some(event.id)), Row::Notice);
        }
        PageEventKind::Issue { .. } => {
            return (RowKey::Notice(Notice::Issue, Some(event.id)), Row::Notice);
        }
        PageEventKind::TaskDeleted => {
            return (
                RowKey::Notice(Notice::TaskDeleted, Some(event.id)),
                Row::Notice,
            );
        }
    };
    let MineFacts {
        screenshot_left,
        repeat,
    } = facts(event.id);
    (
        RowKey::Event(event.id),
        Row::Mine(Mine {
            delivery,
            cause,
            screenshot_left,
            repeat,
        }),
    )
}

#[cfg(test)]
mod tests;
