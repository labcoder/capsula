//! Joins the presenter's accepted sample with the first successful overlay paint.

use std::time::{Duration, Instant};
use std::{cell::Cell, fmt, rc::Rc};

use gpui_kit::App;
#[cfg(any(debug_assertions, all(windows, feature = "gate-draw-replay")))]
use kumochi_protocol::constants::ProductIdentity;
use kumochi_protocol::message::{MAX_VISIBLE_SCENES, SceneId};
use kumochi_shell::QpcClock;
use kumochi_shell_core::presenter::{DrawKey, DrawTiming, Presenter};

#[cfg(any(debug_assertions, all(windows, feature = "gate-draw-replay")))]
use super::super::Launch;
use super::{Observer, Record, Shared};

type Observation = (SceneId, u64, u32);
type Observations = [Option<Observation>; MAX_VISIBLE_SCENES];

#[cfg(any(debug_assertions, all(windows, feature = "gate-draw-replay")))]
#[derive(Debug)]
pub(super) struct DrawFixture {
    pending: bool,
    narrated: bool,
}

#[cfg(any(debug_assertions, all(windows, feature = "gate-draw-replay")))]
impl DrawFixture {
    /// `narrated` is the launch's `DRAW_NARRATED_ENV`, which the brain also reads; only an
    /// admitted fixture parses it, so it never refuses any other launch.
    pub(super) fn new(
        identity: ProductIdentity,
        launch: &Launch,
        mode: Option<&str>,
        narrated: Option<&str>,
    ) -> std::io::Result<Self> {
        let pending =
            identity == ProductIdentity::GATE && launch.draw_timing && mode == Some("draw");
        let narrated = match narrated.filter(|_| pending) {
            None => false,
            Some("1") => true,
            Some(_) => {
                return Err(std::io::Error::other(
                    "the narrated drawing replay accepts only 1",
                ));
            }
        };
        Ok(Self { pending, narrated })
    }

    /// Whether the admitted fixture is the narrated one, whose trial records speech rows.
    pub(super) fn narrated(&self) -> bool {
        self.narrated
    }

    pub(super) fn require(&self) -> std::io::Result<()> {
        if self.pending {
            Ok(())
        } else {
            Err(std::io::Error::other(
                "release drawing replay requires Gate identity and draw mode",
            ))
        }
    }

    /// The draft, and whether its submission waits for this session's Conducted voice.
    pub(super) fn take(&mut self) -> Option<(&'static str, bool)> {
        std::mem::take(&mut self.pending).then_some(("Draw the timing fixture.", self.narrated))
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum DrawRecord {
    Ready {
        key: DrawKey,
        qpc: i64,
    },
    Active {
        key: DrawKey,
        qpc: i64,
        segment_ms: u64,
        entrance_ms: u64,
        narrated: bool,
    },
    Paint {
        key: DrawKey,
        qpc: i64,
    },
    /// The predicted onset when `conducted`, otherwise the activation's own stamp.
    Onset {
        key: DrawKey,
        qpc: i64,
        conducted: bool,
    },
    Narrate {
        key: DrawKey,
        qpc: i64,
        segment: u32,
    },
    Allow {
        key: DrawKey,
        qpc: i64,
    },
    Spoken {
        key: DrawKey,
        qpc: i64,
        played: bool,
    },
    /// A conducted onset the counter couldn't map, stamped at its activation.
    Unmapped {
        key: DrawKey,
        qpc: i64,
    },
}

impl fmt::Display for DrawRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, key, qpc) = match *self {
            Self::Ready { key, qpc } => ("ready", key, qpc),
            Self::Active { key, qpc, .. } => ("active", key, qpc),
            Self::Paint { key, qpc } => ("paint", key, qpc),
            Self::Onset { key, qpc, .. } => ("onset", key, qpc),
            Self::Narrate { key, qpc, .. } => ("narrate", key, qpc),
            Self::Allow { key, qpc } => ("allow", key, qpc),
            Self::Spoken { key, qpc, .. } => ("spoken", key, qpc),
            Self::Unmapped { key, qpc } => ("unmapped", key, qpc),
        };
        write!(
            f,
            "draw_{kind} run={} scene={} index={} qpc={qpc}",
            key.run.0, key.scene.0, key.index
        )?;
        if let Self::Active {
            segment_ms,
            entrance_ms,
            narrated,
            ..
        } = *self
        {
            write!(
                f,
                " segment_ms={segment_ms} entrance_ms={entrance_ms} narrated={}",
                u8::from(narrated)
            )?;
        }
        match *self {
            Self::Onset { conducted, .. } => write!(f, " conducted={}", u8::from(conducted)),
            Self::Narrate { segment, .. } => write!(f, " segment={segment}"),
            Self::Spoken { played, .. } => write!(f, " played={}", u8::from(played)),
            _ => Ok(()),
        }
    }
}

