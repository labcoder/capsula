//! What the core loop asks of the store thread, and the answer a failed write gets.

use kumochi_protocol::message::{
    ClearChatOutcome, Content, DataToShell, Deleted, EventId, HeldScreen, ModelChoice, PageOf,
    RunId, SceneId, Step, ThreadId, ThreadTitle,
};

use std::{fmt, ops::Deref};

use crate::store::{EventKind, NewEvent};

/// The unflushed answer. Delayed delivery doesn't delay acceptance into this buffer.
#[derive(Clone, Default, PartialEq)]
pub struct ReplyText {
    text: String,
    delayed: usize,
    has_reply: bool,
    rows: Vec<Row>,
}

#[derive(Clone, PartialEq)]
enum Row {
    Narration {
        range: std::ops::Range<usize>,
        body: String,
    },
    Note {
        at: usize,
        text: String,
    },
}

impl ReplyText {
    /// Accepted text waits behind what was delivered until [`Self::release`] delivers it.
    pub(super) fn accept(&mut self, text: &str) {
        self.has_reply |= !text.is_empty();
        self.text.push_str(text);
        self.delayed += text.len();
    }

    pub(super) fn has_reply(&self) -> bool {
        self.has_reply
    }

    pub(super) fn delayed(&self) -> &str {
        &self.text[self.text.len() - self.delayed..]
    }

    /// Delivers the next `bytes` of accepted text, after `paragraph`.
    pub(super) fn release(&mut self, paragraph: &str, bytes: usize) {
        self.text
            .insert_str(self.text.len() - self.delayed, paragraph);
        self.delayed -= bytes;
    }

    pub(super) fn narrate(&mut self, line: &str, call: Option<&str>) {
        let at = self.text.len() - self.delayed;
        self.text.insert_str(at, line);
        if let Some(call) = call {
            let body = serde_json::json!({ "draw_call": call }).to_string();
            self.rows.push(Row::Narration {
                range: at..at + line.len(),
                body,
            });
        }
    }

    pub(super) fn note(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let at = self.text.len() - self.delayed;
        if let Some(Row::Note {
            at: previous,
            text: note,
        }) = self.rows.last_mut()
            && *previous == at
        {
            note.push_str(text);
        } else {
            self.rows.push(Row::Note {
                at,
                text: text.to_owned(),
            });
        }
    }

    pub(super) fn take(&mut self) -> Option<Self> {
        self.delayed = 0;
        (!self.text.is_empty() || !self.rows.is_empty()).then(|| std::mem::take(self))
    }

    pub(crate) fn events(&self) -> Vec<NewEvent<'_>> {
        let mut events = Vec::new();
        let mut at = 0;
        for row in &self.rows {
            let (start, end, event) = match row {
                Row::Narration { range, body } => (
                    range.start,
                    range.end,
                    assistant(&self.text[range.clone()], Some(body)),
                ),
                Row::Note { at, text } => (
                    *at,
                    *at,
                    NewEvent {
                        kind: EventKind::Note,
                        text: Some(text),
                        body: None,
                    },
                ),
            };
            if at < start {
                events.push(assistant(&self.text[at..start], None));
            }
            events.push(event);
            at = end;
        }
        if at < self.text.len() {
            events.push(assistant(&self.text[at..], None));
        }
        events
    }
}

fn assistant<'a>(text: &'a str, body: Option<&'a str>) -> NewEvent<'a> {
    NewEvent {
        kind: EventKind::AssistantText,
        text: Some(text),
        body,
    }
}

impl Deref for ReplyText {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

impl From<&str> for ReplyText {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

impl From<String> for ReplyText {
    fn from(text: String) -> Self {
        Self {
            has_reply: !text.is_empty(),
            text,
            ..Self::default()
        }
    }
}

impl fmt::Debug for ReplyText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplyText")
            .field("bytes", &self.text.len())
            .field("delayed_bytes", &self.delayed)
            .field("rows", &self.rows.len())
            .finish_non_exhaustive()
    }
}

#[test]
fn unspoken_chat_debug_redacts_text_and_bytes() {
    const MARKER: &str = "private-narration";
    let key = super::BuildKey {
        run: RunId(1),
        round: 1,
        attempt: 1,
    };
    let mut reply = ReplyText::from(MARKER);
    reply.narrate(MARKER, Some(MARKER));
    reply.note(MARKER);
    let printed = format!(
        "{:?}",
        [
            super::Effect::Store(StoreOp::EndRun {
                screen: None,
                thread: ThreadId(1),
                run: key.run,
                text: Some(reply),
                revealed: None,
                clear: None,
                end: RunEnd::Done,
            }),
            super::Effect::DrawingReplyText {
                key,
                text: MARKER.into(),
                end: crate::drawing::TextEnd::Closed,
            },
        ]
    );
    crate::test_support::assert_no_preview(&printed, MARKER);
}

