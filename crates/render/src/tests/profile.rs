//! The text profile on DirectWrite: the shared sample through the measure on the system's Segoe
//! UI, the fallback check that stands for GPUI's missing glyph, and the text source it reads.

use std::time::{Duration, Instant};

use kumochi_shell_core::presenter::text_profile::{self, Shaper as _, Weight};

use crate::{Measure, stage::read_source};

fn segoe() -> Measure {
    Measure::new("Segoe UI").expect("Windows ships Segoe UI")
}

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

#[test]
fn segoe_ui_samples_a_valid_profile_with_its_line() {
    let profile = text_profile::sample(&mut segoe(), Instant::now() + Duration::from_secs(30))
        .expect("a profile");
    // Segoe UI's ascent and descent, 2,210 and 514 over 2,048 units per em (as tests/measure.rs
    // has them), padded up by a tenth in 1/1024 em.
    let line = (f64::from(2210 + 514) / 2048.0 * 1024.0 * 1.1).ceil();
    assert_eq!(
        (profile.valid(), f64::from(profile.line_height)),
        (true, line)
    );
}

#[test]
fn a_character_no_font_maps_ends_the_shape() {
    let mut measure = segoe();
    assert!(measure.shape(&Weight::Normal, "a", 15.0).is_some());
    assert_eq!(measure.scratch(), [0; 1], "the covered copy is zeroed");
    assert_eq!(measure.shape(&Weight::Normal, "a\u{378}", 15.0), None);
    assert_eq!(measure.scratch(), [0; 2], "the uncovered copy is zeroed");
}

#[test]
fn a_fallback_character_is_shaped() {
    let mut measure = segoe();
    let alone = measure.shape(&Weight::Normal, "a", 15.0).expect("a shapes");
    let mixed = measure
        .shape(&Weight::Normal, "a中", 15.0)
        .expect("a fallback shapes");
    assert!(mixed.0 > alone.0, "{mixed:?} against {alone:?}");
}

#[test]
fn an_empty_text_is_not_covered() {
    assert_eq!(segoe().shape(&Weight::Normal, "", 15.0), None);
}

#[test]
fn a_position_past_the_text_answers_no_text() {
    let text = units("abc");
    assert_eq!(read_source(&text, 1), [Some(units("bc")), Some(units("a"))]);
    assert_eq!(read_source(&text, 3), [None, Some(units("abc"))]);
    assert_eq!(read_source(&text, 99), [None, None]);
}
