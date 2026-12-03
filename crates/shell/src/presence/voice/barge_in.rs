//! A hold or a question that cuts speech (voice.md): the input stops the exact run whose speech
//! it cut, the way Esc does, waits until the pair would take it, then goes on as it would have.
//! One stopped run drains at a time, with at most one input waiting on it, the fresher of two.
//! It never revives the run it stopped, stops it twice, or acts on another run.

use std::time::{Duration, Instant};

use gpui_kit::Task;
use kumochi_protocol::geometry::PhysicalPoint;
use kumochi_protocol::message::{ControlToBrain, GestureId, RunId};
use kumochi_shell_core::link::output::TurnBlock;

use super::super::escape::Stopped;
use super::super::text::HeldSubmit;
use super::{Context, FailureReason, FailureStage, Offer, Presence, Session, Stamp};
use crate::escape::{Interrupt, SpeechEscapeOwner, SpeechPress};
use crate::platform::microphone::{Generation, Mode};
use crate::strings::Text;

/// How long a cutting input waits for the stopped speech's pair to take it [guess].
const WAIT: Duration = Duration::from_secs(3);
/// The fallback wake while one waits: a pair's quiet receipt, `RunEnd` and narration handoff
/// don't all wake the dispatcher.
const RECHECK: Duration = Duration::from_millis(25);

/// What the raw chord captured at key-down for a hold that cuts speech.
#[derive(Clone, Copy)]
pub(in crate::presence) struct Cut {
    /// The run the worker presented at key-down.
    pub(in crate::presence) run: RunId,
    /// The pair's blockers were read: only that run's speech keeps the hold out.
    pub(in crate::presence) classified: bool,
    /// The target, pair and choice the chord went down under.
    pub(in crate::presence) stamp: Stamp,
    /// The offer published when the chord went down.
    pub(in crate::presence) offer: Option<Offer>,
    /// The input's place among explicit inputs, taken at recognition.
    pub(in crate::presence) fresh: u64,
}

/// One stopped run's drain, and the input waiting on it.
pub(in crate::presence) struct Waiting {
    session: u64,
    run: RunId,
    until: Instant,
    /// The pair's blockers were read: only this run's speech keeps the input out. Until then
    /// nothing is stopped, and a busy pair is read again about this run alone.
    classified: bool,
    /// The stop is decided once and never sent again.
    stopped: bool,
    fresh: u64,
    /// None once its input gave way: a later input may still take the drain.
    next: Option<Next>,
    _recheck: Task<()>,
}

enum Next {
    Hold {
        gesture: GestureId,
        token: Generation,
        stamp: Stamp,
        qpc: u64,
        pointer: Option<PhysicalPoint>,
        offer: Option<Offer>,
    },
    /// The draft and the composer opening that showed it.
    Typed { held: HeldSubmit, opening: u64 },
}

impl Presence {
    /// A raw chord recognized a hold while `cut.run` spoke: that run stops and the hold waits.
    pub(in crate::presence) fn cut_hold(
        &mut self,
        gesture: GestureId,
        token: Generation,
        cut: Cut,
        (qpc, pointer): (u64, Option<PhysicalPoint>),
        cx: &mut Context<'_, Self>,
    ) {
        // A stale chord is refused before anything is stopped, and one an ordinary hold would be
        // refused as before it takes Esc or the waiting input's place.
        let stale = self.link.is_quitting()
            || !self.voice.gates.after_enter(cut.fresh)
            || !self.hold_owned(gesture, &token, cut.stamp);
        let refusal = if stale { None } else { self.hold_refusal(cx) };
        let owned = !stale
            && refusal.is_none()
            && self
                .talk_escape
                .acquire(|| self.native.register_talk_escape())
                .is_ok();
        let next = Next::Hold {
            gesture,
            token,
            stamp: cut.stamp,
            qpc,
            pointer,
            offer: cut.offer,
        };
        if !owned {
            self.drop_next(next, refusal, cx);
            return;
        }
        self.voice.state.lost = None;
        self.cut(
            cut.stamp.session,
            Some((cut.run, cut.classified)),
            cut.fresh,
            next,
            cx,
        );
        if self.cut_gesture() == Some(gesture) {
            self.voice_notice(Text::HoldPreparing, cx);
        }
    }

