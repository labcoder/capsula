//! The fill charge: one sweep at about the global fill cap, the largest generated fill's sweep
//! when nothing stops it, and the preparation of a step at the cap under the presenter's paint
//! cap, as the brain counts a step before writing it.
use crate::{
    mermaid_fixture::{scene, typed},
    scene_support::Measure,
};
use kumochi_scene::{
    Admission, GlobalBudget,
    display::{Paint, PaintWork, Prim},
    geom::Vec2,
    layout::{LayoutState, PrepareError, PrepareInput, SurfaceGeometry, prepare},
    record::Rgb,
    theme::Theme,
};
use serde_json::json;
use std::{
    hint::black_box,
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

/// The regular star {n/k} on a circle of radius 1,000: n points and n(k − 1) crossings.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "bounded fixture coordinates"
)]
fn star(n: u32, k: u32) -> Vec<[f32; 2]> {
    (0..n)
        .map(|i| {
            let angle = std::f64::consts::TAU * f64::from(i * k % n) / f64::from(n);
            [(1000.0 * angle.cos()) as f32, (1000.0 * angle.sin()) as f32]
        })
        .collect()
}

fn fill(points: &[[f32; 2]]) -> Prim {
    Prim::Fill {
        points: points.iter().map(|&[x, y]| Vec2::new(x, y)).collect(),
        color: Paint::from(Rgb::try_from(0x33_66_99).expect("fixture colour")),
    }
}

pub(super) fn measure_fill_charge() {
    // {511/4}: 511 points and 1,533 crossings, 2,044 of the 2,048 fill cap. {2048/3}: the most
    // points preparation lets a fill reach the charge with, and 4,096 crossings.
    for (name, prims) in [
        ("star_at_cap", vec![fill(&star(511, 4))]),
        ("largest_generated", vec![fill(&star(2048, 3))]),
    ] {
        for sample in 0..46 {
            let start = Instant::now();
            let work = black_box(PaintWork::of(black_box(&prims), 1.0));
            let ns = start.elapsed().as_nanos();
            if sample >= 5 {
                println!(
                    "FILL_CHARGE case={name} sample={} ns={ns} units={}",
                    sample - 5,
                    work.fill_vertices
                );
            }
        }
    }
    // {127/4} polygons: 127 + 381 = 508 units each, so four fit the cap. Three and a {127/5}
    // are refused by its sweep: its 127 points fit the 524 units left, its 635 units don't.
    // Rounded filled boxes each charge their fallback outline and sweep the outline drawn.
    let polygons = |stars: &[u32]| {
        let put: Vec<_> = stars
            .iter()
            .enumerate()
            .map(|(n, &k)| {
                let points: Vec<[f32; 2]> = star(127, k)
                    .into_iter()
                    .map(|[x, y]| [x / 4.0 + 300.0, y / 4.0 + 300.0])
                    .collect();
                json!({"shape":{"id":format!("f{n}"),"kind":"polygon","fill":"blue","width":0,"points":points}})
            })
            .collect();
        typed(&json!({"id":"fills","put":put}))
    };
    let boxes: Vec<_> = (0_u16..90)
        .map(|n| json!({"shape":{"id":format!("b{n}"),"kind":"rect","box":[n % 10 * 50, n / 10 * 30, 40, 24],"radius":4,"fill":"blue","width":0}}))
        .collect();
    for (name, step, fits) in [
        ("prepare_at_cap", polygons(&[4, 4, 4, 4]), true),
        ("prepare_refused", polygons(&[4, 4, 4, 5]), false),
        (
            "prepare_rects",
            typed(&json!({"id":"boxes","put":boxes})),
            true,
        ),
    ] {
        for sample in 0..46 {
            let mut scene = scene();
            let mut budget = GlobalBudget::default();
            let before = LayoutState::new(&scene);
            let Admission::New(candidate) = scene.admit(&step, &budget).expect("admitted step")
            else {
                panic!("fresh step");
            };
            let committed = scene.commit(candidate, &mut budget).expect("commit");
            let input = PrepareInput::new(
                committed.preparation,
                before,
                SurfaceGeometry::default(),
                Arc::new(Theme::default()),
            )
            .expect("input")
            .with_paint_cap(Some(PaintWork::LIMITS));
            let start = Instant::now();
            let prepared = prepare(input, &mut Measure, &AtomicBool::new(false));
            let ns = start.elapsed().as_nanos();
            let units = match (fits, prepared) {
                (true, Ok(prepared)) => prepared.after.paint_work().fill_vertices.to_string(),
                (false, Err(PrepareError::OverPaintWork)) => "refused".to_owned(),
                _ => panic!("{name} took the wrong path"),
            };
            if sample >= 5 {
                println!(
                    "FILL_CHARGE case={name} sample={} ns={ns} units={units}",
                    sample - 5
                );
            }
        }
    }
}
