//! The GPUI shell's port for the drawing owner's sequences (docs/development/presence.md).

use std::time::Instant;

use gpui_kit::Context;
use kumochi_protocol::message::{AudioSession, ControlToBrain, MaxFrameRate};
use kumochi_scene::display::TextMeasure;
use kumochi_shell_core::presence::frame_rate::FrameLoop;

#[cfg(test)]
use super::tests;
use crate::presence::ink;
use crate::presence::line::on_next_frame;
use crate::presence::overlay_visibility::Visibility;
use crate::presence::owner::{self, Port};
use crate::presence::{EscapePanel, OpenError, Presence};
#[cfg(test)]
use crate::presenter::Effect;
use crate::presenter::{Completion, Measure, PairFont, Presenter, Sample};

/// The GPUI shell's port for the drawing owner's sequences: the presence and its context.
pub(in crate::presence) struct Driver<'a, 'b> {
    pub(in crate::presence) presence: &'a mut Presence,
    pub(in crate::presence) cx: &'a mut Context<'b, Presence>,
}

impl Port for Driver<'_, '_> {
    type Error = OpenError;

    fn presenter(&mut self) -> &mut Presenter {
        &mut self.presence.presenter
    }

    fn frames(&mut self) -> &mut FrameLoop {
        &mut self.presence.frames
    }

    fn max_frame_rate(&mut self) -> MaxFrameRate {
        self.presence
            .settings
            .read(self.cx)
            .view()
            .map(|view| view.max_frame_rate)
            .unwrap_or_default()
    }

    fn generation(&self) -> Option<u64> {
        self.presence
            .session
            .as_ref()
            .map(crate::link::Session::generation)
    }

    fn counted(&self) -> bool {
        matches!(self.presence.overlay, Visibility::Shown(_))
            && self
                .presence
                .overlay
                .window()
                .is_some_and(|host| host.painting.get())
    }

    fn armed(&self) -> Option<Instant> {
        self.presence.scene_deadline
    }

    fn send_control(&mut self, control: ControlToBrain) -> bool {
        let presence = &*self.presence;
        presence
            .session
            .as_ref()
            .is_some_and(|session| presence.link.send_control(session, control))
    }

    fn send_stop(&mut self, message: ControlToBrain) -> bool {
        self.presence
            .session
            .clone()
            .is_some_and(|session| self.presence.send_stop(&session, message, self.cx))
    }

    fn tell(&mut self, message: ControlToBrain) {
        self.presence.tell(message, self.cx);
    }

    fn grant(&mut self, bytes: u32) {
        self.presence.grant(bytes);
    }

    fn work(&mut self, run: impl FnOnce(&mut dyn TextMeasure) -> Completion + Send + 'static) {
        let cx = &mut *self.cx;
        let text = std::sync::Arc::clone(cx.text_system());
        let (family, backend) = PairFont::selection(cx);
        let family = family.clone();
        let backend = backend.map(std::sync::Arc::clone);
        let task = cx
            .background_executor()
            .spawn(async move { run(&mut Measure::with_backend(text, family, backend)) });
        cx.spawn(async move |this, cx| {
            let done = task.await;
            let result = this.update(cx, |presence, cx| {
                owner::completed(&mut Driver { presence, cx }, done)
            });
            if let Ok(Err(error)) = result {
                tracing::error!(%error, "scene completion update failed");
            }
        })
        .detach();
    }

    fn place(&mut self) {
        self.presence.place_drawings(self.cx.weak_entity(), self.cx);
    }

    fn publish_plain_escape(&mut self) {
        self.presence.publish_plain_escape(self.cx);
    }

    fn narration_refused(&mut self, now: Instant) -> bool {
        self.presence.session.as_ref().is_some_and(|session| {
            session.has_narration()
                && !session.update_narration(&self.presence.link, &mut self.presence.presenter, now)
        })
    }

