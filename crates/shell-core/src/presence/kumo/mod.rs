//! The state, words and pose of one Kumo, independent of its renderer.

use std::time::{Duration, Instant};

use crate::link::LinkState;
use crate::presence::frame_rate::{Focus, FrameLoop, KumoRate};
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

#[cfg(test)]
mod presenter_tests;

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

/// Kumo's facts as a shell is told them: what holds now, and what takes a completion's hop's
/// place at its end, which no event marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Told {
    pub facts: Facts,
    pub then: Option<(Instant, Facts)>,
}

impl Told {
    /// Before the link has connected, which is where a shell starts.
    pub const UNLINKED: Self = Self::only(Facts {
        link: LinkState::Connecting,
        ..Facts::READY
    });

    /// Facts nothing is known to follow.
    pub const fn only(facts: Facts) -> Self {
        Self { facts, then: None }
    }

    /// As told, until what follows has taken the hop's place.
    #[must_use]
    pub fn settled(self, now: Instant) -> Self {
        match self.then {
            Some((end, next)) if now >= end => Self::only(next),
            _ => self,
        }
    }

    /// The facts at `now`.
    pub fn at(self, now: Instant) -> Facts {
        self.settled(now).facts
    }
}

/// How long the Done hop names its task before the standing mood takes its place.
pub const DONE: Duration = Duration::from_millis(1500);
const NEEDS_YOU: Duration = Duration::from_secs(4);
const FAILED: Duration = Duration::from_secs(5);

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

    /// When the run's event happened, or `now` for a run that has none.
    fn since(self, now: Instant) -> Instant {
        match self.run {
            Run::Done(at) | Run::NeedsYou(at) | Run::Failed(at) => at,
            Run::None | Run::Thinking | Run::Working => now,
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

/// What the ten states add to the face, eased on a state change like the face is. A state's own
/// motion (Done's hop, Needs you's pulse, the rain and sag, Thinking's lean and Working's bob) is
/// part of it, so a change eases from whatever that motion showed.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Accent {
    /// The share of the face's inner light that shows: none in Ready.
    light: f32,
    /// Light on top of that: Needs you's pulse.
    glow: f32,
    lift: f32,
    /// Both eyes' sideways lean.
    lean: f32,
    smile: f32,
    droop: f32,
    /// How much further the right lid comes down: Thinking's asymmetry.
    skew: f32,
    /// The mouth's opening with no voice.
    mouth: f32,
    opacity: f32,
    saturation: f32,
    rain: f32,
}

impl Accent {
    const PLAIN: Self = Self {
        light: 1.0,
        glow: 0.0,
        lift: 0.0,
        lean: 0.0,
        smile: 0.0,
        droop: 0.0,
        skew: 0.0,
        mouth: 0.0,
        opacity: 1.0,
        saturation: 1.0,
        rain: 0.0,
    };

    /// A state's accent at rest.
    const fn of(state: Mood) -> Self {
        let plain = Self::PLAIN;
        match state {
            Mood::Ready => Self {
                light: 0.0,
                ..plain
            },
            Mood::Listening => Self {
                lift: 0.025,
                ..plain
            },
            Mood::Speaking => Self {
                mouth: 0.25,
                ..plain
            },
            Mood::Thinking => Self { skew: 0.1, ..plain },
            Mood::Working => plain,
            Mood::Done => Self {
                smile: 1.0,
                ..plain
            },
            Mood::NeedsYou => Self {
                lift: 0.055,
                ..plain
            },
            Mood::Failed => Self {
                lift: -0.03,
                droop: 0.4,
                ..plain
            },
            Mood::Offline => Self {
                opacity: 0.5,
                saturation: 0.0,
                ..plain
            },
            Mood::Quiet => Self {
                opacity: 0.8,
                ..plain
            },
        }
    }

    fn channels(self) -> [f32; 11] {
        [
            self.light,
            self.glow,
            self.lift,
            self.lean,
            self.smile,
            self.droop,
            self.skew,
            self.mouth,
            self.opacity,
            self.saturation,
            self.rain,
        ]
    }

    /// Puts this accent on the face's `pose`, the mouth opening further with the voice's `level`.
    fn apply(self, pose: &mut FrameState, level: f32) {
        pose.glow_k = pose.glow_k * self.light + self.glow;
        pose.body_lift = self.lift;
        for eye in &mut pose.eyes {
            eye.center.x += self.lean;
            eye.smile = self.smile;
            eye.droop = self.droop;
        }
        pose.eyes[1].lid += self.skew;
        pose.mouth = self.mouth * (1.0 + 3.0 * level);
        pose.opacity = self.opacity;
        pose.saturation = self.saturation;
        pose.rain = self.rain;
    }

    /// `self` eased toward `to` by `k`, landing on `to` once no channel is visibly off.
    fn toward(self, to: Self, k: f32) -> Self {
        let (from, to_channels) = (self.channels(), to.channels());
        let [
            light,
            glow,
            lift,
            lean,
            smile,
            droop,
            skew,
            mouth,
            opacity,
            saturation,
            rain,
        ] = std::array::from_fn(|i| math::mix(from[i], to_channels[i], k));
        let eased = Self {
            light,
            glow,
            lift,
            lean,
            smile,
            droop,
            skew,
            mouth,
            opacity,
            saturation,
            rain,
        };
        let off = eased
            .channels()
            .into_iter()
            .zip(to_channels)
            .fold(0.0, |far: f32, (a, b)| far.max((a - b).abs()));
        if off <= expression::SETTLED {
            to
        } else {
            eased
        }
    }
}

/// When a state moves on its own, which is when the motion clock runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Moves {
    Not,
    Until(Instant),
    On,
}