    /// An Enter while `run` spoke, with whether its blockers were read, or while this pair's
    /// stopped speech drains (`run` is None): the draft waits, unsent and still in the composer.
    /// False when it can't wait, so the caller refuses it.
    pub(in crate::presence) fn cut_text(
        &mut self,
        session: u64,
        run: Option<(RunId, bool)>,
        held: HeldSubmit,
        opening: u64,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let fresh = self.voice.gates.enter();
        self.cut(session, run, fresh, Next::Typed { held, opening }, cx)
    }

    /// Whether a question waits on speech it cut.
    pub(in crate::presence) fn cut_waits(&self) -> bool {
        matches!(
            self.voice
                .barge
                .as_ref()
                .and_then(|waiting| waiting.next.as_ref()),
            Some(Next::Typed { .. })
        )
    }

    /// The gesture of the hold waiting on stopped speech: Esc ends that hold and nothing else.
    pub(in crate::presence) fn cut_gesture(&self) -> Option<GestureId> {
        match self
            .voice
            .barge
            .as_ref()
            .and_then(|waiting| waiting.next.as_ref())
        {
            Some(Next::Hold { gesture, .. }) => Some(*gesture),
            _ => None,
        }
    }

    /// Ends the waiting hold, or with `gesture` only that one; false when none was ended.
    pub(in crate::presence) fn drop_cut_hold(
        &mut self,
        gesture: Option<GestureId>,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if self
            .cut_gesture()
            .is_none_or(|held| gesture.is_some_and(|gesture| gesture != held))
        {
            return false;
        }
        self.end_next(Some(Text::HoldCancelled), cx);
        true
    }

    /// The question waiting on speech it cut gives way, unsent: its draft was edited, or a newer
    /// send was accepted.
    pub(in crate::presence) fn drop_cut_typed(&mut self, cx: &mut Context<'_, Self>) {
        if self.cut_waits() {
            self.end_next(None, cx);
        }
    }

    /// Whether `gesture`'s hold still is the one its chord went down for, and unstarted.
    fn hold_owned(&self, gesture: GestureId, token: &Generation, stamp: Stamp) -> bool {
        self.link.input_is(gesture)
            && self.voice_current(stamp)
            && self.session.as_ref().is_some_and(|session| {
                token.mode(&session.alive(), Instant::now()) == Ok(Mode::Preparing)
            })
    }

    /// What an ordinary hold would be refused for now beside its pair: hold-to-talk off or its
    /// model unavailable (an unloaded one still takes holds), a screen change or a stop still
    /// owed. The pair's own blockers, its consent among them, are `hold_block`'s.
    fn hold_refusal(&self, cx: &Context<'_, Self>) -> Option<Text> {
        let settings = self.settings.read(cx);
        settings
            .hold_to_talk_notice()
            .or_else(|| self.task_replacement_notice())
            .or_else(|| {
                (settings.show_screen_pending() || self.link.voice_stop_pending())
                    .then_some(Text::TurnBusy)
            })
    }

    /// Ends the waiting input. A drain whose stop went out keeps its run and deadline for a
    /// later input; one whose stop wasn't decided ends with it, stopping nothing.
    fn end_next(&mut self, notice: Option<Text>, cx: &mut Context<'_, Self>) {
        let Some(waiting) = &mut self.voice.barge else {
            return;
        };
        let (next, stopped) = (waiting.next.take(), waiting.stopped);
        if !stopped {
            self.voice.barge = None;
            self.voice.gates.drain(None);
        }
        if let Some(next) = next {
            self.drop_next(next, notice, cx);
        }
    }

