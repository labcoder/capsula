//! Kumochi's drawing renderer: what a stage thread draws from. The owner side stages
//! a view's shared sources in a [`RenderCache`], copies them into a [`BuildInput`] and writes
//! each frame into a [`FrameBuf`]. The stage side builds a [`Mesh`] from that copy once per
//! geometry. Nothing on the stage side can name a scene type, so the copy and the records are
//! all that cross (docs/development/render.md).

mod cache;
#[cfg(any(test, feature = "test-support"))]
pub mod fixture;
mod handle;
mod input;
pub mod limits;
mod measure;
mod painter;
mod record;
mod stage;

pub use cache::{RenderCache, Stager};
pub use handle::{Answer, Exit, Refusal, Refused, Renderer, Shutdown};
pub use measure::Measure;
pub use painter::{Painter, Pass, Taken};
pub use record::record;
pub use stage::{
    Align, BatchLease, BuildInput, Built, Color, Cursor, Drawn, Event, EventSink, Failure,
    FrameBuf, FrameLease, GeometryId, Gpu, GpuFailure, HostEnd, HostFailure, HostId, Label, Mesh,
    Object, Open, OpenFailure, Opened, Outcome, Page, Part, Picture, Piece, Placed, Record,
    Released, Report, RequestId, Shape, Sheet, Span, Stack, SubmissionId, Surface, Swap, Target,
    Tick, Vertex, View,
};

#[cfg(test)]
mod tests;
