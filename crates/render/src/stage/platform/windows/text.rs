//! DirectWrite's layout of one label, for the measure: a family checked to exist, its line
//! height, and a text format per weight at the last size asked. Every layout is let go before
//! the call that made it answers, since it keeps the label's text.

use windows::{
    Win32::Graphics::DirectWrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_METRICS, DWRITE_FONT_STRETCH_NORMAL,
        DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD,
        DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP,
        DWriteCreateFactory, IDWriteFactory, IDWriteFactory2, IDWriteFontCollection,
        IDWriteFontFamily, IDWriteTextAnalysisSource, IDWriteTextFormat,
    },
    core::{BOOL, Interface, PCWSTR, w},
};

use super::source::Source;
use crate::stage::Weight;

/// One family's shaping for the measure, on this thread.
pub(crate) struct Shaper {
    factory: IDWriteFactory,
    fonts: IDWriteFontCollection,
    /// The family's name, nul-terminated.
    family: Vec<u16>,
    /// Ascent and descent in ems, per weight.
    faces: [[f32; 2]; 2],
    /// The format at the last size asked, per weight, with that size's bits.
    formats: [Option<(u32, IDWriteTextFormat)>; 2],
}

impl Shaper {
    /// A shaper for `family`; none when the system has no family of that name, since DirectWrite
    /// would otherwise substitute one without saying so.
    pub(crate) fn new(family: &str) -> Option<Self> {
        // SAFETY: takes the factory's type only.
        let factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.ok()?;
        let mut fonts = None;
        // SAFETY: a writable slot for the collection.
        unsafe { factory.GetSystemFontCollection(&raw mut fonts, false) }.ok()?;
        let fonts = fonts?;
        let family: Vec<u16> = family.encode_utf16().chain([0]).collect();
        let (mut index, mut exists) = (0, BOOL(0));
        // SAFETY: a nul-terminated name that outlives the call, and two writable answers.
        let found = unsafe {
            fonts.FindFamilyName(PCWSTR(family.as_ptr()), &raw mut index, &raw mut exists)
        };
        if found.is_err() || !exists.as_bool() {
            return None;
        }
        // SAFETY: an index the collection just answered.
        let faces = unsafe { fonts.GetFontFamily(index) }.ok()?;
        Some(Self {
            faces: [
                face(&faces, DWRITE_FONT_WEIGHT_NORMAL)?,
                face(&faces, DWRITE_FONT_WEIGHT_BOLD)?,
            ],
            factory,
            fonts,
            family,
            formats: [None, None],
        })
    }

    /// The size `text` takes at `size` logical pixels, as GPUI measures: lines of ascent plus
    /// descent, as wide as the widest line unwrapped but no wider than `wrap`, breaking within a
    /// word only when it can't fit a line.
    pub(crate) fn measure(
        &mut self,
        text: &[u16],
        size: f32,
        weight: Weight,
        wrap: Option<f32>,
    ) -> Option<[f32; 2]> {
        let at = index(weight);
        let line = self.line(weight, size);
        let format = match &self.formats[at] {
            Some((bits, format)) if *bits == size.to_bits() => format.clone(),
            _ => {
                let weight = WEIGHTS[at];
                // SAFETY: a nul-terminated family and locale that outlive the call, and the
                // collection the family was found in.
                let made = unsafe {
                    self.factory.CreateTextFormat(
                        PCWSTR(self.family.as_ptr()),
                        &self.fonts,
                        weight,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        size,
                        w!("en-us"),
                    )
                };
                let format = made.ok()?;
                self.formats[at] = Some((size.to_bits(), format.clone()));
                format
            }
        };
        let unwrapped = self.laid(text, &format, None)?;
        let lines = match wrap {
            Some(width) => self.laid(text, &format, Some(width))?.lineCount,
            None => unwrapped.lineCount,
        };
        let width = unwrapped.widthIncludingTrailingWhitespace;
        let height = line * f32::from(u16::try_from(lines).ok()?);
        (line.is_finite() && line > 0.0)
            .then(|| [wrap.map_or(width, |wrap| wrap.min(width)), height])
    }