    /// Makes `next` the waiting input, unless a fresher one waits, then decides its stop.
    fn cut(
        &mut self,
        session: u64,
        run: Option<(RunId, bool)>,
        fresh: u64,
        next: Next,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if self
            .voice
            .barge
            .as_ref()
            .is_some_and(|waiting| waiting.fresh > fresh)
        {
            self.drop_next(next, None, cx);
            return false;
        }
        let older = match &mut self.voice.barge {
            // The same speech: no second stop and no new deadline.
            Some(waiting)
                if waiting.session == session && run.is_none_or(|(run, _)| run == waiting.run) =>
            {
                waiting.classified |= run.is_some_and(|(_, classified)| classified);
                waiting.fresh = fresh;
                waiting.next.replace(next)
            }
            _ => {
                let Some((run, classified)) = run else {
                    self.drop_next(next, None, cx);
                    return false;
                };
                self.voice.gates.drain(Some((session, run)));
                let waiting = Waiting {
                    session,
                    run,
                    until: Instant::now() + WAIT,
                    classified,
                    stopped: false,
                    fresh,
                    next: Some(next),
                    _recheck: Task::ready(()),
                };
                self.voice
                    .barge
                    .replace(waiting)
                    .and_then(|older| older.next)
            }
        };
        if let Some(older) = older {
            self.drop_next(older, Some(Text::HoldCancelled), cx);
        }
        self.resume_cut(cx);
        true
    }

    /// One dispatcher wake for the drain: its run is stopped once, by the route decided here,
    /// and its input goes on once the pair would take it. Its pair, a successor run or its
    /// deadline ends it first; an input gone stale gives way.
    pub(super) fn resume_cut(&mut self, cx: &mut Context<'_, Self>) {
        let Some(mut waiting) = self.voice.barge.take() else {
            return;
        };
        let Some(session) = self.session.clone().filter(|session| {
            session.generation() == waiting.session
                && session.open()
                && self.voice.gates.draining(waiting.session) == Some(waiting.run)
        }) else {
            return self.end_cut(waiting, Some(Text::HoldCancelled), cx);
        };
        // A hold is still the ordinary hold it would be at every wake, so a stop it defers is
        // never sent for one that was turned off, revoked or changed meanwhile.
        let refused = match &waiting.next {
            None => None,
            Some(Next::Hold {
                gesture,
                token,
                stamp,
                ..
            }) if self.hold_owned(*gesture, token, *stamp) => self.hold_refusal(cx),
            Some(Next::Typed { held, opening }) if self.held_unchanged(held, *opening, cx) => {
                self.task_replacement_notice()
            }
            Some(_) => Some(Text::HoldCancelled),
        };
        if let Some(notice) = refused {
            if let Some(next) = waiting.next.take() {
                self.drop_next(next, Some(notice), cx);
            }
            if !waiting.stopped {
                return self.voice.gates.drain(None);
            }
        }
        if Instant::now() >= waiting.until {
            return self.end_cut(waiting, Some(Text::TurnBusy), cx);
        }
        let hold = matches!(waiting.next, Some(Next::Hold { .. }));
        // A hold reads its pair once a wake: `Open` is the readiness it goes on with, read once,
        // and a busy owner leaves it undecided.
        if !waiting.classified || hold {
            let block = if hold {
                self.link.hold_block(waiting.session, waiting.run)
            } else {
                self.link.text_block(&session, waiting.run)
            };
            match block {
                Ok(TurnBlock::Speech) => waiting.classified = true,
                Ok(TurnBlock::Open) => return self.go_on(waiting, cx),
                // A stopped hold's drain waits for its quiet or deadline; before the stop, a known
                // blocker other than the run's speech ends the input, whatever an earlier read said.
                Ok(TurnBlock::Other) if hold && waiting.stopped => {}
                Ok(TurnBlock::Other) => return self.end_cut(waiting, Some(Text::HoldFailed), cx),
                Err(_) => return self.wait_cut(waiting, cx),
            }
        }
        // A busy owner is no answer: a later wake decides.
        let Ok(active) = self.link.output().active_run(waiting.session) else {
            return self.wait_cut(waiting, cx);
        };
        // A successor's speech is never this input's to stop or to follow.
        if active.is_some_and(|active| active.run() != waiting.run) {
            return self.end_cut(waiting, Some(Text::HoldFailed), cx);
        }
        if !waiting.stopped {
            if !waiting.classified {
                return self.end_cut(waiting, Some(Text::HoldFailed), cx);
            }
            let press = SpeechPress {
                session: waiting.session,
                run: waiting.run,
                owner: SpeechEscapeOwner::Outside,
            };
            match press.interrupt(&self.runs, self.moving_run(Instant::now()), active) {
                Interrupt::Wait => return self.wait_cut(waiting, cx),
                Interrupt::Gone => return self.end_cut(waiting, Some(Text::HoldFailed), cx),
                Interrupt::Stop(stop) => {
                    waiting.stopped = true;
                    let stopped = self.stop_speech_as(press, stop, cx);
                    if stopped.refresh()
                        && let Err(error) = self.runs_changed(cx)
                    {
                        tracing::error!(%error, "can't follow a cut reply's stop");
                    }
                    if matches!(stopped, Stopped::Stale | Stopped::Refused) {
                        return self.end_cut(waiting, Some(Text::HoldFailed), cx);
                    }
                }
            }
        }
        if !self.cut_ready(&waiting, &session) {
            return self.wait_cut(waiting, cx);
        }
        self.go_on(waiting, cx);
    }

