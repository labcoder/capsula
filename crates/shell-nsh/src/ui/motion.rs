//! The app's springs (design spec 1.5). Each is a response and a damping ratio, the two numbers
//! `NativeShell`'s `Spring::new(response_ms).damping_ratio(ratio)` takes. The response is how long
//! one swing would take undamped, the scale the motion is felt at, not when it stops; a ratio of 1
//! doesn't overshoot, and below 1 the motion passes its target and comes back.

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

/// Opening a surface: 0.34 s, 0.80.
pub(crate) fn open() -> Spring {
    Spring::new(340.0).damping_ratio(0.80)
}

/// Expanding one: 0.40 s, 0.80.
pub(crate) fn expand() -> Spring {
    Spring::new(400.0).damping_ratio(0.80)
}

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
    Panel(u64),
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
            Some((Some(ticket), _)) => Self::Panel(ticket),
            Some((_, Some(Visibility::Open))) => Self::Peek,
            Some((_, Some(Visibility::Rest))) => Self::Rest,
            _ => Self::Hidden,
        }
    }

    fn picture(self) -> Picture {
        let peek = self == Self::Peek;
        let panel = matches!(self, Self::Panel(_));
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
        } else if matches!(target, Target::Panel(_)) {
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

/// Both coordinates retain their current velocity when a request reverses.
struct Springs {
    graph: Graph,
    finished: Vec<Finished>,
}

impl Springs {
    fn new(initial: Picture) -> Self {
        let mut graph = Graph::default();
        for (node, value) in [(1, initial.visible), (2, initial.panel)] {
            graph.apply(AnimationOp::CreateValue { node, value }, &mut Vec::new());
        }
        Self {
            graph,
            finished: Vec::new(),
        }
    }

    fn snap(&mut self, end: Picture) {
        self.finished.clear();
        self.graph.set(1, end.visible, &mut self.finished);
        self.graph.set(2, end.panel, &mut self.finished);
    }

    fn aim(&mut self, start: Picture, end: Picture, motion: Motion, at: f64) {
        self.finished.clear();
        let spring = if start.panel > 0.0 || end.panel > 0.0 {
            expand()
        } else {
            open()
        };
        for (node, to) in [(1, end.visible), (2, end.panel)] {
            let driver = if motion == Motion::Reduced {
                Driver::Timing {
                    to,
                    duration_ms: LIGHT_MS,
                    easing: Easing::Linear,
                    delay_ms: 0.0,
                    frame_rate: None,
                }
            } else {
                Driver::Spring {
                    to,
                    stiffness: spring.stiffness,
                    damping: spring.damping,
                    mass: spring.mass,
                    velocity: None,
                    frame_rate: None,
                }
            };
            self.graph.apply(
                AnimationOp::Start {
                    node,
                    animation: node,
                    driver,
                },
                &mut self.finished,
            );
        }
        self.graph.tick(at, &mut self.finished);
    }

    fn step(&mut self, start: Picture, target: Target, motion: Motion, at: f64) -> Picture {
        self.graph.tick(at, &mut self.finished);
        let value = |node| {
            self.graph
                .value(node)
                .expect("the reveal owns its two values")
                .clamp(0.0, 1.0)
        };
        let visible = value(1);
        let panel = value(2).min(visible);
        let end = target.picture();
        if !self.graph.is_animating()
            || [visible, panel].map(f32::to_bits) == [end.visible, end.panel].map(f32::to_bits)
        {
            self.snap(end);
            end
        } else {
            start.at(visible, panel, target, motion)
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
    pub(crate) fn new(
        geometry: Signal<Option<DockGeometry>>,
        preset: Option<Preset>,
        finish: impl Fn(u64) + 'static,
    ) -> Self {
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
        let springs = Rc::new(RefCell::new(Springs::new(picture.get_untracked())));
        let held = Rc::new(Cell::new(None));
        let finish = Rc::new(finish);
        let epoch = now();
        effect(move || {
            let target = target.get();
            let motion = motion.get();
            let display = placement.get();
            let moved = previous.replace(display) != display;
            let start = picture.get_untracked();
            let end = target.picture();
            if let Target::Panel(ticket) = target {
                held.set(Some(ticket));
            }
            let (held, finish) = (Rc::clone(&held), Rc::clone(&finish));
            let settled = move || {
                if !matches!(target, Target::Panel(_))
                    && let Some(ticket) = held.take()
                {
                    finish(ticket);
                }
            };
            let springs = Rc::clone(&springs);
            if moved || target == Target::Hidden || start == end {
                springs.borrow_mut().snap(end);
                if start != end {
                    picture.set(end);
                }
                settled();
                return;
            }
            springs.borrow_mut().aim(
                start,
                end,
                motion,
                now().duration_since(epoch).as_secs_f64(),
            );
            spawn(async move {
                loop {
                    let at = next_frame().await;
                    let next = springs.borrow_mut().step(
                        start,
                        target,
                        motion,
                        at.duration_since(epoch).as_secs_f64(),
                    );
                    if next == end {
                        picture.set(end);
                        settled();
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
            let (travel, header) = layout(p, target.get(), motion.get());
            let pill = g.local_shape(g.shapes.pill());
            let card = g.local_shape(g.shapes.card());
            let panel = g.local_shape(g.shapes.panel());
            Some(std::array::from_fn(|i| {
                between(pill[i], between(card[i], panel[i], header), travel)
            }))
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
        matches!(self.target.get(), Target::Panel(_))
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

fn layout(p: Picture, target: Target, motion: Motion) -> (f32, f32) {
    if motion == Motion::Reduced {
        let header = matches!(target, Target::Panel(_)) || target == Target::Rest && p.panel > 0.0;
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

    #[test]
    fn from_the_bar_the_panel_takes_one_path_without_flashing_the_hint() {
        let rest = Target::Rest.picture();
        let panel = Target::Panel(9);
        let mut springs = Springs::new(rest);
        springs.aim(rest, panel.picture(), Motion::Full, 0.0);
        let mut halfway = false;
        let mut late = false;
        for ms in (10..=500).step_by(10) {
            let p = springs.step(rest, panel, Motion::Full, f64::from(ms) / 1000.0);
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
