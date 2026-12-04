//! The store's thread: one thread owns the connection and runs the coordinator's store
//! operations in order, answering with acknowledgements. Once no run is active it also runs an
//! owed purge: a helper thread copies the store while this one keeps serving, this one swaps the
//! copy in, and a helper removes the purge's files. Page reads go to the page reader instead, and
//! checkpoints to the checkpoint helper ([`page_reader`]).

mod attention;
mod page_reader;

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kumochi_protocol::message::{
    ClearChatOutcome, ConnectionKind, Deleted, ErrorKey, RunId, SceneId, ThreadId,
};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{oneshot, watch};

use crate::config::DefaultIntent;
use crate::coordinator::{ClearMainKey, Input, ScreenGrantRefusal, StoreOp};
use crate::dispatch::Committed;
use crate::platform::SessionLock;
use crate::store::{
    Cancel, Copied, Deletion, EventKind, NewEvent, Side, Store, StoreError, Swap, UnsentScreen,
    cleared_body,
};
use attention::Attention;
use page_reader::{Barrier, Checkpoints, Exit, Read};

/// How often the thread looks at a running helper.
const POLL: Duration = Duration::from_millis(50);
/// Free space a copy leaves for foreground writes [guess]. shortcut: the snapshot's FTS rebuild
/// may grow it by about the index's size before old segments are freed, which this doesn't
/// count; add `events_fts_idx`'s size once indexes near 256 MiB.
const RESERVE: u64 = 256 * 1024 * 1024;
/// How long a ready swap keeps new reads and checkpoints from starting while it waits for the
/// ones running to end [guess]: a search on a large store takes about 350 ms.
const SWAP_WAIT: Duration = Duration::from_secs(2);

/// When an owed purge is tried.
#[derive(Debug)]
pub(crate) struct Schedule {
    pub(crate) context: crate::config::tuning::ContextTuning,
    /// How long after the last op [guess].
    pub(crate) quiet: Duration,
    /// The wait after an attempt that didn't finish, doubling up to `last_retry`, so a store
    /// that keeps being written, a full disk or a stuck file isn't rewritten constantly [guess].
    pub(crate) first_retry: Duration,
    pub(crate) last_retry: Duration,
    /// The volume's free space for a folder.
    pub(crate) free_space: fn(&Path) -> io::Result<u64>,
    /// Hears every attempt's outcome.
    #[cfg(test)]
    pub(crate) attempts: Option<mpsc::Sender<Attempt>>,
    /// Hears every op as it starts.
    #[cfg(test)]
    pub(crate) observed: Option<UnboundedSender<super::Seen>>,
    /// Gates that each hold one op before it runs.
    #[cfg(test)]
    pub(crate) gates: Option<mpsc::Receiver<Gate>>,
    /// Gates that each hold one page read with a snapshot open.
    #[cfg(test)]
    pub(crate) read_gates: Option<mpsc::Receiver<Gate>>,
    /// Holds the checkpoint helper after each checkpoint.
    #[cfg(test)]
    pub(crate) checkpoint_gate: Option<page_reader::HelperGate>,
    /// Holds the worker after its close signal, before post-close purge cleanup.
    #[cfg(test)]
    pub(crate) after_close: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    /// Where the first copy pauses.
    #[cfg(test)]
    pub(crate) pauses: Option<crate::store::Pauses>,
}

/// Holds the next op `matches` accepts, after it's reported started and before it runs, until
/// the test sends on `release`, so a test can take a lock or reorder pipes first.
#[cfg(test)]
pub(crate) struct Gate {
    pub(crate) matches: fn(&StoreOp) -> bool,
    pub(crate) release: mpsc::Receiver<()>,
}

#[cfg(test)]
impl std::fmt::Debug for Gate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gate").finish_non_exhaustive()
    }
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            context: crate::config::tuning::ContextTuning::default(),
            quiet: Duration::from_millis(200),
            first_retry: Duration::from_secs(60),
            last_retry: Duration::from_mins(30),
            free_space: crate::platform::free_space,
            #[cfg(test)]
            attempts: None,
            #[cfg(test)]
            observed: None,
            #[cfg(test)]
            gates: None,
            #[cfg(test)]
            read_gates: None,
            #[cfg(test)]
            checkpoint_gate: None,
            #[cfg(test)]
            after_close: None,
            #[cfg(test)]
            pauses: None,
        }
    }
}

/// What a purge attempt came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Attempt {
    /// A run was active, so it waits for the next op.
    Busy,
    /// An op arrived during the copy, or after it, so the copy was thrown away.
    Stale,
    /// A reader kept the old file open past `SWAP_WAIT`.
    Blocked,
    /// The volume hasn't room for the copies and the foreground's reserve.
    NoRoom,
    /// SQLite or the file system failed.
    Failed,
    /// The clean copy replaced the store and every purge file is gone.
    Done,
}

