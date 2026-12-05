//! Immutable prepared primitives; painters never read records or perform layout.
use crate::{
    Handle, Text,
    geom::{Affine, Rect, Vec2},
    limits::{MAX_GLOBAL_DASH_PIECES, MAX_GLOBAL_FILL_VERTICES, MAX_GLOBAL_OUTLINE_POINTS},
    record::{Align, Rgb},
};
use lyon::{
    math::point,
    path::PathEvent,
    tessellation::{
        FillGeometryBuilder, FillOptions, FillRule, FillTessellator, FillVertex, GeometryBuilder,
        GeometryBuilderError, TessellationResult, VertexId,
    },
};
use std::{
    f64::consts::{FRAC_PI_2, PI},
    fmt,
    sync::Arc,
};

mod metrics;
mod page;
mod wide;
pub use metrics::TextMetricsV1;
pub use page::{Shelf, label_cell};
pub use wide::{ProfileMeasure, WideMeasure};

/// Text shaping parameters shared with painting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextStyle {
    /// Logical-pixel font size.
    pub size: f32,
    /// Whether to use the bold face.
    pub bold: bool,
}
/// Host text shaping, supplied during preparation rather than painting.
pub trait TextMeasure {
    /// Returns width and height, wrapping at `max_width` when present.
    /// # Errors
    /// Returns `MeasureError` when the host cannot shape this text.
    fn measure(
        &mut self,
        text: &str,
        style: TextStyle,
        max_width: Option<f32>,
    ) -> Result<[f32; 2], MeasureError>;
    /// Whether it shapes labels as a renderer that rasters each picture's labels onto one label
    /// page, so preparation must check they all fit there (`LayoutState::fit_label_page`).
    fn label_page(&self) -> bool {
        false
    }
}
/// Content-free text-shaping failure; host diagnostics must not contain drawing text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("scene.TextMeasure")]
pub struct MeasureError;
/// A resolved RGB color and its independent primitive opacity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Paint {
    /// RGB channels.
    pub rgb: Rgb,
    /// Opacity before object and sampled opacity are applied.
    pub opacity: f32,
}
impl From<Rgb> for Paint {
    fn from(rgb: Rgb) -> Self {
        Self { rgb, opacity: 1.0 }
    }
}
impl Paint {
    /// Multiplies this paint's opacity without changing its RGB channels.
    #[must_use]
    pub fn faded(self, opacity: f32) -> Self {
        Self {
            opacity: self.opacity * opacity,
            ..self
        }
    }
}
/// A resolved renderer-independent primitive.
#[derive(Clone, PartialEq)]
pub enum Prim {
    /// Native rounded rectangle, without flattened path storage.
    Rect {
        /// Geometry.
        rect: Rect,
        /// Corner radius.
        radius: f32,
        /// Optional fill.
        fill: Option<Paint>,
        /// Optional border color and width.
        border: Option<(Paint, f32)>,
    },
    /// Filled polygon with immutable vertex storage.
    Fill {
        /// Polygon vertices.
        points: Arc<[Vec2]>,
        /// Fill color.
        color: Paint,
    },
    /// Stroked polyline with immutable vertex storage.
    Line {
        /// Polyline vertices.
        points: Arc<[Vec2]>,
        /// Whether the last vertex connects to the first.
        closed: bool,
        /// Stroke color.
        color: Paint,
        /// Stroke width.
        width: f32,
        /// Whether to paint a dashed stroke.
        dashed: bool,
    },
    /// Text laid out using the host's matching text measurement.
    Text {
        /// Top-left of the wrapping box when `max_width` is set, otherwise of the ink.
        origin: Vec2,
        /// Display content, redacted by Debug.
        text: Text,
        /// Shaping parameters.
        style: TextStyle,
        /// Foreground color.
        color: Paint,
        /// Optional wrapping width.
        max_width: Option<f32>,
        /// Alignment within the wrapping width.
        align: Align,
    },
}
/// Prepared geometry belonging to one deterministic object identity.
#[derive(Clone, PartialEq)]
pub struct Item {
    /// Object identity.
    pub handle: Handle,
    /// Transform parent, if retained.
    pub parent: Option<Handle>,
    /// Shared geometry, never rebuilt by the painter.
    pub primitives: Arc<[Prim]>,
    /// Prepared bounds before sampled motion.
    pub bounds: Rect,
    /// Static transform inherited from detached ancestors.
    pub transform: Affine,
    /// Base opacity.
    pub opacity: f32,
}
/// Prepared object replacements for one step.
#[derive(Default, Clone, PartialEq)]
pub struct DisplayList {
    /// Items in handle order; a view's paint order follows `set.behind` links.
    pub items: Vec<Item>,
}

