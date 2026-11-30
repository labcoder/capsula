//! The DirectWrite measure: the GPUI measure's bounds and refusals, its line and wrap rule on
//! the system's Segoe UI, and no label left in it or printed from it.

use kumochi_scene::display::MeasureError;
#[cfg(windows)]
use kumochi_scene::{
    display::{TextMeasure, TextStyle},
    limits::MAX_COORD,
};

#[cfg(windows)]
use super::contains;
use crate::Measure;

/// Segoe UI's ascent and descent over its 2,048 units per em, at 15 logical pixels.
#[cfg(windows)]
const LINE: f32 = 2210.0 / 2048.0 * 15.0 + 514.0 / 2048.0 * 15.0;

#[cfg(windows)]
const REGULAR: TextStyle = TextStyle {
    size: 15.0,
    bold: false,
};

#[cfg(windows)]
fn segoe() -> Measure {
    Measure::new("Segoe UI").expect("Windows ships Segoe UI")
}

#[cfg(not(windows))]
#[test]
fn off_windows_every_measure_is_refused() {
    assert_eq!(Measure::new("Segoe UI").err(), Some(MeasureError));
}

#[cfg(windows)]
#[test]
fn a_family_the_system_lacks_is_refused() {
    assert_eq!(
        Measure::new("Kumochi No Such Family 7f3a").err(),
        Some(MeasureError)
    );
}

#[cfg(windows)]
#[test]
fn a_size_or_wrap_out_of_bounds_is_refused_and_the_bound_itself_is_taken() {
    let mut measure = segoe();
    let style = |size| TextStyle { size, bold: false };
    for value in [0.0, -1.0, f32::NAN, f32::INFINITY, MAX_COORD + 1.0] {
        assert_eq!(
            measure.measure("text", style(value), None),
            Err(MeasureError)
        );
        assert_eq!(
            measure.measure("text", REGULAR, Some(value)),
            Err(MeasureError)
        );
    }
    let unwrapped = measure.measure("text", REGULAR, None);
    assert_eq!(measure.measure("text", REGULAR, Some(MAX_COORD)), unwrapped);
    assert_eq!(
        measure.measure("a", style(MAX_COORD), None),
        Err(MeasureError),
        "a line past the largest coordinate"
    );
}

#[cfg(windows)]
#[test]
fn a_line_is_ascent_and_descent_and_an_empty_one_counts() {
    let mut measure = segoe();
    let bold = TextStyle {
        size: 15.0,
        bold: true,
    };
    assert_eq!(
        [
            measure.measure("", REGULAR, None),
            measure.measure("\n", REGULAR, None),
            measure.measure("", bold, None),
        ],
        [Ok([0.0, LINE]), Ok([0.0, 2.0 * LINE]), Ok([0.0, LINE])]
    );
}

#[cfg(windows)]
#[test]
fn a_wrap_breaks_between_words_and_the_width_is_the_wrap() {
    let mut measure = segoe();
    let [width, _] = measure.measure("aaaa bbbb", REGULAR, None).expect("shaped");
    let wrap = width - 0.5;
    assert_eq!(
        measure.measure("aaaa bbbb", REGULAR, Some(wrap)),
        Ok([wrap, 2.0 * LINE])
    );
}

#[cfg(windows)]
#[test]
fn a_word_wider_than_its_line_breaks_inside_it() {
    let mut measure = segoe();
    let [one, _] = measure.measure("W", REGULAR, None).expect("shaped");
    let wrap = 3.0 * one + 0.25;
    assert_eq!(
        measure.measure(&"W".repeat(10), REGULAR, Some(wrap)),
        Ok([wrap, 4.0 * LINE]),
        "three a line, then one"
    );
}

