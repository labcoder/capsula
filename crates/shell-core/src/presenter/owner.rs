//! The drawing owner's sequencing: the order a paint is acknowledged in, the scene watchdog's
//! arming, the dispatch of the presenter's effects, the connection's end and the frame step,
//! behind a port the shell implements, so nothing here imports its UI framework. The GPUI shell's
//! port is `overlay::driver::Driver` (docs/development/presence.md).

use std::time::{Duration, Instant};

use kumochi_protocol::message::{ControlToBrain, MaxFrameRate};
use kumochi_scene::display::TextMeasure;

use crate::escape::{RunStop, run_stop};
use crate::presence::frame_rate::FrameLoop;
use crate::presenter::{Broken, Completion, Effect, Presenter, Sample};

/// What the sequences read from the shell that owns the drawing, and do to it.
pub trait Port {
    type Error: std::fmt::Display;

    fn presenter(&mut self) -> &mut Presenter;
    fn frames(&mut self) -> &mut FrameLoop;
    /// The frame rate cap the settings ask for.
    fn max_frame_rate(&mut self) -> MaxFrameRate;
    /// The session's generation; none without a session.
    fn generation(&self) -> Option<u64>;
    /// Whether a paint counts: the overlay is shown and its host may paint.
    fn counted(&self) -> bool;
    /// The deadline the scene watchdog is armed for.
    fn armed(&self) -> Option<Instant>;
    /// Sends `control` on the session; false when there is none or the send was refused.
    fn send_control(&mut self, control: ControlToBrain) -> bool;
    /// Sends a stop or another control the brain must read; false when there is no session or
    /// the send was refused, which ends the session.
    fn send_stop(&mut self, message: ControlToBrain) -> bool;
    /// Sends `message` on the session, or logs that nothing could be told.
    fn tell(&mut self, message: ControlToBrain);
    fn grant(&mut self, bytes: u32);
    /// Runs a preparation off the UI thread; its completion goes to `completed`.
    fn work(&mut self, run: impl FnOnce(&mut dyn TextMeasure) -> Completion + Send + 'static);
    /// Places the drawings on the stage.
    fn place(&mut self);
    fn publish_plain_escape(&mut self);
    /// Updates the session's narration; true when it has narration and the update was refused.
    fn narration_refused(&mut self, now: Instant) -> bool;
    /// Retries a narration that waits on the drawing, off the UI thread.
    fn retry_narration(&mut self);
    /// Lets the open chat and threads panels follow what is drawn.
    fn follow_drawn(&mut self);
    /// Shows the overlay for `sample`, or hides it.
    fn sync(&mut self, sample: Sample) -> Result<(), Self::Error>;
    /// Repaints a shown overlay; true when it is shown and a hold's line has points.
    fn repaint_line(&mut self) -> bool;
    /// Arms the next frame callback; false when it couldn't be armed.
    fn arm_frame(&mut self) -> bool;
    /// Whether the activity the runs report has changed by `now`.
    fn activity_changed(&mut self, now: Instant) -> bool;
    /// Ends the session on the link, if there is one.
    fn end_connection(&mut self);
    /// Drops the session without ending it.
    fn forget_connection(&mut self);
    fn runs_changed(&mut self) -> Result<(), Self::Error>;
    fn runs_changed_at(&mut self, now: Instant) -> Result<(), Self::Error>;
    /// Drops the watchdog's timer and arms one for `deadline`, if any, for the session now.
    fn arm(&mut self, deadline: Option<Instant>);
    /// Sees a failed paint's effects before they apply.
    fn applying(&mut self, _effects: &[Effect]) {}
    /// What was drawn stops being current: a scene was cleared, stopped or failed, or the session
    /// ended.
    fn cut(&mut self) {}
    /// Retires the host if it is past a deadline; true when it was.
    fn host_overdue(&mut self, _now: Instant) -> bool {
        false
    }
}

/// Acknowledges a paint: a failure's effects first, then, while the paint counts and a session
/// stands, each step shown, and the first paint's start. A refused send ends the connection.
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "whether the paint failed, as observe takes it"
)]
pub fn ack_paint<P: Port>(p: &mut P, failed: bool) -> Result<(), P::Error> {
    let effects = p.presenter().paint_failed();
    if failed {
        p.applying(&effects);
    }
    if !effects.is_empty() {
        scene_effects(p, Ok(effects));
    }
    if p.counted()
        && let Some(generation) = p.generation()
    {
        for shown in p.presenter().take_shown(generation).into_iter().flatten() {
            let sent = p.generation() == Some(shown.generation)
                && p.send_control(ControlToBrain::StepShown {
                    run: shown.run,
                    scene: shown.scene,
                    index: shown.index,
                });
            if !sent {
                end_scene_connection(p);
                draw_changed(p);
                break;
            }
        }
        let now = Instant::now();
        // The drawing's loop may have rested while its first paint was outstanding.
        if p.generation().is_some() && p.presenter().begin_painted(now) && draw_changed_at(p, now) {
            want_frames(p);
        }
    }
    p.runs_changed()
}

