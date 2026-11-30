//! UI-thread scene ownership and independent preparation watchdogs.

use std::time::Instant;

use gpui_kit::{Context, Window};
use kumochi_protocol::message::ControlToBrain;

use super::line::on_next_frame;
use super::overlay::Driver;
use super::owner;
use super::{EscapePanel, OpenError, Presence};
use crate::presenter::{Broken, Effect};

impl Presence {
    pub(super) fn scene_effects(
        &mut self,
        result: Result<Vec<Effect>, Broken>,
        cx: &mut Context<'_, Self>,
    ) {
        owner::scene_effects(&mut Driver { presence: self, cx }, result);
    }

    /// Arms the drawing's frames on the dock's window, unless they're armed already. Peek,
    /// typing and Settings changes keep the dock shown, but the status panel hides whenever the
    /// peek closes or the typing panel or Settings is open, and Windows paints no hidden window:
    /// frames armed there would wait, leaving a drawing at its first sample.
    pub(super) fn want_frames(&mut self, cx: &mut Context<'_, Self>) {
        if !self.frames.want(Instant::now()) {
            return;
        }
        // shortcut: a dock that fails closed (presence.md) hides with these frames armed, so
        // drawings wait for a position choice to show it; stop or clear them, or move their
        // loop, once drawings must keep moving through that failure.
        let owner = cx.weak_entity();
        let armed = self
            .dock_window
            .update(cx, |_, window, _| on_next_frame(window, owner, Self::frame));
        if let Err(error) = armed {
            self.frames.idle();
            tracing::warn!(%error, "can't animate the drawing");
        }
    }

    /// One frame callback: the pacer first, so a skipped frame does no animation work.
    fn frame(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Err(error) = self.frame_at(Instant::now(), window, cx) {
            tracing::error!(%error, "scene frame update failed");
        }
    }

    pub(super) fn frame_at(
        &mut self,
        now: Instant,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), OpenError> {
        let mut updated = Ok(());
        let cap = self
            .settings
            .read(cx)
            .view()
            .map(|view| view.max_frame_rate)
            .unwrap_or_default();
        let wanted = if self
            .frames
            .frame(now, cap, window.refresh_interval(cx))
            .is_none()
        {
            true
        } else {
            let scenes = self.draw_changed_at(now, cx);
            let panel = if self.text_open() {
                EscapePanel::Open
            } else {
                EscapePanel::Closed
            };
            let activity = Self::activity_at(&self.runs, panel, &self.presenter, now);
            if self.activity.working != activity.working
                || self.activity.drawing != activity.drawing
            {
                updated = self.runs_changed_at(now, cx);
            }
            scenes && updated.is_ok()
        };
        if wanted {
            on_next_frame(window, cx.weak_entity(), Self::frame);
        } else {
            self.frames.idle();
        }
        updated
    }

    pub(super) fn scene_effects_at(
        &mut self,
        result: Result<Vec<Effect>, Broken>,
        now: Instant,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        owner::scene_effects_at(&mut Driver { presence: self, cx }, result, now)
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "whether the scene is moving, as the frame reports it"
    )]
    pub(super) fn scene_watchdog(
        &mut self,
        now: Instant,
        moving: bool,
        cx: &mut Context<'_, Self>,
    ) {
        owner::watchdog(&mut Driver { presence: self, cx }, now, moving);
    }

    pub(super) fn end_scene_connection(&mut self, cx: &mut Context<'_, Self>) {
        owner::end_scene_connection(&mut Driver { presence: self, cx });
    }

    pub(super) fn stop_run(&mut self, message: ControlToBrain, cx: &mut Context<'_, Self>) {
        owner::stop_run(&mut Driver { presence: self, cx }, message);
    }
}
