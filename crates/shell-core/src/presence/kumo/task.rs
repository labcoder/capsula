//! The bar's task facts, from the current brain pair rather than a pending turn or a page read.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kumochi_protocol::message::{
    ClearChatOutcome, Deleted, ErrorKey, Phase, RunId, TaskFact, TaskRunOutcome, TaskState,
    ThreadId, ThreadKind, ThreadOp, ThreadRow, UserError, WorkingTask,
};

use super::{DONE, Facts, Mood, NEEDS_YOU, Run};
use crate::link::LinkEvent;

/// A task-list row's state: live work is an overlay, never a saved outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// The brain has admitted this exact task and run.
    Working(WorkingTask),
    /// The state the store recorded or the row has since aged into.
    Saved(TaskState),
}

/// The matching character facts and label, with a deadline to restore the standing notice.
#[derive(Debug)]
pub struct Projection<'a> {
    /// Foreground feedback or task animation.
    pub facts: Facts,
    /// The displayed task, if any.
    pub notice: Option<&'a ThreadRow>,
    /// The displayed chat failure's run and cause. Never a recovery grant.
    pub failure: Option<(RunId, Option<ErrorKey>)>,
    /// When an active completion hop stops naming its task.
    pub hop_ends: Option<Instant>,
}

#[derive(Debug)]
struct Notice {
    generation: u64,
    row: ThreadRow,
    animation: Run,
}

#[derive(Debug)]
enum Completion {
    Unseen,
    ChatFailed(Instant, Option<ErrorKey>),
    Spent,
    Deleted,
    Hop { row: ThreadRow, started: Instant },
}

#[derive(Debug)]
struct Announcement {
    run: RunId,
    thread: ThreadId,
    live: bool,
    completion: Completion,
}

impl Announcement {
    fn matches(&self, thread: ThreadId, run: RunId) -> bool {
        (self.thread, self.run) == (thread, run)
    }
}

/// One authoritative task notice and the identity currently announced as live.
#[derive(Debug, Default)]
pub struct Attention {
    generation: Option<u64>,
    main: Option<ThreadId>,
    last_run: Option<Announcement>,
    notice: Option<Notice>,
}

impl Attention {
    /// Follows ordered link events. The clocks are sampled only for an accepted notice.
    pub fn apply(&mut self, event: &LinkEvent, clock: impl FnOnce() -> (Instant, SystemTime)) {
        if event.stale(self.generation) {
            return;
        }
        match event {
            LinkEvent::Connected(session) => {
                self.pair(session.open().then(|| session.generation()));
            }
            LinkEvent::State(_) => self.disconnected(),
            LinkEvent::Settings {
                generation, view, ..
            } if self.generation == Some(*generation) => self.main = Some(view.main_thread),
            LinkEvent::RunState {
                run,
                thread,
                phase,
                error,
                ..
            } => self.phase(
                *run,
                *thread,
                *phase,
                error.as_ref().map(UserError::key),
                || clock().0,
            ),
            LinkEvent::TaskAttention {
                task, completed, ..
            } => {
                let (now, wall) = clock();
                self.snapshot(task.as_deref(), now, wall);
                if let Some(row) = completed {
                    self.completed(row, now, wall);
                }
            }
            LinkEvent::ThreadDeleted {
                thread,
                outcome: Deleted::Hidden | Deleted::Removed,
                last_run,
                ..
            } => self.deleted(*thread, *last_run),
            LinkEvent::MainChatCleared {
                thread,
                outcome: ClearChatOutcome::Complete | ClearChatOutcome::CleanupPending { .. },
                ..
            } if let Some(last) = &mut self.last_run
                && last.thread == *thread
                && matches!(last.completion, Completion::ChatFailed(..)) =>
            {
                last.completion = Completion::Spent;
            }
            _ => {}
        }
    }

    /// Drops the hop and hides the standing mark until a snapshot from the next pair.
    pub fn disconnected(&mut self) {
        self.pair(None);
    }

    fn pair(&mut self, generation: Option<u64>) {
        self.generation = generation;
        self.main = None;
        self.last_run = None;
    }

