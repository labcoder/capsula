use std::sync::atomic::{AtomicBool, AtomicU8};
use std::sync::mpsc::TrySendError;
use std::sync::{OnceLock, Weak};
use std::thread::{self, Thread};
use std::time::Instant;

use async_channel::Sender;
use kumochi_protocol::message::{ControlToBrain, Narration, RunOrigin, SegmentId, SettingsView};

use super::{
    Arc, Denied, Ordering, Output, OutputGeneration, OutputOwner, RunId, State, SyncSender,
};
use crate::link::{
    Attendance, HANDSHAKE_TIMEOUT, Shared, narrated::Narrated, queued::MetadataFrame,
};
use crate::speaker::DRAIN;
use crate::speaker::conductor::Assignment;
use crate::speaker::queued::{
    Command, Input, Packet, RATE, Speech, StopSignal, spawn, spawn_plain,
};

#[cfg(test)]
#[path = "queued_tests.rs"]
mod tests;

const LOCAL_QUIET: u8 = 1;
const RECEIPT_QUEUED: u8 = 2;
const RETIRING: u8 = 4;
const REPORT_REFUSED: u8 = 8;
const TAIL_UNAVAILABLE: u8 = 16;
const DATA_ENDED: u8 = 32;
const CONTROL_ENDED: u8 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::link) enum RefusedTail {
    Quiet,
    Unavailable,
}

/// The run a speaking pair's queue holds, as an input that would cut its speech reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveRun {
    Live(RunId),
    /// Its terminal `RunState` came on control: only its audio may still play.
    Ended(RunId),
}

impl ActiveRun {
    pub fn run(self) -> RunId {
        match self {
            Self::Live(run) | Self::Ended(run) => run,
        }
    }
}

pub(in crate::link) enum NarratedReservation {
    Waiting,
    Reserved,
    Drained,
}

pub(in crate::link) type PlaybackStop = arc_swap::ArcSwapOption<(RunId, StopSignal)>;

/// The bound run's presentation evidence, read without the owner's lock. Unlike
/// [`PlaybackStop`], it outlives `RunEnd` so a terminal tail is still named.
pub(in crate::link) type Speaking = arc_swap::ArcSwapOption<(RunId, Speech)>;

/// What keeps a typed turn out of a queued pair, as one read of its blockers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnBlock {
    /// Nothing: the pair takes the turn the ordinary way.
    Open,
    /// Only the named run's owed quiet receipt.
    Speech,
    /// Anything else: a pending turn, a predecessor, a capture, registration or the pair.
    Other,
}

