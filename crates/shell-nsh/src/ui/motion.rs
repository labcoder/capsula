//! Motion tokens and the shared reveal of the peek and Chat surfaces.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use kumochi_shell_core::presence::geometry::peek::Visibility;
use kumochi_shell_core::presence::kumo::Motion;
use nsh_core::animation::{AnimationOp, Driver, Easing, Finished, Graph};
use nsh_core::element::{
    Memo, Signal, Spring, computed, effect, next_frame, reduce_motion, signal, spawn,
};
use nsh_core::time::now;

use crate::platform::shell::DockGeometry;
use crate::ui::kumo::Preset;

/// Settling the bar's state light, in milliseconds.
pub(crate) const LIGHT_MS: f32 = 120.0;

const SURFACE_MS: f32 = 150.0;
const GROW_EASING: Easing = Easing::EaseOut;
const SHRINK_EASING: Easing = Easing::EaseIn;

/// The window: 0.44 s, 0.84.
pub(crate) fn window() -> Spring {
    Spring::new(440.0).damping_ratio(0.84)
}

/// Kumo's body: 0.30 s, 0.50.
pub(crate) fn kumo() -> Spring {
    Spring::new(300.0).damping_ratio(0.50)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Hidden,
    Rest,
    Peek,
    Panel,
}

/// Two coordinates of one picture: how far it is from the bar, and how much of that
/// distance belongs to the panel. Direct bar-to-panel travel never visits the peek.
#[derive(Clone, Copy, PartialEq)]
struct Picture {
    visible: f32,
    panel: f32,
    words: f32,
    content: f32,
}

impl Target {
    fn from_geometry(g: Option<DockGeometry>) -> Self {
        match g
            .filter(|g| g.preview.is_none())
            .map(|g| (g.panel, g.visibility))
        {
            Some((Some(_), _)) => Self::Panel,
            Some((_, Some(Visibility::Open))) => Self::Peek,
            Some((_, Some(Visibility::Rest))) => Self::Rest,
            _ => Self::Hidden,
        }
    }

    fn picture(self) -> Picture {
        let peek = self == Self::Peek;
        let panel = self == Self::Panel;
        Picture {
            visible: f32::from(peek || panel),
            panel: f32::from(panel),
            words: f32::from(peek),
            content: f32::from(panel),
        }
    }
}

impl Picture {
    fn at(self, visible: f32, panel: f32, target: Target, motion: Motion) -> Self {
        let panel = panel.clamp(0.0, visible);
        let words = if motion == Motion::Reduced {
            visible - panel
        } else {
            (2.0 * visible - 1.0).min(1.0 - panel / 0.4).max(0.0)
        };
        let content = if motion == Motion::Reduced {
            panel
        } else if target == Target::Panel {
            // A reopen can start partway through a closing fade.
            let onset = self.panel.max(0.5);
            let gain = ((panel - onset) / (1.0 - onset).max(f32::EPSILON)).clamp(0.0, 1.0);
            between(self.content, 1.0, gain)
        } else {
            (self.content - (self.panel - panel).max(0.0) / 0.4).max(0.0)
        };
        Self {
            visible,
            panel,
            words: if target == Target::Peek {
                words
            } else {
                words.min(self.words)
            },
            content,
        }
    }
}

const PROGRESS: u32 = 1;

struct SurfaceTiming {
    graph: Graph,
    finished: Vec<Finished>,
}

impl SurfaceTiming {
    fn new() -> Self {
        let mut timing = Self {
            graph: Graph::default(),
            finished: Vec::new(),
        };
        timing.graph.apply(
            AnimationOp::CreateValue {
                node: PROGRESS,
                value: 0.0,
            },
            &mut timing.finished,
        );
        timing
    }

    fn reset(&mut self) {
        self.finished.clear();
        self.graph.set(PROGRESS, 0.0, &mut self.finished);
    }

    fn aim(&mut self, start: Picture, target: Target, motion: Motion, at: f64, g: DockGeometry) {
        let (duration_ms, easing) = match motion {
            Motion::Reduced => (LIGHT_MS, Easing::Linear),
            Motion::Full => {
                let area = |p| {
                    let [_, _, width, height, _] =
                        surface_bounds(g, layout(p, target, Motion::Full));
                    width * height
                };
                let easing = if area(target.picture()) > area(start) {
                    GROW_EASING
                } else {
                    SHRINK_EASING
                };
                (SURFACE_MS, easing)
            }
        };
        // A new segment starts now at the last published picture, not at the old driver's timestamp.
        self.reset();
        self.graph.apply(
            AnimationOp::Start {
                node: PROGRESS,
                animation: PROGRESS,
                driver: Driver::Timing {
                    to: 1.0,
                    duration_ms,
                    easing,
                    delay_ms: 0.0,
                    frame_rate: None,
                },
            },
            &mut self.finished,
        );
        self.graph.tick(at, &mut self.finished);
    }

