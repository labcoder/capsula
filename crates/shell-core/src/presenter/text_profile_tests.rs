//! The sampler against a shaper of fixed measures: the exact profile it pads them into, and each
//! measure that ends the sample with none.

use std::thread;
use std::time::{Duration, Instant};

use super::*;

/// Every ASCII character half an em wide, lines of 1.3 em and shaped lines of 1.2 em, and every
/// other probe an em and a half wide. "Ж" shapes to `probe`, in ems: it shares its range with
/// good probes, so a bad measure can't hide behind the range's floor or the padding's refusal of
/// zero. `stall` sleeps past its deadline on the shape call it names.
struct Fixed {
    bold: bool,
    line: f32,
    probe: Option<(f32, f32)>,
    stall: Option<(usize, Instant)>,
    calls: usize,
}

impl Default for Fixed {
    fn default() -> Self {
        Self {
            bold: true,
            line: 1.3,
            probe: Some((1.5, 1.2)),
            stall: None,
            calls: 0,
        }
    }
}

impl Shaper for Fixed {
    type Font = ();

    fn font(&mut self, weight: Weight) -> Option<()> {
        (weight == Weight::Normal || self.bold).then_some(())
    }

    fn line(&mut self, (): &(), size: f32) -> f32 {
        self.line * size
    }

    fn shape(&mut self, (): &(), text: &str, size: f32) -> Option<(f32, f32)> {
        self.calls += 1;
        if let Some((_, deadline)) = self.stall.filter(|&(call, _)| call == self.calls) {
            let past = deadline.saturating_duration_since(Instant::now());
            thread::sleep(past + Duration::from_millis(10));
        }
        if text.is_ascii() {
            let chars = f32::from(u16::try_from(text.len()).ok()?);
            return Some((0.5 * chars * size, 1.2 * size));
        }
        let (width, height) = if text == "Ж" {
            self.probe?
        } else {
            (1.5, 1.2)
        };
        Some((width * size, height * size))
    }
}

fn later() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

#[test]
fn a_fixed_shaper_profiles_to_exact_values() {
    let profile = sample(&mut Fixed::default(), later());
    assert_eq!(
        profile,
        Some(TextMetricsV1 {
            advances: [564; 95],
            line_height: 1465,
            range_maxima: [1690, 1690, 2048],
        })
    );
}

#[test]
fn every_bad_measure_ends_the_sample() {
    let cases = [
        (
            "no bold font",
            Fixed {
                bold: false,
                ..Fixed::default()
            },
        ),
        (
            "a probe misses",
            Fixed {
                probe: None,
                ..Fixed::default()
            },
        ),
        (
            "a NaN line",
            Fixed {
                line: f32::NAN,
                ..Fixed::default()
            },
        ),
        (
            "a zero line",
            Fixed {
                line: 0.0,
                ..Fixed::default()
            },
        ),
        (
            "a zero width",
            Fixed {
                probe: Some((0.0, 1.2)),
                ..Fixed::default()
            },
        ),
        (
            "a NaN width",
            Fixed {
                probe: Some((f32::NAN, 1.2)),
                ..Fixed::default()
            },
        ),
        (
            "a zero height",
            Fixed {
                probe: Some((1.5, 0.0)),
                ..Fixed::default()
            },
        ),
        (
            "a NaN height",
            Fixed {
                probe: Some((1.5, f32::NAN)),
                ..Fixed::default()
            },
        ),
    ];
    for (case, mut shaper) in cases {
        assert_eq!(sample(&mut shaper, later()), None, "{case}");
    }
}

#[test]
fn a_deadline_mid_corpus_ends_the_sample() {
    let deadline = Instant::now() + Duration::from_millis(100);
    let mut shaper = Fixed {
        stall: Some((10, deadline)),
        ..Fixed::default()
    };
    let profile = sample(&mut shaper, deadline);
    assert_eq!(profile, None);
    assert!(shaper.calls <= 10, "{} shape calls", shaper.calls);
}
