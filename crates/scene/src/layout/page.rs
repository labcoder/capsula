//! Whether a picture's labels all fit the shell's label page, packed as its renderer packs them.

use std::sync::atomic::{AtomicBool, Ordering};

use super::{LayoutState, PrepareError};
use crate::display::{Prim, Shelf, TextMeasure, label_cell};

impl LayoutState {
    /// Measures every label of the picture this layout shows, as the shell's renderer shapes it,
    /// and places its cell on one label page in the renderer's order: objects by handle, then
    /// their primitives in order. With the renderer's own measure, it fits exactly when the
    /// renderer's sheet does.
    ///
    /// # Errors
    /// `OverLabelPage` at the first label the page can't take, `TextMeasure` for one the
    /// measure refuses, and `Cancelled` when `cancel` is set on entry or before a label is
    /// measured; one set during the last measure is the caller's to see.
    pub fn fit_label_page(
        &self,
        measure: &mut dyn TextMeasure,
        cancel: &AtomicBool,
    ) -> Result<(), PrepareError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(PrepareError::Cancelled);
        }
        let mut objects: Vec<_> = self
            .placed()
            .map(|(item, ..)| (item.handle, &item.primitives))
            .collect();
        objects.sort_unstable_by_key(|(handle, _)| *handle);
        let mut page = Shelf::EMPTY;
        for prim in objects.iter().flat_map(|(_, prims)| prims.iter()) {
            let Prim::Text {
                text,
                style,
                max_width,
                ..
            } = prim
            else {
                continue;
            };
            if cancel.load(Ordering::Relaxed) {
                return Err(PrepareError::Cancelled);
            }
            let size = measure
                .measure(text.as_str(), *style, *max_width)
                .map_err(|_| PrepareError::TextMeasure)?;
            label_cell(size)
                .and_then(|cell| page.place(cell))
                .ok_or(PrepareError::OverLabelPage)?;
        }
        Ok(())
    }
}
