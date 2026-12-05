//! A run's streaming half: the engine's events become text frames and committed steps in the
//! engine's order, and a round's end becomes the run's. The run's text counter and deadline
//! belong to the run, not to a round.

use std::borrow::Cow;
use std::fmt;

use kumochi_protocol::message::{
    DataToShell, MAX_STEP_LABEL, MAX_STEPS, Phase, RunId, SceneId, Step,
};

use super::gate::Response;
use super::speech::narration;
use super::{
    BuildKey, Coordinator, Effect, MAX_DELTA, MAX_TEXT, Notify, ReplyText, Run, Stale, StoreOp,
    admission, run_state,
};
use crate::drawing::TextEnd;
use crate::engines::{CallId, Finish, ToolName, TurnEvent};
use crate::store::{Failure, Interruption, RunEnd, SceneTarget};

#[derive(Clone, Copy)]
enum TextPosition {
    First,
    Continuing,
}

/// The draw call a run's steps stream in, one step per closed line of its arguments.
pub(super) struct DrawArgs {
    call: CallId,
    /// Every argument byte so far.
    streamed: String,
    /// Where the line still open starts.
    line: usize,
    ready: bool,
}

impl fmt::Debug for DrawArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DrawArgs")
            .field("call", &self.call)
            .field("streamed_bytes", &self.streamed.len())
            .field("line", &self.line)
            .field("ready", &self.ready)
            .finish()
    }
}

