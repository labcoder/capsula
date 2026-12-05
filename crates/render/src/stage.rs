//! The stage side: what a stage thread holds and reads. A [`BuildInput`] batch is the only way
//! geometry reaches it. `cargo xtask check-core` lints these files for paths to the scene,
//! the presenter or the rest of the crate; it reads spellings, so it is a lint, not a proof.

mod event;
mod frame;
mod gpu;
mod input;
mod label;
mod mesh;
mod platform;
mod show;
mod thread;

use std::fmt;

pub use event::{
    BatchLease, Event, EventSink, FrameLease, HostEnd, HostFailure, HostId, Open, OpenFailure,
    Opened, Report, RequestId, Stack, SubmissionId, Tick,
};
pub(crate) use event::{Control, Inbox, Submission, fresh, queues};
pub use frame::{FrameBuf, Picture, Record, Swap};
#[cfg(all(test, windows))]
pub(crate) use gpu::shader_device;
pub use gpu::{Built, Drawn, Gpu, GpuFailure, Page, Released, Surface, Target, View};
pub use input::{Align, BuildInput, Object, Part, Shape, Span};
#[cfg(any(windows, test))]
pub(crate) use label::colour_glyphs;
pub(crate) use label::extent;
pub use label::{Label, Placed, Sheet};
#[cfg(test)]
pub(crate) use mesh::earliest;
pub use mesh::{Mesh, Piece, Vertex};
#[cfg(test)]
pub(crate) use platform::Timer;
pub(crate) use platform::{Raster, Shaper, Signal, Weight};
#[cfg(all(test, windows))]
pub(crate) use platform::{
    Visual, Window, Woke, dispatch, join, leave, probe, read_source, refresh, wait,
};
#[cfg(test)]
pub(crate) use show::Geometry;
pub use show::Outcome;
pub(crate) use show::Show;
pub(crate) use thread::run;
#[cfg(all(test, windows))]
pub(crate) use thread::{HOOK, Step, TRACE, count};
#[cfg(test)]
pub(crate) use thread::{Stage, Turn};

/// One staged view's geometry, numbered by the stager that staged it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeometryId(pub(crate) u64);

/// Where a view's copy stopped: the first primitive a batch didn't take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// The object's index in its geometry's sorted objects.
    pub object: u32,
    /// The primitive's index in that object.
    pub prim: u32,
}

impl Cursor {
    /// A view's first primitive.
    pub const START: Self = Self { object: 0, prim: 0 };
}

/// A resolved colour: packed RGB and its own opacity.
#[derive(Clone, Copy, PartialEq)]
pub struct Color {
    /// Packed `0xRRGGBB`.
    pub rgb: u32,
    /// Opacity before the object's.
    pub opacity: f32,
}

/// Drawing colours are content: only that there is one.
impl fmt::Debug for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Color(..)")
    }
}

/// Why a picture can't be drawn: a fixed kind with no content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    /// The cache isn't this renderer's, or belongs to another view than the frame's.
    #[error("a drawing's render cache belongs to another view")]
    Stale,
    /// The geometry doesn't fit its reserved buffers, or lyon refused it.
    #[error("a drawing's geometry doesn't fit its reserved buffers")]
    Build,
    /// A batch isn't the next part of the geometry the mesh is building, or a copy names a
    /// cursor no copy returned or a view its batch already holds.
    #[error("a drawing's batch arrived out of order")]
    Order,
    /// The geometry's upload passed the GPU budget. The upload took its last part, so a later frame
    /// builds it only from its first primitive again.
    #[error("a drawing's geometry passes the GPU budget")]
    Budget,
    /// The geometry has more labels than its sheet reserves, a label the page can't hold, or a
    /// page that couldn't be read for its upload. Labels are shaped at their logical size, so a
    /// later pose fails the same way.
    #[error("a drawing's labels don't fit its sheet")]
    Label,
}

/// Appends `value` while `buffer` holds fewer than `cap`, so a reserved buffer never grows.
fn push<T>(buffer: &mut Vec<T>, cap: usize, value: T) -> Result<(), Failure> {
    if buffer.len() >= cap {
        return Err(Failure::Build);
    }
    buffer.push(value);
    Ok(())
}

/// A buffer position as the `u32` the stage side stores.
pub(crate) fn index(value: usize) -> Result<u32, Failure> {
    u32::try_from(value).map_err(|_| Failure::Build)
}

/// Copies `text` into `text16` as the measure and the label raster lay it out. DirectWrite
/// breaks a line at CR, VT, FF, NEL, U+2028 and U+2029 where the brain and GPUI break only at
/// `\n`, and takes a tab to its next stop, past the brain's charge, so each is a space here.
/// `text16` is cleared and grown while empty, never mid-copy, so no unzeroed label is freed: a
/// byte of UTF-8 is at most one UTF-16 unit. The caller zeroes it after use.
pub(crate) fn units(text: &str, text16: &mut Vec<u16>) {
    text16.clear();
    text16.reserve(text.len());
    text16.extend(text.encode_utf16().map(|unit| match unit {
        0x09 | 0x0B | 0x0C | 0x0D | 0x85 | 0x2028 | 0x2029 => 0x20,
        unit => unit,
    }));
}
