//! The state, words and pose of one Kumo, independent of its renderer.

use std::time::{Duration, Instant};

use crate::link::LinkState;
use crate::strings::Text;

mod coverage;
mod expression;
mod frame;
mod look;
mod math;
mod neck;
mod pull;
mod raster;
mod shape;
pub mod task;

pub use coverage::{Placement as Quad, Span, device_spans, row_hulls};
pub use expression::{Animator, Mood, Motion};
pub use frame::{Eye, FrameState};
pub use look::Look;
pub use math::{Vec2, v2};
pub use neck::{GooMismatch, GooShader, MAX_SCALE, Piece, Rect, SNAP_LEN};
pub use pull::{CARRY_WIDTH, Pull};
pub use raster::{Renderer, SizeMismatch};
pub use shape::Silhouette;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Voice {
    On,
    Speaking,
    Off,
}

/// The current foreground run or outstanding task notice. Times belong to the
/// event, not to the surface that happens to show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Run {
    None,
    Thinking,
    Working,
    Done(Instant),
    NeedsYou(Instant),
    Failed(Instant),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    pub link: LinkState,
    pub listening: bool,
    pub voice: Voice,
    pub run: Run,
}

/// How long the Done hop names its task before the standing mood takes its place.
pub const DONE: Duration = Duration::from_millis(1500);
const NEEDS_YOU: Duration = Duration::from_secs(4);

impl Facts {
    pub const READY: Self = Self {
        link: LinkState::Connected,
        listening: false,
        voice: Voice::On,
        run: Run::None,
    };

    pub fn mood(self, now: Instant) -> Mood {
        if self.link != LinkState::Connected {
            return Mood::Offline;
        }
        if self.listening {
            return Mood::Listening;
        }
        if self.voice == Voice::Speaking {
            return Mood::Speaking;
        }
        match self.run {
            Run::Thinking => Mood::Thinking,
            Run::Working => Mood::Working,
            Run::NeedsYou(_) => Mood::NeedsYou,
            Run::Failed(_) => Mood::Failed,
            Run::Done(at) if now.saturating_duration_since(at) < DONE => Mood::Done,
            Run::Done(_) | Run::None if self.voice == Voice::Off => Mood::Quiet,
            Run::Done(_) | Run::None => Mood::Ready,
        }
    }
}

impl Mood {
    pub const fn word(self) -> Text {
        match self {
            Self::Ready => Text::KumoReady,
            Self::Listening => Text::KumoListening,
            Self::Speaking => Text::KumoSpeaking,
            Self::Thinking => Text::KumoThinking,
            Self::Working => Text::KumoWorking,
            Self::Done => Text::KumoDone,
            Self::NeedsYou => Text::KumoNeedsYou,
            Self::Failed => Text::KumoFailed,
            Self::Offline => Text::KumoOffline,
            Self::Quiet => Text::KumoQuiet,
        }
    }
}

/// A frame uses the surface's pacer; a deadline needs just one timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    Frame,
    At(Instant),
    None,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Presentation {
    pub state: Mood,
    pub pose: FrameState,
    pub next_wake: Wake,
}

impl Presentation {
    pub const fn word(self) -> Text {
        self.state.word()
    }
}