#[cfg(windows)]
#[test]
fn bold_is_wider_than_regular() {
    let mut measure = segoe();
    let bold = TextStyle {
        size: 15.0,
        bold: true,
    };
    let [regular, _] = measure.measure("WWWW", REGULAR, None).expect("shaped");
    let [wide, _] = measure.measure("WWWW", bold, None).expect("shaped");
    assert!(wide > regular, "{wide} > {regular}");
}

#[cfg(windows)]
#[test]
fn a_size_asked_again_measures_as_a_fresh_measure_does() {
    let at = |size| TextStyle { size, bold: false };
    let fresh = |size| segoe().measure("WWWW", at(size), None);
    let mut measure = segoe();
    let again = [15.0, 30.0, 15.0].map(|size| measure.measure("WWWW", at(size), None));
    assert_eq!(again, [fresh(15.0), fresh(30.0), fresh(15.0)]);
    assert_ne!(again[0], again[1]);
}

#[cfg(windows)]
#[test]
fn a_trailing_space_counts_in_the_width() {
    let mut measure = segoe();
    let [bare, _] = measure.measure("a", REGULAR, None).expect("shaped");
    let [spaced, _] = measure.measure("a ", REGULAR, None).expect("shaped");
    assert!(spaced > bare, "{spaced} > {bare}");
}

/// The height of `text` unwrapped.
#[cfg(windows)]
fn height(text: &str) -> Result<f32, MeasureError> {
    segoe()
        .measure(text, REGULAR, None)
        .map(|[_, height]| height)
}

#[cfg(windows)]
#[test]
fn a_lone_carriage_return_breaks_no_line() {
    assert_eq!(height("a\rb"), Ok(LINE));
}

#[cfg(windows)]
#[test]
fn a_line_tabulation_breaks_no_line() {
    assert_eq!(height("a\u{B}b"), Ok(LINE));
}

#[cfg(windows)]
#[test]
fn a_form_feed_breaks_no_line() {
    assert_eq!(height("a\u{C}b"), Ok(LINE));
}

#[cfg(windows)]
#[test]
fn a_next_line_breaks_no_line() {
    assert_eq!(height("a\u{85}b"), Ok(LINE));
}

#[cfg(windows)]
#[test]
fn a_line_separator_breaks_no_line() {
    assert_eq!(height("a\u{2028}b"), Ok(LINE));
}

#[cfg(windows)]
#[test]
fn a_paragraph_separator_breaks_no_line() {
    assert_eq!(height("a\u{2029}b"), Ok(LINE));
}

#[cfg(windows)]
#[test]
fn a_carriage_return_and_line_feed_break_once() {
    assert_eq!(height("a\r\nb"), Ok(2.0 * LINE));
}

#[cfg(windows)]
#[test]
fn a_tab_is_no_wider_than_a_space() {
    let mut measure = segoe();
    let [tab, _] = measure.measure("a\tb", REGULAR, None).expect("shaped");
    let [space, _] = measure.measure("a b", REGULAR, None).expect("shaped");
    assert!(tab <= space, "{tab} <= {space}");
}

#[cfg(windows)]
#[test]
fn a_measure_prints_no_label_and_zeroes_its_copy() {
    let marker = "MARKER-3a-label-5e1d";
    let mut measure = segoe();
    measure.measure(marker, REGULAR, None).expect("shaped");
    let printed = [format!("{measure:?}"), format!("{measure:#?}")];
    let units: Vec<u16> = marker.encode_utf16().collect();
    for text in &printed {
        assert!(!text.contains(marker) && !contains(text.as_bytes(), marker.as_bytes()));
        let numbers: Vec<u16> = text
            .split(|c: char| !c.is_ascii_digit())
            .filter_map(|number| number.parse().ok())
            .collect();
        assert!(
            !numbers.windows(units.len()).any(|run| run == units),
            "the label's UTF-16 units are printed"
        );
    }
    assert_eq!(printed[0], "Measure { room: 800, .. }");
    assert_eq!(
        measure.scratch(),
        [0; 20],
        "the copy is zeroed after the call"
    );
}