/// Arms the scene watchdog for the presenter's deadline, or its next wake while nothing moves.
/// The same deadline keeps the timer it has.
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "whether the scene is moving, as the frame reports it"
)]
pub fn watchdog<P: Port>(p: &mut P, now: Instant, moving: bool) {
    let wake = (!moving).then(|| p.presenter().next_wake(now)).flatten();
    let deadline = p.presenter().deadline().into_iter().chain(wake).min();
    if p.armed() == deadline {
        return;
    }
    p.arm(deadline);
}

/// The watchdog's timer for `deadline` fired, armed in the session `generation`. One rearmed
/// since or from another session does nothing; otherwise the presenter ticks.
pub fn watchdog_fired<P: Port>(
    p: &mut P,
    deadline: Instant,
    generation: Option<u64>,
) -> Result<(), P::Error> {
    if p.armed() != Some(deadline) || p.generation() != generation {
        return Ok(());
    }
    p.arm(None);
    let effects = p.presenter().tick(Instant::now());
    scene_effects(p, effects);
    p.runs_changed()
}

/// Applies the presenter's effects now, and asks for frames while the drawing moves.
pub fn scene_effects<P: Port>(p: &mut P, result: Result<Vec<Effect>, Broken>) {
    if scene_effects_at(p, result, Instant::now()) {
        want_frames(p);
    }
}

/// Applies the presenter's effects in order, cuts once if one cleared, stopped or failed a scene,
/// then reconciles narration and redraws; true when the drawing moves. A broken stream or a
/// refused control ends the connection.
pub fn scene_effects_at<P: Port>(
    p: &mut P,
    result: Result<Vec<Effect>, Broken>,
    now: Instant,
) -> bool {
    let effects = match result {
        Ok(effects) => effects,
        Err(error) => {
            tracing::warn!(%error, "invalid scene stream; ending the connection");
            end_scene_connection(p);
            return draw_changed_at(p, now);
        }
    };
    let mut cut = false;
    for effect in effects {
        match effect {
            Effect::Credit(bytes) => p.grant(bytes),
            Effect::Control(message) => {
                let cleared = matches!(&message, ControlToBrain::ClearDrawing { .. });
                cut |= cleared
                    || matches!(
                        &message,
                        ControlToBrain::StopScenes { .. }
                            | ControlToBrain::StepFailed { .. }
                            | ControlToBrain::SceneFailed { .. }
                    );
                let sent = p.send_stop(message);
                if !sent {
                    // A refused control already ended the session (`send_stop`), off this thread.
                    tracing::warn!("scene control queue unavailable; ending the connection");
                    forget_scene_connection(p);
                    return draw_changed_at(p, now);
                }
                if cleared {
                    p.publish_plain_escape();
                }
            }
            Effect::Prepare(job) => {
                p.work(move |measure| job.run(measure));
            }
            Effect::Recover(job) => {
                p.work(move |measure| job.run(measure));
            }
            Effect::Admit(job) => {
                p.work(move |_| job.run());
            }
            Effect::ConsumptionReady { scene, index } => {
                p.place();
                if let Some(generation) = p.generation() {
                    let effects = p
                        .presenter()
                        .consumption_ready(generation, scene, index, now);
                    scene_effects_at(p, effects, now);
                    if p.generation().is_none() {
                        return false;
                    }
                }
            }
        }
    }
    if cut {
        p.cut();
    }
    reconcile_narration_at(p, now);
    draw_changed_at(p, now)
}

/// A worker's preparation is done: the drawings are placed, then the effects the presenter had
/// ready apply before the completion's own.
pub fn completed<P: Port>(p: &mut P, done: Completion) -> Result<(), P::Error> {
    p.place();
    let effects = p.presenter().completed(done, Instant::now());
    let ready = p.presenter().take_ready();
    scene_effects(
        p,
        effects.map(|effects| ready.into_iter().chain(effects).collect()),
    );
    p.runs_changed()
}

/// Ends the session, then forgets it and its drawings.
pub fn end_scene_connection<P: Port>(p: &mut P) {
    p.end_connection();
    forget_scene_connection(p);
}