/// Prim-unit dash and gap of a dashed stroke, measured before the item transform, so dashes
/// scale with their object and their count never depends on pose or display.
pub const DASH: [f32; 2] = [6.0, 4.0];
/// Vertices one tessellation build may emit: a third of lyon's u16 vertex index space.
pub const BUILD_VERTEX_LIMIT: usize = 21_845;
/// Fill units of one fill: what [`tessellate_fill`] emits for it, as [`fill_units`] counts.
pub const FILL_VERTEX_LIMIT: usize = BUILD_VERTEX_LIMIT;
/// Conservative fallback outline cap; a border ring fills at most twice this many points.
pub const OUTLINE_POINT_LIMIT: usize = (BUILD_VERTEX_LIMIT - 4) / 4;
const _: () = assert!(
    3 * BUILD_VERTEX_LIMIT == 65_535,
    "a third of the u16 index space"
);

/// Paint work a prepared item asks of the painter, the same at any display, pose or reveal.
/// Sums saturate, so an overflow can only refuse.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PaintWork {
    /// Dash pieces its dashed lines paint at most.
    pub dash_pieces: usize,
    /// Fill units: [`fill_units`] per fill, and each filled rect's fallback outline points.
    pub fill_vertices: usize,
    /// Its largest single fill, against [`FILL_VERTEX_LIMIT`].
    pub largest_fill: usize,
    /// Fallback outline points of its bordered rects.
    pub outline_points: usize,
    /// Its largest single outline, against [`OUTLINE_POINT_LIMIT`].
    pub largest_outline: usize,
}
impl PaintWork {
    /// Charges every primitive once; a fill costs one lyon sweep.
    ///
    /// Every `Prim::Rect` is charged as if the painter's path fallback draws it at `scale`, the
    /// composed scale its object was charged at, because rotation and partial reveals that
    /// trigger the fallback change from frame to frame.
    pub fn of(primitives: &[Prim], scale: f32) -> Self {
        primitives
            .iter()
            .map(|primitive| Self::one(primitive, scale, FILL_VERTEX_LIMIT))
            .fold(Self::default(), |sum, work| sum + work)
    }
    /// One primitive's work, its fill counted only up to `room` units: a count past it is
    /// `room + 1`, or a rect's fallback points when those alone pass it.
    fn one(primitive: &Prim, scale: f32, room: usize) -> Self {
        match primitive {
            Prim::Line {
                points,
                closed,
                dashed: true,
                ..
            } => Self {
                dash_pieces: dash_pieces(
                    points,
                    if *closed {
                        Contour::Closed
                    } else {
                        Contour::Open
                    },
                    MAX_GLOBAL_DASH_PIECES,
                ),
                ..Self::default()
            },
            Prim::Fill { points, .. } => Self::fills(fill_units(points, room)),
            Prim::Rect {
                rect,
                radius,
                fill,
                border,
            } => {
                let points = fallback_corner_segments(*radius, scale)
                    .saturating_add(1)
                    .saturating_mul(4)
                    .saturating_add(1);
                let outline = usize::from(border.is_some()) * points;
                let body = match fill {
                    Some(_) if points <= room => {
                        let (radius, segments) = rect_corners(*rect, *radius, scale);
                        u32::try_from(segments).map_or(usize::MAX, |segments| {
                            let outline = rounded_outline(*rect, radius, segments);
                            points.max(emitted(outline, room))
                        })
                    }
                    Some(_) => points,
                    None => 0,
                };
                Self {
                    outline_points: outline,
                    largest_outline: outline,
                    ..Self::fills(body)
                }
            }
            Prim::Line { .. } | Prim::Text { .. } => Self::default(),
        }
    }
    fn fills(vertices: usize) -> Self {
        Self {
            fill_vertices: vertices,
            largest_fill: vertices,
            ..Self::default()
        }
    }
    /// The componentwise larger charge, for states that may each become the painted one.
    #[must_use]
    pub fn max(self, other: Self) -> Self {
        Self {
            dash_pieces: self.dash_pieces.max(other.dash_pieces),
            fill_vertices: self.fill_vertices.max(other.fill_vertices),
            largest_fill: self.largest_fill.max(other.largest_fill),
            outline_points: self.outline_points.max(other.outline_points),
            largest_outline: self.largest_outline.max(other.largest_outline),
        }
    }
    /// Whether every single fill and outline fits one tessellation build.
    pub fn fits_builds(self) -> bool {
        self.largest_fill <= FILL_VERTEX_LIMIT && self.largest_outline <= OUTLINE_POINT_LIMIT
    }
    /// Whether this work fits the global paint budgets and every build fits one tessellation.
    pub fn within_limits(self) -> bool {
        self.fits(Self::LIMITS)
    }
    /// The global paint budgets and the single-build limits, as one cap.
    pub const LIMITS: Self = Self {
        dash_pieces: MAX_GLOBAL_DASH_PIECES,
        fill_vertices: MAX_GLOBAL_FILL_VERTICES,
        largest_fill: FILL_VERTEX_LIMIT,
        outline_points: MAX_GLOBAL_OUTLINE_POINTS,
        largest_outline: OUTLINE_POINT_LIMIT,
    };
    /// Whether every component is at most `cap`'s.
    pub(crate) fn fits(self, cap: Self) -> bool {
        self.dash_pieces <= cap.dash_pieces
            && self.fill_vertices <= cap.fill_vertices
            && self.largest_fill <= cap.largest_fill
            && self.outline_points <= cap.outline_points
            && self.largest_outline <= cap.largest_outline
    }
    /// The work of `primitives` on top of `spent`, or `None` once the sum doesn't fit `cap`.
    /// Each fill's sweep, polygon or rect body, emits at most the room left in `cap` (or one
    /// build, if less) before it stops, and a rect whose fallback points alone pass the room
    /// isn't swept. Rects are charged at `scale`, as in [`Self::of`].
    pub(crate) fn within(primitives: &[Prim], spent: Self, cap: Self, scale: f32) -> Option<Self> {
        primitives
            .iter()
            .try_fold(Self::default(), |sum, primitive| {
                let room = cap
                    .fill_vertices
                    .checked_sub(spent.fill_vertices.saturating_add(sum.fill_vertices))?
                    .min(cap.largest_fill)
                    .min(FILL_VERTEX_LIMIT);
                let work = Self::one(primitive, scale, room);
                let sum = sum + work;
                (spent + sum).fits(cap).then_some(sum)
            })
    }
}
/// Both charges together: sums saturate and the largest single builds take the larger.
impl std::ops::Add for PaintWork {
    type Output = Self;
    fn add(self, other: Self) -> Self {
        Self {
            dash_pieces: self.dash_pieces.saturating_add(other.dash_pieces),
            fill_vertices: self.fill_vertices.saturating_add(other.fill_vertices),
            largest_fill: self.largest_fill.max(other.largest_fill),
            outline_points: self.outline_points.saturating_add(other.outline_points),
            largest_outline: self.largest_outline.max(other.largest_outline),
        }
    }
}