use super::Input;
use crate::store::{Generation, RunEnd, SceneTarget, TitleSource};

/// A store operation: a bounded side read, or a write in one transaction.
#[derive(Clone, Debug, PartialEq)]
pub enum StoreOp {
    /// One issue-owner operation on the existing ordered store thread.
    Issue {
        /// The issue owner's outstanding operation identity.
        serial: u64,
        /// Typed data with content-free diagnostics.
        write: crate::issues::Write,
        /// The admitted operation's original cancellation and deadline, if it may advance.
        scope: Option<crate::issues::WriteScope>,
    },
    /// A v1 drawing read or durable transition; its arguments never enter logs.
    Drawing {
        /// The drawing reducer's outstanding operation identity.
        serial: u64,
        /// Typed data with content-free diagnostics.
        write: crate::drawing::Write,
    },
    /// A bounded read that neither stops nor postpones a purge.
    ReadPage {
        /// The admitted read.
        key: super::PageKey,
        /// The page to read.
        page: PageOf,
    },
    /// Read authoritative cards on the page reader, in one snapshot.
    ReadCards {
        /// The original admission and requested source identities.
        cards: std::sync::Arc<super::Cards>,
    },
    /// Build a round's context on the page reader, in one read transaction.
    BuildContext(super::BuildContext),
    /// Read a background job's request on the page reader, in one read transaction.
    ReadJob(super::ReadJob),
    /// Select a history call on the stamped page reader.
    ReadCall(crate::dispatch::ReadCall),
    /// Capture a hold's target choice and live deletion identity on the stamped reader.
    ReadHold(super::HoldRead),
    /// Read an inline compaction's request on the page reader, in one read transaction.
    CompactContext(super::CompactContext),
    /// The turn, its run, and the thread when `title` names a new one.
    BeginTurn {
        /// The thread.
        thread: ThreadId,
        /// The new thread's title, or `None` for an existing thread.
        title: Option<Content>,
        /// The run.
        run: RunId,
        /// The user's text.
        text: Content,
        /// What a screen hold carried into the turn; `None` for every other turn.
        screen: Option<HeldScreen>,
        /// Whether the saved default names the local server; the runtime sets it.
        local_default: crate::config::DefaultIntent,
        /// The local server's `ConnectionTag` when the turn arrived, which a local task must be
        /// bound to; `None` while none was ready.
        local: Option<u64>,
    },
    /// The text streamed since the last write, then one step.
    CommitStep {
        /// The thread.
        thread: ThreadId,
        /// The run.
        run: RunId,
        /// Text streamed before the step, if any.
        text: Option<ReplyText>,
        /// A new scene for a run's first step, or the run's scene.
        scene: SceneTarget,
        /// Its index.
        index: u32,
        /// The step.
        step: Step,
    },
    /// A round's text, native items and results.
    RoundItems(super::RoundItems),
    /// The text streamed since the last write, the revealed set, then the run's outcome.
    EndRun {
        /// The thread.
        thread: ThreadId,
        /// The run.
        run: RunId,
        /// Text streamed since the last step, if any.
        text: Option<ReplyText>,
        /// The steps that stayed on screen, when the user stopped the run.
        revealed: Option<Vec<u32>>,
        /// The run's scene, when a Stop kept none of its steps.
        clear: Option<SceneId>,
        /// How it ended.
        end: RunEnd,
        /// The known-unsent screen correction, committed with the outcome.
        screen: Option<crate::store::UnsentScreen>,
    },
    /// The scenes that left the visible set, in one transaction.
    ClearScenes {
        /// The scenes.
        scenes: Vec<SceneId>,
    },
    /// The steps of a scene's run that stayed, for a Stop no outcome recorded.
    KeepScene {
        /// The scene.
        scene: SceneId,
        /// Indices of the steps that stayed.
        revealed: Vec<u32>,
    },
    /// Delete a thread whatever its state, in up to two transactions.
    Delete {
        /// The thread.
        thread: ThreadId,
    },
    /// Start or stop publishing saved task attention for the pair.
    WatchTaskAttention {
        /// The pair served by the snapshot, or `None` when it is lost.
        session: Option<u64>,
    },
    /// Acknowledge only the Done run the current pair actually opened.
    AcknowledgeTaskDone {
        /// The admitting pair, which alone receives the committed reply.
        session: u64,
        /// The opened task.
        thread: ThreadId,
        /// The Done run displayed for the task.
        run: RunId,
    },
    /// Empty the pinned chat and record the owed purge in one transaction.
    ClearMain {
        /// The originating connection and request.
        key: super::ClearMainKey,
        /// The pinned thread, not a caller-selected target.
        thread: ThreadId,
    },
    /// Check, writing nothing, that no thread has an active run or a filing send, so an erase may
    /// be recorded. `EraseChecked` answers it.
    EraseAdmits {
        /// The fenced erase.
        key: super::EraseKey,
    },
    /// Retitle a live task. A user title always applies; a model title only over first words,
    /// and only in the deletion generation it names. `TitleSet` answers it.
    SetTitle {
        /// The task.
        thread: ThreadId,
        /// Its new title.
        title: ThreadTitle,
        /// Who set it, with a model's generation.
        source: TitleSource,
        /// The job that wrote it; `None` for the user's rename.
        job: Option<super::JobKey>,
    },
    /// Store a summary of a live thread's events, only in the deletion generation it names.
    /// `SummaryStored` answers it.
    StoreSummary {
        /// The job or build that wrote it.
        owner: super::SendKey,
        /// The thread.
        thread: ThreadId,
        /// The deletion generation it was read in.
        generation: Generation,
        /// The first and last events it covers.
        covers: (EventId, EventId),
        /// The summary.
        text: SummaryText,
        /// The model that wrote it; `None` when the engine took none.
        model: Option<String>,
    },
    /// Store or clear a live thread's model and effort; `ModelSet` answers what was committed.
    SetModel {
        /// The session that asked.
        session: u64,
        /// The shell's number for the write.
        request: u32,
        /// The thread.
        thread: ThreadId,
        /// The model and effort, or `None` to inherit.
        choice: Option<ModelChoice>,
    },
    /// Read a thread's committed model choice on the page reader; `ModelRead` answers.
    ReadModel(super::ModelRead),
    /// A tool call's write and its ledger row, in one transaction; answered by `CallCommitted`.
    CommitCall(crate::dispatch::CommitCall),
    /// How far the user heard a released spoken run. Nothing answers it: the run is gone.
    Heard {
        /// The run.
        run: RunId,
        /// The point.
        heard: crate::voice::reply::Heard,
    },
    /// Commit a picture's write-ahead class, answered by `ScreenGrantStored`.
    GrantScreen {
        /// The waiting build's authorization, not a transport lease yet.
        lease: super::LeaseId,
    },
    /// A grant proved unsent and the same held picture may try again.
    RestoreScreen {
        /// The run.
        run: RunId,
    },
    /// The user withdrew a picture before any request could write it.
    WithdrawScreen {
        /// The run.
        run: RunId,
    },
    /// A lease proved its picture unsent; the writer retains the correction until it commits.
    RepairScreen {
        /// The run.
        run: RunId,
        /// What replaces the unsent authorization.
        correction: crate::store::UnsentScreen,
    },
    /// A run's image couldn't go to its model before any request carried it, so its turn's
    /// pending picture becomes `model_cant_see`. Nothing answers it.
    CantSeeScreen {
        /// The run.
        run: RunId,
    },
    /// A send carrying a run's image may have written some of it, so its authorization becomes
    /// `attached` or `screen`. A failed write leaves the authorization for recovery.
    SentScreen {
        /// The run.
        run: RunId,
    },
}

