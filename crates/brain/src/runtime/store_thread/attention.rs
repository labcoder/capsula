//! Committed task attention for the active shell pair, on the ordered writer.

use std::collections::BTreeMap;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use kumochi_protocol::message::{RunId, TaskFact, ThreadId, ThreadRow};
use tokio::sync::mpsc::UnboundedSender;

use super::{Purger, answer, serve_op};
use crate::coordinator::{Input, StoreOp};
use crate::store::{RunEnd, Store, UnsentScreen, now_ms};

pub(super) struct Attention {
    session: Option<u64>,
    published: Result<Option<ThreadRow>, ()>,
    expires: Option<Instant>,
}

impl Attention {
    pub(super) const fn new() -> Self {
        Self {
            session: None,
            published: Err(()),
            expires: None,
        }
    }

    pub(super) fn next_op(
        &mut self,
        ops: &mpsc::Receiver<StoreOp>,
        store: &mut Store,
        purger: &mut Purger,
        acks: &UnboundedSender<Input>,
    ) -> Option<StoreOp> {
        loop {
            if self.expires.is_some() && self.take_expiry(Instant::now()) {
                self.publish(store, acks, None);
            }
            let purge_timeout = purger.timeout();
            let timeout = purge_timeout
                .into_iter()
                .chain(
                    self.expires
                        .map(|at| at.saturating_duration_since(Instant::now())),
                )
                .min();
            let op = match timeout {
                None => ops.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(timeout) => ops.recv_timeout(timeout),
            };
            match op {
                Ok(op) => return Some(op),
                Err(RecvTimeoutError::Timeout) if timeout == purge_timeout => purger.tick(store),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    /// Runs one ordered operation and says whether it may have written to the WAL.
    pub(super) fn serve(
        &mut self,
        store: &mut Store,
        purger: &mut Purger,
        acks: &UnboundedSender<Input>,
        screen_repairs: &mut BTreeMap<RunId, UnsentScreen>,
        op: StoreOp,
    ) -> bool {
        if let StoreOp::WatchTaskAttention { session } = op {
            self.session = session;
            self.published = Err(());
            self.expires = None;
            self.publish(store, acks, None);
            return false;
        }
        if matches!(op, StoreOp::AcknowledgeTaskDone { session, .. } if self.session != Some(session))
        {
            return false;
        }
        let done = match op {
            StoreOp::EndRun {
                thread,
                run,
                end: RunEnd::Done,
                ..
            } => Some((thread, run)),
            _ => None,
        };
        if serve_op(store, purger, acks, screen_repairs, op) {
            self.publish(store, acks, done);
        }
        true
    }

    fn take_expiry(&mut self, now: Instant) -> bool {
        self.expires.take_if(|at| *at <= now).is_some()
    }

    fn publish(
        &mut self,
        store: &mut Store,
        acks: &UnboundedSender<Input>,
        done: Option<(ThreadId, RunId)>,
    ) {
        let Some(session) = self.session else {
            return;
        };
        let clock = (Instant::now(), now_ms());
        let task = match store
            .reconnect()
            .and_then(|()| store.task_attention_at(clock.1))
        {
            Ok(task) => task,
            Err(error) => {
                tracing::warn!(%error, "task attention couldn't be read");
                return;
            }
        };
        let completed = done.and_then(|(thread, run)| {
            store.completed_task(thread, run).unwrap_or_else(|error| {
                tracing::warn!(%error, "a completed task couldn't be read");
                None
            })
        });
        self.snapshot(session, task, completed, clock, acks);
    }

    fn snapshot(
        &mut self,
        session: u64,
        task: Option<ThreadRow>,
        completed: Option<ThreadRow>,
        (now, now_ms): (Instant, i64),
        acks: &UnboundedSender<Input>,
    ) {
        self.expires = task.as_ref().and_then(|row| {
            let expires_ms = row
                .task?
                .last_activity_ms
                .saturating_add(TaskFact::QUIET_MS + 1);
            let delay = u64::try_from(expires_ms.saturating_sub(now_ms)).unwrap_or(0);
            now.checked_add(Duration::from_millis(delay))
        });
        if self.published.as_ref() == Ok(&task) && completed.is_none() {
            return;
        }
        self.published = Ok(task.clone());
        answer(
            acks,
            Input::TaskAttentionRead {
                session,
                task: task.map(Box::new),
                completed: completed.map(Box::new),
            },
        );
    }
}

#[cfg(test)]
mod tests;
