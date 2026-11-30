//! The GPUI shell's port for the drawing owner's sequences (docs/development/presence.md).

use std::time::Instant;

use gpui_kit::Context;
use kumochi_protocol::message::{AudioSession, ControlToBrain};
use kumochi_scene::display::TextMeasure;

#[cfg(test)]
use super::tests;
use crate::presence::overlay_visibility::Visibility;
use crate::presence::owner::{self, Port};
use crate::presence::{OpenError, Presence};
#[cfg(test)]
use crate::presenter::Effect;
use crate::presenter::{Completion, Measure, PairFont, Presenter};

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

    fn reconcile_narration_at(&mut self, now: Instant) {
        self.presence.reconcile_narration_at(now, self.cx);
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

    fn draw_changed(&mut self) {
        self.presence.draw_changed(self.cx);
    }

    fn draw_changed_at(&mut self, now: Instant) -> bool {
        self.presence.draw_changed_at(now, self.cx)
    }

    fn want_frames(&mut self) {
        self.presence.want_frames(self.cx);
    }

    fn runs_changed(&mut self) -> Result<(), OpenError> {
        self.presence.runs_changed(self.cx)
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