/// A summary's text. Its `Debug` shows only the length, so formatting a write never prints it.
#[derive(Clone, PartialEq)]
pub struct SummaryText(pub String);

impl fmt::Debug for SummaryText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SummaryText").field(&self.0.len()).finish()
    }
}

impl StoreOp {
    /// The run a write belongs to; page reads and clears have none.
    pub fn run(&self) -> Option<RunId> {
        match self {
            Self::Drawing {
                write: crate::drawing::Write::Step { run, .. },
                ..
            }
            | Self::BeginTurn { run, .. }
            | Self::CommitStep { run, .. }
            | Self::EndRun { run, .. } => Some(*run),
            Self::CommitCall(call) => Some(call.key.run),
            Self::RoundItems(round) => Some(round.run),
            Self::Issue { .. }
            | Self::Drawing { .. }
            | Self::ReadPage { .. }
            | Self::ReadCards { .. }
            | Self::BuildContext(_)
            | Self::ReadJob(_)
            | Self::ReadCall(_)
            | Self::ReadHold(_)
            | Self::CompactContext(_)
            | Self::ClearScenes { .. }
            | Self::KeepScene { .. }
            | Self::Delete { .. }
            | Self::WatchTaskAttention { .. }
            | Self::AcknowledgeTaskDone { .. }
            | Self::ClearMain { .. }
            | Self::EraseAdmits { .. }
            | Self::SetTitle { .. }
            | Self::StoreSummary { .. }
            | Self::SetModel { .. }
            | Self::ReadModel(_)
            | Self::Heard { .. }
            | Self::GrantScreen { .. }
            | Self::RestoreScreen { .. }
            | Self::WithdrawScreen { .. }
            | Self::RepairScreen { .. }
            | Self::CantSeeScreen { .. }
            | Self::SentScreen { .. } => None,
        }
    }

