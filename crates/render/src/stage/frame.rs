//! A frame's records: a header per picture and one record per paint item, in buffers reserved
//! once for four pictures of a full scene each, or for a stage list's five geometry slots.
//! Writing them never allocates.

use std::{fmt, time::Instant};

use kumochi_protocol::message::SceneId;

use super::{Color, Failure, GeometryId, index, push};
use crate::limits::{PICTURES, RECORDS, STAGE_RECORDS, UPLOADED};

/// One drawn range of one object, with its sampled pose.
#[derive(Clone, Copy, PartialEq)]
pub struct Record {
    /// The object's index in its geometry's sorted objects.
    pub object: u32,
    /// The first primitive this range draws.
    pub first: u32,
    /// Primitives in the range.
    pub count: u32,
    /// World transform `[a, b, c, d, e, f]`, placement included.
    pub transform: [f32; 6],
    /// World opacity.
    pub opacity: f32,
    /// Stroke reveal fraction.
    pub draw: f32,
    /// Colour override; none keeps the prepared paint.
    pub color: Option<Color>,
    /// Dash phase, in periods.
    pub flow: f32,
    /// The scale its rect fallbacks were charged at.
    pub paint_scale: f32,
}

/// The pose is the drawing's: only which range it draws.
impl fmt::Debug for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Record")
            .field("object", &self.object)
            .field("first", &self.first)
            .field("count", &self.count)
            .finish_non_exhaustive()
    }
}

/// One picture in a frame: its scene, the geometry it draws and its records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Picture {
    /// The scene it shows.
    pub scene: SceneId,
    /// The geometry its records index.
    pub geometry: GeometryId,
    /// When a frozen picture leaves though nothing else removes it; none for a live picture.
    pub hold: Option<Instant>,
    /// Its first record's place in the frame.
    pub(super) first: u32,
    count: u32,
}

/// A swap in waiting: the replaced pictures stay until the successor is drawn, or until the
/// deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Swap {
    /// The scene that takes their place.
    pub successor: SceneId,
    /// The scenes it replaces.
    pub replaced: [Option<SceneId>; PICTURES],
    /// When they leave whether or not the successor was drawn.
    pub until: Instant,
}

/// One frame's pictures and records, and the swap it waits on, reserved once.
pub struct FrameBuf {
    pictures: Vec<Picture>,
    records: Vec<Record>,
    swap: Option<Swap>,
    most: [usize; 2],
}

impl FrameBuf {
    /// Bytes one buffer reserves, boxed.
    pub const BYTES: usize =
        size_of::<Self>() + PICTURES * size_of::<Picture>() + RECORDS * size_of::<Record>();
    /// Bytes one of the stage's lists reserves.
    pub(crate) const STAGE_BYTES: usize =
        size_of::<Self>() + UPLOADED * size_of::<Picture>() + STAGE_RECORDS * size_of::<Record>();

    /// Reserves room for every picture of a frame and all their records.
    pub fn new() -> Self {
        Self::reserving(PICTURES, RECORDS)
    }

    fn reserving(pictures: usize, records: usize) -> Self {
        Self {
            pictures: Vec::with_capacity(pictures),
            records: Vec::with_capacity(records),
            swap: None,
            most: [pictures, records],
        }
    }

    /// The swap this frame waits on.
    pub(crate) fn swap(&self) -> Option<Swap> {
        self.swap
    }

    /// Names the swap this frame waits on; [`FrameBuf::clear`] forgets it.
    pub fn set_swap(&mut self, swap: Option<Swap>) {
        self.swap = swap;
    }

    /// The pictures listed so far, in the order they were written.
    pub fn pictures(&self) -> &[Picture] {
        &self.pictures
    }

    /// A listed picture's records, in paint order.
    pub fn records(&self, picture: &Picture) -> &[Record] {
        let start = usize::try_from(picture.first).unwrap_or(usize::MAX);
        let len = usize::try_from(picture.count).unwrap_or(0);
        self.records
            .get(start..start.saturating_add(len))
            .unwrap_or(&[])
    }

    /// The records of `pictures`, consecutive listed pictures, and the first one's place.
    pub(super) fn span(&self, pictures: &[Picture]) -> (u32, &[Record]) {
        let (Some(first), Some(last)) = (pictures.first(), pictures.last()) else {
            return (0, &[]);
        };
        let start = usize::try_from(first.first).unwrap_or(usize::MAX);
        let end = usize::try_from(last.first.saturating_add(last.count)).unwrap_or(0);
        (first.first, self.records.get(start..end).unwrap_or(&[]))
    }

    /// Empties the buffer for the next frame, keeping its reservations, and forgets its swap.
    pub fn clear(&mut self) {
        self.pictures.clear();
        self.records.clear();
        self.swap = None;
    }

