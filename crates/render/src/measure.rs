//! The preparation worker's text measure on DirectWrite, with the GPUI measure's bounds and
//! refusals (docs/development/render.md).

use std::fmt;

use kumochi_scene::{
    display::{MeasureError, TextMeasure, TextStyle},
    limits::MAX_COORD,
    limits::MAX_TEXT_CHARS,
};
use kumochi_shell_core::presenter::text_profile;

use crate::stage::{Shaper, Weight};

/// Measures labels with DirectWrite on the thread that made it. A label is user content: its
/// UTF-16 copy is zeroed after each call, and `Debug` prints only the copy's room.
pub struct Measure {
    shaper: Shaper,
    text16: Vec<u16>,
}

impl Measure {
    /// A measure on `family`.
    ///
    /// # Errors
    ///
    /// `MeasureError` when the system has no family of that name, or no DirectWrite.
    pub fn new(family: &str) -> Result<Self, MeasureError> {
        Ok(Self {
            shaper: Shaper::new(family).ok_or(MeasureError)?,
            text16: Vec::with_capacity(2 * MAX_TEXT_CHARS),
        })
    }

    /// The UTF-16 copy as the last call left it.
    #[cfg(all(test, windows))]
    pub(crate) fn scratch(&self) -> &[u16] {
        &self.text16
    }
}

impl TextMeasure for Measure {
    fn measure(
        &mut self,
        text: &str,
        style: TextStyle,
        max_width: Option<f32>,
    ) -> Result<[f32; 2], MeasureError> {
        let bounded = |value: f32| value.is_finite() && value > 0.0 && value <= MAX_COORD;
        if !bounded(style.size) || max_width.is_some_and(|width| !bounded(width)) {
            return Err(MeasureError);
        }
        let weight = if style.bold {
            Weight::Bold
        } else {
            Weight::Regular
        };
        self.text16.clear();
        // Grown while empty, never mid-copy, so no unzeroed label is freed: a byte of UTF-8 is at
        // most one UTF-16 unit.
        self.text16.reserve(text.len());
        // DirectWrite breaks a line at these where the brain and GPUI break only at `\n`, and
        // takes a tab to its next stop, past the brain's charge: each is measured as a space.
        self.text16
            .extend(text.encode_utf16().map(|unit| match unit {
                0x09 | 0x0B | 0x0C | 0x0D | 0x85 | 0x2028 | 0x2029 => 0x20,
                unit => unit,
            }));
        let measured = self
            .shaper
            .measure(&self.text16, style.size, weight, max_width);
        self.text16.fill(0);
        measured
            .filter(|size| size.iter().all(|value| (0.0..=MAX_COORD).contains(value)))
            .ok_or(MeasureError)
    }
}

/// The text profile's shaper: the measure itself, in the family it was made on, missing a glyph
/// wherever the system's fallback maps no font.
impl text_profile::Shaper for Measure {
    type Font = text_profile::Weight;

    /// The weight: the family was found when the measure was made.
    fn font(&mut self, weight: text_profile::Weight) -> Option<Self::Font> {
        Some(weight)
    }

    fn line(&mut self, weight: &Self::Font, size: f32) -> f32 {
        self.shaper.line(face(*weight), size)
    }

    /// The measure's size of `text` unwrapped, once every character has a font.
    fn shape(&mut self, weight: &Self::Font, text: &str, size: f32) -> Option<(f32, f32)> {
        self.text16.clear();
        self.text16.reserve(text.len());
        self.text16.extend(text.encode_utf16());
        let covered = self.shaper.covers(&self.text16, face(*weight));
        self.text16.fill(0);
        let style = TextStyle {
            size,
            bold: *weight == text_profile::Weight::Bold,
        };
        let [width, height] = covered
            .then(|| TextMeasure::measure(self, text, style, None).ok())
            .flatten()?;
        Some((width, height))
    }
}

/// The profile's weight as the shaper's.
fn face(weight: text_profile::Weight) -> Weight {
    match weight {
        text_profile::Weight::Normal => Weight::Regular,
        text_profile::Weight::Bold => Weight::Bold,
    }
}

impl fmt::Debug for Measure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Measure")
            .field("room", &self.text16.capacity())
            .finish_non_exhaustive()
    }
}