    /// Answers an operation that couldn't reach the store, when it has a reply.
    #[expect(
        clippy::too_many_lines,
        reason = "one exhaustive table of failure replies"
    )]
    pub fn failed(&self) -> Option<Input> {
        Some(match self {
            Self::ReadHold(read) => Input::HoldPrepared {
                key: read.snapshot.key,
                result: Err(()),
            },
            Self::Issue { serial, .. } => Input::IssueWritten {
                serial: *serial,
                reply: Err(()),
            },
            Self::ReadCall(call) => Input::ReadFinished(crate::dispatch::ReadFinished {
                key: call.key.clone(),
                build: call.build,
                result: Err(crate::recall::Error::Read),
            }),
            Self::ReadCards { cards } => Input::CardsRead {
                cards: std::sync::Arc::clone(cards),
                reply: Err(()),
            },
            Self::Drawing { serial, .. } => Input::DrawingWritten {
                serial: *serial,
                reply: Err(()),
            },
            Self::ReadPage { key, .. } => Input::PageRead {
                key: key.clone(),
                reply: DataToShell::PageFailed {
                    request: key.request,
                },
            },
            Self::BuildContext(build) => Input::ContextBuilt(super::ContextBuilt {
                key: build.key,
                snapshot: build.snapshot.clone(),
                result: Err(super::Unbuilt::Failed),
            }),
            Self::CompactContext(read) => Input::CompactBuilt(super::CompactBuilt {
                key: read.key,
                result: Err(super::Unbuilt::Failed),
            }),
            Self::ReadJob(read) => Input::JobBuilt(super::JobBuilt {
                key: read.key,
                result: Err(super::Unbuilt::Failed),
            }),
            Self::SetTitle { job, .. } => Input::TitleSet {
                job: *job,
                applied: false,
            },
            Self::StoreSummary { owner, .. } => Input::SummaryStored {
                owner: *owner,
                applied: false,
            },
            Self::BeginTurn { run, .. }
            | Self::CommitStep { run, .. }
            | Self::EndRun { run, .. } => Input::StoreFailed { run: *run },
            Self::RoundItems(round) => Input::StoreFailed { run: round.run },
            Self::ClearScenes { scenes } => Input::ScenesCleared {
                scenes: scenes.clone(),
                ok: false,
            },
            Self::KeepScene { scene, .. } => Input::SceneKept {
                scene: *scene,
                ok: false,
            },
            Self::Delete { thread } => Input::Deleted {
                thread: *thread,
                outcome: Deleted::NotHidden,
                last_run: None,
            },
            Self::ClearMain { key, .. } => Input::MainChatStored {
                key: *key,
                outcome: ClearChatOutcome::Failed,
            },
            Self::EraseAdmits { key } => Input::EraseChecked {
                key: *key,
                admitted: None,
            },
            Self::CommitCall(call) => Input::CallCommitted {
                key: call.key.clone(),
                outcome: crate::dispatch::Committed::Failed,
                then: None,
            },
            Self::SetModel {
                session,
                request,
                thread,
                ..
            } => Input::ModelSet {
                session: *session,
                request: *request,
                thread: *thread,
                result: kumochi_protocol::message::ChoiceRead::Failed,
            },
            Self::ReadModel(read) => Input::ModelRead {
                read: read.clone(),
                result: kumochi_protocol::message::ChoiceRead::Failed,
            },
            Self::GrantScreen { lease } => Input::ScreenGrantStored {
                lease: *lease,
                result: Err(super::ScreenGrantRefusal::Store),
            },
            Self::Heard { .. }
            | Self::WatchTaskAttention { .. }
            | Self::AcknowledgeTaskDone { .. }
            | Self::RestoreScreen { .. }
            | Self::WithdrawScreen { .. }
            | Self::RepairScreen { .. }
            | Self::CantSeeScreen { .. }
            | Self::SentScreen { .. } => return None,
        })
    }
}
