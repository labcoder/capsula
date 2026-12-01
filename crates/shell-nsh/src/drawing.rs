//! The drawing owner's port for this shell: shell-core's sequences over the link, its session and
//! settings as the reducer holds them, and the presenter beside them. Dormant: nothing builds it
//! until drawings are switched on, so the pump's timer, the painter, the host and the stage
//! (docs/development/shell-nsh.md) read what it leaves here.

use std::convert::Infallible;
use std::time::Instant;

use kumochi_protocol::message::{
    ControlToBrain, DataToShell, MAX_VISIBLE_SCENES, MaxFrameRate, SceneDescriptorV1,
};
use kumochi_scene::deferred::Deferred;
use kumochi_scene::display::TextMeasure;
use kumochi_scene::text::Bounded;
use kumochi_shell_core::link::policy::Sent;
use kumochi_shell_core::link::{LinkHandle, Session};
use kumochi_shell_core::presence::frame_rate::FrameLoop;
use kumochi_shell_core::presenter::owner::{self, Port};
use kumochi_shell_core::presenter::{Completion, Presenter, Sample};
use kumochi_shell_core::settings::Settings;

use crate::platform::shell::Act;

/// A preparation to run off the engine thread with a text measure.
pub(crate) type Work = Box<dyn FnOnce(&mut dyn TextMeasure) -> Completion + Send>;

/// The scene watchdog's deadline and the session it was armed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Watchdog {
    pub(crate) deadline: Instant,
    pub(crate) generation: Option<u64>,
}

/// The drawing owner's state beside the shell's link: the presenter and what the pump owes it.
pub(crate) struct Drawings {
    presenter: Presenter,
    frames: FrameLoop,
    watchdog: Option<Watchdog>,
    work: Vec<Work>,
    /// The last sample the owner synced, for the host.
    sample: Option<Sample>,
    /// The host is confirmed shown by its receipts; paints count only then.
    shown: bool,
    /// A cut is owed to the painter. Owing one twice owes one.
    cut: bool,
}

impl Drawings {
    pub(crate) fn new(presenter: Presenter) -> Self {
        Self {
            presenter,
            frames: FrameLoop::default(),
            watchdog: None,
            work: Vec::new(),
            sample: None,
            shown: false,
            cut: false,
        }
    }

    /// The owed cut, once: true when a cut came since the last take. The painter takes it once
    /// after each dispatch, `ended`'s included, before the next event, so an owed cut can't
    /// follow a paint of newer content.
    pub(crate) fn take_cut(&mut self) -> bool {
        std::mem::take(&mut self.cut)
    }

    /// The queued preparations, oldest first. Taken every turn, after `ended` too: a queued job
    /// holds one of the presenter's worker slots until it runs.
    pub(crate) fn take_work(&mut self) -> Vec<Work> {
        std::mem::take(&mut self.work)
    }

    pub(crate) fn watchdog(&self) -> Option<Watchdog> {
        self.watchdog
    }

    /// Whether the host's receipts say it is shown.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "whether the host is shown, as its receipts report it"
    )]
    pub(crate) fn host_shown(&mut self, shown: bool) {
        self.shown = shown;
    }
}

/// shell-core's `owner::Port` over this shell: the link, its session and settings, the drawing
/// state, and the acts the root runs.
pub(crate) struct Driver<'a> {
    pub(crate) link: &'a LinkHandle,
    pub(crate) session: &'a mut Option<Session>,
    pub(crate) prefs: &'a Settings,
    pub(crate) drawings: &'a mut Drawings,
    pub(crate) acts: &'a mut Vec<Act>,
}

impl Driver<'_> {
    /// The reducer holds a new session: the presenter starts on it.
    pub(crate) fn connected(&mut self) {
        if let Some(generation) = self.generation() {
            self.drawings.presenter.connected(generation);
        }
    }

    /// The connection's `ScenesV1`; a legacy `Scenes` passes an empty list.
    pub(crate) fn described(
        &mut self,
        generation: u64,
        scenes: &Bounded<SceneDescriptorV1, MAX_VISIBLE_SCENES>,
    ) {
        let effects = self
            .drawings
            .presenter
            .described(generation, scenes, Instant::now());
        owner::scene_effects(self, effects);
    }

    /// One scene frame, stale ones included, so the presenter drops them: it earns what the
    /// presenter credits. Every frame is a live run's until this shell records stopped runs
    /// and maps them through `scene_disposition`, so a stopped run's late commit is still prepared.
    pub(crate) fn scene(&mut self, generation: u64, frame: Deferred<DataToShell>, bytes: u32) {
        let effects = self
            .drawings
            .presenter
            .data(generation, frame, bytes, Instant::now());
        owner::scene_effects(self, effects);
    }

    /// The link left the connection: its session and drawings go at once, with a cut.
    pub(crate) fn ended(&mut self) {
        owner::forget_scene_connection(self);
    }

    fn end(&mut self, session: Session) {
        self.acts.push(Act::End(self.link.clone(), session));
    }
}