/// The widest counter bracket around an `Instant` read that still maps an onset: 100 µs.
const BRACKET_US: i64 = 100;

/// The counter at the `Instant` read between `before` and `after`: their midpoint, within half
/// their width. A bracket wider than [`BRACKET_US`], or a counter that went back, maps nothing.
fn bracketed(before: i64, after: i64, frequency: i64) -> Option<i64> {
    let width = after.checked_sub(before)?;
    let widest = frequency.checked_mul(BRACKET_US)? / 1_000_000;
    (0..=widest).contains(&width).then_some(before + width / 2)
}

/// The counter's reading at `at`, from `stamp` read at `now` with `frequency` counts a second.
fn counter_at(at: Instant, now: Instant, stamp: i64, frequency: i64) -> Option<i64> {
    let ticks = |span: Duration| {
        i64::try_from(span.as_nanos() * u128::try_from(frequency).ok()? / 1_000_000_000).ok()
    };
    match now.checked_duration_since(at) {
        Some(before) => stamp.checked_sub(ticks(before)?),
        None => stamp.checked_add(ticks(at.duration_since(now))?),
    }
}

#[derive(Debug, Default)]
pub(super) struct PaintReceipts(Cell<[Option<(Observation, i64)>; MAX_VISIBLE_SCENES]>);

impl PaintReceipts {
    fn remember(&self, before: &Observations, after: &Observations, qpc: i64) {
        let pending = self.0.get();
        self.0.set(after.map(|observation| {
            let observation = observation?;
            if !before.contains(&Some(observation)) {
                return Some((observation, qpc));
            }
            pending
                .iter()
                .flatten()
                .find(|(key, _)| *key == observation)
                .copied()
        }));
    }

    fn take(&self, key: DrawKey, epoch: u64) -> Option<i64> {
        let observation = (key.scene, epoch, key.index.checked_add(1)?);
        let mut pending = self.0.get();
        let slot = pending
            .iter_mut()
            .find(|slot| slot.is_some_and(|(key, _)| key == observation))?;
        let (_, qpc) = slot.take()?;
        self.0.set(pending);
        Some(qpc)
    }
}

impl Observer {
    pub(in crate::presence) fn observe_draw_timing(&self, presenter: &mut Presenter) {
        if self.shared.draw_timing.is_some() {
            let shared = Rc::clone(&self.shared);
            let (clock, frequency) = (self.clock, self.frequency);
            presenter.observe_draw_timing(move |event| {
                shared.record_draw_timing(event, clock, frequency);
            });
        }
    }
}

impl Shared {
    fn record_draw_timing(&self, event: DrawTiming, clock: QpcClock, frequency: i64) {
        let speech = matches!(
            event,
            DrawTiming::Onset { .. }
                | DrawTiming::Narrate { .. }
                | DrawTiming::Allowed(_)
                | DrawTiming::SpeechEnded { .. }
        );
        // A Plain trial's observer file keeps exactly the rows it always had.
        if !self.active.get() || speech && !self.narrated {
            return;
        }
        let record = match event {
            DrawTiming::Ready(key) => DrawRecord::Ready {
                key,
                qpc: clock.stamp(),
            },
            DrawTiming::Active {
                key,
                segment_ms,
                entrance_ms,
                narrated,
            } => DrawRecord::Active {
                key,
                qpc: clock.stamp(),
                segment_ms,
                entrance_ms,
                narrated,
            },
            DrawTiming::Shown { key, epoch } => {
                let Some(qpc) = self
                    .draw_timing
                    .as_ref()
                    .and_then(|paint| paint.take(key, epoch))
                else {
                    return;
                };
                DrawRecord::Paint { key, qpc }
            }
            DrawTiming::Onset { key, at: None } => DrawRecord::Onset {
                key,
                qpc: clock.stamp(),
                conducted: false,
            },
            DrawTiming::Onset { key, at: Some(at) } => {
                let before = clock.stamp();
                let now = Instant::now();
                match bracketed(before, clock.stamp(), frequency)
                    .and_then(|stamp| counter_at(at, now, stamp, frequency))
                {
                    Some(qpc) => DrawRecord::Onset {
                        key,
                        qpc,
                        conducted: true,
                    },
                    None => DrawRecord::Unmapped { key, qpc: before },
                }
            }
            DrawTiming::Narrate { key, segment } => DrawRecord::Narrate {
                key,
                qpc: clock.stamp(),
                segment,
            },
            DrawTiming::Allowed(key) => DrawRecord::Allow {
                key,
                qpc: clock.stamp(),
            },
            DrawTiming::SpeechEnded { key, played } => DrawRecord::Spoken {
                key,
                qpc: clock.stamp(),
                played,
            },
        };
        self.send(Record::DrawTiming(record));
    }
}

