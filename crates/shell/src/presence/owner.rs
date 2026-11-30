//! The drawing owner's sequencing: the order a paint is acknowledged in and the scene watchdog's
//! arming, behind a port the shell implements, so nothing here imports its UI framework. The GPUI
//! shell's port is `overlay::driver::Driver` (docs/development/presence.md).

use std::time::Instant;

use kumochi_protocol::message::ControlToBrain;

use crate::presenter::{Broken, Effect, Presenter};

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
    fn scene_effects(&mut self, result: Result<Vec<Effect>, Broken>);
    fn end_scene_connection(&mut self);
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
        p.scene_effects(Ok(effects));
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
                p.end_scene_connection();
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
    p.scene_effects(effects);
    p.runs_changed()
}