/// The one purge job running on a helper thread. Only one runs at a time, so a removal never
/// takes a later copy's file.
enum Job {
    /// A copy; any write stops it, and waits until it has let go of the live store.
    Copy {
        cancel: Arc<Cancel>,
        helper: JoinHandle<Result<Option<Copied>, StoreError>>,
    },
    /// Removing the purge's files: the old store after a swap, an unused copy, or what a crash
    /// left. Ops don't stop it, and it runs during runs too: until it's done, the old store's
    /// deleted text is still on disk.
    Remove {
        helper: JoinHandle<io::Result<()>>,
        /// What the attempt came to once the files are gone; `None` goes on to an owed copy.
        then: Option<Attempt>,
    },
}

impl Job {
    fn is_finished(&self) -> bool {
        match self {
            Self::Copy { helper, .. } => helper.is_finished(),
            Self::Remove { helper, .. } => helper.is_finished(),
        }
    }

    /// Waits for the helper; false when it panicked.
    fn join(self) -> bool {
        match self {
            Self::Copy { helper, .. } => helper.join().is_ok(),
            Self::Remove { helper, .. } => helper.join().is_ok(),
        }
    }
}

/// The purge's side of the thread: what's running and when to try next.
struct Purger {
    schedule: Schedule,
    next: Option<Instant>,
    retry: Duration,
    job: Option<Job>,
    /// A clean copy waiting for the side connections, and since when.
    swap: Option<(Copied, Instant)>,
    side: Arc<Side>,
    main_clear: Option<(ClearMainKey, ThreadId, UnboundedSender<Input>)>,
    history_cleanup: watch::Sender<bool>,
}