pub(in crate::presence) fn overlay_painted(cx: &App, before: &Observations, after: &Observations) {
    if !cx.has_global::<Observer>() {
        return;
    }
    let observer = cx.global::<Observer>();
    let shared = &observer.shared;
    if shared.active.get()
        && let Some(receipts) = &shared.draw_timing
    {
        receipts.remember(before, after, observer.clock.stamp());
    }
}

#[cfg(test)]
mod tests {
    use kumochi_protocol::message::RunId;

    use super::*;

    const KEY: DrawKey = DrawKey {
        run: RunId(16),
        scene: SceneId(34),
        index: 4,
    };
    const FIRST: i64 = 8132;

    #[test]
    fn exact_scene_epoch_and_bound_keep_the_first_paint_once() {
        let tracker = PaintReceipts::default();
        let observation = Some((SceneId(34), 7, 5));
        let earlier = [observation, None, None, None];
        tracker.remember(&[None; 4], &earlier, FIRST);
        tracker.remember(
            &earlier,
            &[Some((SceneId(22), 8, 2)), observation, None, None],
            8200,
        );
        assert_eq!(tracker.take(KEY, 6), None);
        assert_eq!(tracker.take(DrawKey { index: 3, ..KEY }, 7), None);
        assert_eq!(
            tracker.take(
                DrawKey {
                    scene: SceneId(30),
                    ..KEY
                },
                7
            ),
            None
        );
        assert_eq!(tracker.take(KEY, 7), Some(FIRST));
        assert_eq!(tracker.take(KEY, 7), None);
    }

    #[test]
    fn timing_records_are_exact_content_free_observer_lines() {
        let mut out = Vec::new();
        for receipt in [
            DrawRecord::Ready { key: KEY, qpc: 159 },
            DrawRecord::Active {
                key: KEY,
                qpc: 160,
                segment_ms: 0,
                entrance_ms: 150,
                narrated: true,
            },
            DrawRecord::Active {
                key: DrawKey { index: 5, ..KEY },
                qpc: 161,
                segment_ms: 0,
                entrance_ms: 0,
                narrated: false,
            },
            DrawRecord::Paint {
                key: KEY,
                qpc: FIRST,
            },
            DrawRecord::Narrate {
                key: KEY,
                qpc: 140,
                segment: 2,
            },
            DrawRecord::Allow { key: KEY, qpc: 150 },
            DrawRecord::Onset {
                key: KEY,
                qpc: 8100,
                conducted: true,
            },
            DrawRecord::Onset {
                key: DrawKey { index: 5, ..KEY },
                qpc: 8140,
                conducted: false,
            },
            DrawRecord::Spoken {
                key: KEY,
                qpc: 9000,
                played: true,
            },
            DrawRecord::Spoken {
                key: DrawKey { index: 5, ..KEY },
                qpc: 9100,
                played: false,
            },
            DrawRecord::Unmapped {
                key: KEY,
                qpc: 9200,
            },
        ] {
            super::super::line(&mut out, &Record::DrawTiming(receipt)).unwrap();
        }
        assert_eq!(
            String::from_utf8(out).unwrap(),
            concat!(
                "draw_ready run=16 scene=34 index=4 qpc=159\n",
                "draw_active run=16 scene=34 index=4 qpc=160 segment_ms=0 entrance_ms=150 narrated=1\n",
                "draw_active run=16 scene=34 index=5 qpc=161 segment_ms=0 entrance_ms=0 narrated=0\n",
                "draw_paint run=16 scene=34 index=4 qpc=8132\n",
                "draw_narrate run=16 scene=34 index=4 qpc=140 segment=2\n",
                "draw_allow run=16 scene=34 index=4 qpc=150\n",
                "draw_onset run=16 scene=34 index=4 qpc=8100 conducted=1\n",
                "draw_onset run=16 scene=34 index=5 qpc=8140 conducted=0\n",
                "draw_spoken run=16 scene=34 index=4 qpc=9000 played=1\n",
                "draw_spoken run=16 scene=34 index=5 qpc=9100 played=0\n",
                "draw_unmapped run=16 scene=34 index=4 qpc=9200\n",
            ),
        );
    }