/// Whether a polyline's last point joins its first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contour {
    /// The ends stay apart.
    Open,
    /// A closing edge joins the last point to the first.
    Closed,
}

/// Upper bound on the dash pieces a dashed polyline paints at any flow phase and reveal: an
/// edge of length l meets at most floor(l / period) + 2 dashes. It saturates at `cap + 1`
/// without walking a dash, and a non-finite length saturates too.
pub fn dash_pieces(points: &[Vec2], contour: Contour, cap: usize) -> usize {
    edges(points, contour).fold(0, |total, (a, b)| {
        dash_bound(total, distance(*a, *b), 1, cap)
    })
}
/// Length of a polyline, with its closing edge when [`Contour::Closed`].
pub(crate) fn polyline_length(points: &[Vec2], contour: Contour) -> f64 {
    edges(points, contour).map(|(a, b)| distance(*a, *b)).sum()
}
fn edges(points: &[Vec2], contour: Contour) -> impl Iterator<Item = (&Vec2, &Vec2)> {
    let closing = points
        .last()
        .zip(points.first())
        .filter(|_| contour == Contour::Closed && points.len() > 1);
    points
        .windows(2)
        .map(|pair| (&pair[0], &pair[1]))
        .chain(closing)
}
/// `total` plus floor(length / period) + 2 per edge, saturating at `cap + 1`.
pub(crate) fn dash_bound(total: usize, length: f64, edges: usize, cap: usize) -> usize {
    whole(length / f64::from(DASH[0] + DASH[1]))
        .map_or(usize::MAX, |pieces| {
            total
                .saturating_add(pieces)
                .saturating_add(edges.saturating_mul(2))
        })
        .min(cap.saturating_add(1))
}
fn distance(a: Vec2, b: Vec2) -> f64 {
    (f64::from(b.x) - f64::from(a.x)).hypot(f64::from(b.y) - f64::from(a.y))
}
/// A float's floor as a count; `None` when it is negative, NaN or past `u32::MAX`.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "only a whole number in 0..=u32::MAX is converted"
)]
fn whole(value: f64) -> Option<usize> {
    let value = value.floor();
    (0.0..=f64::from(u32::MAX))
        .contains(&value)
        .then_some(value as usize)
}