impl Purger {
    /// Due at once when a purge is owed or its files are left from an earlier session.
    fn new(schedule: Schedule, store: &Store) -> Self {
        let due = store.purge_pending() || store.leftovers().exist();
        Self {
            retry: schedule.first_retry,
            next: due.then(Instant::now),
            schedule,
            job: None,
            swap: None,
            side: store.side(),
            main_clear: None,
            history_cleanup: watch::channel(due).0,
        }
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "publishes the durable purge marker as a single bit"
    )]
    fn publish_cleanup(&self, owed: bool) {
        self.history_cleanup
            .send_if_modified(|pending| std::mem::replace(pending, owed) != owed);
    }

    /// How long the thread may wait for an op before the purge needs it.
    fn timeout(&self) -> Option<Duration> {
        if self.job.is_some() || self.swap.is_some() {
            return Some(POLL);
        }
        self.next
            .map(|at| at.saturating_duration_since(Instant::now()))
    }

    /// A write is about to run, so a running copy is stale. It stops, and the write waits until
    /// the copy holds no snapshot of the live store, which would keep the write's pages in the
    /// WAL for a later commit to checkpoint. The rest of the copy's work goes on off this thread.
    /// A swap waiting for the side connections is given up, and they start work again.
    fn op_arriving(&self) {
        if let Some(Job::Copy { cancel, .. }) = &self.job {
            cancel.stop_and_release();
        }
        if self.swap.is_some() {
            self.side.end_swap();
        }
    }

    /// An op ran: a copy that waited to swap is removed, and an owed purge waits for quiet
    /// again, but no sooner than a retry already set.
    fn op_arrived(&mut self, store: &Store) {
        if self.swap.take().is_some() {
            self.remove(store, Some(Attempt::Stale));
        }
        if self.job.is_none() && store.purge_pending() {
            let quiet = Instant::now() + self.schedule.quiet;
            self.next = Some(self.next.map_or(quiet, |next| next.max(quiet)));
        }
    }

    /// The wait for an op ran out: finishes a job that's done, or starts one that's due.
    fn tick(&mut self, store: &mut Store) {
        if let Some((copied, since)) = self.swap.take() {
            return self.try_swap(store, copied, since);
        }
        let Some(job) = self.job.take_if(|job| job.is_finished()) else {
            if self.job.is_none() && self.next.is_some_and(|at| at <= Instant::now()) {
                self.start(store);
            }
            return;
        };
        self.finish(store, job);
    }

    fn finish(&mut self, store: &mut Store, job: Job) {
        match job {
            Job::Copy { helper, .. } => match helper.join() {
                Ok(Ok(Some(copied))) => {
                    self.side.begin_swap();
                    self.try_swap(store, copied, Instant::now());
                }
                Ok(Ok(None)) => self.settle(Attempt::Stale, store),
                Ok(Err(error)) => self.settle(failed(&error), store),
                Err(_) => {
                    tracing::error!("the purge's helper panicked");
                    self.settle(Attempt::Failed, store);
                }
            },
            Job::Remove { helper, then } => match (helper.join(), then) {
                (Ok(Ok(())), Some(attempt)) => self.settle(attempt, store),
                (Ok(Ok(())), None) if store.purge_pending() => self.next = Some(Instant::now()),
                (Ok(Ok(())), None) => self.settle(Attempt::Done, store),
                (Ok(Err(error)), _) => {
                    tracing::warn!(kind = ?error.kind(), code = ?error.raw_os_error(), "a purge file couldn't be removed; it's retried later");
                    self.settle(Attempt::Failed, store);
                }
                (Err(_), _) => {
                    tracing::error!("the purge's helper panicked");
                    self.settle(Attempt::Failed, store);
                }
            },
        }
    }

    /// Swaps the copy in. While a side connection is in use it waits, polled, up to `SWAP_WAIT`
    /// since `since`, and none starts new work meanwhile.
    fn try_swap(&mut self, store: &mut Store, copied: Copied, since: Instant) {
        let attempt = match store.swap(&copied) {
            Ok(Swap::Blocked) if since.elapsed() < SWAP_WAIT => {
                #[cfg(test)]
                if let Some(observed) = &self.schedule.observed {
                    observed.send(super::Seen::SwapWaiting).ok();
                }
                self.swap = Some((copied, since));
                return;
            }
            Ok(Swap::Done) => Attempt::Done,
            Ok(Swap::Stale) => Attempt::Stale,
            Ok(Swap::Blocked) => Attempt::Blocked,
            Err(error) => failed(&error),
        };
        self.side.end_swap();
        // The old store, or the copy the swap didn't use, is left to remove.
        self.remove(store, Some(attempt));
    }

    /// Removes what an earlier attempt left, or else copies the store if a purge is owed, no
    /// run is active and the volume has room.
    fn start(&mut self, store: &mut Store) {
        if let Err(error) = store.reconnect() {
            return self.settle(failed(&error), store);
        }
        if store.leftovers().exist() {
            return self.remove(store, None);
        }
        let owed = match store.owed() {
            Ok(Some(owed)) => owed,
            // The swap went through but a failed reopen kept it from settling.
            Ok(None) if !store.purge_pending() => return self.settle(Attempt::Done, store),
            Ok(None) => return self.settle(Attempt::Busy, store),
            Err(error) => return self.settle(failed(&error), store),
        };
        match (self.schedule.free_space)(owed.folder()) {
            Ok(free) if free >= owed.needs().saturating_add(RESERVE) => {}
            Ok(_) => return self.settle(Attempt::NoRoom, store),
            Err(error) => return self.settle(failed(&StoreError::Purge(error)), store),
        }
        #[cfg(test)]
        let cancel = (self.schedule.pauses.take()).map_or_else(Cancel::default, Cancel::pausing);
        #[cfg(not(test))]
        let cancel = Cancel::default();
        let cancel = Arc::new(cancel);
        let cancelling = Arc::clone(&cancel);
        match thread::Builder::new()
            .name("purge".to_owned())
            .spawn(move || owed.copy(&cancelling))
        {
            Ok(helper) => self.job = Some(Job::Copy { cancel, helper }),
            Err(error) => {
                tracing::error!(kind = ?error.kind(), code = ?error.raw_os_error(), "the purge's helper didn't start");
                self.settle(Attempt::Failed, store);
            }
        }
    }

    fn remove(&mut self, store: &Store, then: Option<Attempt>) {
        let leftovers = store.leftovers();
        match thread::Builder::new()
            .name("purge".to_owned())
            .spawn(move || leftovers.remove())
        {
            Ok(helper) => self.job = Some(Job::Remove { helper, then }),
            Err(error) => {
                tracing::error!(kind = ?error.kind(), code = ?error.raw_os_error(), "the purge's helper didn't start");
                self.settle(Attempt::Failed, store);
            }
        }
    }

    fn settle(&mut self, attempt: Attempt, store: &Store) {
        let now = Instant::now();
        let clean =
            attempt == Attempt::Done && !store.purge_pending() && !store.leftovers().exist();
        self.next = match attempt {
            // A deletion while the files were removed owes another purge.
            Attempt::Done => (!clean).then(|| now + self.schedule.quiet),
            Attempt::Busy => None,
            Attempt::Stale | Attempt::Blocked | Attempt::NoRoom | Attempt::Failed => {
                let at = now + self.retry;
                self.retry = (self.retry * 2).min(self.schedule.last_retry);
                Some(at)
            }
        };
        if attempt == Attempt::Done {
            self.retry = self.schedule.first_retry;
            if clean {
                if let Some((key, thread, acks)) = self.main_clear.take() {
                    answer(&acks, Input::MainChatPurged { key, thread });
                }
                self.publish_cleanup(false);
            }
        }
        #[cfg(test)]
        if let Some(attempts) = &self.schedule.attempts {
            attempts.send(attempt).ok();
        }
    }

    /// Tells a running copy to stop, and hands back the job to wait for.
    fn stop(self) -> Option<Job> {
        self.op_arriving();
        self.job
    }
}