    fn phase(
        &mut self,
        run: RunId,
        thread: ThreadId,
        phase: Phase,
        failure: Option<ErrorKey>,
        now: impl FnOnce() -> Instant,
    ) {
        let chat_failed = phase == Phase::Failed && self.main == Some(thread);
        if (matches!(phase, Phase::Thinking | Phase::Answering) || chat_failed)
            && self.last_run.as_ref().is_none_or(|last| run > last.run)
        {
            self.last_run = Some(Announcement {
                run,
                thread,
                live: true,
                completion: Completion::Unseen,
            });
        }
        if matches!(phase, Phase::Done | Phase::Interrupted | Phase::Failed)
            && let Some(last) = self.last_run.as_mut()
            && last.matches(thread, run)
            && last.live
        {
            last.live = false;
            if chat_failed {
                last.completion = Completion::ChatFailed(now(), failure);
            }
        }
    }

    fn snapshot(&mut self, task: Option<&ThreadRow>, now: Instant, wall: SystemTime) {
        if task.is_some_and(|row| self.blocks_row(row)) {
            return;
        }
        self.notice = task.and_then(|row| {
            let fact = task_fact(row)?;
            let previous = self
                .notice
                .as_ref()
                .filter(|old| old.row.id == row.id && old.row.task == row.task);
            let animation = match (fact.state, previous) {
                (TaskState::NeedsYou, Some(old)) => old.animation,
                (TaskState::NeedsYou, None) => {
                    let elapsed = age(fact, wall).min(NEEDS_YOU);
                    Run::NeedsYou(now.checked_sub(elapsed).unwrap_or(now))
                }
                (TaskState::Done, _) if done_run(fact).is_some() => Run::None,
                _ => return None,
            };
            Some(Notice {
                generation: self.generation?,
                row: row.clone(),
                animation,
            })
        });
    }

    fn completed(&mut self, row: &ThreadRow, now: Instant, wall: SystemTime) {
        let (Some(fact), Some(last)) = (task_fact(row), self.last_run.as_mut()) else {
            return;
        };
        if done_run(fact) == Some(last.run)
            && row.id == last.thread
            && matches!(last.completion, Completion::Unseen)
        {
            let elapsed = age(fact, wall);
            last.completion = match now.checked_sub(elapsed) {
                Some(started) if elapsed < DONE => Completion::Hop {
                    row: row.clone(),
                    started,
                },
                _ => Completion::Spent,
            };
        }
    }

    fn deleted(&mut self, thread: ThreadId, last_run: Option<RunId>) {
        let gone = |run| last_run.is_none_or(|last| run <= last);
        if let Some(notice) = &self.notice
            && notice.row.id == thread
            && row_run(&notice.row).is_none_or(gone)
        {
            self.notice = None;
        }
        if let Some(last) = self.last_run.as_mut()
            && last.thread == thread
            && gone(last.run)
        {
            last.live = false;
            last.completion = Completion::Deleted;
        }
    }

    fn blocks_row(&self, row: &ThreadRow) -> bool {
        self.last_run.as_ref().is_some_and(|last| {
            row.id == last.thread
                && match last.completion {
                    Completion::Deleted => true,
                    Completion::Unseen if !last.live => false,
                    _ => row_run(row).is_some_and(|run| run < last.run),
                }
        })
    }

    /// One live task, named by the brain. Kumo's chat never counts as a task.
    pub fn working(&self) -> Option<WorkingTask> {
        let last = self.last_run.as_ref()?;
        (last.live && self.main? != last.thread).then_some(WorkingTask {
            thread: last.thread,
            run: last.run,
        })
    }

    /// Projects a current pair's task row without making a list read into a bar notice.
    pub fn state(&self, generation: u64, row: &ThreadRow, wall: SystemTime) -> Option<Status> {
        if self.generation != Some(generation) || row.kind != ThreadKind::Thread {
            return None;
        }
        if let Some(working) = self.working().filter(|working| working.thread == row.id) {
            return Some(Status::Working(working));
        }
        let fact = row.task?;
        let state = if sleeping(fact, wall) {
            TaskState::Sleeping
        } else if self.blocks_row(row) {
            TaskState::Earlier
        } else {
            fact.state
        };
        Some(Status::Saved(state))
    }