impl Coordinator {
    #[expect(
        clippy::too_many_lines,
        reason = "one router for every engine event behind the build fence"
    )]
    pub(super) fn engine(
        &mut self,
        key: BuildKey,
        event: TurnEvent,
        effects: &mut Vec<Effect>,
    ) -> Result<(), Stale> {
        let run = key.run;
        if !self
            .current(run)?
            .build
            .as_ref()
            .is_some_and(|build| build.key() == key && build.admitted())
        {
            return Err(Stale);
        }
        let trusted_draw = self.trusted_draw();
        let current = self.current(run)?;
        // The engine hasn't started before its turn is stored, and has nothing more after Done.
        if !current.started() || current.finishing {
            return Err(Stale);
        }
        if current
            .build
            .as_ref()
            .is_some_and(|build| build.inline.is_some())
        {
            return self.compact_event(run, event, effects);
        }
        if matches!(event, TurnEvent::Finished(Finish::Completed)) && current.tools.all_ready() {
            self.provider_finished(run, effects)?;
            if !self
                .current(run)?
                .build
                .as_ref()
                .is_some_and(|build| build.key() == key && build.admitted())
            {
                return Ok(());
            }
        }
        let drawing_pending = matches!(&event, TurnEvent::Finished(Finish::Completed))
            && self.drawing.pending_for(run);
        let limit = self.tuning.calls;
        let current = self.current(run)?;
        if matches!(event, TurnEvent::ToolCallStarted { .. })
            && let Some(held) = current.gate.calls_tool()
            && let Response::Notes(paragraph) = current.gate.response()
        {
            for (text, closed) in held.parts() {
                current.unstored.note(paragraph.before(text));
                current.unstored.note(text);
                if closed {
                    paragraph.close();
                }
            }
        }
        match event {
            TurnEvent::TextDelta(delta) => self.text(key, &delta, effects)?,
            TurnEvent::TextClosed => self.text_closed(key, effects),
            // Charged before anything of the call is kept (D13-M2).
            TurnEvent::ToolCallStarted { .. } if !current.tools.charge(limit) => {
                self.fail(run, Failure::Budget, effects)?;
            }
            // A draw the request didn't offer has no effect (D13-H2).
            TurnEvent::ToolCallStarted {
                call,
                name: ToolName::Draw,
            } if trusted_draw
                && current.draw.is_none()
                && current
                    .build
                    .as_ref()
                    .is_some_and(admission::Build::offers_draw) =>
            {
                current.draw = Some(DrawArgs {
                    call,
                    streamed: String::new(),
                    line: 0,
                    ready: false,
                });
            }
            TurnEvent::ToolCallStarted {
                call,
                name: ToolName::Draw,
            } if !trusted_draw
                && current
                    .build
                    .as_ref()
                    .is_some_and(|build| build.offered().contains(&ToolName::Draw)) =>
            {
                self.provider_started(key, &call, effects)?;
            }
            // Every other call goes to the dispatcher when its round ends.
            TurnEvent::ToolCallStarted { call, name } => {
                if current.draw.as_ref().is_some_and(|draw| draw.call == call)
                    || !current.tools.open(call, name)
                {
                    self.fail(run, Failure::Engine, effects)?;
                }
            }
            TurnEvent::ToolArgsDelta { call, delta }
                if current
                    .tools
                    .open
                    .iter()
                    .any(|open| open.call == call && open.provider.is_some()) =>
            {
                self.provider_delta::<false>(run, &call, &delta, effects)?;
            }
            #[cfg(all(windows, any(debug_assertions, feature = "gate-draw-replay")))]
            TurnEvent::ReplayDrawDelta { call, delta } => {
                self.provider_delta::<true>(run, &call, &delta, effects)?;
            }
            TurnEvent::ToolArgsDelta { call, .. } if current.tools.takes(&call) => {}
            TurnEvent::ToolArgsDelta { call, delta } => {
                self.draw_delta(run, &call, &delta, effects)?;
            }
            TurnEvent::ToolCallReady { call, args }
                if current
                    .tools
                    .open
                    .iter()
                    .any(|open| open.call == call && open.provider.is_some()) =>
            {
                self.provider_ready(run, &call, &args, effects)?;
            }
            TurnEvent::ToolCallReady { call, args } if current.tools.takes(&call) => {
                current.tools.ready(&call, args);
            }
            TurnEvent::ToolCallReady { call, args } => {
                self.draw_ready(run, &call, &args, effects)?;
            }
            TurnEvent::OutputItem { index, item } => {
                if !current.tools.keep(index, item) {
                    self.fail(run, Failure::Budget, effects)?;
                }
            }
            TurnEvent::KeyCall { index, call } => {
                if !current.tools.keep_call(index, call) {
                    self.fail(run, Failure::Budget, effects)?;
                }
            }
            // Nothing records usage yet.
            TurnEvent::Usage(_) => {}
            TurnEvent::Finished(Finish::Completed) if !current.tools.all_ready() => {
                self.fail(run, Failure::Engine, effects)?;
            }
            // shortcut: the offered draw call gets no result and ends its round's loop, which
            // only the fixture's draw-only rounds rely on until B10 offers draw to a model.
            TurnEvent::Finished(Finish::Completed)
                if current.acked < current.steps || drawing_pending =>
            {
                current.finishing = true;
                self.fence_mcp(effects);
            }
            TurnEvent::Finished(Finish::Completed) => self.round_end(run, effects)?,
            // Only the coordinator interrupts a run, so an engine's interruption fails it too.
            TurnEvent::Finished(finish) => {
                current.retain_failed_reply(effects);
                let failure = super::history_failure::from_finish(key, current, &finish);
                self.current(run)?.error = self.round_reason(key, finish);
                self.fail(run, failure, effects)?;
            }
        }
        Ok(())
    }

    fn text(&mut self, key: BuildKey, delta: &str, effects: &mut Vec<Effect>) -> Result<(), Stale> {
        let run = key.run;
        let current = self.current(run)?;
        if current.progress.text_bytes + delta.len() > MAX_TEXT {
            return self.fail(run, Failure::Budget, effects);
        }
        let position = if current.progress.text_bytes == 0 {
            TextPosition::First
        } else {
            TextPosition::Continuing
        };
        current.progress.text_bytes += delta.len();
        match current.gate.response() {
            Response::Reply => self.reply_delta(key, delta, position, effects),
            Response::Held(held) => {
                if held.text.is_empty() && !delta.is_empty() && current.reply.is_some() {
                    tracing::info!(run = run.0, round = key.round, kind = "held", "narration");
                }
                held.text.push_str(delta);
                Ok(())
            }
            Response::Notes(paragraph) => {
                current.unstored.note(paragraph.before(delta));
                current.unstored.note(delta);
                Ok(())
            }
        }
    }

    /// More of the answer: sent in frames that fit the data pipe, or held behind a pending step.
    fn reply_delta(
        &mut self,
        key: BuildKey,
        delta: &str,
        position: TextPosition,
        effects: &mut Vec<Effect>,
    ) -> Result<(), Stale> {
        let run = key.run;
        let delayed = self.drawing.pending_for(run);
        let current = self.current(run)?;
        current.unstored.accept(delta);
        if delayed {
            let output = self.drawing.hold_reply_text(key, delta);
            self.drawing_output(output, effects);
        } else {
            if matches!(position, TextPosition::First) && !delta.is_empty() {
                narration(current, "text", None);
            }
            let shown = Self::deliver_reply_text(current, delta, effects);
            self.spoken_text(run, &shown, effects);
        }
        Ok(())
    }

    fn text_closed(&mut self, key: BuildKey, effects: &mut Vec<Effect>) {
        if let Ok(current) = self.current(key.run) {
            match current.gate.response() {
                Response::Reply => self.reply_closed(key, effects),
                Response::Held(held) => held.close(),
                Response::Notes(paragraph) => paragraph.close(),
            }
        }
    }

    pub(super) fn release_repair_reply(
        &mut self,
        key: BuildKey,
        effects: &mut Vec<Effect>,
    ) -> Result<(), Stale> {
        let current = self.current(key.run)?;
        if let Some(held) = current.gate.take_held() {
            if !held.text.is_empty() && current.reply.is_some() {
                tracing::info!(
                    run = key.run.0,
                    round = key.round,
                    kind = "released",
                    "narration"
                );
            }
            let mut position = if current.progress.text_bytes == held.text.len() {
                TextPosition::First
            } else {
                TextPosition::Continuing
            };
            for (text, closed) in held.parts() {
                if !text.is_empty() {
                    self.reply_delta(key, text, position, effects)?;
                    position = TextPosition::Continuing;
                }
                if closed {
                    self.reply_closed(key, effects);
                }
            }
        }
        Ok(())
    }

    /// The provider closed its text: the next text starts a new paragraph and a spoken run's
    /// tail is spoken now, unless text of the run is still held, which closes when released.
    fn reply_closed(&mut self, key: BuildKey, effects: &mut Vec<Effect>) {
        let run = key.run;
        let held = self.drawing.holds_reply_text(key);
        let pending = self.drawing.pending_for(run);
        let Ok(current) = self.current(run) else {
            return;
        };
        let spoken = current.reply.is_some();
        if spoken {
            narration(current, "closed", None);
        }
        // Held text closes when released; a spoken run's tail waits for the step.
        if held || (pending && spoken) {
            self.drawing.close_reply_text(key);
        } else {
            current.progress.paragraph.close();
            self.spoken_text_closed(run, effects);
        }
    }

    pub(super) fn release_reply_text(
        &mut self,
        key: BuildKey,
        delta: &str,
        end: TextEnd,
        effects: &mut Vec<Effect>,
    ) {
        let Some(current) = self.current_attempt(key) else {
            return;
        };
        let shown = (!delta.is_empty()).then(|| {
            narration(current, "text", None);
            Self::deliver_reply_text(current, delta, effects)
        });
        if end == TextEnd::Closed {
            current.progress.paragraph.close();
        }
        if let Some(shown) = shown {
            self.spoken_text(key.run, &shown, effects);
        }
        if end == TextEnd::Closed {
            self.spoken_text_closed(key.run, effects);
        }
    }

    /// Delivers the next accepted text to the stored reply and chat, after the paragraph break
    /// the delivery order calls for, and returns it as shown for speech.
    fn deliver_reply_text<'a>(
        current: &mut Run,
        delta: &'a str,
        effects: &mut Vec<Effect>,
    ) -> Cow<'a, str> {
        let paragraph = current.order_reply_text(delta);
        let shown = if paragraph.is_empty() {
            Cow::Borrowed(delta)
        } else {
            Cow::Owned(format!("{paragraph}{delta}"))
        };
        Self::carry_reply_text(current, &shown, effects);
        shown
    }

    pub(super) fn carry_reply_text(current: &mut Run, delta: &str, effects: &mut Vec<Effect>) {
        let run = current.id;
        answering(current, effects);
        let mut rest = delta;
        while !rest.is_empty() {
            let mut cut = rest.len().min(MAX_DELTA);
            while !rest.is_char_boundary(cut) {
                cut -= 1;
            }
            let (piece, tail) = rest.split_at(cut);
            let frame = || DataToShell::AssistantText {
                run,
                delta: piece.into(),
            };
            // Held text joins the frame before it, so small deltas don't each cost an entry.
            match current.held.back_mut() {
                Some(behind) => match behind.last_mut() {
                    Some(DataToShell::AssistantText { delta, .. })
                        if delta.len() + piece.len() <= MAX_DELTA =>
                    {
                        delta.push_str(piece);
                    }
                    _ => behind.push(frame()),
                },
                None => effects.push(Effect::Data(frame())),
            }
            rest = tail;
        }
    }

    /// Each closed line of the draw call's arguments is one step. The open line is charged
    /// against the label cap before it grows, so arguments with no newline fail at the cap.
    fn draw_delta(
        &mut self,
        run: RunId,
        call: &CallId,
        delta: &str,
        effects: &mut Vec<Effect>,
    ) -> Result<(), Stale> {
        let open = self.current(run)?.draw.as_ref();
        if !open.is_some_and(|draw| draw.call == *call && !draw.ready) {
            return self.fail(run, Failure::Engine, effects);
        }
        let mut pieces = delta.split('\n').peekable();
        while let Some(piece) = pieces.next() {
            // A step over the run's budget ended it.
            let Ok(current) = self.current(run) else {
                return Ok(());
            };
            let draw = current
                .draw
                .as_mut()
                .expect("the draw call was checked open");
            if draw.streamed.len() - draw.line + piece.len() > MAX_STEP_LABEL {
                return self.fail(run, Failure::Engine, effects);
            }
            draw.streamed.push_str(piece);
            if pieces.peek().is_none() {
                break;
            }
            let label = draw.streamed[draw.line..].to_owned();
            draw.streamed.push('\n');
            draw.line = draw.streamed.len();
            self.step(run, Step { label }, effects)?;
        }
        Ok(())
    }

    /// The draw call's whole arguments must be what streamed; a last line with no newline is one
    /// more step.
    fn draw_ready(
        &mut self,
        run: RunId,
        call: &CallId,
        args: &str,
        effects: &mut Vec<Effect>,
    ) -> Result<(), Stale> {
        let Some(draw) = self
            .current(run)?
            .draw
            .as_mut()
            .filter(|draw| draw.call == *call && !draw.ready && draw.streamed == args)
        else {
            return self.fail(run, Failure::Engine, effects);
        };
        draw.ready = true;
        let streamed = std::mem::take(&mut draw.streamed);
        let tail = &streamed[draw.line..];
        if tail.is_empty() {
            return Ok(());
        }
        self.step(
            run,
            Step {
                label: tail.to_owned(),
            },
            effects,
        )
    }

    pub(super) fn fail(
        &mut self,
        run: RunId,
        failure: Failure,
        effects: &mut Vec<Effect>,
    ) -> Result<(), Stale> {
        let failed = self.take(run)?;
        self.end(
            failed,
            RunEnd::Failed(failure),
            None,
            Notify::Shell,
            effects,
        );
        Ok(())
    }

    /// An engine step: committed in order, or failing the run when it's over a limit. A run's
    /// first step begins its scene; the steps after it wait for the scene's id.
    fn step(&mut self, run: RunId, step: Step, effects: &mut Vec<Effect>) -> Result<(), Stale> {
        let current = self.current(run)?;
        let failure = if step.label.len() > MAX_STEP_LABEL {
            Some(Failure::Engine)
        } else if usize::try_from(current.steps).is_ok_and(|steps| steps >= MAX_STEPS) {
            Some(Failure::Budget)
        } else {
            None
        };
        if let Some(failure) = failure {
            let failed = self.take(run)?;
            self.end(
                failed,
                RunEnd::Failed(failure),
                None,
                Notify::Shell,
                effects,
            );
            return Ok(());
        }
        answering(current, effects);
        let evict = if current.steps == 0 {
            self.evict()
        } else {
            None
        };
        let current = self.current(run)?;
        let (text, index) = (current.unstored.take(), current.steps);
        current.steps += 1;
        current.held.push_back(Vec::new());
        let scene = match current.scene {
            Some(scene) => SceneTarget::Existing(scene),
            None if index == 0 => {
                current.evict = evict;
                SceneTarget::New { evict }
            }
            // The scene's id comes with the first step's ack; the core loop never waits.
            None => {
                current.waiting.push_back((text, index, step));
                return Ok(());
            }
        };
        current.wrote_reply(text.as_ref());
        effects.push(Effect::Store(StoreOp::CommitStep {
            thread: current.thread,
            run,
            text,
            scene,
            index,
            step,
        }));
        Ok(())
    }

    /// The store acknowledges steps in order, so anything but the next pending index is stale.
    /// The first ack gives the run its scene and sends the steps that waited for it.
    pub(super) fn step_stored(
        &mut self,
        run: RunId,
        index: u32,
        step: Step,
        scene: SceneId,
        effects: &mut Vec<Effect>,
    ) -> Result<(), Stale> {
        let found = self.find(run)?;
        if !found.turn_stored || index != found.acked || index >= found.sent() {
            return Err(Stale);
        }
        found.acked += 1;
        let first = found.scene.is_none();
        let scene = *found.scene.get_or_insert(scene);
        let (thread, evict) = (found.thread, found.evict.take());
        // Late acks after a Stop count in the revision but never come back into the kept set.
        let stopped = found
            .ending
            .as_ref()
            .is_some_and(|ending| ending.outcome == RunEnd::Interrupted(Interruption::Stop));
        let ending = found.ending.is_some();
        let waiting = std::mem::take(&mut found.waiting);
        if first {
            self.begin_scene(scene, (thread, run), evict);
        }
        self.scene_stored(scene, (!stopped).then_some(&step));
        if ending {
            self.settle(run, effects);
            return Ok(());
        }
        effects.push(Effect::Data(DataToShell::StepCommit {
            run,
            scene,
            index,
            step,
        }));
        let found = self.find(run)?;
        effects.extend(
            found
                .held
                .pop_front()
                .into_iter()
                .flatten()
                .map(Effect::Data),
        );
        for (text, index, step) in waiting {
            found.wrote_reply(text.as_ref());
            effects.push(Effect::Store(StoreOp::CommitStep {
                thread,
                run,
                text,
                scene: SceneTarget::Existing(scene),
                index,
                step,
            }));
        }
        if found.finishing
            && !found.tools.writing()
            && found.acked == found.steps
            && !self.drawing.pending_for(run)
        {
            self.round_end(run, effects)?;
        }
        Ok(())
    }
}