fn failed(error: &StoreError) -> Attempt {
    tracing::error!(%error, "the purge failed; it's retried later");
    Attempt::Failed
}

#[derive(Debug)]
pub(crate) struct StoreThread {
    card_side: Arc<Side>,
    ops: mpsc::Sender<StoreOp>,
    reads: mpsc::Sender<Read>,
    /// Ops other than reads queued so far; a read waits until that many have finished.
    accepted: AtomicU64,
    history_cleanup: watch::Receiver<bool>,
    /// Fires after queued ops and reads finish, the store closes and its reply sender drops.
    done: oneshot::Receiver<()>,
}

#[cfg(test)]
pub(crate) use page_reader::REFUSE_SPAWN;

impl StoreThread {
    /// Starts the thread that owns `store`. It keeps `custody`, the profile's writer lock, until
    /// its last helper ends: past close's acknowledgement and any caller's wait that timed out.
    pub(crate) fn spawn(
        mut store: Store,
        custody: Arc<SessionLock>,
        acks: UnboundedSender<Input>,
        #[cfg_attr(not(test), expect(unused_mut, reason = "tests take the read gates"))]
        mut schedule: Schedule,
    ) -> std::io::Result<Self> {
        let (ops_tx, ops) = mpsc::channel::<StoreOp>();
        let (reads_tx, reads) = mpsc::channel();
        let (finished, done) = oneshot::channel();
        let card_side = store.side();
        // Made first, so a failed start below stops whatever already started.
        let exit = Exit {
            side: store.side(),
            barrier: Arc::new(Barrier::new(
                #[cfg(test)]
                schedule.observed.clone(),
            )),
            checkpoints: Arc::new(Checkpoints::default()),
        };
        let helper = page_reader::spawn_helper(
            &exit,
            #[cfg(test)]
            schedule.checkpoint_gate.take(),
        )?;
        let reader = page_reader::spawn_reader(
            reads,
            &exit,
            acks.clone(),
            schedule.context,
            #[cfg(test)]
            page_reader::Hooks {
                observed: schedule.observed.clone(),
                gates: schedule.read_gates.take(),
            },
        )?;
        #[cfg(test)]
        let after_close = schedule.after_close.take();
        let mut purger = Purger::new(schedule, &store);
        let history_cleanup = purger.history_cleanup.subscribe();
        thread::Builder::new()
            .name("store".to_owned())
            .spawn(move || {
                // Every queued op runs, even with nobody left to hear the acknowledgement.
                // shortcut: in a debug build a panic here leaves queued ops unanswered, so their runs
                // never leave the coordinator and new turns stop once 16 pile up; release builds
                // abort on panic instead. Restart the brain on a store panic once it has a supervisor.
                // shortcut: Quit before the correction commits leaves crash uncertainty; persist
                // no retry state unless this must survive a restart.
                let mut screen_repairs = BTreeMap::new();
                let mut attention = Attention::new();
                #[cfg(test)]
                let mut gates: Vec<Gate> = Vec::new();
                while let Some(op) = attention.next_op(&ops, &mut store, &mut purger, &acks) {
                    #[cfg(test)]
                    {
                        if let Some(observed) = &purger.schedule.observed {
                            observed.send(super::Seen::StoreOpStarted(op.clone())).ok();
                        }
                        if let Some(added) = &purger.schedule.gates {
                            gates.extend(added.try_iter());
                        }
                        if let Some(at) = gates.iter().position(|gate| (gate.matches)(&op)) {
                            gates.remove(at).release.recv().ok();
                        }
                    }
                    let write =
                        attention.serve(&mut store, &mut purger, &acks, &mut screen_repairs, op);
                    exit.barrier.complete();
                    if write {
                        exit.checkpoints.raise();
                        #[cfg(test)]
                        if let Some(observed) = &purger.schedule.observed {
                            observed.send(super::Seen::CheckpointOwed).ok();
                        }
                    }
                }
                let job = purger.stop();
                // Every queued read's ops have run, so the reader finishes them and ends.
                if reader.join().is_err() {
                    tracing::error!("the page reader panicked");
                }
                drop(exit);
                if helper.join().is_err() {
                    tracing::error!("the checkpoint helper panicked");
                }
                drop(store);
                drop(acks);
                if finished.send(()).is_err() {
                    tracing::debug!("nobody waited for the store to close");
                }
                #[cfg(test)]
                tests::after_close(after_close);
                // After the store closed: a copy's sync and a removal can't be stopped, and close
                // needn't wait for them. Files the exit cuts short are removed at the next start.
                if job.is_some_and(|job| !job.join()) {
                    tracing::error!("the purge's helper panicked");
                }
                drop(custody);
            })?;
        Ok(Self {
            card_side,
            ops: ops_tx,
            reads: reads_tx,
            accepted: AtomicU64::new(0),
            history_cleanup,
            done,
        })
    }

