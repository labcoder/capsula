//! The text profile on DirectWrite: the shared sample through the measure on the system's Segoe
//! UI, the fallback check that stands for GPUI's missing glyph, and the text source it reads.

use std::time::{Duration, Instant};

use kumochi_scene::display::{ProfileMeasure, TextMeasure, TextStyle};
use kumochi_shell_core::presenter::text_profile::{self, Shaper as _, Weight};

use crate::{Measure, limits::LABEL_HEIGHT, stage::read_source};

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

/// The brain measures with the profile this shell sends, so it must count at least as many lines
/// as DirectWrite lays out for the same label, width and style, or a label it thought fit the
/// page would be cut, or one it laid out would overlap the next. DirectWrite's measure keeps only
/// the lines that fit [`LABEL_HEIGHT`], so its count is compared as kept, and a label with more
/// lines than fit, which it certainly cuts, must measure past that in the brain too.
#[test]
fn the_brain_never_counts_fewer_lines_than_directwrite() {
    let mut measure = segoe();
    let profile = text_profile::sample(&mut measure, Instant::now() + Duration::from_secs(30))
        .expect("a profile");
    let mut brain = ProfileMeasure::new(Some(profile));
    let sentence =
        "The quick brown fox jumps over the lazy dog, then naps; WWW mmm iii 0123456789.";
    let long = sentence.repeat(5);
    let unbroken = "W".repeat(300);
    let han = "汉字的宽度和换行规则与拉丁文字不同，每个字都可以断开。".repeat(4);
    let emoji = "Emoji 🚀🎉👍 between words 🧪 and at the end 🌍".repeat(3);
    let mixed = "Ünïcödé àccents, Кириллица и Ελληνικά mixed with ASCII text".repeat(3);
    let labels = [
        sentence,
        long.as_str(),
        unbroken.as_str(),
        "first line\nsecond, a little longer\n\nfourth",
        han.as_str(),
        emoji.as_str(),
        mixed.as_str(),
    ];
    let base = kumochi_scene::theme::Theme::default().font_size;
    for (weight, bold) in [(Weight::Normal, false), (Weight::Bold, true)] {
        let font = measure.font(weight).expect("Segoe UI has both weights");
        for size in [base, base - 2.0, base * 0.8] {
            let line = measure.line(&font, size);
            let style = TextStyle { size, bold };
            let kept = (LABEL_HEIGHT / line).floor();
            let over = ["l"; 30].join("\n");
            let shell = TextMeasure::measure(&mut measure, &over, style, None)
                .expect("DirectWrite measures it");
            let ours = brain
                .measure(&over, style, None)
                .expect("the brain measures it");
            assert_eq!(
                ((shell[1] / line).round(), ours[1] > LABEL_HEIGHT),
                (kept, true),
                "thirty lines are cut to {kept} at {size} px, bold {bold}"
            );
            for width in [None, Some(40.0), Some(180.0), Some(3000.0)] {
                for label in labels {
                    let shell = TextMeasure::measure(&mut measure, label, style, width)
                        .expect("DirectWrite measures it");
                    let ours = brain
                        .measure(label, style, width)
                        .expect("the brain measures it");
                    let shell_lines = (shell[1] / line).round();
                    let our_lines =
                        (ours[1] / (f32::from(profile.line_height) / 1024.0 * size)).round();
                    let at = format!(
                        "{size} px, bold {bold}, width {width:?}, label {} chars",
                        label.chars().count()
                    );
                    assert!(
                        our_lines >= shell_lines,
                        "{our_lines} < {shell_lines} lines at {at}"
                    );
                }
            }
        }
    }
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