impl Run {
    /// Orders accepted text with the displayed or retained reply.
    fn order_reply_text(&mut self, delta: &str) -> &'static str {
        let paragraph = self.progress.paragraph.before(delta);
        self.unstored.release(paragraph, delta.len());
        paragraph
    }

    /// An ending run keeps accepted text and its paragraph boundaries, not pending narration.
    pub(super) fn retain_drawing_reply(&mut self, drawing: &crate::drawing::Drawing) {
        if let Some(build) = self.build.as_ref().filter(|build| build.admitted()) {
            for (text, end) in drawing.held_reply_text(build.key()) {
                self.order_reply_text(text);
                if end == TextEnd::Closed {
                    self.progress.paragraph.close();
                }
            }
        }
        // A delta that could not enter a full queue was still accepted before the session broke.
        let delayed = self.unstored.delayed();
        let paragraph = self.progress.paragraph.before(delayed);
        self.unstored.release(paragraph, delayed.len());
    }

    pub(super) fn wrote_reply(&mut self, text: Option<&ReplyText>) {
        self.progress.wrote_reply |= text.is_some_and(ReplyText::has_reply);
    }

    pub(super) fn retain_failed_reply(&mut self, effects: &mut Vec<Effect>) {
        if let Some(held) = self.gate.take_held() {
            if self
                .build
                .as_ref()
                .is_some_and(|build| !build.voided(build.sources()).is_empty())
            {
                return;
            }
            for (text, closed) in held.parts() {
                if !text.is_empty() {
                    self.unstored.accept(text);
                    drop(Coordinator::deliver_reply_text(self, text, effects));
                }
                if closed {
                    self.progress.paragraph.close();
                }
            }
        }
    }
}

fn answering(run: &mut Run, effects: &mut Vec<Effect>) {
    if !run.answering {
        run.answering = true;
        effects.push(run_state(run, Phase::Answering));
    }
}