    /// A current, explicitly opened Done row gives the exact compare-to-latest operation.
    pub fn acknowledge_open(
        &mut self,
        generation: u64,
        row: &ThreadRow,
        wall: SystemTime,
    ) -> Option<ThreadOp> {
        if self.generation != Some(generation) || self.blocks_row(row) {
            return None;
        }
        let op = done_opened(row, wall)?;
        if let ThreadOp::AcknowledgeDone { thread, run } = op
            && let Some(last) = self.last_run.as_mut()
            && last.matches(thread, run)
        {
            last.completion = Completion::Spent;
        }
        Some(op)
    }

    /// Projects the label and pose together: a live hop names its own task, then standing returns.
    pub fn project(&self, facts: Facts, now: Instant, wall: SystemTime) -> Projection<'_> {
        let mut view = Projection {
            facts,
            notice: None,
            failure: None,
            hop_ends: None,
        };
        if !matches!(facts.mood(now), Mood::Ready | Mood::Quiet) {
            return view;
        }
        if self.working().is_some() {
            view.facts.run = Run::Working;
        } else if let Some(Announcement {
            completion: Completion::ChatFailed(at, cause),
            run,
            ..
        }) = self.last_run.as_ref()
        {
            view.facts.run = Run::Failed(*at);
            view.failure = Some((*run, *cause));
        } else if let Some(last) = &self.last_run
            && let Completion::Hop { row, started } = &last.completion
            && let Some(end) = started.checked_add(DONE).filter(|end| now < *end)
        {
            view.facts.run = Run::Done(*started);
            view.notice = Some(row);
            view.hop_ends = Some(end);
        } else if let Some(standing) = &self.notice
            && self.generation == Some(standing.generation)
            && standing.row.task.is_some_and(|fact| !sleeping(fact, wall))
        {
            view.facts.run = standing.animation;
            view.notice = Some(&standing.row);
        }
        view
    }
}

/// A page may supply a working task's title only if it names the exact announced run.
pub fn working_title(working: WorkingTask, row: &ThreadRow) -> Option<&str> {
    let latest = task_fact(row)?.latest_run?;
    (row.id == working.thread && latest.id == working.run).then_some(row.title.as_str())
}

/// The compare-to-latest operation for a fresh row from the current pair, on explicit open only.
pub fn done_opened(row: &ThreadRow, wall: SystemTime) -> Option<ThreadOp> {
    let fact = task_fact(row)?;
    let run = done_run(fact)?;
    (!sleeping(fact, wall)).then_some(ThreadOp::AcknowledgeDone {
        thread: row.id,
        run,
    })
}

fn task_fact(row: &ThreadRow) -> Option<TaskFact> {
    row.task.filter(|_| row.kind == ThreadKind::Thread)
}

fn row_run(row: &ThreadRow) -> Option<RunId> {
    Some(row.task?.latest_run?.id)
}

fn done_run(fact: TaskFact) -> Option<RunId> {
    let run = fact.latest_run?;
    (fact.state == TaskState::Done && run.outcome == TaskRunOutcome::Done).then_some(run.id)
}

fn sleeping(fact: TaskFact, wall: SystemTime) -> bool {
    fact.state == TaskState::Sleeping
        || age(fact, wall) > Duration::from_millis(TaskFact::QUIET_MS.unsigned_abs())
}

fn age(fact: TaskFact, wall: SystemTime) -> Duration {
    let millis = |elapsed: Duration| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX);
    let now = wall
        .duration_since(UNIX_EPOCH)
        .map_or_else(|before| -millis(before.duration()), millis);
    Duration::from_millis(u64::try_from(now.saturating_sub(fact.last_activity_ms)).unwrap_or(0))
}

#[cfg(test)]
mod tests;