    pub(crate) fn history_cleanup(&self) -> watch::Receiver<bool> {
        self.history_cleanup.clone()
    }

    /// Queues an operation, a page read or a context build with the page reader. False when the thread has gone,
    /// which only a panic there causes.
    pub(crate) fn send(&self, op: StoreOp) -> bool {
        if let StoreOp::ReadCards { cards } = &op
            && self.card_side.register_cards(cards).is_err()
        {
            return false;
        }
        if matches!(
            op,
            StoreOp::ReadPage { .. }
                | StoreOp::ReadModel(_)
                | StoreOp::ReadCall(_)
                | StoreOp::ReadHold(_)
                | StoreOp::ReadCards { .. }
                | StoreOp::BuildContext(_)
                | StoreOp::ReadJob(_)
                | StoreOp::CompactContext(_)
        ) {
            let stamp = self.accepted.load(Ordering::Relaxed);
            return self.reads.send(Read { stamp, op }).is_ok();
        }
        let sent = self.ops.send(op).is_ok();
        if sent {
            self.accepted.fetch_add(1, Ordering::Relaxed);
        }
        sent
    }

    #[cfg(all(test, windows))]
    pub(super) fn take_close_receipt(&mut self) -> oneshot::Receiver<()> {
        std::mem::replace(&mut self.done, oneshot::channel().1)
    }

    /// Lets the queued operations and reads finish, then closes the store; a running copy stops,
    /// and the purge stays owed. The receiver fires after the store closes and its reply sender
    /// drops, and fails if the thread panicked; nothing blocks on the thread itself.
    pub(crate) fn close(self) -> oneshot::Receiver<()> {
        drop(self.ops);
        self.done
    }
}