    /// One line's height at `size` logical pixels: the face's ascent plus descent.
    pub(crate) fn line(&self, weight: Weight, size: f32) -> f32 {
        let [ascent, descent] = self.faces[index(weight)];
        ascent * size + descent * size
    }

    /// Whether the system's fallback maps a font to every character of `text` in `weight`, as
    /// GPUI's shaping finds a glyph for each; a layout would draw a missing one without saying so.
    /// An empty text has no glyph, so it isn't covered.
    pub(crate) fn covers(&self, text: &[u16], weight: Weight) -> bool {
        let Ok(length) = u32::try_from(text.len()) else {
            return false;
        };
        let Ok(factory) = self.factory.cast::<IDWriteFactory2>() else {
            return false;
        };
        // SAFETY: takes nothing.
        let Ok(fallback) = (unsafe { factory.GetSystemFontFallback() }) else {
            return false;
        };
        let source: IDWriteTextAnalysisSource = Source(text.to_vec()).into();
        let mut at = 0;
        while at < length {
            let (mut mapped, mut font, mut scale) = (0, None, 0.0);
            // SAFETY: the source holds its own copy of the text as long as DirectWrite holds the
            // source; a nul-terminated family that outlives the call, the collection it was
            // found in, and three writable answers.
            let found = unsafe {
                fallback.MapCharacters(
                    &source,
                    at,
                    length - at,
                    &self.fonts,
                    PCWSTR(self.family.as_ptr()),
                    WEIGHTS[index(weight)],
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    &raw mut mapped,
                    &raw mut font,
                    &raw mut scale,
                )
            };
            if found.is_err() || font.is_none() || mapped == 0 {
                return false;
            }
            at = at.saturating_add(mapped);
        }
        length > 0
    }

    /// One layout's metrics, wrapped at `wrap` or not at all.
    fn laid(
        &self,
        text: &[u16],
        format: &IDWriteTextFormat,
        wrap: Option<f32>,
    ) -> Option<DWRITE_TEXT_METRICS> {
        // SAFETY: the text and the format outlive the call; the layout copies the text.
        let layout = unsafe {
            self.factory
                .CreateTextLayout(text, format, wrap.unwrap_or(f32::MAX), f32::MAX)
        }
        .ok()?;
        if wrap.is_none() {
            // SAFETY: a value; a wrapped layout keeps the default, which breaks a word that
            // can't fit a line.
            unsafe { layout.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP) }.ok()?;
        }
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: a writable record.
        unsafe { layout.GetMetrics(&raw mut metrics) }.ok()?;
        Some(metrics)
    }
}

/// DirectWrite's weight for each of ours, in `index` order.
const WEIGHTS: [DWRITE_FONT_WEIGHT; 2] = [DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_BOLD];

/// Where `weight`'s face and format are kept.
fn index(weight: Weight) -> usize {
    match weight {
        Weight::Regular => 0,
        Weight::Bold => 1,
    }
}

/// The ascent and descent of `family`'s face nearest `weight`, in ems.
fn face(family: &IDWriteFontFamily, weight: DWRITE_FONT_WEIGHT) -> Option<[f32; 2]> {
    // SAFETY: plain values.
    let font = unsafe {
        family.GetFirstMatchingFont(weight, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL)
    }
    .ok()?;
    let mut metrics = DWRITE_FONT_METRICS::default();
    // SAFETY: a writable record.
    unsafe { font.GetMetrics(&raw mut metrics) };
    let em = f32::from(metrics.designUnitsPerEm);
    (em > 0.0).then(|| {
        [
            f32::from(metrics.ascent) / em,
            f32::from(metrics.descent) / em,
        ]
    })
}
