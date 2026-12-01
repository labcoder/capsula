//! The layout the label raster will draw: a line that falls back to another font is spaced at
//! the face's line, as the measure counts it.

use crate::stage::{Shaper, Weight, units};

#[test]
fn a_kept_layout_spaces_a_fallback_line_at_the_faces_line() {
    let mut segoe = Shaper::new("Segoe UI").expect("Windows ships Segoe UI");
    let mut text16 = Vec::new();
    units("a\n🙂 नमस्ते", &mut text16);
    let shaped = segoe
        .shaped(&text16, 14.0, Weight::Regular, None)
        .expect("it lays out");
    let line = segoe.line(Weight::Regular, 14.0);
    let (uniform, [spacing, spaced, height, baseline]) = shaped.spacing().expect("its metrics");
    assert!(uniform, "the kept layout's spacing is uniform");
    assert!(
        (spacing - line).abs() < 1e-3 && (spaced - shaped.ascent).abs() < 1e-3,
        "the layout holds a spacing of {spacing} and a baseline of {spaced}"
    );
    assert!(
        (shaped.size[1] - 2.0 * line).abs() < 1e-3,
        "the measure counts two lines"
    );
    assert!(
        (height - 2.0 * line).abs() < 1e-3,
        "the layout is {height} tall where two lines are {}",
        2.0 * line
    );
    assert!(
        (baseline - shaped.ascent).abs() < 1e-3,
        "the first baseline is {baseline} where the ascent is {}",
        shaped.ascent
    );
}
