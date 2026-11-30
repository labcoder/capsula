//! The drawing owner's sequencing: the order a paint is acknowledged in, the scene watchdog's
//! arming, the dispatch of the presenter's effects and the connection's end, behind a port the
//! shell implements, so nothing here imports its UI framework. The GPUI shell's port is
//! `overlay::driver::Driver` (docs/development/presence.md).

use std::time::Instant;

use kumochi_protocol::message::ControlToBrain;
use kumochi_scene::display::TextMeasure;

use crate::escape::{RunStop, run_stop};
use crate::presenter::{Broken, Completion, Effect, Presenter};

/// What the sequences read from the shell that owns the drawing, and do to it.
pub(super) trait Port {
    type Error;

    fn presenter(&mut self) -> &mut Presenter;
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
    fn reconcile_narration_at(&mut self, now: Instant);
    /// Ends the session on the link, if there is one.
    fn end_connection(&mut self);
    /// Drops the session without ending it.
    fn forget_connection(&mut self);
    fn draw_changed(&mut self);
    fn draw_changed_at(&mut self, now: Instant) -> bool;
    fn want_frames(&mut self);
    fn runs_changed(&mut self) -> Result<(), Self::Error>;
    /// Drops the watchdog's timer and arms one for `deadline`, if any, for the session now.
    fn arm(&mut self, deadline: Option<Instant>);
    /// Sees a failed paint's effects before they apply.
    fn applying(&mut self, _effects: &[Effect]) {}
}

/// Acknowledges a paint: a failure's effects first, then, while the paint counts and a session
/// stands, each step shown, and the first paint's start. A refused send ends the connection.
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "whether the paint failed, as observe takes it"
)]
pub(super) fn ack_paint<P: Port>(p: &mut P, failed: bool) -> Result<(), P::Error> {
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
                p.draw_changed();
                break;
            }
        }
        let now = Instant::now();
        // The drawing's loop may have rested while its first paint was outstanding.
        if p.generation().is_some() && p.presenter().begin_painted(now) && p.draw_changed_at(now) {
            p.want_frames();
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
pub(super) fn watchdog<P: Port>(p: &mut P, now: Instant, moving: bool) {
    let wake = (!moving).then(|| p.presenter().next_wake(now)).flatten();
    let deadline = p.presenter().deadline().into_iter().chain(wake).min();
    if p.armed() == deadline {
        return;
    }
    p.arm(deadline);
}

/// The watchdog's timer for `deadline` fired, armed in the session `generation`. One rearmed
/// since or from another session does nothing; otherwise the presenter ticks.
pub(super) fn watchdog_fired<P: Port>(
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

pub(super) fn scene_effects<P: Port>(p: &mut P, result: Result<Vec<Effect>, Broken>) {
    if scene_effects_at(p, result, Instant::now()) {
        p.want_frames();
    }
}

/// Applies the presenter's effects in order, then reconciles narration and redraws; true when the
/// drawing moves. A broken stream or a refused control ends the connection.
pub(super) fn scene_effects_at<P: Port>(
    p: &mut P,
    result: Result<Vec<Effect>, Broken>,
    now: Instant,
) -> bool {
    let effects = match result {
        Ok(effects) => effects,
        Err(error) => {
            tracing::warn!(%error, "invalid scene stream; ending the connection");
            end_scene_connection(p);
            return p.draw_changed_at(now);
        }
    };
    for effect in effects {
        match effect {
            Effect::Credit(bytes) => p.grant(bytes),
            Effect::Control(message) => {
                let cleared = matches!(&message, ControlToBrain::ClearDrawing { .. });
                let sent = p.send_stop(message);
                if !sent {
                    // A refused control already ended the session (`send_stop`), off this thread.
                    tracing::warn!("scene control queue unavailable; ending the connection");
                    forget_scene_connection(p);
                    return p.draw_changed_at(now);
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
    p.reconcile_narration_at(now);
    p.draw_changed_at(now)
}

/// A worker's preparation is done: the drawings are placed, then the effects the presenter had
/// ready apply before the completion's own.
pub(super) fn completed<P: Port>(p: &mut P, done: Completion) -> Result<(), P::Error> {
    p.place();
    let effects = p.presenter().completed(done, Instant::now());
    let ready = p.presenter().take_ready();
    scene_effects(
        p,
        effects.map(|effects| ready.into_iter().chain(effects).collect()),
    );
    p.runs_changed()
}

pub(super) fn end_scene_connection<P: Port>(p: &mut P) {
    p.end_connection();
    forget_scene_connection(p);
}

/// Forgets the session and its drawings at once, without ending it.
fn forget_scene_connection<P: Port>(p: &mut P) {
    p.forget_connection();
    p.presenter().disconnected();
    p.arm(None);
    p.publish_plain_escape();
}

pub(super) fn stop_run<P: Port>(p: &mut P, message: ControlToBrain) {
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