    #[test]
    fn a_predicted_onset_maps_onto_the_counter_on_either_side_of_its_reading() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        let before = now.checked_sub(ms(10)).unwrap();
        assert_eq!(
            counter_at(before, now, 1_000_000, 10_000_000),
            Some(900_000)
        );
        assert_eq!(
            counter_at(now + ms(10), now, 1_000_000, 10_000_000),
            Some(1_100_000)
        );
        assert_eq!(counter_at(now, now, 7, 10_000_000), Some(7));
        assert_eq!(counter_at(before, now, i64::MIN + 1, 10_000_000), None);
        assert_eq!(counter_at(now, now, 7, -1), None);
    }

    #[test]
    fn an_instant_maps_only_inside_a_bracket_of_at_most_a_hundred_microseconds() {
        assert_eq!(bracketed(5_000, 5_000, 10_000_000), Some(5_000));
        assert_eq!(bracketed(5_000, 5_999, 10_000_000), Some(5_499));
        assert_eq!(bracketed(5_000, 6_000, 10_000_000), Some(5_500));
        assert_eq!(bracketed(5_000, 6_001, 10_000_000), None);
        assert_eq!(bracketed(5_000, 4_999, 10_000_000), None);
        assert_eq!(bracketed(i64::MIN, i64::MAX, 10_000_000), None);
        assert_eq!(bracketed(0, 0, i64::MAX), None);
    }

    #[cfg(any(debug_assertions, all(windows, feature = "gate-draw-replay")))]
    #[test]
    fn only_the_debug_gate_draw_observer_arms_one_fixed_fixture_draft() {
        use ProductIdentity as Identity;

        for (identity, draw_timing, mode) in [
            (Identity::RELEASE, true, Some("draw")),
            (Identity::DEV, true, Some("draw")),
            (Identity::GATE, false, Some("draw")),
            (Identity::GATE, true, None),
            (Identity::GATE, true, Some("1")),
        ] {
            let launch = Launch {
                draw_timing,
                ..Launch::default()
            };
            assert_eq!(
                DrawFixture::new(identity, &launch, mode, None)
                    .unwrap()
                    .take(),
                None
            );
        }
        let launch = Launch {
            draw_timing: true,
            ..Launch::default()
        };
        for (narrated, expected) in [(None, false), (Some("1"), true)] {
            let mut fixture =
                DrawFixture::new(Identity::GATE, &launch, Some("draw"), narrated).unwrap();
            assert_eq!(fixture.take(), Some(("Draw the timing fixture.", expected)));
            assert_eq!(fixture.take(), None);
        }
        for (identity, draw_timing, mode) in [
            (Identity::RELEASE, true, Some("draw")),
            (Identity::GATE, false, Some("draw")),
            (Identity::GATE, true, None),
        ] {
            let launch = Launch {
                draw_timing,
                ..Launch::default()
            };
            let mut other = DrawFixture::new(identity, &launch, mode, Some("yes")).unwrap();
            assert!(
                !other.narrated(),
                "a malformed value is ignored without the fixture"
            );
            assert_eq!(other.take(), None);
        }
        for refused in ["", "0", "true", "11"] {
            assert_eq!(
                DrawFixture::new(Identity::GATE, &launch, Some("draw"), Some(refused))
                    .unwrap_err()
                    .to_string(),
                "the narrated drawing replay accepts only 1"
            );
        }
    }
}