    fn step(&mut self, start: Picture, target: Target, motion: Motion, at: f64) -> Picture {
        self.graph.tick(at, &mut self.finished);
        let end = target.picture();
        let progress = self
            .graph
            .value(PROGRESS)
            .expect("the reveal owns its progress");
        if !self.graph.is_animating() {
            end
        } else if progress <= 0.0 {
            start
        } else {
            start.at(
                between(start.visible, end.visible, progress),
                between(start.panel, end.panel, progress),
                target,
                motion,
            )
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct ComposerFrame {
    pub(crate) glass: [f32; 5],
    pub(crate) panel: [f32; 5],
    pub(crate) opacity: f32,
}

/// The bounds, Kumo and both surfaces' copy read the same reversible journey.
#[derive(Clone, Copy)]
pub(crate) struct Reveal {
    geometry: Signal<Option<DockGeometry>>,
    picture: Signal<Picture>,
    target: Memo<Target>,
    motion: Memo<Motion>,
    pub(crate) bounds: Memo<Option<[f32; 5]>>,
}

impl Reveal {
    pub(crate) fn new(geometry: Signal<Option<DockGeometry>>, preset: Option<Preset>) -> Self {
        let motion = computed(move || {
            if preset.is_some_and(|p| p.still) || reduce_motion() {
                Motion::Reduced
            } else {
                Motion::Full
            }
        });
        let target = computed(move || Target::from_geometry(geometry.get()));
        let placement = computed(move || geometry.get().map(|g| (g.position, g.area, g.scale)));
        let previous = Cell::new(placement.get_untracked());
        let picture = signal(target.get_untracked().picture());
        let timing = Rc::new(RefCell::new(SurfaceTiming::new()));
        let epoch = now();
        effect(move || {
            let target = target.get();
            let motion = motion.get();
            let display = placement.get();
            let moved = previous.replace(display) != display;
            let start = picture.get_untracked();
            let end = target.picture();
            let Some(g) = geometry
                .get_untracked()
                .filter(|_| !moved && target != Target::Hidden && start != end)
            else {
                timing.borrow_mut().reset();
                if start != end {
                    picture.set(end);
                }
                return;
            };
            timing.borrow_mut().aim(
                start,
                target,
                motion,
                now().duration_since(epoch).as_secs_f64(),
                g,
            );
            let timing = Rc::clone(&timing);
            spawn(async move {
                loop {
                    let at = next_frame().await;
                    let next = timing.borrow_mut().step(
                        start,
                        target,
                        motion,
                        at.duration_since(epoch).as_secs_f64(),
                    );
                    if next == end {
                        picture.set(end);
                        break;
                    }
                    if picture.get_untracked() != next {
                        picture.set(next);
                    }
                }
            });
        });
        let bounds = computed(move || {
            let g = geometry.get().filter(|g| g.preview.is_none())?;
            let p = picture.get();
            if p.visible <= 0.0 || target.get() == Target::Hidden {
                return None;
            }
            Some(surface_bounds(g, layout(p, target.get(), motion.get())))
        });
        Self {
            geometry,
            picture,
            target,
            motion,
            bounds,
        }
    }

    pub(crate) fn reduced(self) -> bool {
        self.motion.get() == Motion::Reduced
    }

    pub(crate) fn open(self) -> bool {
        self.target.get() == Target::Peek
    }

    pub(crate) fn panel_requested(self) -> bool {
        self.target.get() == Target::Panel
    }

    pub(crate) fn panel_content(self) -> f32 {
        self.picture.get().content
    }

    pub(crate) fn composer_frame(self) -> Option<ComposerFrame> {
        let glass = self.bounds.get()?;
        let g = self.geometry.get()?;
        Some(ComposerFrame {
            glass,
            panel: g.local_shape(g.shapes.panel()),
            opacity: self.panel_content(),
        })
    }

    pub(crate) fn visible(self) -> f32 {
        self.picture.get().visible
    }

    pub(crate) fn travel(self) -> (f32, f32) {
        layout(self.picture.get(), self.target.get(), self.motion.get())
    }

    pub(crate) fn words(self) -> f32 {
        self.picture.get().words
    }
}

fn surface_bounds(g: DockGeometry, (travel, header): (f32, f32)) -> [f32; 5] {
    let pill = g.local_shape(g.shapes.pill());
    let card = g.local_shape(g.shapes.card());
    let panel = g.local_shape(g.shapes.panel());
    std::array::from_fn(|i| between(pill[i], between(card[i], panel[i], header), travel))
}

fn layout(p: Picture, target: Target, motion: Motion) -> (f32, f32) {
    if motion == Motion::Reduced {
        let header = target == Target::Panel || target == Target::Rest && p.panel > 0.0;
        (1.0, f32::from(header))
    } else {
        (
            p.visible,
            if p.visible > 0.0 {
                p.panel / p.visible
            } else {
                0.0
            },
        )
    }
}

/// Keeps even a fractional-DPI endpoint bit-for-bit the placed shape.
#[expect(clippy::float_cmp, reason = "one is the exact settled pose")]
pub(crate) fn between(start: f32, end: f32, fraction: f32) -> f32 {
    if fraction == 1.0 {
        end
    } else {
        start + (end - start) * fraction
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kumochi_shell_core::presence::geometry::Position;

    fn dock() -> DockGeometry {
        DockGeometry::new(Position::TopCenter, [0, 0, 2560, 1392], 1.0, None)
            .expect("room for all three surfaces")
    }

    #[test]
    fn surfaces_grow_quickly_and_shrink_gradually_in_150_ms() {
        for (from, to) in [
            (Target::Rest, Target::Peek),
            (Target::Peek, Target::Panel),
            (Target::Rest, Target::Panel),
            (Target::Panel, Target::Peek),
            (Target::Panel, Target::Rest),
            (Target::Peek, Target::Rest),
        ] {
            let start = from.picture();
            let end = to.picture();
            let mut motion = SurfaceTiming::new();
            motion.aim(start, to, Motion::Full, 0.0, dock());
            let halfway = motion.step(start, to, Motion::Full, 0.075);
            let (from_value, value, to_value) = if from == Target::Panel || to == Target::Panel {
                (start.panel, halfway.panel, end.panel)
            } else {
                (start.visible, halfway.visible, end.visible)
            };
            let progress = (value - from_value) / (to_value - from_value);
            if to_value > from_value {
                assert!(progress > 0.5 && progress < 1.0, "growth: {progress}");
            } else {
                assert!(progress > 0.0 && progress < 0.5, "shrink: {progress}");
            }
            assert!(motion.step(start, to, Motion::Full, 0.149) != end);
            assert!(motion.step(start, to, Motion::Full, 0.150) == end);
        }
    }

    #[test]
    fn reopening_between_frames_restarts_from_the_picture_on_screen() {
        let panel = Target::Panel;
        let rest = Target::Rest;
        let mut motion = SurfaceTiming::new();
        motion.aim(panel.picture(), rest, Motion::Full, 0.0, dock());
        let shown = motion.step(panel.picture(), rest, Motion::Full, 0.075);
        assert!((0.0..1.0).contains(&shown.panel));

        motion.aim(shown, panel, Motion::Full, 0.083, dock());
        assert!(motion.step(shown, panel, Motion::Full, 0.083) == shown);
        let next = motion.step(shown, panel, Motion::Full, 0.099);
        assert!(next.panel > shown.panel && next.panel < 1.0);
        assert!(next.content >= shown.content);
        assert!(motion.step(shown, panel, Motion::Full, 0.232) != panel.picture());
        assert!(motion.step(shown, panel, Motion::Full, 0.233) == panel.picture());
    }

    #[test]
    fn from_the_bar_the_panel_takes_one_path_without_flashing_the_hint() {
        let rest = Target::Rest.picture();
        let panel = Target::Panel;
        let mut timing = SurfaceTiming::new();
        timing.aim(rest, panel, Motion::Full, 0.0, dock());
        let mut halfway = false;
        let mut late = false;
        for ms in (10..=500).step_by(10) {
            let p = timing.step(rest, panel, Motion::Full, f64::from(ms) / 1000.0);
            assert_eq!(p.words.to_bits(), 0);
            assert_eq!(
                p.visible.to_bits(),
                p.panel.to_bits(),
                "never visits the peek"
            );
            if (0.0..=0.5).contains(&p.visible) {
                assert_eq!(p.content.to_bits(), 0);
                halfway = true;
            } else if p.visible < 1.0 {
                assert!(p.content > 0.0 && p.content < 1.0);
                late = true;
            }
        }
        assert!(halfway && late);
        let closing = panel.picture().at(0.75, 0.75, Target::Rest, Motion::Full);
        assert_eq!(closing.content.to_bits(), 0.375_f32.to_bits());
        let reversed = closing.at(0.75, 0.75, panel, Motion::Full);
        assert_eq!(reversed.content.to_bits(), closing.content.to_bits());
        assert_eq!(
            panel
                .picture()
                .at(0.55, 0.55, Target::Rest, Motion::Full)
                .content
                .to_bits(),
            0
        );
    }
}