impl Animator {
    /// Projects the current facts into a drawable pose and a wake request.
    /// Notice times stay with the event, even while another mood wins.
    pub fn present(
        &mut self,
        facts: Facts,
        now: Instant,
        motion: Motion,
        voice_level: f32,
    ) -> Presentation {
        let state = facts.mood(now);
        // Rest moves nothing: only a gap the last presentation asked a frame for steps motion.
        let last = self.sampled_at.replace(now).filter(|_| self.framed);
        let dt = last.map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f32());
        let level = if voice_level.is_finite() {
            voice_level.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let full = motion == Motion::Full;
        let dt = self.retarget(state, dt);
        let since = match facts.run {
            Run::Done(at) | Run::NeedsYou(at) | Run::Failed(at) => at,
            Run::None | Run::Thinking | Run::Working => now,
        };
        let age = now.saturating_duration_since(since);
        let settled = match state {
            Mood::NeedsYou => age >= NEEDS_YOU,
            Mood::Failed => age >= Duration::from_secs(5),
            Mood::Quiet | Mood::Offline => true,
            _ => false,
        };
        self.set_motion(if settled { Motion::Reduced } else { motion });
        let mut next_wake = Wake::None;
        if full && state == Mood::Ready {
            let gap = Duration::from_millis(3600);
            let mut at = self.blink_at.unwrap_or_else(|| now + gap);
            if now >= at {
                self.engage();
                at = now + gap;
            }
            self.blink_at = Some(at);
            next_wake = Wake::At(at);
        } else {
            self.blink_at = None;
        }
        let mut pose = self.tick(dt, level);
        if self.is_animating() {
            next_wake = Wake::Frame;
        }
        match state {
            Mood::Ready => pose.glow_k = 0.0,
            Mood::Listening => pose.body_lift = 0.025,
            Mood::Speaking => pose.mouth = if full { 0.25 + level * 0.75 } else { 0.25 },
            Mood::Thinking | Mood::Working => {
                if state == Mood::Thinking {
                    pose.eyes[1].lid += 0.1;
                }
                if full {
                    self.task_motion(state, &mut pose);
                    next_wake = Wake::Frame;
                }
            }
            Mood::Done => {
                for eye in &mut pose.eyes {
                    eye.smile = 1.0;
                }
                if full {
                    let progress = age.as_secs_f32() / DONE.as_secs_f32();
                    pose.glow_k = 1.0 - progress;
                    pose.body_lift = (progress * std::f32::consts::PI).sin() * 0.075;
                    next_wake = Wake::Frame;
                } else {
                    next_wake = Wake::At(since + DONE);
                }
            }
            Mood::NeedsYou => {
                pose.body_lift = 0.055;
                if full && !settled {
                    let pulse = (age.as_secs_f32() * std::f32::consts::PI * 0.75).sin();
                    pose.glow_k += pulse * pulse * 0.6;
                    next_wake = Wake::Frame;
                }
            }
            Mood::Failed => {
                for eye in &mut pose.eyes {
                    eye.droop = 0.4;
                }
                pose.body_lift = -0.03;
                if full && !settled {
                    pose.time = age.as_secs_f32();
                    pose.rain = (4.0 - pose.time).clamp(0.0, 1.0);
                    pose.body_lift -= (1.0 - pose.time / 5.0) * 0.02;
                    next_wake = Wake::Frame;
                }
            }
            Mood::Offline => {
                pose.opacity = 0.5;
                pose.saturation = 0.0;
            }
            Mood::Quiet => pose.opacity = 0.8,
        }
        self.framed = next_wake == Wake::Frame;
        Presentation {
            state,
            pose,
            next_wake,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strings::Strings;

    #[test]
    fn the_visible_turn_wins_over_a_run_and_quiet_is_only_the_fallback() {
        let now = Instant::now();
        let mut facts = Facts {
            link: LinkState::Reconnecting,
            listening: true,
            voice: Voice::Speaking,
            run: Run::Working,
        };
        for down in [
            LinkState::Connecting,
            LinkState::Reconnecting,
            LinkState::Failed,
            LinkState::OutputUnavailable,
            LinkState::StoreFull,
        ] {
            facts.link = down;
            assert_eq!(facts.mood(now), Mood::Offline);
        }
        facts.link = LinkState::Connected;
        assert_eq!(facts.mood(now), Mood::Listening);
        facts.listening = false;
        assert_eq!(facts.mood(now), Mood::Speaking);
        facts.voice = Voice::Off;
        assert_eq!(facts.mood(now), Mood::Working);
        facts.run = Run::None;
        assert_eq!(facts.mood(now), Mood::Quiet);
    }

    #[test]
    fn reduced_poses_keep_their_words_and_only_done_needs_a_timer() {
        let now = Instant::now();
        let strings = Strings::english();
        let mut presenter = Animator::new(Mood::Ready, 1);
        let ready = Facts::READY;
        let run = |run| Facts { run, ..ready };
        let voice = |voice| Facts { voice, ..ready };
        let held = Facts {
            listening: true,
            ..ready
        };
        let down = Facts {
            link: LinkState::Reconnecting,
            ..ready
        };
        for (facts, state, word, lid, lift, opacity) in [
            (ready, Mood::Ready, "Ready", 0.0, 0.0, 1.0),
            (held, Mood::Listening, "Listening", 0.0, 0.025, 1.0),
            (
                voice(Voice::Speaking),
                Mood::Speaking,
                "Speaking",
                0.0,
                0.0,
                1.0,
            ),
            (
                run(Run::Thinking),
                Mood::Thinking,
                "Thinking",
                0.3,
                0.0,
                1.0,
            ),
            (run(Run::Working), Mood::Working, "Working", 0.5, 0.0, 1.0),
            (run(Run::Done(now)), Mood::Done, "Done", 0.0, 0.0, 1.0),
            (
                run(Run::NeedsYou(now)),
                Mood::NeedsYou,
                "Needs you",
                0.0,
                0.055,
                1.0,
            ),
            (
                run(Run::Failed(now)),
                Mood::Failed,
                "Something failed",
                0.55,
                -0.03,
                1.0,
            ),
            (down, Mood::Offline, "Offline", 0.0, 0.0, 0.5),
            (voice(Voice::Off), Mood::Quiet, "Quiet", 0.0, 0.0, 0.8),
        ] {
            let got = presenter.present(facts, now, Motion::Reduced, 0.0);
            assert_eq!(got.state, state);
            assert_eq!(strings.get(got.word()), word);
            assert_eq!(
                (got.pose.eyes[0].lid, got.pose.body_lift, got.pose.opacity),
                (lid, lift, opacity)
            );
            let wake = if state == Mood::Done {
                Wake::At(now + Duration::from_millis(1500))
            } else {
                Wake::None
            };
            assert_eq!(got.next_wake, wake);
            assert_eq!(
                presenter.present(
                    facts,
                    now + Duration::from_millis(700),
                    Motion::Reduced,
                    1.0
                ),
                got
            );
        }
    }

    #[test]
    fn notice_deadlines_belong_to_the_event_even_if_its_pose_was_hidden() {
        let at = Instant::now();
        let mut presenter = Animator::new(Mood::Ready, 1);
        for (run, state, end_ms) in [
            (Run::Done(at), Mood::Done, 1500),
            (Run::NeedsYou(at), Mood::NeedsYou, 4000),
            (Run::Failed(at), Mood::Failed, 5000),
        ] {
            let facts = Facts {
                run,
                ..Facts::READY
            };
            let end = at + Duration::from_millis(end_ms);
            let before = presenter.present(
                facts,
                end.checked_sub(Duration::from_nanos(1))
                    .expect("end follows start"),
                Motion::Full,
                0.0,
            );
            assert_eq!((before.state, before.next_wake), (state, Wake::Frame));
            presenter.present(
                Facts {
                    listening: true,
                    ..facts
                },
                end,
                Motion::Full,
                0.5,
            );
            let after = presenter.present(facts, end, Motion::Full, 0.0);
            if state == Mood::Done {
                assert_eq!(after.state, Mood::Ready);
            } else {
                assert_eq!((after.state, after.next_wake), (state, Wake::None));
                assert_eq!(
                    presenter.present(facts, end + Duration::from_secs(60), Motion::Full, 0.0),
                    after
                );
            }
        }
    }

    #[test]
    fn a_done_hop_peaks_halfway_and_failure_rain_ends_before_the_droop() {
        let at = Instant::now();
        let mut presenter = Animator::new(Mood::Ready, 1);
        let done = Facts {
            run: Run::Done(at),
            ..Facts::READY
        };
        let hop = presenter.present(done, at + Duration::from_millis(750), Motion::Full, 0.0);
        assert_eq!(
            (hop.pose.body_lift, hop.pose.glow_k, hop.pose.eyes[0].smile),
            (0.075, 0.5, 1.0)
        );
        let failed = Facts {
            run: Run::Failed(at),
            ..Facts::READY
        };
        for (ms, rain, wake) in [
            (3500, 0.5, Wake::Frame),
            (4000, 0.0, Wake::Frame),
            (5000, 0.0, Wake::None),
        ] {
            let shown =
                presenter.present(failed, at + Duration::from_millis(ms), Motion::Full, 0.0);
            assert_eq!(
                (shown.pose.rain, shown.pose.eyes[0].droop, shown.next_wake),
                (rain, 0.4, wake)
            );
        }
    }

    #[test]
    fn a_state_change_after_rest_eases_from_the_pose_on_screen() {
        let at = Instant::now();
        let mut presenter = Animator::new(Mood::Ready, 1);
        let rest = presenter.present(Facts::READY, at, Motion::Full, 0.0);
        let held = Facts {
            listening: true,
            ..Facts::READY
        };
        let later = at + Duration::from_secs(3);
        let first = presenter.present(held, later, Motion::Full, 0.0);
        assert_eq!(
            (first.state, first.next_wake, first.pose.eyes[0].half_h),
            (Mood::Listening, Wake::Frame, rest.pose.eyes[0].half_h)
        );
        let next = presenter.present(held, later + Duration::from_millis(16), Motion::Full, 0.0);
        let height = next.pose.eyes[0].half_h;
        assert!(rest.pose.eyes[0].half_h < height && height < 0.118);
    }

    #[test]
    fn a_state_that_arrives_on_a_late_frame_eases_from_the_pose_on_screen() {
        let at = Instant::now();
        let mut presenter = Animator::new(Mood::Working, 1);
        let run = |run| Facts {
            run,
            ..Facts::READY
        };
        let working = presenter.present(run(Run::Working), at, Motion::Full, 0.0);
        assert_eq!(working.next_wake, Wake::Frame);
        // The frame it asked for comes two seconds late and brings Done: the wait was Working's.
        let late = at + Duration::from_secs(2);
        let done = run(Run::Done(late));
        let first = presenter.present(done, late, Motion::Full, 0.0);
        let eye = first.pose.eyes[0];
        assert_eq!(
            (first.state, eye.half_h, eye.lid),
            (Mood::Done, working.pose.eyes[0].half_h, 0.5)
        );
        let next = presenter.present(done, late + Duration::from_millis(16), Motion::Full, 0.0);
        let height = next.pose.eyes[0].half_h;
        assert!(0.06 < height && height < eye.half_h);
        // An ease the late frame cut short isn't finished unseen: Working had drawn Ready's open
        // lids once when Done came, and Done starts from those.
        let mut presenter = Animator::new(Mood::Ready, 1);
        presenter.present(Facts::READY, at, Motion::Full, 0.0);
        let begun = presenter.present(run(Run::Working), at, Motion::Full, 0.0);
        assert_eq!(
            (begun.pose.eyes[0].lid, begun.next_wake),
            (0.0, Wake::Frame)
        );
        let cut = presenter.present(done, late, Motion::Full, 0.0);
        assert_eq!((cut.state, cut.pose.eyes[0].lid), (Mood::Done, 0.0));
    }

    #[test]
    fn a_working_bob_keeps_moving_once_its_pose_has_settled() {
        let at = Instant::now();
        let mut presenter = Animator::new(Mood::Working, 1);
        let working = Facts {
            run: Run::Working,
            ..Facts::READY
        };
        let still = presenter.present(working, at, Motion::Full, 0.0);
        let moved = presenter.present(working, at + Duration::from_millis(100), Motion::Full, 0.0);
        assert_eq!((still.pose.body_lift, still.next_wake), (0.0, Wake::Frame));
        assert!(moved.pose.body_lift > 0.0);
    }

    #[test]
    fn a_ready_blink_sleeps_between_bursts_and_reduced_motion_disarms_it() {
        let at = Instant::now();
        let mut presenter = Animator::new(Mood::Ready, 1);
        let ready = Facts::READY;
        let deadline = at + Duration::from_millis(3600);
        assert_eq!(
            presenter.present(ready, at, Motion::Full, 0.0).next_wake,
            Wake::At(deadline)
        );
        assert_eq!(
            presenter
                .present(ready, deadline, Motion::Full, 0.0)
                .next_wake,
            Wake::Frame
        );
        assert_eq!(
            presenter
                .present(
                    ready,
                    deadline + Duration::from_millis(200),
                    Motion::Full,
                    0.0
                )
                .next_wake,
            Wake::At(deadline + Duration::from_millis(3600))
        );
        assert_eq!(
            presenter
                .present(
                    ready,
                    deadline + Duration::from_secs(1),
                    Motion::Reduced,
                    0.0
                )
                .next_wake,
            Wake::None
        );
    }
}
