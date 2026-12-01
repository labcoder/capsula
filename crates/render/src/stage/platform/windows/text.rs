//! DirectWrite's layout of one label, for the measure and the label raster: a family checked to
//! exist, its line height, and a text format per weight at the last size asked. A layout keeps
//! the label's text, so the measure lets every one go before it answers, and `shaped`'s caller
//! lets the one it keeps go once it has drawn it.

use windows::{
    Win32::Graphics::DirectWrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_METRICS, DWRITE_FONT_STRETCH_NORMAL,
        DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD,
        DWRITE_FONT_WEIGHT_NORMAL, DWRITE_LINE_SPACING_METHOD_UNIFORM,
        DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TRIMMING,
        DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_EMERGENCY_BREAK,
        DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteFactory2,
        IDWriteFontCollection, IDWriteFontFamily, IDWriteTextAnalysisSource, IDWriteTextFormat,
        IDWriteTextLayout,
    },
    core::{BOOL, Interface, PCWSTR, w},
};

use super::source::Source;
use crate::limits::{LABEL_HEIGHT, LABEL_LINE, LABEL_WIDTH};
use crate::stage::{Align, Weight};

/// The one locale every format and text source names.
pub(super) const LOCALE: PCWSTR = w!("en-us");

/// One label laid out as it was measured. The layout keeps the label's text.
pub(crate) struct Shaped {
    /// Wrapped where the measure wraps, in a box as wide as the wrap or, unwrapped, as the text,
    /// aligned in it, each line spaced at the face's line.
    pub(crate) layout: IDWriteTextLayout,
    /// The measure's size.
    pub(crate) size: [f32; 2],
    /// Where the leftmost ink starts in the layout's box, after alignment.
    pub(crate) left: f32,
    /// The face's ascent at this size: where each line's baseline sits below its top.
    pub(crate) ascent: f32,
}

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
        self.shaped(text, size, weight, wrap, Align::Left)
            .map(|shaped| shaped.size)
    }

    /// `text` laid out as `measure` sizes it, aligned by `align`. The unwrapped layout gives the
    /// width and is let go before the kept one is made, so only one holds the text at a time.
    /// The kept one's box is the wrap, or the text's own width when nothing wraps it, so an
    /// alignment moves lines only inside it. It spaces every line at the face's line with its
    /// baseline at the face's ascent, as the measure counts, so a line that falls back to a
    /// taller font doesn't push the next one down. Text wider than [`LABEL_WIDTH`] wraps at it,
    /// and text taller than [`LABEL_HEIGHT`] keeps the whole lines that fit, the last ending in
    /// an ellipsis. A line past [`LABEL_LINE`] is refused.
    pub(crate) fn shaped(
        &mut self,
        text: &[u16],
        size: f32,
        weight: Weight,
        wrap: Option<f32>,
        align: Align,
    ) -> Option<Shaped> {
        let at = index(weight);
        let line = self.line(weight, size);
        if !(line.is_finite() && line > 0.0 && line <= LABEL_LINE) {
            return None;
        }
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
                        LOCALE,
                    )
                };
                let format = made.ok()?;
                self.formats[at] = Some((size.to_bits(), format.clone()));
                format
            }
        };
        let unwrapped = self.laid(text, &format, None)?;
        let width = metrics(&unwrapped)?.widthIncludingTrailingWhitespace;
        let wrap = if width > LABEL_WIDTH {
            Some(wrap.map_or(LABEL_WIDTH, |wrap| wrap.min(LABEL_WIDTH)))
        } else {
            wrap
        };
        let layout = if let Some(wrap) = wrap {
            drop(unwrapped);
            self.laid(text, &format, Some(wrap))?
        } else {
            // SAFETY: a value.
            unsafe { unwrapped.SetMaxWidth(width) }.ok()?;
            unwrapped
        };
        let ascent = self.faces[at][0] * size;
        // SAFETY: plain values.
        unsafe { layout.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line, ascent) }.ok()?;
        let align = match align {
            Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
            Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
        };
        // SAFETY: a value.
        unsafe { layout.SetTextAlignment(align) }.ok()?;
        let lines = f32::from(u16::try_from(metrics(&layout)?.lineCount).ok()?);
        let kept = lines.min((LABEL_HEIGHT / line).floor()).max(1.0);
        if kept < lines {
            // SAFETY: a value.
            unsafe { layout.SetMaxHeight(kept * line) }.ok()?;
            // SAFETY: the format outlives the call.
            let sign = unsafe { self.factory.CreateEllipsisTrimmingSign(&format) }.ok()?;
            let trimming = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            // SAFETY: a record that outlives the call; the layout keeps its own sign.
            unsafe { layout.SetTrimming(&raw const trimming, &sign) }.ok()?;
        }
        let metrics = metrics(&layout)?;
        Some(Shaped {
            size: [
                wrap.map_or(width, |wrap| wrap.min(width)),
                (line * kept).min(LABEL_HEIGHT),
            ],
            left: metrics.left,
            layout,
            ascent,
        })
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

    /// One layout, wrapped at `wrap` or not at all.
    fn laid(
        &self,
        text: &[u16],
        format: &IDWriteTextFormat,
        wrap: Option<f32>,
    ) -> Option<IDWriteTextLayout> {
        // SAFETY: the text and the format outlive the call; the layout copies the text.
        let layout = unsafe {
            self.factory
                .CreateTextLayout(text, format, wrap.unwrap_or(f32::MAX), f32::MAX)
        }
        .ok()?;
        // Trimming turns off plain WRAP's breaks inside a word; this mode keeps them.
        let wrapping = if wrap.is_some() {
            DWRITE_WORD_WRAPPING_EMERGENCY_BREAK
        } else {
            DWRITE_WORD_WRAPPING_NO_WRAP
        };
        // SAFETY: a value.
        unsafe { layout.SetWordWrapping(wrapping) }.ok()?;
        Some(layout)
    }
}

#[cfg(test)]
impl Shaped {
    /// Whether the kept layout's line spacing is uniform, the spacing and baseline it holds, then
    /// its own height and its first line's baseline, as DirectWrite lays them.
    pub(crate) fn spacing(&self) -> Option<(bool, [f32; 4])> {
        use windows::Win32::Graphics::DirectWrite::DWRITE_LINE_SPACING_METHOD;
        let (mut method, mut line, mut baseline) =
            (DWRITE_LINE_SPACING_METHOD::default(), 0.0, 0.0);
        // SAFETY: three writable answers.
        unsafe {
            self.layout
                .GetLineSpacing(&raw mut method, &raw mut line, &raw mut baseline)
        }
        .ok()?;
        let metrics = metrics(&self.layout)?;
        let mut lines = vec![
            windows::Win32::Graphics::DirectWrite::DWRITE_LINE_METRICS::default();
            usize::try_from(metrics.lineCount).ok()?
        ];
        let mut count = 0;
        // SAFETY: room for every line the metrics counted, and a writable count.
        unsafe { self.layout.GetLineMetrics(Some(&mut lines), &raw mut count) }.ok()?;
        Some((
            method == DWRITE_LINE_SPACING_METHOD_UNIFORM,
            [line, baseline, metrics.height, lines.first()?.baseline],
        ))
    }
}

/// A layout's metrics.
fn metrics(layout: &IDWriteTextLayout) -> Option<DWRITE_TEXT_METRICS> {
    let mut metrics = DWRITE_TEXT_METRICS::default();
    // SAFETY: a writable record.
    unsafe { layout.GetMetrics(&raw mut metrics) }.ok()?;
    Some(metrics)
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
