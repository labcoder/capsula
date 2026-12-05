//! The label page's packing, shared by the shell's renderer, which rasters one picture's labels
//! into the page, and preparation, which admits a picture only when its labels all fit there.

use std::fmt;

use crate::limits::{LABEL_PAGE, MAX_PAGE_LABELS};

/// The cell a label measured at `size` logical pixels takes, `[width, height]`: rounded up to
/// whole pixels with a pixel of margin on every side; none when it can't be a page's cell.
#[must_use]
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a whole value, checked to be in range first"
)]
pub fn label_cell(size: [f32; 2]) -> Option<[u16; 2]> {
    let [width, height] = size.map(|value| {
        let value = value.ceil() + 2.0;
        (0.0..=f32::from(u16::MAX))
            .contains(&value)
            .then_some(value as u16)
    });
    Some([width?, height?])
}

/// The page's rows: cells pack left to right, and a cell that doesn't fit its row starts the
/// next one, below that row's tallest cell.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Shelf {
    at: [u16; 2],
    row: u16,
    labels: usize,
}

impl Shelf {
    /// A page with nothing on it.
    pub const EMPTY: Self = Self {
        at: [0, 0],
        row: 0,
        labels: 0,
    };

    /// Where a cell of `size` goes, or none past [`MAX_PAGE_LABELS`] cells or when the page
    /// can't take it; a refusal moves nothing.
    pub fn place(&mut self, [width, height]: [u16; 2]) -> Option<[u16; 2]> {
        let (at, row) = if width <= LABEL_PAGE[0].saturating_sub(self.at[0]) {
            (self.at, self.row)
        } else {
            ([0, self.at[1].saturating_add(self.row)], 0)
        };
        if self.labels >= MAX_PAGE_LABELS
            || width > LABEL_PAGE[0]
            || height > LABEL_PAGE[1].saturating_sub(at[1])
        {
            return None;
        }
        self.at = [at[0] + width, at[1]];
        self.row = row.max(height);
        self.labels += 1;
        Some(at)
    }
}

/// Where cells sit tells a label's size: the count only.
impl fmt::Debug for Shelf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shelf")
            .field("labels", &self.labels)
            .finish_non_exhaustive()
    }
}

impl Default for Shelf {
    fn default() -> Self {
        Self::EMPTY
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_rounds_up_and_adds_its_margin() {
        assert_eq!(label_cell([0.0, 0.0]), Some([2, 2]));
        assert_eq!(label_cell([10.2, 19.0]), Some([13, 21]));
        assert_eq!(label_cell([2046.0, 318.0]), Some([2048, 320]));
        assert_eq!(label_cell([f32::NAN, 1.0]), None);
        assert_eq!(label_cell([1.0, f32::INFINITY]), None);
        assert_eq!(label_cell([-3.5, 1.0]), None);
        assert_eq!(label_cell([65_534.0, 1.0]), None);
    }

    #[test]
    fn debug_prints_the_count_not_where_cells_sit() {
        let mut shelf = Shelf::EMPTY;
        assert_eq!(shelf.place([1234, 56]), Some([0, 0]));
        assert_eq!(format!("{shelf:?}"), "Shelf { labels: 1, .. }");
    }

    #[test]
    fn a_row_takes_the_page_width_exactly_and_a_pixel_more_starts_the_next() {
        let mut shelf = Shelf::EMPTY;
        assert_eq!(shelf.place([1024, 10]), Some([0, 0]));
        assert_eq!(shelf.place([1024, 20]), Some([1024, 0]));
        assert_eq!(
            shelf.place([1, 5]),
            Some([0, 20]),
            "below the row's tallest cell"
        );
        assert_eq!(shelf.place([2048, 5]), Some([0, 25]));
    }

    #[test]
    fn the_page_takes_its_last_row_exactly_and_refuses_one_past_it_moving_nothing() {
        let mut shelf = Shelf::EMPTY;
        assert_eq!(shelf.place([2048, 300]), Some([0, 0]));
        assert_eq!(shelf.place([10, 21]), None, "a pixel past the bottom");
        assert_eq!(shelf.place([2049, 1]), None, "wider than the page");
        assert_eq!(
            shelf.place([10, 20]),
            Some([0, 300]),
            "the refusals moved nothing"
        );
        assert_eq!(shelf.place([2, 2]), Some([10, 300]));
        assert_eq!(shelf.place([2048, 1]), None, "nothing below the last row");
    }

    #[test]
    fn many_tiny_cells_stop_at_the_reservation_while_the_page_has_room() {
        let mut shelf = Shelf::EMPTY;
        let placed: Vec<_> = (0..MAX_PAGE_LABELS).map(|_| shelf.place([2, 2])).collect();
        assert!(placed.iter().all(Option::is_some));
        assert_eq!(
            placed.last(),
            Some(&Some([2046, 6])),
            "four full rows of 1,024"
        );
        assert_eq!(shelf.place([2, 2]), None, "one past the reservation");
    }
}
