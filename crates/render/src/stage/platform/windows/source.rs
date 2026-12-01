//! The text DirectWrite's fallback reads for `Shaper::covers`: a COM text source over its own
//! copy of the text.

use std::ptr::null_mut;

use windows::{
    Win32::{
        Foundation::E_POINTER,
        Graphics::DirectWrite::{
            DWRITE_READING_DIRECTION, DWRITE_READING_DIRECTION_LEFT_TO_RIGHT,
            IDWriteNumberSubstitution, IDWriteTextAnalysisSource, IDWriteTextAnalysisSource_Impl,
        },
    },
    core::{OutRef, Result},
};
use windows_core::implement;

use super::text::LOCALE;

/// The text `covers` asks the fallback about, as DirectWrite reads it. Each pointer it hands out
/// borrows its own copy, which lives as long as DirectWrite holds the source; the copy is zeroed
/// when it goes, since a caller may pass a label.
#[implement(IDWriteTextAnalysisSource)]
pub(super) struct Source(pub(super) Vec<u16>);

impl Drop for Source {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

impl IDWriteTextAnalysisSource_Impl for Source_Impl {
    fn GetTextAtPosition(
        &self,
        position: u32,
        text: *mut *mut u16,
        length: *mut u32,
    ) -> Result<()> {
        let after = usize::try_from(position)
            .ok()
            .and_then(|at| self.0.get(at..));
        answer(after.unwrap_or_default(), text, length)
    }

    fn GetTextBeforePosition(
        &self,
        position: u32,
        text: *mut *mut u16,
        length: *mut u32,
    ) -> Result<()> {
        let before = usize::try_from(position)
            .ok()
            .and_then(|at| self.0.get(..at));
        answer(before.unwrap_or_default(), text, length)
    }

    fn GetParagraphReadingDirection(&self) -> DWRITE_READING_DIRECTION {
        DWRITE_READING_DIRECTION_LEFT_TO_RIGHT
    }

    fn GetLocaleName(&self, position: u32, length: *mut u32, locale: *mut *mut u16) -> Result<()> {
        if locale.is_null() {
            return Err(E_POINTER.into());
        }
        let rest = usize::try_from(position)
            .ok()
            .and_then(|at| self.0.get(at..));
        count(rest.unwrap_or_default(), length)?;
        // SAFETY: a non-null slot DirectWrite gave; the locale is a static string.
        unsafe { locale.write(LOCALE.as_ptr().cast_mut()) };
        Ok(())
    }

    fn GetNumberSubstitution(
        &self,
        position: u32,
        length: *mut u32,
        substitution: OutRef<'_, IDWriteNumberSubstitution>,
    ) -> Result<()> {
        let rest = usize::try_from(position)
            .ok()
            .and_then(|at| self.0.get(at..));
        count(rest.unwrap_or_default(), length)?;
        substitution.write(None)
    }
}

/// Answers `text` as DirectWrite's pointer and length: a null pointer for no text.
fn answer(text: &[u16], at: *mut *mut u16, length: *mut u32) -> Result<()> {
    if at.is_null() {
        return Err(E_POINTER.into());
    }
    count(text, length)?;
    let pointer = if text.is_empty() {
        null_mut()
    } else {
        text.as_ptr().cast_mut()
    };
    // SAFETY: a non-null slot DirectWrite gave for this answer.
    unsafe { at.write(pointer) };
    Ok(())
}

/// Answers `text`'s length in DirectWrite's slot for it.
fn count(text: &[u16], length: *mut u32) -> Result<()> {
    if length.is_null() {
        return Err(E_POINTER.into());
    }
    let units = u32::try_from(text.len()).map_err(|_| E_POINTER)?;
    // SAFETY: a non-null slot DirectWrite gave for this answer.
    unsafe { length.write(units) };
    Ok(())
}

/// What DirectWrite reads from a source over `text` at `position`: the text at it and before it,
/// none for no text.
#[cfg(test)]
pub(crate) fn read_source(text: &[u16], position: u32) -> [Option<Vec<u16>>; 2] {
    let source: IDWriteTextAnalysisSource = Source(text.to_vec()).into();
    let read = |before: bool| {
        let (mut pointer, mut length) = (null_mut(), 0);
        let asked = if before {
            // SAFETY: two writable answers, read below while `source` lives.
            unsafe { source.GetTextBeforePosition(position, &raw mut pointer, &raw mut length) }
        } else {
            // SAFETY: the same.
            unsafe { source.GetTextAtPosition(position, &raw mut pointer, &raw mut length) }
        };
        asked.ok()?;
        if pointer.is_null() {
            return None;
        }
        let units = usize::try_from(length).ok()?;
        // SAFETY: `units` units at `pointer`, the source's own copy, alive while `source` is.
        Some(unsafe { std::slice::from_raw_parts(pointer, units) }.to_vec())
    };
    [read(false), read(true)]
}