pub(in crate::link) struct Queued {
    closing: Arc<AtomicBool>,
    playback_stop: Arc<PlaybackStop>,
    speaking: Arc<Speaking>,
    deadline: Instant,
    ack: Option<SyncSender<()>>,
    talk_back: Option<bool>,
    default_notice: DefaultNotice,
    switching: Option<TalkBackSwitch>,
    show_screen: Option<bool>,
    wake: Arc<OnceLock<Thread>>,
    stopped: RunId,
    narrated: Option<Arc<Narrated>>,
    predecessor: Option<(RunId, Delivery, Option<Instant>)>,
    early_end: Option<RunId>,
    pending: Option<u32>,
    active: Option<Active>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DefaultNotice {
    Unseen,
    Deferred,
    Retired,
}

#[derive(PartialEq, Eq)]
enum TalkBackSwitch {
    Pending(bool),
    Refused,
}

/// A run's promised steps: committed ones awaiting their announcement, in segment order, then
/// the announced Speech segments and whether each was locally allowed.
#[derive(Default)]
struct Delivery {
    unannounced: Vec<Assignment>,
    announced: Vec<(SegmentId, bool)>,
}

enum DeliveryTarget<'a> {
    Waiting,
    Live(&'a mut Delivery),
    Draining(&'a mut Delivery),
}

struct Active {
    id: RunId,
    input: Option<Input>,
    proof: Arc<AtomicU8>,
    delivery: Option<Delivery>,
    stop_accepted: bool,
    run_end_by: Option<Instant>,
    speech: Speech,
}

impl Queued {
    pub(in crate::link) fn new(
        deadline: Instant,
        ack: SyncSender<()>,
        wake: Arc<OnceLock<Thread>>,
        (closing, playback_stop, speaking): (Arc<AtomicBool>, Arc<PlaybackStop>, Arc<Speaking>),
        narrated: Option<Arc<Narrated>>,
    ) -> Self {
        Self {
            closing,
            playback_stop,
            speaking,
            deadline,
            ack: Some(ack),
            talk_back: None,
            default_notice: DefaultNotice::Unseen,
            switching: None,
            show_screen: None,
            wake,
            stopped: RunId(0),
            narrated,
            predecessor: None,
            early_end: None,
            pending: None,
            active: None,
        }
    }

    pub(super) fn owes(&self) -> bool {
        self.owes_proof(LOCAL_QUIET)
    }

    fn owes_proof(&self, bit: u8) -> bool {
        self.talk_back == Some(true)
            && self
                .active
                .as_ref()
                .is_some_and(|run| run.proof.load(Ordering::Acquire) & bit == 0)
    }

    pub(super) fn close(&mut self) {
        self.speaking.store(None);
        self.ack = None;
        self.predecessor = None;
        if let Some(active) = &mut self.active {
            active.delivery = None;
        }
        self.retire();
    }

    fn retire(&mut self) {
        self.playback_stop.store(None);
        if let Some(run) = &mut self.active {
            run.proof.fetch_or(RETIRING, Ordering::AcqRel);
            drop(run.input.take());
        }
    }

    pub(super) fn refuse(&self) {
        self.closing.store(true, Ordering::Release);
        self.wake();
    }

    pub(super) fn stop(&mut self, run: RunId) -> bool {
        let Some(active) = self.active.as_mut().filter(|active| run <= active.id) else {
            return false;
        };
        if run != active.id {
            return true;
        }
        self.stopped = run;
        active
            .run_end_by
            .get_or_insert(Instant::now() + HANDSHAKE_TIMEOUT);
        let accepted = active.input.as_ref().is_none_or(Input::stop);
        if accepted && let Some(bridge) = &self.narrated {
            active.stop_accepted = true;
            bridge.stop(run);
        }
        self.wake();
        accepted
    }

    fn wake(&self) {
        if let Some(reader) = self.wake.get() {
            reader.unpark();
        }
    }

    fn ready(&self) -> bool {
        self.talk_back.is_some() && self.ack.is_none() && self.switching.is_none()
    }

    /// A turn needs the registration answered, the previous run's receipt and nothing reserved;
    /// while the mic is captured, only a silent pair takes one.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the microphone's capture state is a boolean"
    )]
    fn admits_turn(&self, capturing: bool) -> bool {
        self.turn_block(capturing, None) == TurnBlock::Open
    }

    /// What keeps a turn out; asked about `run`, any other active run is `Other`, and only its
    /// owed quiet receipt, with nothing captured, counts as speech.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the microphone's capture state is a boolean"
    )]
    fn turn_block(&self, capturing: bool, run: Option<RunId>) -> TurnBlock {
        if (capturing && self.talk_back == Some(true))
            || !self.ready()
            || self.pending.is_some()
            || self.predecessor.is_some()
            || run.is_some() && self.active.as_ref().map(|active| active.id) != run
        {
            TurnBlock::Other
        } else if !self.owes_proof(RECEIPT_QUEUED) {
            TurnBlock::Open
        } else if !capturing && run.is_some() {
            TurnBlock::Speech
        } else {
            TurnBlock::Other
        }
    }

    /// What keeps a hold out, asked about `run`: any other active run, or a stop sent for a later
    /// one, is `Other`; a pair that takes holds is `Open` even once `run` left it; and only
    /// `run`'s own speech (its owed quiet receipt, delivery or narration) counts as speech.
    fn hold_block(&self, run: RunId) -> TurnBlock {
        let active = self.active.as_ref().map(|active| active.id);
        if !self.ready()
            || self.show_screen.is_none()
            || self.closing.load(Ordering::Acquire)
            || self.pending.is_some()
            || self.predecessor.is_some()
            || active.is_some_and(|active| active != run)
            || self.stopped > run
        {
            TurnBlock::Other
        } else if self.hold_ready() {
            TurnBlock::Open
        } else if active == Some(run) && self.talk_back == Some(true) {
            TurnBlock::Speech
        } else {
            TurnBlock::Other
        }
    }

    /// A speaking pair also needs the previous run's delivered quiet receipt and nothing reserved.
    fn hold_ready(&self) -> bool {
        self.ready()
            && self.show_screen.is_some()
            && !self.closing.load(Ordering::Acquire)
            && (self.talk_back == Some(false)
                || self.pending.is_none()
                    && self.predecessor.is_none()
                    && !self.owes_proof(RECEIPT_QUEUED)
                    && self.narration_ended(Narrated::idle))
    }

    /// A narrated run is over once its exact `RunEnd` cleared its delivery and its promise handed off.
    fn narration_ended(&self, idle: fn(&Narrated) -> bool) -> bool {
        self.active
            .as_ref()
            .is_none_or(|run| run.delivery.is_none())
            && self.narrated.as_deref().is_none_or(idle)
    }

    fn delivery(&mut self, run: RunId, hold: &AtomicBool) -> Result<DeliveryTarget<'_>, ()> {
        if let Some((_, delivery, _)) = self.predecessor.as_mut().filter(|(id, ..)| *id == run) {
            return Ok(DeliveryTarget::Draining(delivery));
        }
        let current = self.active.as_ref().map_or(RunId(0), |active| active.id);
        let named = self.pending.is_some() || hold.load(Ordering::Acquire);
        if run > current && named && self.early_end != Some(run) {
            return Ok(DeliveryTarget::Waiting);
        }
        let active = self
            .active
            .as_mut()
            .filter(|active| active.id == run)
            .ok_or(())?;
        let delivery = active.delivery.as_mut().ok_or(())?;
        if run <= self.stopped {
            Ok(DeliveryTarget::Draining(delivery))
        } else {
            Ok(DeliveryTarget::Live(delivery))
        }
    }
}

