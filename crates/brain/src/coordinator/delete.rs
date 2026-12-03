//! Deleting threads in the core loop. A delete ends the thread's current run and goes to the
//! store; until it's answered, and after a hide or removal until every submit the shell sent
//! before it has been read, a turn naming the thread is refused before it gets a run. The answer
//! retires the thread's runs and scenes, so nothing of them reaches the store or the shell again.

use std::collections::BTreeSet;

use kumochi_protocol::message::{
    ClearChatOutcome, Content, ControlToShell, DataToShell, Deleted, MAX_PENDING_DELETES, RunId,
    SceneId, ThreadId, WorkingTask,
};

use super::{Coordinator, Effect, Ending, Input, Notify, Stale, StoreOp};
use crate::store::{Failure, Interruption, RunEnd};

/// Deletes in flight before another is refused: those that outlived earlier connections, whose
/// shells may have restarted and forgotten them, and the current shell's.
const MAX_DELETING: usize = 2 * MAX_PENDING_DELETES;

/// A delete sent to the store and not answered yet.
#[derive(Debug)]
pub(super) struct Deleting {
    thread: ThreadId,
    /// How many submits this connection's shell sent before the delete; `None` until a
    /// connection after the one that sent it names it again.
    watermark: Option<u32>,
    /// A lease still carries the thread, so its op isn't sent yet.
    held: bool,
}

/// The clear receipt's identity on its originating connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClearMainKey {
    pub(crate) epoch: u64,
    pub(crate) request: u32,
}

/// A Delete everything's identity on the connection that asked, with what it keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EraseKey {
    pub(crate) epoch: u64,
    pub(crate) request: u32,
    pub(crate) models: crate::erase::Models,
}

#[derive(Debug)]
pub(super) struct ClearingMain {
    key: ClearMainKey,
    watermark: Option<u32>,
}

impl Coordinator {
    pub(super) fn deleting_thread(&self, thread: ThreadId) -> bool {
        (thread == self.main_thread && self.main_clearing())
            || self.deleting.iter().any(|entry| entry.thread == thread)
    }

    pub(crate) fn main_clearing(&self) -> bool {
        self.clearing_main.is_some()
    }

    /// Threads whose delete waits for a lease to settle.
    pub(super) fn held_deletes(&self) -> Vec<ThreadId> {
        self.deleting
            .iter()
            .filter(|entry| entry.held)
            .map(|entry| entry.thread)
            .collect()
    }

    /// Sends each held delete no lease carries any more, once, in the order they were accepted.
    pub(super) fn release_deletes(
        &mut self,
        leased: &BTreeSet<ThreadId>,
        effects: &mut Vec<Effect>,
    ) {
        for entry in &mut self.deleting {
            if entry.held && !leased.contains(&entry.thread) {
                entry.held = false;
                effects.push(Effect::Store(StoreOp::Delete {
                    thread: entry.thread,
                }));
            }
        }
    }

    /// Threads with a delete accepted and not answered yet.
    pub(super) fn pending_deletes(&self) -> BTreeSet<ThreadId> {
        self.deleting
            .iter()
            .map(|entry| entry.thread)
            .chain(self.main_clearing().then_some(self.main_thread))
            .collect()
    }

    /// A task delete or a main chat clear is waiting on the store.
    pub fn deletes_pending(&self) -> bool {
        !self.deleting.is_empty() || self.main_clearing()
    }

    /// A delete on this connection was refused, for capacity or behind a send that failed
    /// closed. Its answer may never reach a shell that's quitting, so the quit counts it as a
    /// delete that didn't happen.
    pub fn refused_delete(&self) -> bool {
        self.refused_delete
    }

    /// A new connection: the old one's counts and fences mean nothing to it.
    pub(super) fn begin_deletes(&mut self) {
        for entry in &mut self.deleting {
            entry.watermark = None;
        }
        if let Some(clear) = &mut self.clearing_main {
            clear.watermark = None;
        }
        self.fenced.clear();
        self.crossed.clear();
        self.turns_read = 0;
        self.refused_delete = false;
    }

    /// A typed turn, counted before it's classified: one naming a thread being deleted, or one
    /// the shell sent before deleting it, a blank one, or one with the wrong replacement
    /// authority is refused before it gets a run.
    pub(super) fn typed(
        &mut self,
        turn: u32,
        thread: Option<ThreadId>,
        working: Option<WorkingTask>,
        text: Content,
        effects: &mut Vec<Effect>,
    ) {
        if !self.count(effects) {
            return;
        }
        if self.admits(thread)
            && !text.trim().is_empty()
            && self.replacement_for(thread) == working
            && (working.is_none() || turn == self.turns_read)
        {
            self.turn(turn, thread, text, effects);
        } else {
            let refused = ControlToShell::TurnRefused { turn, thread };
            effects.push(Effect::Control(refused));
        }
    }