/// Pieces per quarter turn that keep a rounded corner of this world radius within the
/// flattening tolerance: 0 without a radius, `usize::MAX` for NaN or radii no build holds.
pub fn corner_segments(world_radius: f64) -> usize {
    if world_radius.is_nan() {
        return usize::MAX;
    }
    if world_radius <= 0.0 {
        return 0;
    }
    // acos(1 − t/R) as 2·asin(√(t/2R)), which stays accurate for large radii.
    let half_angle = 2.0
        * (crate::path::TOLERANCE / (2.0 * world_radius))
            .sqrt()
            .min(1.0)
            .asin();
    whole((std::f64::consts::FRAC_PI_4 / half_angle).ceil()).map_or(usize::MAX, |n| n.max(1))
}
/// Corner pieces a `Prim::Rect` fallback is charged: its declared radius at the composed scale
/// its object was charged at, so no admitted pose needs more. The painter clamps the radius to
/// half the shorter side, which only lowers the count; charging before the clamp keeps a rect
/// squeezed by wider text from costing less.
pub fn fallback_corner_segments(radius: f32, scale: f32) -> usize {
    corner_segments(f64::from(radius) * f64::from(scale))
}
/// The radius a filled or bordered rect is drawn with, its declared radius clamped to half its
/// shorter side, and that radius's pieces per corner at the scale it was charged at.
pub fn rect_corners(rect: Rect, radius: f32, scale: f32) -> (f32, usize) {
    let radius = radius.clamp(0.0, (rect.size.x.min(rect.size.y) * 0.5).max(0.0));
    (
        radius,
        corner_segments(f64::from(radius) * f64::from(scale)),
    )
}
/// A rect's rounded outline as the renderer fills it, clockwise from the right end of the top
/// edge: four corners of `segments + 1` points each, at the radius [`rect_corners`] gives.
pub fn rounded_outline(
    rect: Rect,
    radius: f32,
    segments: u32,
) -> impl Iterator<Item = [f32; 2]> + Clone {
    let rect = [rect.origin.x, rect.origin.y, rect.size.x, rect.size.y];
    let per = usize::try_from(segments).map_or(usize::MAX, |segments| segments.saturating_add(1));
    (0..per.saturating_mul(4)).map(move |at| rounded_point(rect, radius, segments, at))
}
/// Point `at` of a rounded outline: `rect` is `[x, y, width, height]`, and `radius` and
/// `segments` are [`rect_corners`]'s.
pub fn rounded_point(rect: [f32; 4], radius: f32, segments: u32, at: usize) -> [f32; 2] {
    let [x, y, width, height] = rect;
    let near = [x + radius, y + radius];
    let far = [x + width - radius, y + height - radius];
    let per = usize::try_from(segments).map_or(usize::MAX, |segments| segments.saturating_add(1));
    let (center, start) = [
        ([far[0], near[1]], -FRAC_PI_2),
        (far, 0.0),
        ([near[0], far[1]], FRAC_PI_2),
        (near, PI),
    ][at / per];
    let step = FRAC_PI_2 / f64::from(segments.max(1));
    let angle = start + step * f64::from(u32::try_from(at % per).unwrap_or(u32::MAX));
    [
        center[0] + narrow(angle.cos()) * radius,
        center[1] + narrow(angle.sin()) * radius,
    ]
}

/// How the renderer fills a polygon or rect body: lyon's nonzero fill of `points` in order,
/// closed. Its mesh and [`fill_units`] both run it, so a fill's charge counts what it builds.
///
/// # Errors
/// What lyon's fill or `output` refuses.
pub fn tessellate_fill(
    tessellator: &mut FillTessellator,
    points: impl Iterator<Item = [f32; 2]> + Clone,
    output: &mut dyn FillGeometryBuilder,
) -> TessellationResult {
    const OPTIONS: FillOptions = FillOptions::DEFAULT.with_fill_rule(FillRule::NonZero);
    let points = points.map(|[x, y]| point(x, y));
    let first = points.clone().next();
    let last = points.clone().last();
    let lines = points.skip(1).scan(first, |from, to| {
        Some(PathEvent::Line {
            from: from.replace(to)?,
            to,
        })
    });
    let events = first
        .map(|at| PathEvent::Begin { at })
        .into_iter()
        .chain(lines)
        .chain(first.zip(last).map(|(first, last)| PathEvent::End {
            first,
            last,
            close: true,
        }));
    tessellator.tessellate(events, &OPTIONS, output)
}