#[expect(clippy::too_many_lines, reason = "one short arm per store op")]
fn serve_op(
    store: &mut Store,
    purger: &mut Purger,
    acks: &UnboundedSender<Input>,
    screen_repairs: &mut BTreeMap<RunId, UnsentScreen>,
    op: StoreOp,
) -> bool {
    // A refused non-build authorization must not commit or announce unrelated repairs.
    if !screen_repairs.is_empty()
        && !matches!(&op, StoreOp::GrantScreen { lease }
            if !matches!(lease.key, crate::coordinator::SendKey::Build(_)))
    {
        purger.op_arriving();
        if store.reconnect().is_ok() {
            screen_repairs.retain(
                |run, correction| match store.repair_screen(*run, *correction) {
                    Ok(thread) => {
                        if let Some(thread) = thread {
                            answer(acks, Input::ScreenRepaired { thread });
                        }
                        false
                    }
                    Err(_) => true,
                },
            );
        }
        purger.op_arrived(store);
    }
    match op {
        StoreOp::Issue {
            serial,
            write,
            scope,
        } => {
            purger.op_arriving();
            let reply = store
                .reconnect()
                .and_then(|()| store.issue_write(&write, scope.as_ref()))
                .map_err(|_| ());
            if reply.is_err() {
                tracing::warn!("an issue store operation failed");
            }
            let refresh = matches!(reply, Ok(crate::issues::Answer::Changed(_)));
            answer(acks, Input::IssueWritten { serial, reply });
            purger.op_arrived(store);
            refresh
        }
        StoreOp::Drawing { serial, write } => {
            purger.op_arriving();
            let reply = store
                .reconnect()
                .and_then(|()| store.drawing_write(&write))
                .map_err(|_| ());
            #[cfg(all(windows, any(debug_assertions, feature = "gate-draw-replay")))]
            if let (
                Ok(crate::drawing::Reply::Step(scene)),
                crate::drawing::Write::Step { run, step, .. },
            ) = (&reply, &write)
                && let Some(observation) =
                    crate::connections::model::text_observation::Observation::drawing()
            {
                observation.mark_draw(
                    *run,
                    crate::platform::qpc_now(),
                    crate::connections::model::text_observation::DrawStage::Durable {
                        scene: *scene,
                        step: step.id.as_str(),
                    },
                );
            }
            if reply.is_err() {
                tracing::warn!("a drawing store operation failed");
            }
            answer(acks, Input::DrawingWritten { serial, reply });
            purger.op_arrived(store);
            false
        }
        StoreOp::ReadPage { .. }
        | StoreOp::ReadModel(_)
        | StoreOp::ReadCall(_)
        | StoreOp::ReadHold(_)
        | StoreOp::ReadCards { .. }
        | StoreOp::BuildContext(_)
        | StoreOp::ReadJob(_)
        | StoreOp::CompactContext(_) => {
            unreachable!("StoreThread::send hands reads to the reader")
        }
        StoreOp::ClearScenes { scenes } => {
            purger.op_arriving();
            answer(acks, clear(store, scenes));
            purger.op_arrived(store);
            false
        }
        StoreOp::KeepScene { scene, revealed } => {
            purger.op_arriving();
            let ok = match store
                .reconnect()
                .and_then(|()| store.keep_scene(scene, &revealed))
            {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(%error, "a kept selection failed; it's retried");
                    false
                }
            };
            answer(acks, Input::SceneKept { scene, ok });
            purger.op_arrived(store);
            false
        }
        StoreOp::Delete { thread } => {
            purger.op_arriving();
            let reply = delete(store, thread);
            let refresh = !matches!(
                reply,
                Input::Deleted {
                    outcome: Deleted::NotHidden,
                    ..
                }
            );
            if store.purge_pending() {
                purger.publish_cleanup(true);
            }
            answer(acks, reply);
            purger.op_arrived(store);
            refresh
        }
        StoreOp::ClearMain { key, thread } => {
            purger.op_arriving();
            let outcome = match store.reconnect().and_then(|()| store.clear_main(thread)) {
                Ok((_, last_run)) => {
                    purger.main_clear = Some((key, thread, acks.clone()));
                    ClearChatOutcome::CleanupPending { last_run }
                }
                Err(StoreError::ClearBusy) => ClearChatOutcome::Busy,
                Err(error) => {
                    tracing::warn!(%error, "the main chat wasn't cleared");
                    ClearChatOutcome::Failed
                }
            };
            if store.purge_pending() {
                purger.publish_cleanup(true);
            }
            answer(acks, Input::MainChatStored { key, outcome });
            purger.op_arrived(store);
            false
        }
        StoreOp::WatchTaskAttention { .. } => {
            unreachable!("the ordered writer owns the pair's attention watch")
        }
        StoreOp::AcknowledgeTaskDone {
            session,
            thread,
            run,
        } => {
            purger.op_arriving();
            let applied = store
                .reconnect()
                .and_then(|()| store.acknowledge_task_done(thread, run))
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "a Done acknowledgment wasn't stored");
                    false
                });
            if applied {
                answer(acks, Input::TaskDoneAcknowledged { session });
            }
            purger.op_arrived(store);
            applied
        }
        StoreOp::EraseAdmits { key } => {
            purger.op_arriving();
            let admitted = match store.reconnect().and_then(|()| store.erase_admits()) {
                Ok(admitted) => Some(admitted),
                Err(error) => {
                    tracing::warn!(%error, "an erase couldn't be checked");
                    None
                }
            };
            answer(acks, Input::EraseChecked { key, admitted });
            purger.op_arrived(store);
            false
        }
        StoreOp::SetTitle {
            thread,
            title,
            source,
            job,
        } => {
            purger.op_arriving();
            let applied = match store
                .reconnect()
                .and_then(|()| store.set_title(thread, &title, source))
            {
                Ok(applied) => applied,
                Err(error) => {
                    tracing::warn!(%error, "a title wasn't stored");
                    false
                }
            };
            answer(acks, Input::TitleSet { job, applied });
            purger.op_arrived(store);
            applied
        }
        StoreOp::StoreSummary {
            owner,
            thread,
            generation,
            covers,
            text,
            model,
        } => {
            purger.op_arriving();
            let applied = match store.reconnect().and_then(|()| {
                store.store_summary(thread, generation, covers, &text.0, model.as_deref())
            }) {
                Ok(applied) => applied,
                Err(error) => {
                    tracing::warn!(%error, "a summary wasn't stored");
                    false
                }
            };
            answer(acks, Input::SummaryStored { owner, applied });
            purger.op_arrived(store);
            false
        }
        StoreOp::CommitCall(call) => {
            purger.op_arriving();
            let outcome = store
                .reconnect()
                .and_then(|()| store.commit_call(&call))
                .unwrap_or_else(|_| {
                    tracing::warn!("a tool call wasn't stored");
                    Committed::Failed
                });
            let refresh = outcome == Committed::Done
                && matches!(call.write, crate::dispatch::LocalWrite::DraftIssue { .. });
            answer(
                acks,
                Input::CallCommitted {
                    key: call.key,
                    outcome,
                    then: call.then,
                },
            );
            purger.op_arrived(store);
            refresh
        }
        StoreOp::SetModel {
            session,
            request,
            thread,
            choice,
        } => {
            purger.op_arriving();
            let result = store
                .reconnect()
                .and_then(|()| store.set_model(thread, choice.as_ref()))
                .unwrap_or_else(|_| {
                    tracing::warn!("a model choice wasn't stored");
                    kumochi_protocol::message::ChoiceRead::Failed
                });
            answer(
                acks,
                Input::ModelSet {
                    session,
                    request,
                    thread,
                    result,
                },
            );
            purger.op_arrived(store);
            false
        }
        StoreOp::Heard { run, heard } => {
            purger.op_arriving();
            // shortcut: failure leaves unknown; add bounded retry ownership if a future consumer
            // requires stronger durability.
            if store
                .reconnect()
                .and_then(|()| store.heard(run, heard))
                .is_err()
            {
                tracing::warn!("a heard point wasn't stored");
            }
            purger.op_arrived(store);
            false
        }
        StoreOp::GrantScreen { lease } => {
            let crate::coordinator::SendKey::Build(key) = lease.key else {
                answer(
                    acks,
                    Input::ScreenGrantStored {
                        lease,
                        result: Err(ScreenGrantRefusal::NotBuild),
                    },
                );
                return false;
            };
            // With an old correction still owed, no new picture can add to the in-flight cohort.
            let stored = screen_repairs.is_empty() && {
                purger.op_arriving();
                let stored = store
                    .reconnect()
                    .and_then(|()| store.grant_screen(key.run))
                    .inspect_err(|_| tracing::warn!("a picture authorization wasn't stored"));
                purger.op_arrived(store);
                matches!(stored, Ok(true))
            };
            answer(
                acks,
                Input::ScreenGrantStored {
                    lease,
                    result: stored.then_some(()).ok_or(ScreenGrantRefusal::Store),
                },
            );
            false
        }
        StoreOp::RestoreScreen { run } => {
            purger.op_arriving();
            if store
                .reconnect()
                .and_then(|()| store.restore_screen(run))
                .is_err()
            {
                tracing::warn!("an unsent picture's authorization wasn't cleared");
            }
            purger.op_arrived(store);
            false
        }
        op @ (StoreOp::RepairScreen { run, .. }
        | StoreOp::WithdrawScreen { run }
        | StoreOp::CantSeeScreen { run }) => {
            let (correction, retain) = match op {
                StoreOp::RepairScreen { correction, .. } => (correction, true),
                StoreOp::WithdrawScreen { .. } => (UnsentScreen::Withdrawn, false),
                _ => (UnsentScreen::ModelCantSee, false),
            };
            purger.op_arriving();
            let mut correct = || {
                store
                    .reconnect()
                    .and_then(|()| store.unsent_screen(run, correction))
            };
            if correct().or_else(|_| correct()).is_err() {
                if retain {
                    screen_repairs.insert(run, correction);
                }
                tracing::warn!("an unsent screen's correction wasn't stored");
            } else {
                screen_repairs.remove(&run);
            }
            purger.op_arrived(store);
            false
        }
        StoreOp::SentScreen { run } => {
            purger.op_arriving();
            if store
                .reconnect()
                .and_then(|()| store.sent_screen(run))
                .is_err()
            {
                tracing::warn!("a sent screen's mark wasn't stored");
            }
            purger.op_arrived(store);
            false
        }
        StoreOp::BeginTurn {
            thread,
            title,
            run,
            text,
            screen,
            local_default,
            local,
        } => write(store, purger, acks, run, "turn", |store| {
            // A local task's turn is kept only bound to the server it arrived under; one that
            // inherits a local default, or a default that can't be read and may name it, never.
            let refused = match (store.saved_route(thread)?, local_default) {
                (Some(ConnectionKind::LocalChat), _) => {
                    let Some(tag) = local else {
                        return Ok(Input::TurnRefused {
                            run,
                            reason: ErrorKey::LocalOff.into(),
                        });
                    };
                    if screen.is_some() {
                        return Ok(Input::TurnRefused {
                            run,
                            reason: ErrorKey::ScreenUnavailable.into(),
                        });
                    }
                    let tag = crate::context::ConnectionTag(tag);
                    return Ok(if store.begin_local_turn(thread, tag, run, &text)? {
                        Input::TurnStored { run }
                    } else {
                        Input::TurnRefused {
                            run,
                            reason: crate::coordinator::model_unavailable(),
                        }
                    });
                }
                (None, DefaultIntent::Local) => Some(ErrorKey::LocalOff.into()),
                (None, DefaultIntent::Unknown) => Some(ErrorKey::ConfigUnreadable.into()),
                _ => None,
            };
            if let Some(reason) = refused {
                return Ok(Input::TurnRefused { run, reason });
            }
            store
                .begin_held_turn(thread, title.as_deref(), run, &text, screen)
                .map(|()| Input::TurnStored { run })
        }),
        StoreOp::CommitStep {
            thread,
            run,
            text,
            scene,
            index,
            step,
        } => write(store, purger, acks, run, "step", |store| {
            let text = text
                .as_ref()
                .map_or_else(Vec::new, crate::coordinator::ReplyText::events);
            store
                .commit_step((thread, run), &text, scene, index, &step.label)
                .map(|scene| Input::StepStored {
                    run,
                    index,
                    step,
                    scene,
                })
        }),
        StoreOp::RoundItems(round) => write(store, purger, acks, round.run, "round", |store| {
            let ids = (round.thread, round.run);
            let text = round
                .text
                .as_ref()
                .map_or_else(Vec::new, crate::coordinator::ReplyText::events);
            match round.connection.kind {
                ConnectionKind::AnthropicKey if round.items.is_empty() => store
                    .append_key_round_events(
                        ids,
                        round.connection.tag,
                        &text,
                        &round.key_calls,
                        &round.calls,
                        round.picture_model.as_ref(),
                    ),
                // `append_round` refuses the key's route, so its opaque items are never written.
                _ if round.key_calls.is_empty() => store.append_round_events(
                    ids,
                    round.connection,
                    &text,
                    &round.items,
                    &round.calls,
                    round.picture_model.as_ref(),
                ),
                _ => Err(StoreError::RoundRecord),
            }
            .map(|()| Input::RoundStored {
                run: round.run,
                round: round.round,
            })
        }),
        StoreOp::EndRun {
            thread,
            run,
            text,
            revealed,
            clear,
            end,
            screen,
        } => write(store, purger, acks, run, "outcome", |store| {
            let revealed = revealed.map(|steps| serde_json::json!(steps).to_string());
            let clear = clear.map(cleared_body);
            let mut events = text
                .as_ref()
                .map_or_else(Vec::new, crate::coordinator::ReplyText::events);
            if let Some(revealed) = &revealed {
                events.push(NewEvent {
                    kind: EventKind::Revealed,
                    text: None,
                    body: Some(revealed.as_str()),
                });
            }
            if let Some(clear) = &clear {
                events.push(NewEvent {
                    kind: EventKind::SceneCleared,
                    text: None,
                    body: Some(clear.as_str()),
                });
            }
            let result = store.end_run_with_screen(thread, run, &events, end, screen);
            let result = if result.is_err() && screen.is_some() {
                store.end_run_with_screen(thread, run, &events, end, screen)
            } else {
                result
            };
            if result.is_ok() && screen.is_some() {
                screen_repairs.remove(&run);
            }
            result.map(|()| Input::RunStored { run })
        }),
    }
}