    /// Appends a picture's records with `write`, and lists the picture under `hold` if it wrote
    /// any. On an error, nothing `write` appended stays.
    pub(crate) fn picture(
        &mut self,
        scene: SceneId,
        geometry: GeometryId,
        hold: Option<Instant>,
        write: impl FnOnce(&mut Records<'_>) -> Result<(), Failure>,
    ) -> Result<bool, Failure> {
        let start = self.records.len();
        let written = self.write_picture(scene, geometry, hold, start, write);
        if written.is_err() {
            self.records.truncate(start);
        }
        written
    }

    fn write_picture(
        &mut self,
        scene: SceneId,
        geometry: GeometryId,
        hold: Option<Instant>,
        start: usize,
        write: impl FnOnce(&mut Records<'_>) -> Result<(), Failure>,
    ) -> Result<bool, Failure> {
        let [most_pictures, most_records] = self.most;
        write(&mut Records(&mut self.records, most_records))?;
        let count = self.records.len() - start;
        if count == 0 {
            return Ok(false);
        }
        let picture = Picture {
            scene,
            geometry,
            hold,
            first: index(start)?,
            count: index(count)?,
        };
        push(&mut self.pictures, most_pictures, picture)?;
        Ok(true)
    }
}

/// The stage's lists.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the stage thread, not yet built, keeps a show per host"
    )
)]
impl FrameBuf {
    /// Reserves a stage list: a picture for each geometry slot and the records they can hold.
    pub(super) fn staged() -> Self {
        Self::reserving(UPLOADED, STAGE_RECORDS)
    }

    /// Appends `picture` of `from` with its records, after this buffer's own, under `hold`.
    ///
    /// # Errors
    /// [`Failure::Build`] past this buffer's pictures or records; it is then as it was.
    pub(super) fn carry(
        &mut self,
        from: &Self,
        picture: &Picture,
        hold: Option<Instant>,
    ) -> Result<(), Failure> {
        let [most_pictures, most_records] = self.most;
        let records = from.records(picture);
        let start = self.records.len();
        if self.pictures.len() >= most_pictures || start + records.len() > most_records {
            return Err(Failure::Build);
        }
        let carried = Picture {
            hold,
            first: index(start)?,
            ..*picture
        };
        self.records.extend_from_slice(records);
        self.pictures.push(carried);
        Ok(())
    }

    /// Keeps each picture `kept` answers for, under the hold it answers, with its records moved
    /// down so none is left between them. Whether any picture left.
    pub(super) fn retain(&mut self, mut kept: impl FnMut(&Picture) -> Option<Picture>) -> bool {
        let before = self.pictures.len();
        let mut end = 0;
        let mut placed = 0;
        for at in 0..before {
            let picture = self.pictures[at];
            let Some(stays) = kept(&picture) else {
                continue;
            };
            let start = usize::try_from(picture.first).unwrap_or(usize::MAX);
            let len = usize::try_from(picture.count).unwrap_or(0);
            self.records.copy_within(start..start + len, end);
            self.pictures[placed] = Picture {
                hold: stays.hold,
                first: u32::try_from(end).unwrap_or(u32::MAX),
                ..picture
            };
            end += len;
            placed += 1;
        }
        self.pictures.truncate(placed);
        self.records.truncate(end);
        placed < before
    }
}

impl FrameBuf {
    /// The buffers' addresses and capacities, which a write must leave as they were.
    #[cfg(test)]
    pub(crate) fn reservation(&self) -> [usize; 4] {
        [
            self.pictures.as_ptr().addr(),
            self.pictures.capacity(),
            self.records.as_ptr().addr(),
            self.records.capacity(),
        ]
    }

    /// Fills the records with copies of `record` up to `len`, as if earlier pictures held them.
    #[cfg(test)]
    pub(crate) fn fill_records(&mut self, record: Record, len: usize) {
        self.records.resize(len, record);
    }

    /// The bytes its buffers really reserve.
    #[cfg(test)]
    pub(crate) fn reserved(&self) -> usize {
        size_of::<Self>()
            + self.pictures.capacity() * size_of::<Picture>()
            + self.records.capacity() * size_of::<Record>()
    }
}

impl Default for FrameBuf {
    fn default() -> Self {
        Self::new()
    }
}

/// Counts only: records carry the drawing's poses.
impl fmt::Debug for FrameBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameBuf")
            .field("pictures", &self.pictures.len())
            .field("records", &self.records.len())
            .finish_non_exhaustive()
    }
}

/// The record list of the picture being written; it can't grow past its buffer's most.
pub(crate) struct Records<'a>(&'a mut Vec<Record>, usize);

impl Records<'_> {
    pub(crate) fn push(&mut self, record: Record) -> Result<(), Failure> {
        push(self.0, self.1, record)
    }
}
