//! A question that cuts speech (voice.md): Enter stops the exact run whose speech it cut, the
//! way Esc does, waits until the pair would take a turn, then sends it as Enter would have.
//! One stopped run drains at a time, with at most one question waiting on it. It never revives
//! the run it stopped, stops it twice, or acts on another run.

use std::time::{Duration, Instant};

use gpui_kit::Task;
use kumochi_protocol::message::RunId;
use kumochi_shell_core::presence::typing::{self, Admission};

use super::super::escape::Stopped;
use super::super::text::HeldSubmit;
use super::{Context, Presence};
use crate::escape::{Interrupt, SpeechEscapeOwner, SpeechPress};
use crate::strings::Text;

/// How long a question waits for the stopped speech's pair to take it [guess].
const WAIT: Duration = Duration::from_secs(3);
/// The fallback wake while one waits: a pair's quiet receipt, `RunEnd` and narration handoff
/// don't all wake the dispatcher.
const RECHECK: Duration = Duration::from_millis(25);

/// One stopped run's drain, and the question waiting on it.
pub(in crate::presence) struct Waiting {
    session: u64,
    run: RunId,
    until: Instant,
    /// The stop is decided once and never sent again.
    stopped: bool,
    /// The draft and the composer opening that showed it. None once it gave way: a later
    /// question may still take the drain.
    next: Option<(HeldSubmit, u64)>,
    _recheck: Task<()>,
}

impl Presence {
    /// An Enter while `run` spoke, or while this pair's stopped speech drains (`run` is None):
    /// the draft waits, unsent and still in the composer. False when it can't wait, so the
    /// caller refuses it.
    pub(in crate::presence) fn cut_text(
        &mut self,
        session: u64,
        run: Option<RunId>,
        held: HeldSubmit,
        opening: u64,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        match &mut self.voice.barge {
            // The same stopped speech: no second stop and no new deadline.
            Some(waiting)
                if waiting.session == session && run.is_none_or(|run| run == waiting.run) =>
            {
                waiting.next = Some((held, opening));
            }
            _ => {
                let Some(run) = run else {
                    return false;
                };
                self.voice.barge = Some(Waiting {
                    session,
                    run,
                    until: Instant::now() + WAIT,
                    stopped: false,
                    next: Some((held, opening)),
                    _recheck: Task::ready(()),
                });
            }
        }
        self.resume_cut(cx);
        true
    }

    /// A newer send was accepted: the question waiting on stopped speech gives way, unsent. A
    /// drain whose stop went out stays until quiet or its deadline, for a later question to
    /// take; one whose stop wasn't decided ends with it, stopping nothing.
    pub(in crate::presence) fn drop_cut_typed(&mut self) {
        let Some(waiting) = &mut self.voice.barge else {
            return;
        };
        waiting.next = None;
        if !waiting.stopped {
            self.voice.barge = None;
        }
    }

    /// One dispatcher wake for the drain: its run is stopped once, by the route decided here,
    /// and its question is sent once the pair would take a turn. Its pair, its draft, a
    /// successor run or its deadline ends it first.
    pub(super) fn resume_cut(&mut self, cx: &mut Context<'_, Self>) {
        let Some(mut waiting) = self.voice.barge.take() else {
            return;
        };
        let paired = self
            .session
            .as_ref()
            .is_some_and(|session| session.generation() == waiting.session && session.open());
        let current = paired
            && match &waiting.next {
                None => true,
                Some((held, opening)) => self.held_unchanged(held, *opening, cx),
            };
        if !current {
            return;
        }
        if Instant::now() >= waiting.until {
            return self.refuse_cut(&waiting, cx);
        }
        // A busy owner is no answer: a later wake decides.
        let Ok(active) = self.link.output().active_run(waiting.session) else {
            return self.wait_cut(waiting, cx);
        };
        // A successor's speech is never this question's to stop or to follow.
        if active.is_some_and(|active| active.run() != waiting.run) {
            return self.refuse_cut(&waiting, cx);
        }
        if !waiting.stopped {
            let press = SpeechPress {
                session: waiting.session,
                run: waiting.run,
                owner: SpeechEscapeOwner::Outside,
            };
            match press.interrupt(&self.runs, self.moving_run(Instant::now()), active) {
                Interrupt::Wait => return self.wait_cut(waiting, cx),
                Interrupt::Gone => return self.refuse_cut(&waiting, cx),
                Interrupt::Stop(stop) => {
                    waiting.stopped = true;
                    let stopped = self.stop_speech_as(press, stop, cx);
                    if stopped.refresh()
                        && let Err(error) = self.runs_changed(cx)
                    {
                        tracing::error!(%error, "can't follow a cut reply's stop");
                    }
                    if matches!(stopped, Stopped::Stale | Stopped::Refused) {
                        return self.refuse_cut(&waiting, cx);
                    }
                }
            }
        }
        if typing::admit(&self.link, self.session.as_ref()) != Admission::Proceed {
            return self.wait_cut(waiting, cx);
        }
        if waiting.next.is_some()
            && let Err(error) = self.send_draft(cx)
        {
            tracing::error!(%error, "can't send the question that cut a reply");
        }
    }

    fn wait_cut(&mut self, waiting: Waiting, cx: &mut Context<'_, Self>) {
        self.voice.barge = Some(Waiting {
            _recheck: self.voice.gates.after(cx.background_executor(), RECHECK),
            ..waiting
        });
    }

    /// Ends the drain; a waiting draft stays in the composer, refused as a busy turn.
    fn refuse_cut(&mut self, waiting: &Waiting, cx: &mut Context<'_, Self>) {
        if waiting.next.is_some() {
            self.refuse_submit(Text::TurnBusy, cx);
        }
    }
}