    /// Counts a turn or an ask on this connection; `false` once the count would overflow.
    pub(super) fn count(&mut self, effects: &mut Vec<Effect>) -> bool {
        let Some(read) = self.turns_read.checked_add(1) else {
            effects.push(Effect::Broken("more turns than a connection counts"));
            return false;
        };
        self.turns_read = read;
        true
    }

    /// Classifies the turn just counted. Fences the turn has passed retire after.
    pub(super) fn admits(&mut self, thread: Option<ThreadId>) -> bool {
        let read = self.turns_read;
        let refused = self.erasing.is_some()
            || thread.is_some_and(|thread| {
                self.deleting_thread(thread)
                    || self
                        .fenced
                        .iter()
                        .any(|&(fenced, before)| fenced == thread && read <= before)
            });
        self.fenced.retain(|&(_, before)| before > read);
        !refused
    }

    /// Fences every turn and ask for a Delete everything before the store checks it, as Clear
    /// sets its own fence before its op; false, with nothing fenced, while work still owns the
    /// profile: a run current or ending, a lease held or failed closed, a delete or Clear in
    /// flight, the background job, or another erase.
    pub(crate) fn fence_erase(&mut self, key: EraseKey) -> bool {
        if self.erasing.is_some()
            || self.current.is_some()
            || !self.ending.is_empty()
            || !self.leases.is_empty()
            || self.deletes_pending()
            || self.job.is_some()
        {
            return false;
        }
        self.erasing = Some(key);
        true
    }

    /// The fenced erase, if any.
    pub(crate) fn erasing(&self) -> Option<EraseKey> {
        self.erasing
    }

    /// An erase that wasn't recorded: turns and asks are admitted again.
    pub(crate) fn release_erase(&mut self) {
        self.erasing = None;
    }

    pub(crate) fn clear_main(&mut self, key: ClearMainKey, after_turns: u32) -> Vec<Effect> {
        let thread = self.main_thread;
        if self.main_clearing()
            || self
                .current
                .iter()
                .chain(&self.ending)
                .any(|run| run.thread == thread || (run.key_granted && run.sent.contains(&thread)))
            || self.leased().contains(&thread)
        {
            return vec![main_chat_answer(key, thread, ClearChatOutcome::Busy)];
        }
        self.clearing_main = Some(ClearingMain {
            key,
            watermark: Some(after_turns),
        });
        let mut effects = Vec::new();
        if let Some(job) = self.job.as_ref().filter(|job| job.key.thread == thread) {
            self.cancel_job_if(job.key, &mut effects);
        }
        self.expose(thread);
        self.fence_mcp(&mut effects);
        self.provider_sources_changed(&mut effects);
        effects.push(Effect::Store(StoreOp::ClearMain { key, thread }));
        effects
    }

    pub(super) fn main_chat_stored(
        &mut self,
        key: ClearMainKey,
        outcome: ClearChatOutcome,
        effects: &mut Vec<Effect>,
    ) -> Result<(), Stale> {
        if outcome == ClearChatOutcome::Complete {
            return Err(Stale);
        }
        let clear = self
            .clearing_main
            .take_if(|clear| clear.key == key)
            .ok_or(Stale)?;
        let thread = self.main_thread;
        if matches!(outcome, ClearChatOutcome::CleanupPending { .. }) {
            self.drawing_deleted(thread, effects);
            let removed = self.remove_thread_scenes(thread);
            Self::revoke_thread_scenes(removed, effects);
            if let Some(before) = clear.watermark {
                self.fence_turns(thread, before, effects);
                effects.push(Effect::RevokeMainReads { thread });
            } else {
                effects.push(Effect::Data(DataToShell::EventsChanged { thread }));
            }
        } else {
            self.drawing_not_deleted(thread, effects);
        }
        if clear.watermark.is_some() {
            effects.push(main_chat_answer(key, thread, outcome));
        }
        self.unblock(effects);
        Ok(())
    }

    /// A delete or its answer.
    pub(super) fn deletion(
        &mut self,
        input: &Input,
        effects: &mut Vec<Effect>,
    ) -> Result<(), Stale> {
        match *input {
            // The main thread is never deleted: nothing is interrupted, fenced or sent to the store.
            Input::Delete { thread, .. } if thread == self.main_thread => {
                let refused = ControlToShell::ThreadDeleted {
                    thread,
                    outcome: Deleted::NotHidden,
                    last_run: None,
                };
                effects.push(Effect::Control(refused));
                Ok(())
            }
            Input::Delete {
                thread,
                after_turns,
                resend,
            } => {
                let crossed = self.crossed.iter().position(|&crossed| crossed == thread);
                if let Some(at) = crossed {
                    self.crossed.swap_remove(at);
                }
                // This connection already carries the answer a crossed resend asks for.
                if !(crossed.is_some() && resend) {
                    self.delete(thread, after_turns, effects);
                }
                Ok(())
            }
            Input::Deleted {
                thread,
                outcome,
                last_run,
            } => self.deleted(thread, outcome, last_run, effects),
            _ => Err(Stale),
        }
    }