impl Moves {
    fn of(state: Mood, since: Instant, motion: Motion) -> Self {
        if motion == Motion::Reduced {
            return Self::Not;
        }
        match state {
            Mood::Listening | Mood::Speaking | Mood::Thinking | Mood::Working => Self::On,
            Mood::Done => Self::Until(since + DONE),
            Mood::NeedsYou => Self::Until(since + NEEDS_YOU),
            Mood::Failed => Self::Until(since + FAILED),
            Mood::Ready | Mood::Offline | Mood::Quiet => Self::Not,
        }
    }

    /// How long it moves between `from` and `to`.
    fn within(self, from: Instant, to: Instant) -> Duration {
        let end = match self {
            Self::Not => return Duration::ZERO,
            Self::Until(end) => to.min(end),
            Self::On => to,
        };
        end.saturating_duration_since(from)
    }

    fn at(self, now: Instant) -> bool {
        match self {
            Self::Not => false,
            Self::Until(end) => now < end,
            Self::On => true,
        }
    }
}

/// Kumo on an absolute clock: the ten states' projection of the face, the wake each asks for
/// and the pace its frames keep. A state change eases over the seconds since it, from what the
/// state before showed at that instant, and a state's motion runs on a clock that counts only
/// its own window, so what an instant shows doesn't depend on which frames the cap let through.
/// The face's delta-stepped [`Animator`] sits inside, out of reach.
#[derive(Debug)]
pub struct Presenter {
    animator: Animator,
    /// The accent when the state last changed, and when that was.
    accent_from: Accent,
    changed_at: Option<Instant>,
    /// What it was told, and the state's event and motion preference, as last presented.
    told: Option<Told>,
    since: Option<Instant>,
    motion: Motion,
    /// How long states have moved on their own, counted up to `moved_until`, and when the state
    /// last presented moves.
    moved: Duration,
    moved_until: Option<Instant>,
    moves: Moves,
    /// The failure whose rain shows.
    rain_at: Option<Instant>,
    sampled_at: Option<Instant>,
    blink_at: Option<Instant>,
    /// Whether the last presentation asked for a frame, so the gap since it steps blinks.
    framed: bool,
    frames: FrameLoop,
}

impl Presenter {
    /// Kumo already in `state`'s pose; `seed` sets its blinks.
    pub fn new(state: Mood, seed: u32) -> Self {
        Self {
            animator: Animator::new(state, seed),
            accent_from: Accent::of(state),
            changed_at: None,
            told: None,
            since: None,
            motion: Motion::Full,
            moved: Duration::ZERO,
            moved_until: None,
            moves: Moves::Not,
            rain_at: None,
            sampled_at: None,
            blink_at: None,
            framed: false,
            frames: FrameLoop::default(),
        }
    }