impl State {
    pub(super) fn queued_hold(&self) -> Option<OutputGeneration> {
        if let Output::Queued(output) = self.output
            && self.session.is_some()
            && !self.off
            && self.queued.as_ref().is_some_and(Queued::hold_ready)
        {
            return Some(output);
        }
        None
    }

    fn queue(&mut self, session: u64) -> Option<(OutputGeneration, &mut Queued)> {
        let Output::Queued(output) = self.output else {
            return None;
        };
        if self.session != Some(session) || self.off {
            return None;
        }
        self.queued
            .as_mut()
            .filter(|owner| !owner.closing.load(Ordering::Acquire))
            .map(|owner| (output, owner))
    }

    fn speech_queue(&mut self, session: u64) -> Option<(OutputGeneration, &mut Queued)> {
        self.queue(session)
            .filter(|(_, owner)| owner.talk_back == Some(true) && owner.ready())
    }
}

impl OutputOwner {
    /// The run `session`'s native route is presenting, and when that evidence runs out.
    ///
    /// # Errors
    /// `Busy` on contention.
    pub fn speech(&self, session: u64) -> Result<Option<(RunId, Instant)>, Denied> {
        // The plain lock: refusals a test scripts for the owner's calls aren't spent on this read.
        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::Poisoned(state)) => state.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Err(Denied::Busy),
        };
        Ok(state.queue(session).and_then(|(_, owner)| {
            let active = owner.active.as_ref()?;
            Some((active.id, active.speech.until()?))
        }))
    }

    /// The exact run `session`'s speaking queue holds, and whether its control ended.
    ///
    /// # Errors
    /// `Busy` on contention.
    pub fn active_run(&self, session: u64) -> Result<Option<ActiveRun>, Denied> {
        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::Poisoned(state)) => state.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Err(Denied::Busy),
        };
        Ok(state.speech_queue(session).and_then(|(_, owner)| {
            let active = owner.active.as_ref()?;
            Some(
                if active.proof.load(Ordering::Acquire) & CONTROL_ENDED == 0 {
                    ActiveRun::Live(active.id)
                } else {
                    ActiveRun::Ended(active.id)
                },
            )
        }))
    }

    /// What keeps a typed turn out of `session`'s queue, with `run` the one speech may block it.
    ///
    /// # Errors
    /// `Busy` on contention: ask again, about the same run.
    pub(in crate::link) fn try_turn_block(
        &self,
        session: u64,
        run: RunId,
    ) -> Result<TurnBlock, Denied> {
        let mut state = self.try_lock()?;
        let capturing = state.inhibit.is_some();
        Ok(state.queue(session).map_or(TurnBlock::Other, |(_, owner)| {
            owner.turn_block(capturing, Some(run))
        }))
    }

    /// What keeps a hold out of `session`'s queue, with `run` the one speech may block it.
    ///
    /// # Errors
    /// `Busy` on contention: ask again, about the same run.
    pub(in crate::link) fn try_hold_block(
        &self,
        session: u64,
        run: RunId,
    ) -> Result<TurnBlock, Denied> {
        Ok(self
            .try_lock()?
            .queue(session)
            .map_or(TurnBlock::Other, |(_, owner)| owner.hold_block(run)))
    }

    /// Stops `run`'s audio on `session` locally; nothing it finds refuses the pair.
    ///
    /// # Errors
    /// `Busy` on contention.
    pub fn stop_locally(&self, session: u64, run: RunId) -> Result<(), Denied> {
        if let Some((_, owner)) = self.try_lock()?.queue(session) {
            owner.stop(run);
        }
        Ok(())
    }

    pub(in crate::link) fn wait_for_refused_tail(&self) -> Option<RefusedTail> {
        let proof = {
            let state = self.lock();
            let active = state.queued.as_ref()?.active.as_ref()?;
            if active.proof.load(Ordering::Acquire) & REPORT_REFUSED == 0 {
                return None;
            }
            Arc::clone(&active.proof)
        };
        let deadline = Instant::now() + DRAIN;
        loop {
            let flags = proof.load(Ordering::Acquire);
            if flags & LOCAL_QUIET != 0 {
                return Some(RefusedTail::Quiet);
            }
            if flags & TAIL_UNAVAILABLE != 0 {
                return Some(RefusedTail::Unavailable);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                if proof
                    .compare_exchange(
                        flags,
                        flags | TAIL_UNAVAILABLE,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    return Some(RefusedTail::Unavailable);
                }
            } else {
                thread::park_timeout(left);
            }
        }
    }

    pub(in crate::link) fn queued_turn(
        &self,
        session: u64,
        turn: Option<u32>,
        send: impl FnOnce() -> bool,
    ) -> bool {
        let mut state = self.lock();
        let capturing = state.inhibit.is_some();
        state
            .queue(session)
            .filter(|(_, owner)| owner.admits_turn(capturing))
            .is_some_and(|(_, owner)| {
                if !send() {
                    return false;
                }
                owner.pending = turn;
                true
            })
    }

    pub(in crate::link) fn queued_refused(&self, session: u64, turn: u32) {
        if let Some((_, owner)) = self.lock().queue(session) {
            let _pending = owner.pending.take_if(|pending| *pending == turn);
        }
    }

    /// Whether [`Self::queued_turn`] would take a turn now; a busy owner answers false.
    pub(in crate::link) fn try_queued_turn_ready(&self, session: u64) -> bool {
        self.try_lock().is_ok_and(|mut state| {
            let capturing = state.inhibit.is_some();
            state
                .queue(session)
                .is_some_and(|(_, owner)| owner.admits_turn(capturing))
        })
    }

    pub(in crate::link) fn try_queued_hold_ready(&self, session: u64) -> bool {
        self.try_lock()
            .is_ok_and(|state| state.session == Some(session) && state.queued_hold().is_some())
    }

    pub(in crate::link) fn queued_hold_ready(&self, session: u64) -> bool {
        let state = self.lock();
        state.session == Some(session) && state.queued_hold().is_some()
    }

    pub(in crate::link) fn can_reserve_hold(&self, session: u64) -> bool {
        self.lock()
            .queue(session)
            .is_some_and(|(_, owner)| owner.hold_ready() && owner.pending.is_none())
    }

    /// Whether this pair registered to speak, independent of the saved preference.
    pub fn queued_speaking(&self, session: u64) -> bool {
        self.lock()
            .queue(session)
            .is_some_and(|(_, owner)| owner.talk_back == Some(true))
    }

    /// Whether the brain acknowledged this pair's Conducted registration to speak. It never
    /// waits: a busy owner answers false, so a polling caller asks again on its next tick.
    pub fn try_queued_narrating(&self, session: u64) -> bool {
        self.try_lock().is_ok_and(|mut state| {
            state.queue(session).is_some_and(|(_, owner)| {
                owner.ready() && owner.talk_back == Some(true) && owner.narrated.is_some()
            })
        })
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the wire preference is a boolean"
    )]
    pub(in crate::link) fn switch_talk_back(
        &self,
        session: u64,
        on: bool,
        send: impl FnOnce() -> bool,
    ) -> Result<(), Denied> {
        let mut state = self.lock();
        let inhibited = state.inhibit.is_some();
        let Some((_, owner)) = state.queue(session) else {
            return Err(Denied::Stale);
        };
        let ended = DATA_ENDED | CONTROL_ENDED;
        if inhibited
            || !owner.ready()
            || owner.pending.is_some()
            || owner.predecessor.is_some()
            || owner.owes_proof(RECEIPT_QUEUED)
            || owner
                .active
                .as_ref()
                .is_some_and(|run| run.proof.load(Ordering::Acquire) & ended != ended)
        {
            return Err(Denied::Busy);
        }
        if (owner.talk_back == Some(on) && owner.default_notice != DefaultNotice::Deferred)
            || !send()
        {
            return Err(Denied::Lost);
        }
        owner.switching = Some(TalkBackSwitch::Pending(on));
        Ok(())
    }

    pub(in crate::link) fn refuse_talk_back(&self, session: u64) {
        if let Some((_, owner)) = self.lock().queue(session)
            && owner.switching.is_some()
        {
            owner.switching = Some(TalkBackSwitch::Refused);
        }
    }

    pub(in crate::link) fn defer_spoken_replies(
        &self,
        session: u64,
        settings: &SettingsView,
    ) -> bool {
        self.lock()
            .queue(session)
            .filter(|(_, owner)| {
                owner.talk_back == Some(false)
                    && owner.default_notice == DefaultNotice::Unseen
                    && owner.show_screen == Some(settings.show_screen)
                    && settings.talk_back
            })
            .is_some_and(|(_, owner)| {
                owner.default_notice = DefaultNotice::Deferred;
                true
            })
    }

    /// Whether the pair's registered Show Screen differs from the one `settings` carries.
    pub(in crate::link) fn show_screen_changes(
        &self,
        session: u64,
        settings: &SettingsView,
    ) -> bool {
        self.lock().queue(session).is_some_and(|(_, owner)| {
            owner
                .show_screen
                .is_some_and(|known| known != settings.show_screen)
        })
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the wire bit attributes an answer"
    )]
    pub(in crate::link) fn register_queued(
        &self,
        session: u64,
        settings: &SettingsView,
        answer: bool,
        out: &Sender<ControlToBrain>,
    ) -> Result<(), Attendance> {
        let mut state = self.lock();
        let Some((output, owner)) = state.queue(session) else {
            return Err(Attendance::Lost);
        };
        if owner
            .talk_back
            .is_some_and(|registered| registered != settings.talk_back)
        {
            if answer && owner.switching == Some(TalkBackSwitch::Pending(settings.talk_back)) {
                owner.show_screen = None;
                return Err(Attendance::TalkBackChanged);
            }
            if owner.default_notice != DefaultNotice::Deferred {
                owner.show_screen = None;
                return Err(Attendance::Lost);
            }
        } else if owner.default_notice == DefaultNotice::Deferred {
            owner.default_notice = DefaultNotice::Retired;
        }
        if answer {
            owner.switching = None;
        }
        owner.show_screen = Some(settings.show_screen);
        if owner.talk_back.is_some() {
            return Ok(());
        }
        let narration = if owner.narrated.is_some() {
            Narration::Conducted
        } else {
            Narration::Plain
        };
        if out
            .try_send(ControlToBrain::QueuedAudioOutput(RATE, output, narration))
            .is_err()
        {
            return Err(Attendance::Lost);
        }
        owner.talk_back = Some(settings.talk_back);
        Ok(())
    }

    /// Whether the queued pair `session` still waits for its registration receipt.
    pub(in crate::link) fn awaiting_registration(&self, session: u64) -> bool {
        self.lock()
            .queue(session)
            .is_some_and(|(_, owner)| owner.ack.is_some())
    }

    /// A maintenance start registers no audio, so its pair stays up unregistered: no turn is
    /// admitted, and the startup deadline doesn't end it.
    pub(in crate::link) fn excuse_registration(&self, session: u64) {
        let mut state = self.lock();
        if let Some((_, owner)) = state.queue(session)
            && let Some(ack) = owner.ack.take()
        {
            let _excused = ack.try_send(());
        }
    }

    pub(in crate::link) fn acknowledge_queued(
        &self,
        session: u64,
        output: OutputGeneration,
    ) -> bool {
        let mut state = self.lock();
        let Some((_, owner)) = state.queue(session).filter(|(key, owner)| {
            *key == output && owner.talk_back.is_some() && Instant::now() < owner.deadline
        }) else {
            return false;
        };
        if owner
            .ack
            .as_ref()
            .is_none_or(|ack| ack.try_send(()).is_err())
        {
            return false;
        }
        owner.ack = None;
        true
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one transition binds either kind of run before deciding whether to start playback"
    )]
    pub(in crate::link) fn bind_queued(
        &self,
        session: u64,
        run: RunId,
        turn: RunOrigin,
        out: &Sender<ControlToBrain>,
        mut credit: impl FnMut(u32) + Send + 'static,
        shared: Weak<Shared>,
    ) -> bool {
        let proof = Arc::new(AtomicU8::new(0));
        let speech = Speech::new(self.changed.clone());
        let (output, wake, narrated) = {
            let mut state = self.lock();
            let Some((output, owner)) = state.queue(session).filter(|(_, q)| {
                q.ready() && !q.owes_proof(RECEIPT_QUEUED) && q.predecessor.is_none()
            }) else {
                return false;
            };
            let offered = match turn {
                RunOrigin::Typed { turn } => owner.pending == Some(turn),
                RunOrigin::Hold { .. } => {
                    owner.pending.is_none()
                        && (owner.talk_back == Some(false)
                            || owner.narration_ended(Narrated::wait_idle))
                }
            };
            if !offered {
                return false;
            }
            owner.pending = None;
            self.hold_released.store(false, Ordering::Release);
            owner.retire();
            if let Some(old) = owner.active.take().filter(|old| old.stop_accepted)
                && let Some(delivery) = old.delivery
            {
                owner.predecessor = Some((old.id, delivery, old.run_end_by));
            }
            let ended = owner.early_end == Some(run);
            if ended {
                owner.stopped = run;
                owner.early_end = None;
                proof.fetch_or(DATA_ENDED, Ordering::Relaxed);
            }
            let silent = owner.talk_back == Some(false);
            owner.active = Some(Active {
                id: run,
                input: None,
                proof: Arc::clone(&proof),
                delivery: (!silent && owner.narrated.is_some() && !ended).then(Delivery::default),
                stop_accepted: false,
                run_end_by: None,
                speech: speech.clone(),
            });
            owner.speaking.store(Some(Arc::new((run, speech.clone()))));
            if silent {
                owner.wake();
                return true;
            }
            (output, Arc::clone(&owner.wake), owner.narrated.clone())
        };
        let out = out.clone();
        let exit = Arc::clone(&proof);
        let tail = Arc::clone(&proof);
        let link_thread = thread::current();
        let reporter = Weak::clone(&shared);
        #[cfg(any(test, feature = "test-support"))]
        let fake = fake_queued_output(&shared);
        let fault = Arc::clone(&proof);
        let grant = move |bytes| {
            credit(bytes);
            if let Some(reader) = wake.get() {
                reader.unpark();
            }
        };
        let reports = (
            move |report| offer_queued_report(&reporter, &proof, session, run, &out, report),
            move |quiet| {
                let bit = if quiet { LOCAL_QUIET } else { TAIL_UNAVAILABLE };
                let _updated = tail.fetch_update(Ordering::AcqRel, Ordering::Acquire, |flags| {
                    (flags & REPORT_REFUSED != 0 && flags & TAIL_UNAVAILABLE == 0)
                        .then_some(flags | bit)
                });
                link_thread.unpark();
            },
            speech,
        );
        let exit = move |refused| {
            if (refused || exit.load(Ordering::Acquire) & RETIRING == 0)
                && let Some(shared) = shared.upgrade()
            {
                shared.output.end(session);
            }
        };
        let result = if let Some(mode) = narrated {
            spawn(
                run,
                output,
                session,
                mode.origin,
                mode.worker(
                    run,
                    move || {
                        fault.fetch_or(REPORT_REFUSED, Ordering::AcqRel);
                    },
                    exit,
                ),
                grant,
                reports,
                #[cfg(any(test, feature = "test-support"))]
                fake,
            )
        } else {
            spawn_plain(
                run,
                output,
                session,
                grant,
                reports,
                exit,
                #[cfg(any(test, feature = "test-support"))]
                fake,
            )
        };
        #[cfg(all(windows, debug_assertions))]
        #[cfg(any(test, feature = "test-support"))]
        if INSTALLS_HELD.load(std::sync::atomic::Ordering::Acquire) {
            drop(
                INSTALLING
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
        }
        result.is_ok_and(|input| self.install_queued_input(session, run, input))
    }

    fn install_queued_input(&self, session: u64, run: RunId, input: Input) -> bool {
        let mut state = self.lock();
        let Some((_, owner)) = state.queue(session) else {
            return false;
        };
        let stopped = run <= owner.stopped;
        let Some(active) = owner.active.as_mut().filter(|active| active.id == run) else {
            return false;
        };
        if stopped && !input.stop() {
            return false;
        }
        owner
            .playback_stop
            .store(Some(Arc::new((run, input.stop_signal()))));
        active.input = Some(input);
        owner.wake();
        if let Some(bridge) = &owner.narrated {
            bridge.input_installed();
        }
        true
    }

    pub(in crate::link) fn narrated_metadata(
        &self,
        assignment: Assignment,
        frame: MetadataFrame,
    ) -> Result<NarratedReservation, ()> {
        let mut state = self.lock();
        let (_, owner) = state
            .speech_queue(assignment.session)
            .filter(|(output, _)| *output == assignment.output)
            .ok_or(())?;
        let (delivery, outcome) = match owner.delivery(assignment.run, &self.hold_released)? {
            DeliveryTarget::Waiting => return Ok(NarratedReservation::Waiting),
            DeliveryTarget::Live(delivery) => (delivery, NarratedReservation::Reserved),
            DeliveryTarget::Draining(delivery) => (delivery, NarratedReservation::Drained),
        };
        match frame {
            MetadataFrame::Commit => {
                let last = delivery
                    .unannounced
                    .last()
                    .map(|a| a.segment)
                    .or_else(|| delivery.announced.last().map(|&(segment, _)| segment));
                if last.is_some_and(|last| assignment.segment <= last) {
                    return Err(());
                }
                delivery.unannounced.push(assignment);
            }
            MetadataFrame::Announcement => {
                if delivery.unannounced.first() != Some(&assignment) {
                    return Err(());
                }
                delivery.unannounced.remove(0);
                delivery.announced.push((assignment.segment, false));
            }
        }
        Ok(outcome)
    }

    pub(in crate::link) fn wait_narrated_gate(&self) {
        drop(self.state.lock());
    }

    /// `Ok(false)`: the exact run stopped or ended first, so nothing was enqueued or published.
    pub(in crate::link) fn narrated_gate(
        &self,
        command: Command,
        before: impl FnOnce() -> bool,
    ) -> Result<bool, super::Denied> {
        use super::Denied;

        let a = match command {
            Command::Allow(binding) | Command::Revoke(binding) => binding.assignment,
            Command::Narrate(assignment) | Command::RevokeSource(assignment) => assignment,
            _ => return Err(Denied::Stale),
        };
        let mut state = self.try_lock()?;
        let (_, owner) = state
            .queue(a.session)
            .filter(|(output, owner)| *output == a.output && owner.ready())
            .ok_or(Denied::Stale)?;
        if !matches!(command, Command::Allow(_)) && a.run <= owner.stopped {
            return Ok(true);
        }
        let stopped = owner.stopped;
        let active = owner
            .active
            .as_mut()
            .filter(|active| active.id == a.run)
            .ok_or(Denied::Lost)?;
        if a.run <= stopped {
            return Ok(false);
        }
        let input = active.input.as_ref().ok_or(Denied::Opening)?;
        match input.command(command) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => return Err(Denied::Busy),
            Err(TrySendError::Disconnected(_)) => return Err(Denied::Lost),
        }
        if matches!(command, Command::Allow(_))
            && let Some((_, allowed)) = active.delivery.as_mut().and_then(|delivery| {
                delivery
                    .announced
                    .iter_mut()
                    .find(|(segment, _)| *segment == a.segment)
            })
        {
            *allowed = true;
        }
        before().then_some(true).ok_or(Denied::Lost)
    }

    pub(in crate::link) fn queued_feed(
        &self,
        session: u64,
        run: RunId,
        output: OutputGeneration,
        segment: SegmentId,
        packet: &mut Option<Packet>,
    ) -> Result<bool, ()> {
        let mut state = self.lock();
        let (_, owner) = state
            .speech_queue(session)
            .filter(|(key, _)| *key == output)
            .ok_or(())?;
        if owner.narrated.is_some() {
            let live = run > owner.stopped;
            let delivery = owner
                .predecessor
                .as_ref()
                .filter(|(id, ..)| *id == run)
                .map(|(_, delivery, _)| delivery)
                .or_else(|| {
                    owner
                        .active
                        .as_ref()
                        .filter(|active| active.id == run)?
                        .delivery
                        .as_ref()
                });
            let sound = packet.as_ref().is_some_and(Packet::sound);
            if delivery.is_some_and(|delivery| {
                delivery.unannounced.iter().any(|a| a.segment == segment)
                    || live
                        && sound
                        && delivery
                            .announced
                            .iter()
                            .any(|&(id, allowed)| id == segment && !allowed)
            }) {
                return Err(());
            }
        }
        let Some(active) = &owner.active else {
            return Ok(false);
        };
        if run > active.id {
            return Ok(false);
        }
        if run < active.id || run <= owner.stopped {
            return Ok(true);
        }
        let Some(input) = &active.input else {
            return Ok(false);
        };
        if let Some(pcm) = packet.take() {
            match input.submit(pcm) {
                Ok(()) => {}
                Err(TrySendError::Full(pcm)) => {
                    *packet = Some(pcm);
                    return Ok(false);
                }
                Err(TrySendError::Disconnected(_)) => return Err(()),
            }
        }
        Ok(true)
    }

    pub(in crate::link) fn revoke_queued(&self, session: u64, run: RunId) -> bool {
        self.lock()
            .speech_queue(session)
            .is_some_and(|(_, owner)| owner.stop(run))
    }

    pub(in crate::link) fn queued_terminal(&self, session: u64, run: RunId) {
        if let Some(active) = self
            .lock()
            .queue(session)
            .and_then(|(_, owner)| owner.active.as_ref())
            && active.id == run
        {
            active.proof.fetch_or(CONTROL_ENDED, Ordering::Release);
        }
    }

    /// Terminal control starts the wait for the run's exact `RunEnd`.
    pub(in crate::link) fn queued_run_ended(&self, session: u64, run: RunId) {
        if let Some((_, owner)) = self.lock().queue(session)
            && let Some(active) = owner.active.as_mut().filter(|active| active.id == run)
        {
            active
                .run_end_by
                .get_or_insert(Instant::now() + HANDSHAKE_TIMEOUT);
        }
    }

    /// A fenced narrated run whose `RunEnd` never came; the caller tears the pair down.
    pub(in crate::link) fn run_end_overdue(&self, session: u64, now: Instant) -> bool {
        let overdue = |by: Option<Instant>| by.is_some_and(|by| now >= by);
        self.lock().queue(session).is_some_and(|(_, owner)| {
            owner
                .predecessor
                .as_ref()
                .is_some_and(|(.., by)| overdue(*by))
                || owner
                    .active
                    .as_ref()
                    .is_some_and(|active| active.delivery.is_some() && overdue(active.run_end_by))
        })
    }

    pub(in crate::link) fn end_queued_run(&self, session: u64, run: RunId) -> bool {
        let mut state = self.lock();
        let Some((_, owner)) = state.queue(session) else {
            return false;
        };
        if owner.predecessor.take_if(|(id, ..)| *id == run).is_some() {
            return true;
        }
        let current = owner.active.as_ref().map_or(RunId(0), |active| active.id);
        if let Some(active) = owner.active.as_mut().filter(|active| active.id == run) {
            active.proof.fetch_or(DATA_ENDED, Ordering::Release);
            active.delivery = None;
            owner.retire();
            owner.stopped = run;
            owner.wake();
        } else if run > current && owner.early_end.replace(run).is_some() {
            return false;
        }
        true
    }
}

