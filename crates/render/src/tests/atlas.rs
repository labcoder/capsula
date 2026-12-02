//! The label raster measured on the shipped font, run by hand on a quiet machine: each label's
//! ink against its layout box at scales 1.0 and 1.5, one label's and one whole drawing's raster
//! time, what making a raster costs, and each drawing's extent on the page. It prints numbers
//! only, never a label's text.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use kumochi_scene::{
    GlobalBudget,
    display::{Prim, TextMeasure, TextStyle},
    geom::Vec2,
    limits::MAX_TEXT_CHARS,
};
use kumochi_shell_core::presenter::Stage as _;

use super::{FAMILY, fixture, handle, label::steps, render};
use crate::{
    BuildInput, Cursor, Failure, Measure, Placed, RenderCache, Sheet, Stager,
    limits::{LABEL_WIDTH, PAGE},
    stage::{Raster, extent},
};

/// The drawings measured: the recorded responses, the scene crate's producer fixtures and 44
/// labels of the longest text.
fn corpus() -> Vec<(&'static str, Vec<String>)> {
    let mut drawings: Vec<_> = [
        (
            "water_cycle",
            include_str!("../../../brain/fixtures/responses/draw_water_cycle.json"),
        ),
        (
            "y_squared_1",
            include_str!("../../../brain/fixtures/responses/draw_y_squared_1.json"),
        ),
        (
            "y_squared_2",
            include_str!("../../../brain/fixtures/responses/draw_y_squared_2.json"),
        ),
        (
            "canvas_graph",
            include_str!("../../../scene/tests/fixtures/canvas-graph.json"),
        ),
    ]
    .into_iter()
    .map(|(name, response)| (name, steps(response)))
    .collect();
    for (name, source) in [
        (
            "mermaid_branching",
            include_str!("../../../scene/tests/fixtures/mermaid/gates/branching.mmd"),
        ),
        (
            "mermaid_labelled_edges",
            include_str!("../../../scene/tests/fixtures/mermaid/gates/labelled-edges.mmd"),
        ),
        (
            "mermaid_long_label_cycle",
            include_str!("../../../scene/tests/fixtures/mermaid/gates/long-label-cycle.mmd"),
        ),
        (
            "mermaid_nested_cross_group",
            include_str!("../../../scene/tests/fixtures/mermaid/gates/nested-cross-group.mmd"),
        ),
        (
            "mermaid_orientations",
            include_str!("../../../scene/tests/fixtures/mermaid/gates/orientations.mmd"),
        ),
        (
            "mermaid_self_loop",
            include_str!("../../../scene/tests/fixtures/mermaid/gates/self-loop.mmd"),
        ),
        (
            "mermaid_two_way",
            include_str!("../../../scene/tests/fixtures/mermaid/gates/two-way.mmd"),
        ),
    ] {
        let source = source
            .replace('\r', "")
            .replace('\\', r"\\")
            .replace('"', r#"\""#)
            .replace('\n', r"\n");
        let mermaid = format!(r#"{{"mermaid":{{"in":"target","src":"{source}"}}}}"#);
        let put = format!(r#"{{"diagram":{{"id":"target"}}}},{mermaid}"#);
        let graph = format!(r#"{{"id":"graph","put":[{put}]}}"#);
        drawings.push((name, vec![graph]));
    }
    let text = "x".repeat(MAX_TEXT_CHARS);
    let labels: Vec<String> = (0..44)
        .map(|n| format!(r#"{{"text":{{"id":"t{n}","at":[0,0],"text":"{text}"}}}}"#))
        .collect();
    drawings.push((
        "at_limit",
        vec![format!(r#"{{"id":"labels","put":[{}]}}"#, labels.join(","))],
    ));
    drawings
}

/// Every label of `cache` rastered as one geometry, batch by batch, as the stage thread
/// does.
fn drawn(
    raster: &mut Raster,
    sheet: &mut Sheet,
    input: &mut BuildInput,
    cache: &RenderCache,
) -> Result<(), Failure> {
    sheet.begin(cache.id());
    let mut from = Some(Cursor::START);
    while let Some(at) = from {
        let copied = input.add(cache, at).and_then(|to| {
            let part = input.part(cache.id()).ok_or(Failure::Build)?;
            raster.extend(sheet, input, part).map(|()| to)
        });
        input.wipe();
        from = copied?;
    }
    sheet.finish();
    Ok(())
}

/// How far `placed`'s ink, drawn with its anchor rounded, reaches past `bounds`,
/// `[left, top, right, bottom]`, in pixels; none for a label with no ink.
fn overreach(raster: &Raster, placed: Placed, bounds: [f32; 4]) -> Option<f32> {
    let [left, top, width, height] = placed.cell.map(usize::from);
    let ink = raster
        .page(placed.cell[1] + placed.cell[3], |pixels, stride| {
            let stride = usize::try_from(stride).expect("a stride");
            let mut ink: Option<[usize; 4]> = None;
            for row in 0..height {
                for column in 0..width {
                    if pixels[(top + row) * stride + (left + column) * 4 + 3] != 0 {
                        ink = Some(ink.map_or(
                            [column, row, column, row],
                            |[first, high, last, low]| {
                                [
                                    first.min(column),
                                    high.min(row),
                                    last.max(column),
                                    low.max(row),
                                ]
                            },
                        ));
                    }
                }
            }
            ink
        })
        .expect("the page reads")?;
    let pixel = |at: usize| f32::from(u16::try_from(at).expect("a cell pixel"));
    let [first, high, last, low] = ink.map(pixel);
    let column = placed.label.anchor[0].round() - 1.0;
    let row = placed.label.anchor[1].round() - f32::from(placed.label.baseline);
    Some(
        0.0_f32
            .max(bounds[0] - (column + first))
            .max(bounds[1] - (row + high))
            .max(column + last + 1.0 - bounds[2])
            .max(row + low + 1.0 - bounds[3]),
    )
}

/// Each of `labels` rastered alone with its shape scaled by `scale`, against its layout box
/// scaled alike: how many the raster refused, how many have no ink, how many reach past the box
/// by more than a pixel and the farthest reach, then how many have a scaled box wider than the
/// page holds, which the raster wraps narrower, and their farthest reach. Each drawn label's
/// raster time goes into `spent`.
fn inked(
    raster: &mut Raster,
    measure: &mut Measure,
    labels: &[Prim],
    scale: f32,
    spent: &mut Vec<Duration>,
) -> (usize, usize, usize, f32, usize, f32) {
    let (mut input, mut sheet) = (BuildInput::new(), Sheet::new());
    let (mut refused, mut blank, mut over, mut worst) = (0, 0, 0, 0.0_f32);
    let (mut past_page, mut past_page_worst) = (0, 0.0_f32);
    for prim in labels {
        let Prim::Text {
            origin,
            text,
            style,
            color,
            max_width,
            align,
        } = prim.clone()
        else {
            continue;
        };
        let Ok([width, height]) = measure.measure(text.as_str(), style, max_width) else {
            refused += 1;
            continue;
        };
        let at = Vec2::new(origin.x * scale, origin.y * scale);
        let bounds = [
            at.x,
            at.y,
            at.x + max_width.unwrap_or(width) * scale,
            at.y + height * scale,
        ];
        let scaled = Prim::Text {
            origin: at,
            text,
            style: TextStyle {
                size: style.size * scale,
                ..style
            },
            color,
            max_width: max_width.map(|wrap| wrap * scale),
            align,
        };
        let one = RenderCache::of(1, vec![(handle(0), 1.0, Arc::from(vec![scaled]))]);
        input.add(&one, Cursor::START).expect("one label copies");
        sheet.begin(one.id());
        let part = input.part(one.id()).expect("its part");
        let start = Instant::now();
        let drew = raster.extend(&mut sheet, &input, part);
        if drew.is_ok() {
            spent.push(start.elapsed());
        }
        input.wipe();
        if drew.is_err() {
            refused += 1;
        } else if let Some(reach) = overreach(raster, sheet.placed()[0], bounds) {
            if bounds[2] - bounds[0] > LABEL_WIDTH {
                past_page += 1;
                past_page_worst = past_page_worst.max(reach);
            } else {
                worst = worst.max(reach);
                over += usize::from(reach > 1.0);
            }
        } else {
            blank += 1;
        }
        sheet.wipe();
        raster.wipe();
    }
    (refused, blank, over, worst, past_page, past_page_worst)
}

#[test]
#[ignore = "manual label raster measurement on a quiet machine, no window, input or GPU"]
fn measure_label_raster() {
    let made: Vec<u128> = (0..6)
        .map(|_| {
            let start = Instant::now();
            let raster = Raster::new(FAMILY).expect("Windows ships Segoe UI, WIC and Direct2D");
            let took = start.elapsed().as_nanos();
            drop(raster);
            took
        })
        .collect();
    println!(
        "label_raster raster_new_ns cold={} warm={:?}",
        made[0],
        &made[1..]
    );
    let mut raster = Raster::new(FAMILY).expect("Windows ships Segoe UI, WIC and Direct2D");
    let mut measure = Measure::new(FAMILY).expect("Windows ships Segoe UI");
    let (mut input, mut sheet) = (BuildInput::new(), Sheet::new());
    let (mut limit, mut rest) = (Vec::new(), Vec::new());
    let (mut over_total, mut refused_total, mut past_total) = (0, 0, 0);
    for (name, steps) in corpus() {
        let view = fixture::measured(name, &steps, &mut GlobalBudget::default(), &mut measure);
        let staged = Stager::new().stage(&view);
        let cache = render(&*staged);
        let start = Instant::now();
        let whole = drawn(&mut raster, &mut sheet, &mut input, cache);
        let batch = start.elapsed();
        let [width, height] = extent(sheet.placed());
        println!(
            "label_raster atlas drawing={name} labels={} batch_ns={} \
            extent={width}x{height} bytes={} page_rows_bytes={} \
            result={whole:?}",
            sheet.placed().len(),
            batch.as_nanos(),
            u32::from(width) * u32::from(height) * 4,
            u32::from(height) * u32::from(PAGE[0]) * 4
        );
        sheet.wipe();
        raster.wipe();
        let labels: Vec<Prim> = cache
            .sources()
            .iter()
            .flat_map(|source| source.2.iter())
            .filter(|prim| matches!(prim, Prim::Text { .. }))
            .cloned()
            .collect();
        for (scale, timed) in [(1.0_f32, true), (1.5, false)] {
            let mut spent = Vec::new();
            let (refused, blank, over, worst, past, past_worst) =
                inked(&mut raster, &mut measure, &labels, scale, &mut spent);
            if timed {
                if name == "at_limit" {
                    limit.extend(spent);
                } else {
                    rest.extend(spent);
                }
            }
            println!(
                "label_raster ink drawing={name} scale={scale} labels={} refused={refused} \
                 blank={blank} over_1px={over} max_over_px={worst:.3} past_page={past} \
                 max_past_over_px={past_worst:.3}",
                labels.len()
            );
            over_total += over;
            refused_total += refused;
            past_total += past;
        }
    }
    let all = [&limit[..], &rest[..]].concat();
    for (set, mut times) in [("", all), (" set=at_limit", limit), (" set=rest", rest)] {
        times.sort_unstable();
        let at = |share: usize| times[(times.len() - 1) * share / 100].as_nanos();
        println!(
            "label_raster raster_label_ns{set} labels={} p50={} p95={} max={}",
            times.len(),
            at(50),
            at(95),
            at(100)
        );
    }
    println!(
        "label_raster verdict over_1px={over_total} past_page={past_total} refused={refused_total}"
    );
}
