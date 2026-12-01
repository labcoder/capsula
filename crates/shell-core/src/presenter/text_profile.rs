//! The fixed-corpus startup sample of the drawing font: the weights, sizes and text it measures,
//! the floors and the padding that turn the measures into the profile the pair sends. The shaping
//! is the shell's, behind [`Shaper`].

use std::time::Instant;

use kumochi_protocol::message::TextMetricsV1;

const PROBES: [&[&str]; 3] = [
    &["中", "カ", "한", "Ｗ"],
    &["Ω", "Ж", "م", "‰", "⸺"],
    &["‱", "⸻", "🚀", "👍"],
];

/// A weight the profile is sampled at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weight {
    Normal,
    Bold,
}

/// The drawing font as a shaper measures it, in pixels.
pub trait Shaper {
    /// The font resolved at one weight.
    type Font;

    /// The drawing font at `weight`; none when it doesn't resolve.
    fn font(&mut self, weight: Weight) -> Option<Self::Font>;

    /// The font's ascent and descent at `size`, added.
    fn line(&mut self, font: &Self::Font, size: f32) -> f32;

    /// The width of `text` shaped as one line at `size`, and that line's ascent and descent,
    /// added; none when it doesn't shape, shapes to no glyph or misses one. A non-finite or
    /// non-positive line, width or height ends the sample with none.
    fn shape(&mut self, font: &Self::Font, text: &str, size: f32) -> Option<(f32, f32)>;
}

/// Measures the corpus with `shaper` and pads it into a profile; none past `deadline`, on a
/// measure that fails, or for a profile that isn't valid.
pub fn sample(shaper: &mut impl Shaper, deadline: Instant) -> Option<TextMetricsV1> {
    let mut advances = [0.0_f32; 95];
    let mut line_em = 0.0_f32;
    let mut ranges = [0.0_f32; 3];
    let base = kumochi_scene::theme::Theme::default().font_size;
    for weight in [Weight::Normal, Weight::Bold] {
        if Instant::now() >= deadline {
            return None;
        }
        let font = shaper.font(weight)?;
        for size in [base, base - 2.0, base * 0.8] {
            let line = shaper.line(&font, size);
            let height = line / size;
            if !height.is_finite() || height <= 0.0 {
                return None;
            }
            line_em = line_em.max(height);
            let mut width = |text: &str| {
                if Instant::now() >= deadline {
                    return None;
                }
                let (width, height) = shaper.shape(&font, text, size)?;
                let width = width / size;
                if !width.is_finite() || width <= 0.0 {
                    return None;
                }
                let height = height / size;
                if !height.is_finite() || height <= 0.0 {
                    return None;
                }
                line_em = line_em.max(height);
                Some(width)
            };
            for (byte, widest) in (b' '..=b'~').zip(&mut advances) {
                let repeated = [byte; 4];
                let text = std::str::from_utf8(&repeated).ok()?;
                *widest = widest.max(width(text.get(..1)?)?).max(width(text)? / 4.0);
            }
            for (samples, widest) in PROBES.into_iter().zip(&mut ranges) {
                for text in samples {
                    *widest = widest.max(width(text)?);
                }
            }
        }
    }
    let mut profile = TextMetricsV1 {
        advances: [0; 95],
        line_height: padded(line_em, 4096)?,
        range_maxima: [1024, 1536, 2048],
    };
    for (value, measured) in profile.advances.iter_mut().zip(advances) {
        *value = padded(measured, 8192)?;
    }
    for (floor, measured) in profile.range_maxima.iter_mut().zip(ranges) {
        *floor = (*floor).max(padded(measured, 8192)?);
    }
    (Instant::now() < deadline && profile.valid()).then_some(profile)
}

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the rounded value is checked against a u16 range before conversion"
)]
fn padded(em: f32, max: u16) -> Option<u16> {
    let units = (f64::from(em) * 1024.0 * 1.10).ceil();
    if !(1.0..=f64::from(max)).contains(&units) {
        return None;
    }
    Some(units as u16)
}

#[cfg(test)]
#[path = "text_profile_tests.rs"]
mod tests;