/// Deletes a thread; an unavailable store hides nothing. A failure is logged by kind only.
fn delete(store: &mut Store, thread: ThreadId) -> Input {
    let deletion = match store.reconnect() {
        Ok(()) => store.delete(thread),
        Err(error) => Deletion {
            outcome: Deleted::NotHidden,
            last_run: None,
            error: Some(error),
        },
    };
    if let Some(error) = &deletion.error {
        tracing::warn!(%error, outcome = ?deletion.outcome, "a delete didn't finish");
    }
    Input::Deleted {
        thread,
        outcome: deletion.outcome,
        last_run: deletion.last_run,
    }
}

/// Writes a clear. A failed one is logged for retry.
fn clear(store: &mut Store, scenes: Vec<SceneId>) -> Input {
    let ok = match store.reconnect().and_then(|()| store.clear_scenes(&scenes)) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(%error, "a clear failed; it's retried");
            false
        }
    };
    Input::ScenesCleared { scenes, ok }
}

/// Runs one write in one transaction and answers it, holding off the purge meanwhile. Errors are
/// logged by classification only, never content. Only committed run boundaries change attention.
fn write(
    store: &mut Store,
    purger: &mut Purger,
    acks: &UnboundedSender<Input>,
    run: RunId,
    what: &'static str,
    op: impl FnOnce(&mut Store) -> Result<Input, StoreError>,
) -> bool {
    purger.op_arriving();
    // After a swap's reopen failed: fails closed until the file opens again.
    let reply = match store.reconnect().map(|()| op(store)) {
        Err(error) => {
            tracing::warn!(%error, "the store is unavailable");
            Input::StoreFailed { run }
        }
        Ok(Err(error)) => {
            tracing::warn!(%error, what, "a store operation failed");
            Input::StoreFailed { run }
        }
        Ok(Ok(stored)) => stored,
    };
    let refresh = matches!(reply, Input::TurnStored { .. } | Input::RunStored { .. });
    answer(acks, reply);
    purger.op_arrived(store);
    refresh
}

fn answer(acks: &UnboundedSender<Input>, reply: Input) {
    if acks.send(reply).is_err() {
        tracing::debug!("an acknowledgement had no listener");
    }
}

#[cfg(test)]
mod tests;