    fn retry_narration(&mut self) {
        let cx = &mut *self.cx;
        if let Some(session) = self.presence.session.as_ref()
            && session.has_narration()
            && let Some(retry) = session.retry_narration()
        {
            let waiting = session.clone();
            let ready = cx.background_executor().spawn(async move { retry() });
            cx.spawn(async move |this, cx| {
                ready.await;
                let _updated = this.update(cx, |this, cx| {
                    if this
                        .session
                        .as_ref()
                        .is_some_and(|s| s.resumes_narration(&waiting))
                    {
                        this.scene_effects(Ok(Vec::new()), cx);
                    }
                });
            })
            .detach();
        }
    }

    fn follow_drawn(&mut self) {
        let cx = &mut *self.cx;
        let (chat, tasks) = (self.presence.text_open(), self.presence.threads_open());
        let drawn = (chat || tasks).then(|| self.presence.presenter.on_screen());
        if let Some(drawn) = drawn.filter(|drawn| *drawn != self.presence.on_screen) {
            self.presence.on_screen = drawn;
            for (model, open) in [(&self.presence.chat, chat), (&self.presence.threads, tasks)] {
                if open {
                    model.update(cx, |state, cx| {
                        if state.follow_drawn(drawn) {
                            cx.notify();
                        }
                    });
                }
            }
        }
    }

    fn sync(&mut self, sample: Sample) -> Result<(), OpenError> {
        self.presence.sync_overlay(sample, self.cx)
    }

    fn repaint_line(&mut self) -> bool {
        if let Visibility::Shown(overlay) = &self.presence.overlay {
            overlay.drawing.update(self.cx, |_, cx| cx.notify());
            if ink::drawn(&self.presence.ink) {
                return true;
            }
        }
        false
    }

    fn arm_frame(&mut self) -> bool {
        // shortcut: a dock that fails closed (presence.md) hides with these frames armed, so
        // drawings wait for a position choice to show it; stop or clear them, or move their
        // loop, once drawings must keep moving through that failure.
        let owner = self.cx.weak_entity();
        let armed = self.presence.dock_window.update(self.cx, |_, window, _| {
            on_next_frame(window, owner, Presence::frame);
        });
        if let Err(error) = &armed {
            tracing::warn!(%error, "can't animate the drawing");
        }
        armed.is_ok()
    }

    fn activity_changed(&mut self, now: Instant) -> bool {
        let panel = if self.presence.text_open() {
            EscapePanel::Open
        } else {
            EscapePanel::Closed
        };
        let activity =
            Presence::activity_at(&self.presence.runs, panel, &self.presence.presenter, now);
        self.presence.activity.working != activity.working
            || self.presence.activity.drawing != activity.drawing
    }

    fn end_connection(&mut self) {
        let presence = &*self.presence;
        if let Some(session) = &presence.session {
            if presence.link.audio_session() == AudioSession::QueuedRequired {
                presence.end_session(session, self.cx).detach();
            } else {
                presence.link.end(session);
            }
        }
    }

    fn forget_connection(&mut self) {
        self.presence.session = None;
    }

    fn runs_changed(&mut self) -> Result<(), OpenError> {
        self.presence.runs_changed(self.cx)
    }

    fn runs_changed_at(&mut self, now: Instant) -> Result<(), OpenError> {
        self.presence.runs_changed_at(now, self.cx)
    }

    fn arm(&mut self, deadline: Option<Instant>) {
        self.presence.scene_timer = None;
        self.presence.scene_deadline = deadline;
        let Some(deadline) = deadline else {
            return;
        };
        let generation = self.generation();
        self.presence.scene_timer = Some(self.cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(deadline.saturating_duration_since(Instant::now()))
                .await;
            let result = this.update(cx, |presence, cx| {
                owner::watchdog_fired(&mut Driver { presence, cx }, deadline, generation)
            });
            if let Ok(Err(error)) = result {
                tracing::error!(%error, "scene watchdog update failed");
            }
        }));
    }

    #[cfg(test)]
    fn applying(&mut self, effects: &[Effect]) {
        tests::recovery::intent(effects);
    }
}
