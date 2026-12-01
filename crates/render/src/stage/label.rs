//! The label sheet: where each label of one geometry sits on the one label page. Cells pack in
//! rows, left to right, starting a row below when a cell doesn't fit the one it is on. The mesh's
//! results drive the sheet: a part reaches it only after the mesh took that part, so it numbers
//! primitives as the mesh does and never answers `Order` itself.

use std::fmt;

use super::{BuildInput, Color, Failure, GeometryId, Part, Shape};
use crate::limits::{MAX_LABELS, PAGE};

/// What drawing a label takes besides its cell.
#[derive(Clone, Copy, PartialEq)]
pub struct Label {
    /// The row of its first line's baseline, counted from the cell's top.
    pub baseline: u16,
    /// Where the leftmost ink, at the first line's baseline, sits in primitive space, unrounded:
    /// the shape's origin moved by its alignment in the wrapping width and down by its ascent. A
    /// consumer rounds this and subtracts `baseline` to find where the cell's top goes.
    pub anchor: [f32; 2],
    /// Its colour. The RGB is rastered in at full alpha; the opacity is the consumer's to apply.
    pub color: Color,
    /// Whether a record's colour override recolours it: false for a label with colour glyphs.
    pub recolour: bool,
}

/// Where a label goes and its colour are drawing content: nothing.
impl fmt::Debug for Label {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Label")
    }
}

/// One label's cell on the page and what drawing it takes.
#[derive(Clone, Copy, PartialEq)]
pub struct Placed {
    /// The mesh's number for its primitive, counted across every shape of the geometry.
    pub prim: u32,
    /// Its cell on the page, `[x, y, width, height]`, a pixel of margin on every side included.
    pub cell: [u16; 4],
    /// What drawing it takes.
    pub label: Label,
}

/// Where a label goes is drawing content: nothing.
impl fmt::Debug for Placed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Placed")
    }
}

/// A placement with nothing in it, written over each one a wipe forgets.
const WIPED: Placed = Placed {
    prim: 0,
    cell: [0; 4],
    label: Label {
        baseline: 0,
        anchor: [0.0; 2],
        color: Color {
            rgb: 0,
            opacity: 0.0,
        },
        recolour: false,
    },
};

/// Whether `text` holds a character a font draws in its own colours, which a colour override
/// would flatten: Unicode's `Emoji_Presentation` ranges outside the U+1F000 block, the
/// Miscellaneous Symbols and Dingbats blocks, that block, and the emoji presentation selector.
/// Symbols in those blocks that a font draws in one colour are flagged too, so an override
/// misses them.
#[cfg(any(windows, test))]
pub(crate) fn colour_glyphs(text: &str) -> bool {
    text.chars().any(|character| {
        matches!(
            u32::from(character),
            0x231A..=0x231B
                | 0x23E9..=0x23EC
                | 0x23F0
                | 0x23F3
                | 0x25FD..=0x25FE
                | 0x2600..=0x27BF
                | 0x2B1B..=0x2B1C
                | 0x2B50
                | 0x2B55
                | 0xFE0F
                | 0x1_F000..=0x1_FAFF
        )
    })
}

/// The page's part `placed` covers, `[width, height]` from its top left.
pub(crate) fn extent(placed: &[Placed]) -> [u16; 2] {
    placed.iter().fold([0, 0], |[width, height], label| {
        let [x, y, w, h] = label.cell;
        [
            width.max(x.saturating_add(w)),
            height.max(y.saturating_add(h)),
        ]
    })
}

/// Rows on the page: the next cell's corner and the height of the row it is on.
#[derive(Clone, Copy)]
struct Packer {
    at: [u16; 2],
    row: u16,
}

impl Packer {
    const EMPTY: Self = Self { at: [0, 0], row: 0 };

    /// Where a cell of `size` goes, or none when the page can't take it; a refusal moves nothing.
    fn place(&mut self, [width, height]: [u16; 2]) -> Option<[u16; 2]> {
        let (at, row) = if width <= PAGE[0].saturating_sub(self.at[0]) {
            (self.at, self.row)
        } else {
            ([0, self.at[1].saturating_add(self.row)], 0)
        };
        if width > PAGE[0] || height > PAGE[1].saturating_sub(at[1]) {
            return None;
        }
        self.at = [at[0] + width, at[1]];
        self.row = row.max(height);
        Some(at)
    }
}