/// A polygon's fill units: its points, or what [`tessellate_fill`] emits for it when that is
/// more, as vertices or half its triangles rounded up, so one unit holds a point, a vertex and
/// two triangles. It stops at `cap + 1`: more points than `cap` charge that without a sweep,
/// the sweep stops at the vertex past it, and a non-finite point or a polygon lyon refuses
/// charges it too.
pub fn fill_units(points: &[Vec2], cap: usize) -> usize {
    if points.len() > cap
        || points
            .iter()
            .any(|at| !at.x.is_finite() || !at.y.is_finite())
    {
        return cap.saturating_add(1);
    }
    points
        .len()
        .max(emitted(points.iter().map(|at| [at.x, at.y]), cap))
}

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "outline coordinates are f32"
)]
fn narrow(value: f64) -> f32 {
    value as f32
}

/// What [`tessellate_fill`] emits for finite `points`, in units, or `cap + 1` once it would
/// emit more than `cap` vertices.
fn emitted(points: impl Iterator<Item = [f32; 2]> + Clone, cap: usize) -> usize {
    let over = cap.saturating_add(1);
    let mut count = Count {
        vertices: 0,
        triangles: 0,
        cap,
    };
    if tessellate_fill(&mut FillTessellator::new(), points, &mut count).is_err() {
        return over;
    }
    count.vertices.max(count.triangles.div_ceil(2)).min(over)
}

/// Counts what a fill emits, refusing the vertex past `cap`.
struct Count {
    vertices: usize,
    triangles: usize,
    cap: usize,
}

impl GeometryBuilder for Count {
    fn add_triangle(&mut self, _: VertexId, _: VertexId, _: VertexId) {
        self.triangles = self.triangles.saturating_add(1);
    }
}

impl FillGeometryBuilder for Count {
    fn add_fill_vertex(&mut self, _: FillVertex<'_>) -> Result<VertexId, GeometryBuilderError> {
        if self.vertices >= self.cap {
            return Err(GeometryBuilderError::TooManyVertices);
        }
        let id = u32::try_from(self.vertices).map_err(|_| GeometryBuilderError::TooManyVertices)?;
        self.vertices += 1;
        Ok(VertexId(id))
    }
}