#[cfg(all(windows, debug_assertions))]
#[cfg(any(test, feature = "test-support"))]
static INSTALLING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Raised only by a crate test's hold, so no other build takes the install barrier.
#[cfg(all(windows, debug_assertions))]
#[cfg(any(test, feature = "test-support"))]
static INSTALLS_HELD: AtomicBool = AtomicBool::new(false);

/// Holds every bound run's speaker input short of its install until the guard drops.
#[cfg(all(windows, debug_assertions))]
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "only the crate's own tests hold the barrier")
)]
pub(in crate::link) fn hold_input_installs() -> std::sync::MutexGuard<'static, ()> {
    INSTALLS_HELD.store(true, std::sync::atomic::Ordering::Release);
    INSTALLING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(any(test, feature = "test-support"))]
fn fake_queued_output(shared: &Weak<Shared>) -> Option<crate::speaker::queued::FakeOutput> {
    let owner = shared.upgrade()?;
    Some(crate::speaker::queued::FakeOutput {
        sender: owner.fake_playback.get()?.clone(),
        prime: owner.prime_fake_playback.swap(false, Ordering::AcqRel),
    })
}

fn offer_queued_report(
    reporter: &Weak<Shared>,
    proof: &Arc<AtomicU8>,
    session: u64,
    run: RunId,
    out: &Sender<ControlToBrain>,
    report: ControlToBrain,
) -> bool {
    let quiet = matches!(
        &report,
        ControlToBrain::SpeechStopped { run: stopped, .. } if *stopped == run
    );
    if quiet {
        proof.fetch_or(LOCAL_QUIET, Ordering::AcqRel);
    }
    let Some(shared) = reporter.upgrade() else {
        return false;
    };
    let mut state = shared.output.lock();
    let Some((_, owner)) = state.queue(session).filter(|(_, owner)| {
        owner
            .active
            .as_ref()
            .is_some_and(|active| active.id == run && Arc::ptr_eq(&active.proof, proof))
    }) else {
        return true;
    };
    #[cfg(any(test, feature = "test-support"))]
    #[cfg(windows)]
    let retirement = match &report {
        ControlToBrain::SpeechRetired(receipt) => Some(*receipt),
        _ => None,
    };
    if out.try_send(report).is_err() {
        #[cfg(any(test, feature = "test-support"))]
        #[cfg(windows)]
        if let Some(receipt) = retirement {
            *shared
                .refused_retirement
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(receipt);
        }
        if !quiet {
            proof.fetch_or(REPORT_REFUSED, Ordering::AcqRel);
        }
        owner.refuse();
        return false;
    }
    if quiet {
        proof.fetch_or(RECEIPT_QUEUED, Ordering::AcqRel);
    }
    true
}