/// One geometry's labels on the page, in a list reserved once and reused for the next geometry.
pub struct Sheet {
    placed: Vec<Placed>,
    packer: Packer,
    /// The mesh's number for the next shape of the geometry being built.
    next_prim: u32,
    /// The geometry being built.
    building: Option<GeometryId>,
    /// The geometry its last finished build holds.
    built: Option<GeometryId>,
}

impl Sheet {
    /// Bytes its list reserves, boxed; the page is `limits::PAGE_BYTES`.
    pub const BYTES: usize = size_of::<Self>() + MAX_LABELS * size_of::<Placed>();

    /// Reserves the list at its cap.
    pub fn new() -> Self {
        Self {
            placed: Vec::with_capacity(MAX_LABELS),
            packer: Packer::EMPTY,
            next_prim: 0,
            building: None,
            built: None,
        }
    }

    /// Starts placing the geometry `id`'s labels in place of whatever this sheet held.
    pub fn begin(&mut self, id: GeometryId) {
        self.placed.clear();
        self.packer = Packer::EMPTY;
        self.next_prim = 0;
        self.building = Some(id);
        self.built = None;
    }

    /// Numbers the shapes of `part`, which the mesh has just taken, as the mesh does, and hands
    /// `label` each text with its number to place. The batch isn't wiped here.
    ///
    /// # Errors
    /// The first failure `label` answers, and [`Failure::Build`] for an object whose shapes the
    /// batch doesn't hold, which a part the mesh took can't be. The caller then cancels the
    /// build, the mesh's with it.
    pub fn extend(
        &mut self,
        input: &BuildInput,
        part: Part<'_>,
        mut label: impl FnMut(&mut Self, u32, Shape) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        for object in part.objects {
            for shape in input.shapes(object).ok_or(Failure::Build)? {
                let prim = self.next_prim;
                self.next_prim = prim.checked_add(1).ok_or(Failure::Build)?;
                if matches!(shape, Shape::Text { .. }) {
                    label(self, prim, *shape)?;
                }
            }
        }
        Ok(())
    }

    /// Places primitive `prim`'s label in a cell of `size`, its margin included, and answers the
    /// cell's corner.
    ///
    /// # Errors
    /// [`Failure::Label`] past [`MAX_LABELS`] labels or for a cell the page can't take; nothing
    /// is placed.
    pub fn place(&mut self, prim: u32, size: [u16; 2], label: Label) -> Result<[u16; 2], Failure> {
        if self.placed.len() >= MAX_LABELS {
            return Err(Failure::Label);
        }
        let at = self.packer.place(size).ok_or(Failure::Label)?;
        self.placed.push(Placed {
            prim,
            cell: [at[0], at[1], size[0], size[1]],
            label,
        });
        Ok(at)
    }

    /// Ends the build with the mesh's; it can't fail. Its labels stay until the next `begin`.
    pub fn finish(&mut self) {
        if let Some(id) = self.building.take() {
            self.built = Some(id);
        }
    }

    /// The geometry its last finished build holds; none before one finishes and from the next
    /// `begin` on.
    pub fn geometry(&self) -> Option<GeometryId> {
        self.built
    }

    /// Drops the build in progress and the labels it placed, so a failed or cut geometry keeps
    /// none. A finished build stays.
    pub fn cancel(&mut self) {
        if self.building.take().is_some() {
            self.placed.clear();
            self.packer = Packer::EMPTY;
        }
    }

    /// Overwrites every placement and forgets the build, finished or not, so nothing of a
    /// geometry's labels stays once it is uploaded, cut or replaced.
    pub fn wipe(&mut self) {
        self.placed.fill(WIPED);
        self.placed.clear();
        self.packer = Packer::EMPTY;
        self.built = None;
    }

    /// Every label placed, in primitive order.
    pub fn placed(&self) -> &[Placed] {
        &self.placed
    }

    /// The bytes its list really reserves.
    #[cfg(test)]
    pub(crate) fn reserved(&self) -> usize {
        size_of::<Self>() + self.placed.capacity() * size_of::<Placed>()
    }
}

impl Default for Sheet {
    fn default() -> Self {
        Self::new()
    }
}

/// Counts only: where labels go is the drawing's.
impl fmt::Debug for Sheet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sheet")
            .field("placed", &self.placed.len())
            .finish_non_exhaustive()
    }
}