impl fmt::Debug for Prim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rect { .. } => f.write_str("Rect { .. }"),
            Self::Fill { points, .. } => f
                .debug_struct("Fill")
                .field("vertices", &points.len())
                .finish_non_exhaustive(),
            Self::Line { points, .. } => f
                .debug_struct("Line")
                .field("vertices", &points.len())
                .finish_non_exhaustive(),
            Self::Text { text, .. } => f
                .debug_struct("Text")
                .field("characters", &text.as_str().chars().count())
                .finish_non_exhaustive(),
        }
    }
}
impl fmt::Debug for DisplayList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DisplayList")
            .field("items", &self.items.len())
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Item {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Item")
            .field("handle", &self.handle)
            .field("primitives", &self.primitives.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::MAX_COMPOSED_SCALE;

    /// A cap of 512 in each budget, so the boundary fixtures below stay hand-countable whatever
    /// the global limits are.
    const CAP_512: PaintWork = PaintWork {
        dash_pieces: 512,
        fill_vertices: 512,
        outline_points: 512,
        ..PaintWork::LIMITS
    };

    /// Charges `primitives` at the largest admitted composed scale.
    fn at_64(primitives: &[Prim]) -> PaintWork {
        PaintWork::of(primitives, MAX_COMPOSED_SCALE)
    }

    fn points(points: &[[f32; 2]]) -> Arc<[Vec2]> {
        points.iter().map(|p| Vec2::new(p[0], p[1])).collect()
    }
    fn paint() -> Paint {
        crate::theme::Theme::default().fg.into()
    }
    fn rect(size: f32, radius: f32, fill: Option<Paint>, border: Option<(Paint, f32)>) -> Prim {
        Prim::Rect {
            rect: Rect {
                origin: Vec2::default(),
                size: Vec2::new(size, size),
            },
            radius,
            fill,
            border,
        }
    }
    /// The regular star polygon {n/k}: n vertices, each edge crossing 2(k − 1) others.
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        reason = "small fixture indices and bounded coordinates"
    )]
    fn star(n: usize, k: usize) -> Arc<[Vec2]> {
        (0..n)
            .map(|i| {
                let angle = std::f64::consts::TAU * ((i * k) % n) as f64 / n as f64;
                Vec2::new((1000.0 * angle.cos()) as f32, (1000.0 * angle.sin()) as f32)
            })
            .collect()
    }

    /// A convex polygon of `n` points on a circle: no crossings, so lyon emits its points.
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        reason = "small fixture indices and bounded coordinates"
    )]
    fn circle(n: usize) -> Arc<[Vec2]> {
        (0..n)
            .map(|i| {
                let angle = std::f64::consts::TAU * i as f64 / n as f64;
                Vec2::new(
                    (20_000.0 * angle.cos()) as f32,
                    (20_000.0 * angle.sin()) as f32,
                )
            })
            .collect()
    }

    #[test]
    fn dash_pieces_bound_each_edge_and_saturate_without_walking() {
        assert_eq!(dash_pieces(&[], Contour::Closed, 1_024), 0);
        assert_eq!(
            dash_pieces(&points(&[[3.0, 4.0]]), Contour::Closed, 1_024),
            0
        );
        assert_eq!(
            dash_pieces(&points(&[[0.0, 0.0], [100.0, 0.0]]), Contour::Open, 1_024),
            12
        );
        let triangle = points(&[[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]);
        assert_eq!(dash_pieces(&triangle, Contour::Open, 1_024), 4);
        assert_eq!(
            dash_pieces(&triangle, Contour::Closed, 1_024),
            6,
            "the closing edge counts"
        );
        let at_cap = points(&[[0.0, 0.0], [10_220.0, 0.0]]);
        assert_eq!(dash_pieces(&at_cap, Contour::Open, 1_024), 1_024);
        let over = points(&[[0.0, 0.0], [10_230.0, 0.0]]);
        assert_eq!(dash_pieces(&over, Contour::Open, 1_024), 1_025);
        let huge = points(&[[0.0, 0.0], [1e30, 0.0], [0.0, 0.0]]);
        assert_eq!(dash_pieces(&huge, Contour::Open, 1_024), 1_025);
        let nan = points(&[[0.0, 0.0], [f32::NAN, 0.0]]);
        assert_eq!(dash_pieces(&nan, Contour::Open, 1_024), 1_025);
    }

    #[test]
    fn corner_segments_keep_every_radius_within_tolerance() {
        assert_eq!(corner_segments(0.0), 0);
        assert_eq!(corner_segments(-5.0), 0);
        for radius in [f64::NAN, f64::INFINITY, 1e300] {
            assert_eq!(
                corner_segments(radius),
                usize::MAX,
                "unbuildable radius saturates"
            );
        }
        // Expected from ceil((π/4) / acos(1 − 0.25 / R)), computed separately.
        for (radius, expected) in [
            (0.1, 1),
            (40.0, 8),
            (51.0, 8),
            (53.0, 9),
            (512.0, 26),
            (640.0, 29),
            (10_000.0, 112),
            (20_000.0, 158),
            (1_280_000.0, 1_257),
        ] {
            let n = corner_segments(radius);
            assert_eq!(n, expected, "radius {radius}");
            let error = |pieces: usize| {
                let pieces = f64::from(u32::try_from(pieces).expect("small count"));
                radius * (1.0 - (std::f64::consts::FRAC_PI_4 / pieces).cos())
            };
            assert!(error(n) <= 0.25, "radius {radius} stays within tolerance");
            assert!(
                n == 1 || error(n - 1) > 0.25,
                "radius {radius} uses no extra piece"
            );
        }
    }

    #[test]
    fn fill_units_count_what_the_fill_emits_up_to_the_cap() {
        let square = points(&[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
        assert_eq!(fill_units(&square, 100), 4);
        let repeated = points(&[[0.0, 0.0], [1.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
        assert_eq!(
            fill_units(&repeated, 100),
            5,
            "its points, though lyon merges the repeat"
        );
        let bowtie = points(&[[0.0, 0.0], [1.0, 1.0], [1.0, 0.0], [0.0, 1.0]]);
        assert_eq!(fill_units(&bowtie, 100), 5, "4 points and the crossing");
        assert_eq!(fill_units(&star(5, 2), 100), 10, "5 points and 5 crossings");
        assert_eq!(fill_units(&star(5, 2), 7), 8, "stops one past the cap");
        let comb: Arc<[Vec2]> = (0..256_u16)
            .flat_map(|k| [[k, 0], [256 + k, 256]])
            .map(|[x, y]| Vec2::new(f32::from(x), f32::from(y)))
            .collect();
        assert_eq!(
            fill_units(&comb, 2_000),
            997,
            "the closing edge crosses 509 edges, and lyon merges the crossings that share an f32 \
             point into 997 vertices"
        );
        assert_eq!(fill_units(&points(&[[0.0, 0.0], [1.0, 1.0]]), 100), 2);
        assert_eq!(fill_units(&[], 100), 0);
        for bad in [f32::NAN, f32::INFINITY] {
            let polygon = points(&[[0.0, 0.0], [bad, 1.0], [1.0, 0.0]]);
            assert_eq!(fill_units(&polygon, 7), 8);
        }
    }

    #[test]
    fn paint_work_charges_dashes_fills_and_every_rect_as_its_fallback() {
        let segment = [[0.0, 0.0], [100.0, 0.0]];
        let dashed = at_64(&[
            Prim::Line {
                points: points(&segment),
                closed: false,
                color: paint(),
                width: 2.0,
                dashed: true,
            },
            Prim::Line {
                points: points(&segment),
                closed: false,
                color: paint(),
                width: 2.0,
                dashed: false,
            },
        ]);
        assert_eq!(
            dashed,
            PaintWork {
                dash_pieces: 12,
                ..PaintWork::default()
            }
        );
        let at_limit = at_64(&[Prim::Fill {
            points: circle(21_845),
            color: paint(),
        }]);
        assert_eq!(
            (at_limit.fill_vertices, at_limit.largest_fill),
            (21_845, 21_845)
        );
        assert!(at_limit.fits_builds(), "21,845 convex points fit one build");
        let over = at_64(&[Prim::Fill {
            points: circle(21_846),
            color: paint(),
        }]);
        assert_eq!(over.largest_fill, 21_846);
        assert!(!over.fits_builds(), "one more point exceeds one build");

        let square = at_64(&[rect(100.0, 0.0, Some(paint()), Some((paint(), 2.0)))]);
        assert_eq!(
            square,
            PaintWork {
                fill_vertices: 5,
                largest_fill: 5,
                outline_points: 5,
                largest_outline: 5,
                ..PaintWork::default()
            }
        );
        // Radius 8 at scale 64 needs 26 pieces per corner: 4 · 27 + 1 points.
        let bordered = [rect(100.0, 8.0, None, Some((paint(), 2.0)))];
        let node = at_64(&bordered);
        assert_eq!((node.outline_points, node.fill_vertices), (109, 0));
        assert_eq!(PaintWork::of(&bordered, 2.0).outline_points, 25);
        // Charged at its declared radius 8, not the 5 the painter clamps a 10-unit side to.
        assert_eq!(
            at_64(&[rect(10.0, 8.0, Some(paint()), None)]).fill_vertices,
            109
        );
        assert_eq!(
            fallback_corner_segments(f32::NAN, MAX_COMPOSED_SCALE),
            usize::MAX
        );
        let largest = Prim::Rect {
            rect: Rect {
                origin: Vec2::new(-20_000.0, -20_000.0),
                size: Vec2::new(40_000.0, 40_000.0),
            },
            radius: 20_000.0,
            fill: None,
            border: Some((paint(), 2.0)),
        };
        assert_eq!(at_64(&[largest]).largest_outline, 5_033);
        // Radii 23,510 and 23,545 need 1,363 and 1,364 pieces at scale 64.
        let outline = at_64(&[rect(50_000.0, 23_510.0, None, Some((paint(), 2.0)))]);
        assert_eq!(outline.largest_outline, 5_457);
        assert!(outline.fits_builds(), "the largest outline under the limit");
        let outline = at_64(&[rect(
            50_000.0,
            23_545.0,
            Some(paint()),
            Some((paint(), 2.0)),
        )]);
        assert_eq!(
            (outline.largest_outline, outline.largest_fill),
            (5_461, 5_461)
        );
        assert!(
            !outline.fits_builds(),
            "one more corner piece passes the outline limit"
        );
    }

    #[test]
    fn text_adds_no_tessellation_work() {
        let text = Prim::Text {
            origin: Vec2::default(),
            text: "label".to_owned().try_into().expect("bounded fixture text"),
            style: TextStyle {
                size: 12.0,
                bold: false,
            },
            color: paint(),
            max_width: None,
            align: Align::Left,
        };
        assert_eq!(at_64(&[text]), PaintWork::default());
    }

    #[test]
    fn paint_work_sums_saturate_and_limits_hold_at_each_bound() {
        let full = PaintWork {
            dash_pieces: usize::MAX,
            largest_fill: 7,
            ..PaintWork::default()
        };
        let one = PaintWork {
            dash_pieces: 1,
            fill_vertices: 2,
            largest_fill: 3,
            ..PaintWork::default()
        };
        assert_eq!(
            full + one,
            PaintWork {
                dash_pieces: usize::MAX,
                fill_vertices: 2,
                largest_fill: 7,
                ..PaintWork::default()
            }
        );
        assert_eq!(
            full.max(one),
            PaintWork {
                dash_pieces: usize::MAX,
                fill_vertices: 2,
                largest_fill: 7,
                ..PaintWork::default()
            }
        );
        let only =
            |dash_pieces, fill_vertices, outline_points, largest_fill, largest_outline| PaintWork {
                dash_pieces,
                fill_vertices,
                largest_fill,
                outline_points,
                largest_outline,
            };
        for (at, over) in [
            (
                only(MAX_GLOBAL_DASH_PIECES, 0, 0, 0, 0),
                only(MAX_GLOBAL_DASH_PIECES + 1, 0, 0, 0, 0),
            ),
            (
                only(0, MAX_GLOBAL_FILL_VERTICES, 0, 0, 0),
                only(0, MAX_GLOBAL_FILL_VERTICES + 1, 0, 0, 0),
            ),
            (
                only(0, 0, MAX_GLOBAL_OUTLINE_POINTS, 0, 0),
                only(0, 0, MAX_GLOBAL_OUTLINE_POINTS + 1, 0, 0),
            ),
            (
                only(0, 0, 0, FILL_VERTEX_LIMIT, 0),
                only(0, 0, 0, FILL_VERTEX_LIMIT + 1, 0),
            ),
            (
                only(0, 0, 0, 0, OUTLINE_POINT_LIMIT),
                only(0, 0, 0, 0, OUTLINE_POINT_LIMIT + 1),
            ),
        ] {
            assert!(at.within_limits(), "exactly at the limit fits");
            assert!(!over.within_limits(), "one over is refused");
        }
    }

    #[test]
    fn within_stops_counting_once_a_bounded_scene_passes_its_cap() {
        let spent = |fill_vertices| PaintWork {
            fill_vertices,
            ..PaintWork::default()
        };
        let exact = |fill_vertices, largest_fill| PaintWork {
            fill_vertices,
            largest_fill,
            ..PaintWork::default()
        };
        let fill = |corners: &[[f32; 2]]| Prim::Fill {
            points: points(corners),
            color: paint(),
        };
        let square = fill(&[[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]]);
        let bowtie = fill(&[[0.0, 0.0], [10.0, 10.0], [10.0, 0.0], [0.0, 10.0]]);
        let within = |prims: &[Prim], fill_vertices| {
            PaintWork::within(prims, spent(fill_vertices), CAP_512, MAX_COMPOSED_SCALE)
        };
        assert_eq!(
            within(std::slice::from_ref(&bowtie), 507),
            Some(exact(5, 5)),
            "4 points and 1 crossing reach 512 exactly"
        );
        assert_eq!(
            within(std::slice::from_ref(&bowtie), 508),
            None,
            "the crossing is one over"
        );
        assert_eq!(
            within(std::slice::from_ref(&square), 508),
            Some(exact(4, 4))
        );
        assert_eq!(
            within(std::slice::from_ref(&square), 509),
            None,
            "the points alone are one over"
        );
        assert_eq!(
            within(&[square.clone(), bowtie.clone()], 503),
            Some(exact(9, 5)),
            "fills in one item share the room left"
        );
        assert_eq!(within(&[square, bowtie], 504), None);
        let body = [rect(10.0, 0.0, Some(paint()), None)];
        assert_eq!(
            within(&body, 507),
            Some(exact(5, 5)),
            "a rect body's 5 points fit"
        );
        assert_eq!(within(&body, 508), None, "its points alone are one over");
    }

    #[test]
    fn within_checks_accumulated_dash_and_outline_work_componentwise() {
        let dash = |length| Prim::Line {
            points: points(&[[0.0, 0.0], [length, 0.0]]),
            color: paint(),
            width: 1.0,
            closed: false,
            dashed: true,
        };
        for (squares, radius, length, outlines, dashes, new_outline, accepted) in [
            (99, 0.0625, 2_100.0, 512, 512, 17, true),
            (99, 0.0625, 2_110.0, 512, 513, 17, false),
            (100, 0.015_625, 2_100.0, 513, 512, 13, false),
        ] {
            let mut previous = vec![rect(100.0, 0.0, None, Some((paint(), 2.0))); squares];
            previous.push(dash(2_980.0));
            let spent = at_64(&previous);
            let next = [
                dash(length),
                rect(100.0, radius, None, Some((paint(), 2.0))),
            ];
            let work = at_64(&next);
            let total = spent + work;
            assert_eq!(
                (total.dash_pieces, total.outline_points),
                (dashes, outlines)
            );
            assert_eq!(
                PaintWork::within(&next, spent, CAP_512, MAX_COMPOSED_SCALE),
                accepted.then_some(PaintWork {
                    dash_pieces: 212,
                    outline_points: new_outline,
                    largest_outline: new_outline,
                    ..PaintWork::default()
                })
            );
        }
    }
}
