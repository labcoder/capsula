//! The layout the label raster will draw: a line that falls back to another font is spaced at
//! the face's line, as the measure counts it.

use crate::stage::{Align, Shaper, Weight, units};

/// Segoe UI's ascent at 14 px: 2,210 of 2,048 units per em, as `tests/measure.rs` has it.
const ASCENT: f32 = 2210.0 / 2048.0 * 14.0;
/// Segoe UI's line at 14 px: its ascent and 514 units of descent.
const LINE: f32 = (2210.0 + 514.0) / 2048.0 * 14.0;

#[test]
fn a_kept_layout_spaces_a_fallback_line_at_the_faces_line() {
    let mut segoe = Shaper::new("Segoe UI").expect("Windows ships Segoe UI");
    let mut text16 = Vec::new();
    units("a\n🙂 नमस्ते", &mut text16);
    let shaped = segoe
        .shaped(&text16, 14.0, Weight::Regular, None, Align::Left)
        .expect("it lays out");
    let (uniform, [spacing, spaced, height, baseline]) = shaped.spacing().expect("its metrics");
    assert!(uniform, "the kept layout's spacing is uniform");
    assert!(
        (spacing - LINE).abs() < 1e-3 && (spaced - ASCENT).abs() < 1e-3,
        "the layout holds a spacing of {spacing} and a baseline of {spaced}"
    );
    assert!(
        (shaped.ascent - ASCENT).abs() < 1e-3,
        "the ascent is {}",
        shaped.ascent
    );
    assert!(
        (shaped.size[1] - 2.0 * LINE).abs() < 1e-3,
        "the measure counts two lines"
    );
    assert!(
        (height - 2.0 * LINE).abs() < 1e-3,
        "the layout is {height} tall where two lines are {}",
        2.0 * LINE
    );
    assert!(
        (baseline - ASCENT).abs() < 1e-3,
        "the first baseline is {baseline} where the ascent is {ASCENT}"
    );
}