    /// Projects what it's `told` into a drawable pose and a wake request, at `now`. Its owner
    /// presents whenever what it's told changes, and when the wake it last asked for comes.
    /// Notice times stay with the event, even while another mood wins.
    pub fn present(
        &mut self,
        told: Told,
        now: Instant,
        motion: Motion,
        voice_level: f32,
    ) -> Presentation {
        let facts = told.at(now);
        let state = facts.mood(now);
        let seen = self.sampled_at.replace(now);
        // Rest moves nothing: only a gap the last presentation asked a frame for steps a blink.
        let last = seen.filter(|_| self.framed);
        let dt = last.map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f32());
        let level = if voice_level.is_finite() {
            voice_level.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let full = motion == Motion::Full;
        let since = facts.since(now);
        // What was told before changes on its own at the deadlines it named, whichever frame
        // first shows them: a hop runs out, or what was told to follow it takes its place.
        if let (Some(before), Some(seen)) = (self.told, seen) {
            let hop = match before.at(seen).run {
                Run::Done(at) => Some(at + DONE),
                _ => None,
            };
            let mut ends = [hop, before.then.map(|(end, _)| end)];
            ends.sort_unstable();
            for end in ends.into_iter().flatten() {
                let then = before.at(end);
                if seen < end && end <= now && then.mood(end) != self.animator.mood() {
                    self.change(then.mood(end), then.since(end), end);
                }
            }
        }
        self.told = Some(told);
        // Anything newly told came now.
        if state != self.animator.mood() {
            self.change(state, since, now);
        }
        if let Some(counted) = self.moved_until.replace(now) {
            self.moved += self.moves.within(counted, now);
        }
        self.moves = Moves::of(state, since, motion);
        self.since = Some(since);
        self.motion = motion;
        self.animator.set_motion(motion);
        let mut next_wake = Wake::None;
        if full && state == Mood::Ready {
            let gap = Duration::from_millis(3600);
            let mut at = self.blink_at.unwrap_or_else(|| now + gap);
            if now >= at {
                self.animator.engage();
                at = now + gap;
            }
            self.blink_at = Some(at);
            next_wake = Wake::At(at);
        } else {
            self.blink_at = None;
        }
        let eased = self
            .changed_at
            .map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f32());
        let mut pose = self
            .animator
            .step(self.moved.as_secs_f64(), dt, eased, level);
        let target = self.target(state, now.saturating_duration_since(since), motion);
        if !full {
            self.accent_from = target;
        }
        let accent = self.shown(target, now);
        if self.animator.is_animating() || accent != target || self.moves.at(now) {
            next_wake = Wake::Frame;
        }
        if state == Mood::Done && !full {
            next_wake = Wake::At(since + DONE);
        }
        accent.apply(&mut pose, if full { level } else { 0.0 });
        pose.time = expression::drift(self.moved.as_secs_f64());
        if state == Mood::Failed {
            self.rain_at = Some(since);
        }
        if let Some(fell) = self.rain_at.filter(|_| accent.rain > 0.0) {
            pose.rain_secs = now.saturating_duration_since(fell).as_secs_f32();
        }
        self.framed = next_wake == Wake::Frame;
        if self.framed {
            self.frames.want(now);
        } else {
            self.frames.idle();
        }
        Presentation {
            state,
            pose,
            next_wake,
        }
    }

    /// Changes to `state`, whose event was at `since`, at `at`: the motion clock counts the state
    /// before up to then, and the accent eases from what that state showed then.
    fn change(&mut self, state: Mood, since: Instant, at: Instant) {
        if let Some(counted) = self.moved_until.replace(at) {
            self.moved += self.moves.within(counted, at);
        }
        let was = self.animator.mood();
        let age = at.saturating_duration_since(self.since.unwrap_or(at));
        self.accent_from = self.shown(self.target(was, age, self.motion), at);
        self.animator.set_mood(state);
        self.changed_at = Some(at);
        self.moves = Moves::of(state, since, self.motion);
        self.since = Some(since);
    }

    /// Whether the display's frame at `now` is one to present on: every frame uncapped, else
    /// those `rate`'s cap for `focus` admits at this `refresh`.
    pub fn admits(
        &mut self,
        rate: KumoRate,
        focus: Focus,
        now: Instant,
        refresh: Option<Duration>,
    ) -> bool {
        rate.cap(focus)
            .is_none_or(|cap| self.frames.frame(now, cap, refresh).is_some())
    }

    /// What shows at `at` of the way from the last change's accent to `target`.
    fn shown(&self, target: Accent, at: Instant) -> Accent {
        let k = self.changed_at.map_or(1.0, |changed| {
            expression::eased(at.saturating_duration_since(changed).as_secs_f32())
        });
        self.accent_from.toward(target, k)
    }

    /// `state`'s accent `age` into its event, with its own motion at the motion clock's time.
    fn target(&self, state: Mood, age: Duration, motion: Motion) -> Accent {
        let mut accent = Accent::of(state);
        if motion == Motion::Reduced {
            return accent;
        }
        let wave = expression::turn(self.moved.as_secs_f64(), 0.5).sin();
        let secs = age.as_secs_f32();
        match state {
            Mood::Thinking => {
                accent.lean = 0.035 * wave;
                accent.light *= 1.0 + 0.08 * wave;
            }
            Mood::Working => accent.lift += 0.02 * wave,
            Mood::Done => {
                let progress = (secs / DONE.as_secs_f32()).min(1.0);
                accent.light *= 1.0 - progress;
                accent.lift += (progress * std::f32::consts::PI).sin() * 0.075;
            }
            Mood::NeedsYou if age < NEEDS_YOU => {
                let pulse = (secs * std::f32::consts::PI * 0.75).sin();
                accent.glow = pulse * pulse * 0.6;
            }
            Mood::Failed if age < FAILED => {
                accent.rain = (4.0 - secs).clamp(0.0, 1.0);
                accent.lift -= (1.0 - secs / 5.0) * 0.02;
            }
            _ => {}
        }
        accent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strings::Strings;

    const FRAME_60: Duration = Duration::from_nanos(16_666_667);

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
        let mut presenter = Presenter::new(Mood::Ready, 1);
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
            let got = presenter.present(Told::only(facts), now, Motion::Reduced, 0.0);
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
                    Told::only(facts),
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
        let mut presenter = Presenter::new(Mood::Ready, 1);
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
                Told::only(facts),
                end.checked_sub(Duration::from_nanos(1))
                    .expect("end follows start"),
                Motion::Full,
                0.0,
            );
            assert_eq!((before.state, before.next_wake), (state, Wake::Frame));
            presenter.present(
                Told::only(Facts {
                    listening: true,
                    ..facts
                }),
                end,
                Motion::Full,
                0.5,
            );
            let mut after = presenter.present(Told::only(facts), end, Motion::Full, 0.0);
            if state == Mood::Done {
                assert_eq!(after.state, Mood::Ready);
            } else {
                // The way back from Listening eases, but the notice's own motion stays over.
                let mut frames = 0_u32;
                while after.next_wake == Wake::Frame {
                    assert_eq!((after.state, after.pose.rain), (state, 0.0));
                    frames += 1;
                    assert!(frames <= 120, "{state:?} still easing after two seconds");
                    after = presenter.present(
                        Told::only(facts),
                        end + FRAME_60 * frames,
                        Motion::Full,
                        0.0,
                    );
                }
                assert_eq!((after.state, after.next_wake), (state, Wake::None));
                assert_eq!(
                    presenter.present(
                        Told::only(facts),
                        end + Duration::from_secs(60),
                        Motion::Full,
                        0.0
                    ),
                    after
                );
            }
        }
    }

    #[test]
    fn a_done_hop_peaks_halfway_and_failure_rain_ends_before_the_droop() {
        // Each starts in its state, so no change of state eases under the hop or the rain.
        let at = Instant::now();
        let mut presenter = Presenter::new(Mood::Done, 1);
        let done = Facts {
            run: Run::Done(at),
            ..Facts::READY
        };
        let hop = presenter.present(
            Told::only(done),
            at + Duration::from_millis(750),
            Motion::Full,
            0.0,
        );
        assert_eq!(
            (hop.pose.body_lift, hop.pose.glow_k, hop.pose.eyes[0].smile),
            (0.075, 0.5, 1.0)
        );
        let mut presenter = Presenter::new(Mood::Failed, 1);
        let failed = Facts {
            run: Run::Failed(at),
            ..Facts::READY
        };
        for (ms, rain, wake) in [
            (3500, 0.5, Wake::Frame),
            (4000, 0.0, Wake::Frame),
            (5000, 0.0, Wake::None),
        ] {
            let shown = presenter.present(
                Told::only(failed),
                at + Duration::from_millis(ms),
                Motion::Full,
                0.0,
            );
            assert_eq!(
                (shown.pose.rain, shown.pose.eyes[0].droop, shown.next_wake),
                (rain, 0.4, wake)
            );
        }
    }

    #[test]
    fn a_state_change_after_rest_eases_from_the_pose_on_screen() {
        let at = Instant::now();
        let mut presenter = Presenter::new(Mood::Ready, 1);
        let rest = presenter.present(Told::only(Facts::READY), at, Motion::Full, 0.0);
        let held = Facts {
            listening: true,
            ..Facts::READY
        };
        let later = at + Duration::from_secs(3);
        let first = presenter.present(Told::only(held), later, Motion::Full, 0.0);
        assert_eq!(
            (first.state, first.next_wake, first.pose.eyes[0].half_h),
            (Mood::Listening, Wake::Frame, rest.pose.eyes[0].half_h)
        );
        let next = presenter.present(
            Told::only(held),
            later + Duration::from_millis(16),
            Motion::Full,
            0.0,
        );
        let height = next.pose.eyes[0].half_h;
        assert!(rest.pose.eyes[0].half_h < height && height < 0.118);
    }

    #[test]
    fn a_state_that_arrives_on_a_late_frame_eases_from_the_pose_on_screen() {
        let at = Instant::now();
        let mut presenter = Presenter::new(Mood::Working, 1);
        let run = |run| Facts {
            run,
            ..Facts::READY
        };
        let working = presenter.present(Told::only(run(Run::Working)), at, Motion::Full, 0.0);
        assert_eq!(working.next_wake, Wake::Frame);
        // The frame it asked for comes two seconds late and brings Done: the wait was Working's.
        let late = at + Duration::from_secs(2);
        let done = run(Run::Done(late));
        let first = presenter.present(Told::only(done), late, Motion::Full, 0.0);
        let eye = first.pose.eyes[0];
        assert_eq!(
            (first.state, eye.half_h, eye.lid),
            (Mood::Done, working.pose.eyes[0].half_h, 0.5)
        );
        let next = presenter.present(
            Told::only(done),
            late + Duration::from_millis(16),
            Motion::Full,
            0.0,
        );
        let height = next.pose.eyes[0].half_h;
        assert!(0.06 < height && height < eye.half_h);
        // An ease the late frame cut short isn't finished unseen: Working had drawn Ready's open
        // lids once when Done came, and Done starts from those.
        let mut presenter = Presenter::new(Mood::Ready, 1);
        presenter.present(Told::only(Facts::READY), at, Motion::Full, 0.0);
        let begun = presenter.present(Told::only(run(Run::Working)), at, Motion::Full, 0.0);
        assert_eq!(
            (begun.pose.eyes[0].lid, begun.next_wake),
            (0.0, Wake::Frame)
        );
        let cut = presenter.present(Told::only(done), late, Motion::Full, 0.0);
        assert_eq!((cut.state, cut.pose.eyes[0].lid), (Mood::Done, 0.0));
    }

    #[test]
    fn a_working_bob_keeps_moving_once_its_pose_has_settled() {
        let at = Instant::now();
        let mut presenter = Presenter::new(Mood::Working, 1);
        let working = Facts {
            run: Run::Working,
            ..Facts::READY
        };
        let still = presenter.present(Told::only(working), at, Motion::Full, 0.0);
        let moved = presenter.present(
            Told::only(working),
            at + Duration::from_millis(100),
            Motion::Full,
            0.0,
        );
        assert_eq!((still.pose.body_lift, still.next_wake), (0.0, Wake::Frame));
        assert!(moved.pose.body_lift > 0.0);
    }

    #[test]
    fn a_ready_blink_sleeps_between_bursts_and_reduced_motion_disarms_it() {
        let at = Instant::now();
        let mut presenter = Presenter::new(Mood::Ready, 1);
        let ready = Facts::READY;
        let deadline = at + Duration::from_millis(3600);
        assert_eq!(
            presenter
                .present(Told::only(ready), at, Motion::Full, 0.0)
                .next_wake,
            Wake::At(deadline)
        );
        assert_eq!(
            presenter
                .present(Told::only(ready), deadline, Motion::Full, 0.0)
                .next_wake,
            Wake::Frame
        );
        assert_eq!(
            presenter
                .present(
                    Told::only(ready),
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
                    Told::only(ready),
                    deadline + Duration::from_secs(1),
                    Motion::Reduced,
                    0.0
                )
                .next_wake,
            Wake::None
        );
    }
}
