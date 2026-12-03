//! The app's springs (design spec 1.5). Each is a response and a damping ratio, the two numbers
//! `NativeShell`'s `Spring::new(response_ms).damping_ratio(ratio)` takes. The response is how long
//! one swing would take undamped, the scale the motion is felt at, not when it stops; a ratio of 1
//! doesn't overshoot, and below 1 the motion passes its target and comes back.

use std::cell::RefCell;
use std::rc::Rc;

use kumochi_shell_core::presence::geometry::peek::Visibility;
use nsh_core::animation::{AnimationOp, Driver, Easing, Graph};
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

/// The bounds, Kumo and the two fades all read the same interruptible journey.
#[derive(Clone, Copy)]
pub(crate) struct Reveal {
    pub(crate) fraction: Signal<f32>,
    pub(crate) reduced: Memo<bool>,
    visibility: Memo<Option<Visibility>>,
    pub(crate) bounds: Memo<Option<[f32; 5]>>,
}

impl Reveal {
    #[expect(
        clippy::float_cmp,
        reason = "the bounded reveal snaps to an exact endpoint"
    )]
    pub(crate) fn new(geometry: Signal<Option<DockGeometry>>, preset: Option<Preset>) -> Self {
        let reduced = computed(move || preset.is_some_and(|p| p.still) || reduce_motion());
        let visibility = computed(move || {
            geometry
                .get()
                .filter(|g| g.preview.is_none())
                .and_then(|g| g.visibility)
        });
        let initial = f32::from(visibility.get_untracked() == Some(Visibility::Open));
        let fraction = signal(initial);
        let mut graph = Graph::default();
        graph.apply(
            AnimationOp::CreateValue {
                node: 1,
                value: initial,
            },
            &mut Vec::new(),
        );
        let graph = Rc::new(RefCell::new(graph));
        let epoch = now();
        effect(move || {
            let visible = visibility.get();
            let reduced = reduced.get();
            let to = f32::from(visible == Some(Visibility::Open));
            let mut finished = Vec::new();
            if visible.is_none() || fraction.get_untracked() == to {
                graph.borrow_mut().set(1, to, &mut finished);
                if fraction.get_untracked() != to {
                    fraction.set(to);
                }
                return;
            }
            let driver = if reduced {
                Driver::Timing {
                    to,
                    duration_ms: LIGHT_MS,
                    easing: Easing::Linear,
                    delay_ms: 0.0,
                    frame_rate: None,
                }
            } else {
                let spring = open();
                Driver::Spring {
                    to,
                    stiffness: spring.stiffness,
                    damping: spring.damping,
                    mass: spring.mass,
                    velocity: None,
                    frame_rate: None,
                }
            };
            let graph = Rc::clone(&graph);
            graph.borrow_mut().apply(
                AnimationOp::Start {
                    node: 1,
                    animation: 1,
                    driver,
                },
                &mut finished,
            );
            graph
                .borrow_mut()
                .tick(now().duration_since(epoch).as_secs_f64(), &mut finished);
            spawn(async move {
                loop {
                    let at = next_frame().await;
                    let mut graph = graph.borrow_mut();
                    graph.tick(at.duration_since(epoch).as_secs_f64(), &mut finished);
                    let value = graph
                        .value(1)
                        .expect("the reveal owns its value")
                        .clamp(0.0, 1.0);
                    if fraction.get_untracked() != value {
                        fraction.set(value);
                    }
                    if value == to || !graph.is_animating() {
                        graph.set(1, to, &mut finished);
                        break;
                    }
                }
            });
        });
        let bounds = computed(move || {
            let g = geometry
                .get()
                .filter(|g| g.visibility.is_some() && g.preview.is_none())?;
            let p = fraction.get();
            if p <= 0.0 {
                return None;
            }
            let pill = g.local_shape(g.shapes.pill());
            let card = g.local_shape(g.shapes.card());
            let p = if reduced.get() { 1.0 } else { p };
            Some(std::array::from_fn(|i| between(pill[i], card[i], p)))
        });
        Self {
            fraction,
            reduced,
            visibility,
            bounds,
        }
    }

    pub(crate) fn open(self) -> bool {
        self.visibility.get() == Some(Visibility::Open)
    }

    pub(crate) fn travel(self) -> f32 {
        if self.reduced.get() {
            1.0
        } else {
            self.fraction.get()
        }
    }

    pub(crate) fn words(self) -> f32 {
        let fraction = self.fraction.get();
        if self.reduced.get() {
            fraction
        } else {
            (2.0 * fraction - 1.0).max(0.0)
        }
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