impl Port for Driver<'_> {
    type Error = Infallible;

    fn presenter(&mut self) -> &mut Presenter {
        &mut self.drawings.presenter
    }

    fn frames(&mut self) -> &mut FrameLoop {
        &mut self.drawings.frames
    }

    fn max_frame_rate(&mut self) -> MaxFrameRate {
        self.prefs
            .view()
            .map(|view| view.max_frame_rate)
            .unwrap_or_default()
    }

    fn generation(&self) -> Option<u64> {
        self.session.as_ref().map(Session::generation)
    }

    fn counted(&self) -> bool {
        self.drawings.shown
    }

    fn armed(&self) -> Option<Instant> {
        self.drawings.watchdog.map(|watchdog| watchdog.deadline)
    }

    fn send_control(&mut self, control: ControlToBrain) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| self.link.send_control(session, control))
    }

    /// A control the brain must read; one refused on an open session seals it here and ends it
    /// once, off the engine thread. No speaker plays here, so a run's stop is only told.
    fn send_stop(&mut self, message: ControlToBrain) -> bool {
        let Some(session) = self.session.clone() else {
            return false;
        };
        let sent = Sent::send(
            message,
            |message| self.link.send_control(&session, message),
            || session.open(),
        );
        if let Sent::Seal(_) = sent {
            session.close();
            self.end(session);
        }
        sent.told()
    }

    /// A stop whose local effect already happened: one refused on an open session seals it, as
    /// `send_stop` does, since the brain kept what the shell dropped.
    fn tell(&mut self, message: ControlToBrain) {
        if !self.send_stop(message) {
            tracing::warn!("no connection took the stop");
        }
    }

    fn grant(&mut self, bytes: u32) {
        if let Some(session) = self.session.as_ref().filter(|_| bytes > 0) {
            session.grant(bytes);
        }
    }

    fn work(&mut self, run: impl FnOnce(&mut dyn TextMeasure) -> Completion + Send + 'static) {
        self.drawings.work.push(Box::new(run));
    }

    /// Nothing to place until the dock's geometry reaches the engine. When it does, `scene` must
    /// place before a current frame and `connected` must clear the stage, as the GPUI shell does.
    fn place(&mut self) {}

    fn publish_plain_escape(&mut self) {}

    /// This shell asks for plain narration, so there is none to update.
    fn narration_refused(&mut self, _now: Instant) -> bool {
        false
    }

    fn retry_narration(&mut self) {}

    fn follow_drawn(&mut self) {}

    /// Records the sample and answers `Ok` while nothing is shown. A drawing no host can show is
    /// refused through `host_overdue` instead, which keeps the trait's default until the host
    /// lands.
    fn sync(&mut self, sample: Sample) -> Result<(), Infallible> {
        self.drawings.sample = Some(sample);
        Ok(())
    }

    fn repaint_line(&mut self) -> bool {
        false
    }

    /// No frame callback until the painter's ticks reach the engine, so the loop stays idle.
    fn arm_frame(&mut self) -> bool {
        false
    }

    fn activity_changed(&mut self, _now: Instant) -> bool {
        false
    }

    fn end_connection(&mut self) {
        if let Some(session) = self.session.clone() {
            self.end(session);
        }
    }

    fn forget_connection(&mut self) {
        *self.session = None;
    }

    fn runs_changed(&mut self) -> Result<(), Infallible> {
        Ok(())
    }

    fn runs_changed_at(&mut self, _now: Instant) -> Result<(), Infallible> {
        Ok(())
    }

    fn arm(&mut self, deadline: Option<Instant>) {
        let generation = self.generation();
        self.drawings.watchdog = deadline.map(|deadline| Watchdog {
            deadline,
            generation,
        });
    }

    fn cut(&mut self) {
        self.drawings.cut = true;
    }
}

#[cfg(test)]
#[path = "drawing_tests.rs"]
mod tests;