    /// The shell asked to delete `thread`. A delete already in flight answers for this one too.
    fn delete(&mut self, thread: ThreadId, after_turns: u32, effects: &mut Vec<Effect>) {
        if let Some(entry) = self
            .deleting
            .iter_mut()
            .find(|entry| entry.thread == thread)
        {
            entry.watermark = Some(after_turns);
            return;
        }
        if self.deleting.len() >= MAX_DELETING || self.fenced_for_good().contains(&thread) {
            let refused = ControlToShell::ThreadDeleted {
                thread,
                outcome: Deleted::NotHidden,
                last_run: None,
            };
            effects.push(Effect::Control(refused));
            self.refused_delete = true;
            return;
        }
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.thread == thread)
            && let Some(current) = self.detach()
        {
            let deleted = RunEnd::Interrupted(Interruption::Deleted);
            self.end(current, deleted, None, Notify::Shell, effects);
        }
        if let Some(current) = self
            .current
            .as_ref()
            .filter(|current| current.key_granted && current.sent.contains(&thread))
        {
            self.fail(current.id, Failure::Engine, effects)
                .expect("the run is current");
        }
        let held = self.leased().contains(&thread);
        self.deleting.push(Deleting {
            thread,
            watermark: Some(after_turns),
            held,
        });
        self.expose(thread);
        self.fence_mcp(effects);
        if !held {
            effects.push(Effect::Store(StoreOp::Delete { thread }));
        }
    }

    /// The store answered a delete. Once the thread is hidden its runs and scenes retire: their
    /// later replies are stale, and the shell hears which scenes left.
    pub(super) fn deleted(
        &mut self,
        thread: ThreadId,
        outcome: Deleted,
        stored: Option<RunId>,
        effects: &mut Vec<Effect>,
    ) -> Result<(), Stale> {
        let at = self
            .deleting
            .iter()
            .position(|entry| entry.thread == thread)
            .ok_or(Stale)?;
        let Deleting { watermark, .. } = self.deleting.remove(at);
        if watermark.is_none() {
            self.crossed.push(thread);
        }
        self.unblock(effects);
        if outcome == Deleted::NotHidden {
            let answer = ControlToShell::ThreadDeleted {
                thread,
                outcome,
                last_run: None,
            };
            effects.push(Effect::Control(answer));
            self.drawing_not_deleted(thread, effects);
            return Ok(());
        }
        self.drawing_deleted(thread, effects);
        // Before the runs retire: a turn still held behind an older outcome has no row yet.
        let named = self
            .current
            .iter()
            .chain(&self.ending)
            .filter(|run| run.thread == thread)
            .map(|run| run.id)
            .max();
        if let Some(before) = watermark {
            self.fence_turns(thread, before, effects);
        }
        debug_assert!(
            self.current.as_ref().is_none_or(|run| run.thread != thread),
            "a turn naming a thread being deleted is refused"
        );
        let removed = self.remove_thread_scenes(thread);
        effects.push(Effect::Control(ControlToShell::ThreadDeleted {
            thread,
            outcome,
            last_run: stored.max(named),
        }));
        Self::revoke_thread_scenes(removed, effects);
        self.ending.retain(|run| {
            if run.thread != thread {
                return true;
            }
            if run.ending.as_ref().is_some_and(Ending::data_end_unissued) {
                effects.push(Effect::Data(DataToShell::RunEnd { run: run.id }));
            }
            false
        });
        Ok(())
    }

    fn fence_turns(&mut self, thread: ThreadId, before: u32, effects: &mut Vec<Effect>) {
        if self.turns_read >= before {
            return;
        }
        if let Some((_, previous)) = self.fenced.iter_mut().find(|(id, _)| *id == thread) {
            *previous = (*previous).max(before);
        } else if thread != self.main_thread
            && self
                .fenced
                .iter()
                .filter(|(id, _)| *id != self.main_thread)
                .count()
                >= MAX_PENDING_DELETES
        {
            effects.push(Effect::Broken("more deletes fenced than the shell holds"));
        } else {
            self.fenced.push((thread, before));
        }
    }

    fn remove_thread_scenes(&mut self, thread: ThreadId) -> Vec<SceneId> {
        let mut removed = Vec::new();
        self.scenes.retain(|state| {
            if state.thread == thread {
                removed.push(state.scene);
                return false;
            }
            true
        });
        removed
    }

    fn revoke_thread_scenes(removed: Vec<SceneId>, effects: &mut Vec<Effect>) {
        if !removed.is_empty() {
            effects.push(Effect::RevokeScenes {
                scenes: removed.clone(),
            });
            effects.push(Effect::Data(DataToShell::ScenesRemoved { scenes: removed }));
        }
    }
}

fn main_chat_answer(key: ClearMainKey, thread: ThreadId, outcome: ClearChatOutcome) -> Effect {
    Effect::Control(ControlToShell::MainChatCleared {
        request: key.request,
        thread,
        outcome,
    })
}