    /// Whether the pair would take the waiting input now, or either input when none waits.
    /// Never waits; the input's own path is the gate that decides.
    fn cut_ready(&self, waiting: &Waiting, session: &Session) -> bool {
        let hold = || self.link.can_start_voice_gesture(waiting.session);
        let turn = || self.link.try_admits_text(session);
        match waiting.next {
            Some(Next::Hold { .. }) => hold(),
            Some(Next::Typed { .. }) => turn(),
            None => hold() || turn(),
        }
    }

    fn wait_cut(&mut self, waiting: Waiting, cx: &mut Context<'_, Self>) {
        self.voice.barge = Some(Waiting {
            _recheck: self.voice.gates.after(cx.background_executor(), RECHECK),
            ..waiting
        });
    }

    /// Ends the drain; its input, if one waits, goes on the ordinary way.
    fn go_on(&mut self, waiting: Waiting, cx: &mut Context<'_, Self>) {
        self.voice.gates.drain(None);
        let Some(next) = waiting.next else {
            return;
        };
        // A hold's key-down warm hint was held back with its inhibit: the quiet pair takes it now,
        // before recognition, and a hold whose hint is refused goes no further.
        if let Next::Hold {
            gesture,
            stamp,
            qpc,
            ..
        } = &next
            && !self.session.as_ref().is_some_and(|session| {
                session.generation() == stamp.session
                    && self.link.send_control(
                        session,
                        ControlToBrain::KeyDown {
                            gesture: *gesture,
                            t_qpc: *qpc,
                        },
                    )
            })
        {
            tracing::debug!(stage = ?FailureStage::Admission, reason = ?FailureReason::WarmSend, "held speech input refused");
            return self.drop_next(next, Some(Text::HoldFailed), cx);
        }
        match next {
            Next::Hold {
                gesture,
                token,
                stamp,
                qpc,
                pointer,
                offer,
            } => {
                // The normal sequence from here: the inhibit, then recognition, once.
                let gates = &self.voice.gates;
                gates.warm_with(
                    self.link.output(),
                    gesture,
                    stamp.session,
                    stamp.choice,
                    offer,
                );
                gates.recognized(gesture, true);
                self.recognize_voice(gesture, Ok(token), stamp, qpc, pointer, cx);
            }
            Next::Typed { .. } => {
                if let Err(error) = self.send_draft(cx) {
                    tracing::error!(%error, "can't send the question that cut a reply");
                }
            }
        }
    }

    fn end_cut(&mut self, waiting: Waiting, notice: Option<Text>, cx: &mut Context<'_, Self>) {
        self.voice.gates.drain(None);
        if let Some(next) = waiting.next {
            self.drop_next(next, notice, cx);
        }
    }

    /// Ends an input that won't go on. A hold's generation is discarded, and its notice shown
    /// while no other hold owns the status; a draft stays in the composer, refused only when the
    /// pair never took it.
    fn drop_next(&mut self, next: Next, notice: Option<Text>, cx: &mut Context<'_, Self>) {
        match next {
            Next::Hold { gesture, token, .. } => {
                self.unused_voice(&token, None);
                self.link.clear_input(gesture);
                if self.voice.state.pending.is_some() {
                    return;
                }
                match notice {
                    Some(notice) => self.voice_notice(notice, cx),
                    None if self.cut_gesture().is_none() => self.talk_escape.release(),
                    None => {}
                }
            }
            Next::Typed { .. } => match notice {
                Some(Text::AnotherTaskWorking) => self.refuse_submit(Text::AnotherTaskWorking, cx),
                Some(Text::HoldCancelled) | None => {}
                Some(_) => self.refuse_submit(Text::TurnBusy, cx),
            },
        }
    }
}