/// Forgets the session and its drawings at once, without ending it, and cuts.
pub fn forget_scene_connection<P: Port>(p: &mut P) {
    p.forget_connection();
    p.presenter().disconnected();
    p.cut();
    p.arm(None);
    p.publish_plain_escape();
}

/// Stops a run's drawing where the presenter can, or tells the brain the stop.
pub fn stop_run<P: Port>(p: &mut P, message: ControlToBrain) {
    let now = Instant::now();
    match run_stop(p.presenter(), message, now) {
        RunStop::PlaceAndStop(run) => {
            p.place();
            let effects = p.presenter().stop(run, now);
            scene_effects(p, effects);
        }
        RunStop::Tell(message) => p.tell(message),
    }
}

/// Retires a host past its deadline, then refuses its drawings as failures; a host on time
/// changes nothing. Asked on a tick and at the painter's next deadline, never per frame.
pub fn overdue<P: Port>(p: &mut P, now: Instant) {
    if p.host_overdue(now) {
        refuse(p, now);
    }
}

/// Refuses every drawing as a failure: no host can show them.
pub fn refuse<P: Port>(p: &mut P, now: Instant) {
    let effects = p.presenter().refuse_all(now);
    scene_effects(p, effects);
}

/// Arms the drawing's frames, unless they're armed already. A failed arm leaves the loop idle.
pub fn want_frames<P: Port>(p: &mut P) {
    if !p.frames().want(Instant::now()) {
        return;
    }
    if !p.arm_frame() {
        p.frames().idle();
    }
}

/// One frame callback at `now`, the pacer first, so a skipped frame does no animation work: true
/// while the loop wants another frame. A failed runs update ends the loop with its error.
pub fn frame_at<P: Port>(
    p: &mut P,
    now: Instant,
    refresh: Option<Duration>,
) -> Result<bool, P::Error> {
    let mut updated = Ok(());
    let cap = p.max_frame_rate();
    let wanted = if p.frames().frame(now, cap, refresh).is_none() {
        true
    } else {
        let scenes = draw_changed_at(p, now);
        if p.activity_changed(now) {
            updated = p.runs_changed_at(now);
        }
        scenes && updated.is_ok()
    };
    updated.map(|()| wanted)
}

/// Follows a change in the mirrored scenes now, and asks for frames while the drawing moves.
pub fn draw_changed<P: Port>(p: &mut P) {
    if draw_changed_at(p, Instant::now()) {
        want_frames(p);
    }
}

/// Ends the connection when its narration's update is refused.
fn reconcile_narration_at<P: Port>(p: &mut P, now: Instant) {
    if p.narration_refused(now) {
        end_scene_connection(p);
    }
}

/// Draws the scenes at `now`, retries a waiting narration and lets the open panels follow what
/// is drawn; true while the drawing moves.
pub fn draw_changed_at<P: Port>(p: &mut P, now: Instant) -> bool {
    let moving = draw_current_at(p, now);
    p.retry_narration();
    p.follow_drawn();
    moving
}

/// The per-frame sequence: placement, the presenter's advance, narration, the sample and the
/// overlay's sync, then the watchdog. A drawing that can't be shown is refused.
fn draw_current_at<P: Port>(p: &mut P, now: Instant) -> bool {
    if p.presenter().placement_due(now) {
        p.place();
    }
    if let Some(generation) = p.generation() {
        let effects = p.presenter().advance(generation, now);
        match effects {
            Ok(effects) if effects.is_empty() => {}
            effects => {
                return scene_effects_at(p, effects, now);
            }
        }
    }
    if p.presenter().take_narration_change() {
        reconcile_narration_at(p, now);
    }
    let (sample, effects) = match p.presenter().sample_at(now) {
        Ok(sampled) => sampled,
        Err(broken) => return scene_effects_at(p, Err(broken), now),
    };
    if !effects.is_empty() {
        return scene_effects_at(p, Ok(effects), now);
    }
    if let Err(error) = p.sync(sample) {
        tracing::error!(%error, "the drawing overlay couldn't update");
        // A drawing that can't be shown is cleared rather than kept off screen.
        if sample.visible {
            let effects = p.presenter().refuse_all(now);
            return scene_effects_at(p, effects, now);
        }
    }
    let moving = p.presenter().animating(now);
    watchdog(p, now, moving);
    moving
}

/// Follows a change in a screen hold's line: a shown overlay with a line only repaints.
pub fn line_changed<P: Port>(p: &mut P) {
    if p.repaint_line() {
        return;
    }
    draw_changed(p);
}

#[cfg(test)]
#[path = "owner_tests.rs"]
mod tests;
