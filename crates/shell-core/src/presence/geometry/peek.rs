//! Settled placement and pointer ownership for the bare dock peek.

use kumochi_protocol::message::{DockEdge, DockPosition};

use super::{Position, along_center, rounded};
use crate::presence::line::machine::RowSpans;

/// The centered second-line link's target, in logical pixels on the card.
pub const RETRY_WIDTH: f32 = 80.0;
pub const RETRY_HEIGHT: f32 = 24.0;
pub const RETRY_TOP: f32 = 50.0;

/// A paint shape in physical pixels. The rectangle is `[x, y, width, height]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoundedRect {
    pub rect: [i32; 4],
    pub radius: f64,
}

/// What a click in the proxy's hit region targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    /// The band opens the peek on hover or touch/pen tap, never the panel.
    Bar,
    /// A click in the open card or its corridor opens the panel.
    Peek,
    /// The same recovery offer must still be visible at both ends of the press.
    Retry(u64),
}

/// The hit and input source at one end of a click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Press {
    /// The shape that owns the point.
    pub hit: Hit,
    /// A touch or pen contact rather than an ordinary mouse button.
    pub touch_or_pen: bool,
}

/// What the dock requests after a matching release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    /// A contact on the bar keeps the peek open.
    BarTapped,
    /// A click on the card or corridor requests typing.
    OpenTyping,
    Retry(u64),
}

impl Press {
    /// Both ends must belong to the same target and input source.
    pub fn released_on(self, target: Option<Self>) -> Option<Click> {
        if Some(self) != target {
            return None;
        }
        match self.hit {
            Hit::Bar => self.touch_or_pen.then_some(Click::BarTapped),
            Hit::Peek => Some(Click::OpenTyping),
            Hit::Retry(id) => Some(Click::Retry(id)),
        }
    }
}

/// Which of the bare peek's shapes own input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    Rest,
    Open,
}

/// The same placement supplies the paint shapes and the hit rows. Kumo and the trail are not
/// input shapes, and the panel's window owns its own input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shapes {
    pill: RoundedRect,
    card: RoundedRect,
    kumo: [i32; 4],
    panel: RoundedRect,
    band: [i32; 4],
    corridor: [i32; 4],
}

impl Position {
    /// Place the dock's shapes in a physical work area at its current scale. Returns `None` if
    /// the inputs are invalid or the edge insets leave no room for the pill, card and panel:
    /// one place yields every shape or none.
    pub fn peek_shapes(self, area: [i32; 4], scale: f32) -> Option<Shapes> {
        let [x, y, width, height] = area;
        if width <= 0 || height <= 0 || !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        x.checked_add(width)?;
        y.checked_add(height)?;
        let end = DockPosition::MAX_PERMILLE;
        let (edge, permille) = match self {
            Self::TopLeft => (DockEdge::Top, 0),
            Self::TopCenter | Self::Center => (DockEdge::Top, end / 2),
            Self::TopRight => (DockEdge::Top, end),
            Self::MiddleLeft => (DockEdge::Left, end / 2),
            Self::MiddleRight => (DockEdge::Right, end / 2),
            Self::BottomLeft => (DockEdge::Bottom, 0),
            Self::BottomCenter => (DockEdge::Bottom, end / 2),
            Self::BottomRight => (DockEdge::Bottom, end),
            Self::Along { edge, permille } => (edge, permille),
        };
        let (span, depth, card_span, card_depth, card_inset) = match edge {
            DockEdge::Top => (width, height, 340.0, 92.0, 64.0),
            DockEdge::Bottom => (width, height, 340.0, 92.0, 30.0),
            DockEdge::Left | DockEdge::Right => (height, width, 92.0, 340.0, 30.0),
        };
        let scale = f64::from(scale);
        let px = |dp: f64| rounded(dp * scale);
        let margin = px(12.0);
        let card_inset = px(card_inset);
        if margin > (span - 1) / 2 || card_inset >= depth || margin >= depth - card_inset {
            return None;
        }
        let card_span = px(card_span).min(span - 2 * margin);
        let card_depth = px(card_depth).min(depth - card_inset - margin);
        let pill_span = px(64.0).min(span);
        let pill_depth = px(6.0);
        let pill_inset = px(5.0);
        if pill_depth == 0 {
            return None;
        }
        let panel_inset = px(24.0);
        let panel_height = px(600.0).min(height - px(48.0));
        let (panel_span, panel_depth) = match edge {
            DockEdge::Top | DockEdge::Bottom => (px(520.0), panel_height),
            DockEdge::Left | DockEdge::Right => (panel_height, px(520.0)),
        };
        let panel_span = panel_span.min(span - 2 * margin);
        let panel_depth = panel_depth.min(depth - panel_inset - margin);
        if panel_span <= 0 || panel_depth <= 0 {
            return None;
        }

        let center = along_center(span, scale, permille);
        let start = |size: i32, margin| (center - size / 2).clamp(margin, span - size - margin);
        let band_span = px(96.0).min(span);
        let band_start = start(band_span, 0);
        let rect = |[along, inward, span, depth]: [i32; 4]| match edge {
            DockEdge::Top => [x + along, y + inward, span, depth],
            DockEdge::Bottom => [x + along, y + (height - inward - depth), span, depth],
            DockEdge::Left => [x + inward, y + along, depth, span],
            DockEdge::Right => [x + (width - inward - depth), y + along, depth, span],
        };
        let kumo = px(64.0);
        let card_start = start(card_span, margin);
        let card_start = match edge {
            DockEdge::Left | DockEdge::Right => card_start.max(kumo.min(span - card_span - margin)),
            DockEdge::Top | DockEdge::Bottom => card_start,
        };
        let card = RoundedRect::new(
            rect([card_start, card_inset, card_span, card_depth]),
            22.0 * scale,
        );
        let [card_x, card_y, card_width, _] = card.rect;
        let kumo_x = card_x.checked_add((card_width - kumo) / 2)?;
        kumo_x.checked_add(kumo)?;
        Some(Shapes {
            pill: RoundedRect::new(
                rect([start(pill_span, 0), pill_inset, pill_span, pill_depth]),
                3.0 * scale,
            ),
            card,
            kumo: [kumo_x, card_y.checked_sub(kumo)?, kumo, kumo],
            panel: RoundedRect::new(
                rect([
                    start(panel_span, margin),
                    panel_inset,
                    panel_span,
                    panel_depth,
                ]),
                22.0 * scale,
            ),
            band: rect([band_start, 0, band_span, px(24.0)]),
            corridor: rect([band_start, 0, band_span, card_inset]),
        })
    }
}

impl Shapes {
    pub fn pill(&self) -> RoundedRect {
        self.pill
    }

    pub fn card(&self) -> RoundedRect {
        self.card
    }

    /// Kumo's 64-pixel square, centred on the card's upper side. It owns no input pixels.
    pub fn kumo(&self) -> [i32; 4] {
        self.kumo
    }

    /// The docked panel's settled rectangle: centred on the bar, 24 from its edge.
    pub fn panel(&self) -> RoundedRect {
        self.panel
    }

    /// Bounding rectangle of the open corridor and card, in physical screen coordinates.
    pub fn bounds(&self) -> [i32; 4] {
        let [cx, cy, cw, ch] = self.card.rect;
        let [x, y, w, h] = self.corridor;
        let left = x.min(cx);
        let top = y.min(cy);
        [
            left,
            top,
            (x + w).max(cx + cw) - left,
            (y + h).max(cy + ch) - top,
        ]
    }

    /// Pad the bounds by 32 logical pixels, and the card by 78 above it, where Kumo sits with its
    /// light, clipped to the work area used for placement.
    pub fn envelope(&self, area: [i32; 4], scale: f32) -> [i32; 4] {
        let [ax, ay, aw, ah] = area;
        let [x, y, w, h] = self.bounds();
        let px = |dp: f64| rounded(dp * f64::from(scale));
        let pad = px(32.0);
        let perch = self.card.rect[1].saturating_sub(px(78.0));
        let left = x.saturating_sub(pad).max(ax);
        let top = y.saturating_sub(pad).min(perch).max(ay);
        let right = (x + w).saturating_add(pad).min(ax + aw);
        let bottom = (y + h).saturating_add(pad).min(ay + ah);
        [left, top, right - left, bottom - top]
    }

    /// Sorted, disjoint, half-open spans in physical screen coordinates. Only the band is owned
    /// at rest. When open, the corridor already contains the band.
    pub fn row_spans(&self, y: i32, visibility: Visibility) -> RowSpans {
        let mut rows = RowSpans::default();
        if visibility == Visibility::Rest {
            rows[0] = span(self.band, y);
            return rows;
        }
        match (span(self.corridor, y), self.card.span(y)) {
            (Some(a), Some(b)) => {
                let (left, right) = if a[0] <= b[0] { (a, b) } else { (b, a) };
                if left[1] < right[0] {
                    rows[0] = Some(left);
                    rows[1] = Some(right);
                } else {
                    rows[0] = Some([left[0], left[1].max(right[1])]);
                }
            }
            (a, b) => rows[0] = a.or(b),
        }
        rows
    }

    /// Classify a point using the same rows the proxy owns. The band takes precedence over the
    /// corridor, so clicking the bar never opens the panel.
    pub fn hit(&self, [x, y]: [i32; 2], visibility: Visibility) -> Option<Hit> {
        let contains = |[left, right]: [i32; 2]| (left..right).contains(&x);
        if span(self.band, y).is_some_and(contains) {
            Some(Hit::Bar)
        } else if visibility == Visibility::Open
            && (self.bar_or_corridor([x, y]) || self.card.span(y).is_some_and(contains))
        {
            Some(Hit::Peek)
        } else {
            None
        }
    }

    /// A link refines an already-owned card hit. It never adds a pixel to the mask.
    pub fn hit_with_retry(
        &self,
        point: [i32; 2],
        visibility: Visibility,
        scale: f32,
        retry: Option<u64>,
    ) -> Option<Hit> {
        let mut hit = self.hit(point, visibility)?;
        if hit == Hit::Peek
            && let Some(id) = retry
        {
            let [x, y, width, _] = self.card.rect;
            let px = |dp| rounded(f64::from(dp) * f64::from(scale));
            let w = px(RETRY_WIDTH).min(width);
            let left = x + (width - w) / 2;
            let dy = i64::from(point[1]) - i64::from(y) - i64::from(px(RETRY_TOP));
            if (left..left + w).contains(&point[0])
                && (0..i64::from(px(RETRY_HEIGHT))).contains(&dy)
                && self
                    .card
                    .span(point[1])
                    .is_some_and(|[l, r]| (l..r).contains(&point[0]))
            {
                hit = Hit::Retry(id);
            }
        }
        Some(hit)
    }

    /// Of the confirmed hits, only the band and corridor can start a drag, never the card.
    pub fn bar_or_corridor(&self, [x, y]: [i32; 2]) -> bool {
        span(self.corridor, y).is_some_and(|[left, right]| (left..right).contains(&x))
    }

    /// The visual overlay in every pose: the union of the dock envelope and the padded panel,
    /// clipped to the same work area. The hit proxy uses the smaller dock envelope.
    pub fn panel_envelope(&self, area: [i32; 4], scale: f32) -> [i32; 4] {
        let [ax, ay, aw, ah] = area;
        let [dx, dy, dw, dh] = self.envelope(area, scale);
        let [x, y, w, h] = self.panel.rect;
        let pad = rounded(32.0 * f64::from(scale));
        let left = dx.min(x.saturating_sub(pad).max(ax));
        let top = dy.min(y.saturating_sub(pad).max(ay));
        let right = (dx + dw).max((x + w).saturating_add(pad).min(ax + aw));
        let bottom = (dy + dh).max((y + h).saturating_add(pad).min(ay + ah));
        [left, top, right - left, bottom - top]
    }
}

impl RoundedRect {
    fn new(rect: [i32; 4], radius: f64) -> Self {
        Self {
            rect,
            radius: radius.min(f64::from(rect[2].min(rect[3])) / 2.0),
        }
    }

    fn span(self, y: i32) -> Option<[i32; 2]> {
        let [_, top, _, height] = self.rect;
        let [left, right] = span(self.rect, y)?;
        let row = y - top;
        let dy = self.radius - (f64::from(row.min(height - 1 - row)) + 0.5);
        if dy <= 0.0 {
            return Some([left, right]);
        }
        let dx = (self.radius * self.radius - dy * dy).sqrt();
        let inset = rounded((self.radius - dx - 0.5).ceil().max(0.0));
        (left + inset < right - inset).then_some([left + inset, right - inset])
    }
}

fn span([x, y, width, height]: [i32; 4], row: i32) -> Option<[i32; 2]> {
    (y..y + height).contains(&row).then_some([x, x + width])
}

#[cfg(test)]
mod tests {
    use super::{
        Click, DockEdge, DockPosition, Hit, Position, Press, RoundedRect, RowSpans, Shapes,
        Visibility,
    };

    const NONE: RowSpans = [None; 4];

    #[test]
    fn retry_requires_the_same_visible_offer_at_both_ends_of_a_card_press() {
        let shapes = Position::TopCenter
            .peek_shapes([0, 0, 1440, 900], 1.0)
            .expect("fits");
        let hit = |point, retry| {
            shapes
                .hit_with_retry(point, Visibility::Open, 1.0, retry)
                .map(|hit| Press {
                    hit,
                    touch_or_pen: false,
                })
        };
        let down = hit([680, 114], Some(7)).expect("top-left of the link");
        assert_eq!(
            down.released_on(hit([759, 137], Some(7))),
            Some(Click::Retry(7))
        );
        assert_eq!(down.released_on(hit([759, 137], Some(8))), None);
        assert_eq!(down.released_on(hit([759, 137], None)), None);
        assert_eq!(down.released_on(hit([760, 137], Some(7))), None);
        assert_eq!(down.released_on(hit([759, 138], Some(7))), None);
    }

    fn one(span: [i32; 2]) -> RowSpans {
        [Some(span), None, None, None]
    }

    fn two(first: [i32; 2], second: [i32; 2]) -> RowSpans {
        [Some(first), Some(second), None, None]
    }

    struct Placed<'a> {
        position: Position,
        area: [i32; 4],
        scale: f32,
        pill: [i32; 4],
        card: [i32; 4],
        kumo: [i32; 4],
        panel: [i32; 4],
        panel_envelope: [i32; 4],
        rows: &'a [(i32, Visibility, RowSpans)],
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one exact table for every edge at both scales"
    )]
    fn every_edge_places_its_shapes_and_owns_their_exact_rows_at_100_and_150_percent() {
        use Visibility::{Open, Rest};

        let desk = [0, 0, 1440, 900];
        let above_left = [-2160, -1350, 2160, 1350];
        let cases = [
            Placed {
                position: Position::TopCenter,
                area: desk,
                scale: 1.0,
                pill: [688, 5, 64, 6],
                card: [550, 64, 340, 92],
                kumo: [688, 0, 64, 64],
                panel: [460, 24, 520, 600],
                panel_envelope: [428, 0, 584, 656],
                rows: &[
                    (10, Rest, one([672, 768])),
                    (40, Rest, NONE),
                    (40, Open, one([672, 768])),
                    (64, Open, one([567, 873])),
                    (100, Open, one([550, 890])),
                    (156, Open, NONE),
                ],
            },
            // Off centre: the card and panel are pushed 12 inside, and Kumo follows the card.
            Placed {
                position: Position::TopLeft,
                area: desk,
                scale: 1.0,
                pill: [44, 5, 64, 6],
                card: [12, 64, 340, 92],
                kumo: [150, 0, 64, 64],
                panel: [12, 24, 520, 600],
                panel_envelope: [0, 0, 564, 656],
                rows: &[
                    (10, Rest, one([28, 124])),
                    (63, Open, one([28, 124])),
                    (64, Open, one([29, 335])),
                ],
            },
            Placed {
                position: Position::BottomCenter,
                area: desk,
                scale: 1.0,
                pill: [688, 889, 64, 6],
                card: [550, 778, 340, 92],
                kumo: [688, 714, 64, 64],
                panel: [460, 276, 520, 600],
                panel_envelope: [428, 244, 584, 656],
                rows: &[
                    (880, Rest, one([672, 768])),
                    (872, Rest, NONE),
                    (872, Open, one([672, 768])),
                    (869, Open, one([567, 873])),
                    (800, Open, one([550, 890])),
                    (777, Open, NONE),
                ],
            },
            Placed {
                position: Position::MiddleLeft,
                area: desk,
                scale: 1.0,
                pill: [5, 418, 6, 64],
                card: [30, 404, 340, 92],
                kumo: [168, 340, 64, 64],
                panel: [24, 150, 520, 600],
                panel_envelope: [0, 118, 576, 664],
                rows: &[
                    (420, Rest, one([0, 24])),
                    (401, Open, NONE),
                    (403, Open, one([0, 30])),
                    (404, Open, two([0, 30], [47, 353])),
                    (450, Open, one([0, 370])),
                    (495, Open, two([0, 30], [47, 353])),
                    (496, Open, one([0, 30])),
                ],
            },
            Placed {
                position: Position::MiddleRight,
                area: desk,
                scale: 1.0,
                pill: [1429, 418, 6, 64],
                card: [1070, 404, 340, 92],
                kumo: [1208, 340, 64, 64],
                panel: [896, 150, 520, 600],
                panel_envelope: [864, 118, 576, 664],
                rows: &[
                    (420, Rest, one([1416, 1440])),
                    (403, Open, one([1410, 1440])),
                    (404, Open, two([1087, 1393], [1410, 1440])),
                    (450, Open, one([1070, 1440])),
                ],
            },
            Placed {
                position: Position::TopCenter,
                area: above_left,
                scale: 1.5,
                pill: [-1128, -1342, 96, 9],
                card: [-1335, -1254, 510, 138],
                kumo: [-1128, -1350, 96, 96],
                panel: [-1470, -1314, 780, 900],
                panel_envelope: [-1518, -1350, 876, 984],
                rows: &[
                    (-1340, Rest, one([-1152, -1008])),
                    (-1300, Rest, NONE),
                    (-1300, Open, one([-1152, -1008])),
                    (-1254, Open, one([-1308, -852])),
                    (-1200, Open, one([-1335, -825])),
                ],
            },
            Placed {
                position: Position::BottomCenter,
                area: above_left,
                scale: 1.5,
                pill: [-1128, -17, 96, 9],
                card: [-1335, -183, 510, 138],
                kumo: [-1128, -279, 96, 96],
                panel: [-1470, -936, 780, 900],
                panel_envelope: [-1518, -984, 876, 984],
                rows: &[
                    (-10, Rest, one([-1152, -1008])),
                    (-40, Rest, NONE),
                    (-40, Open, one([-1152, -1008])),
                    (-46, Open, one([-1308, -852])),
                    (-100, Open, one([-1335, -825])),
                ],
            },
            Placed {
                position: Position::MiddleLeft,
                area: above_left,
                scale: 1.5,
                pill: [-2152, -723, 9, 96],
                card: [-2115, -744, 510, 138],
                kumo: [-1908, -840, 96, 96],
                panel: [-2124, -1125, 780, 900],
                panel_envelope: [-2160, -1173, 864, 996],
                rows: &[
                    (-700, Rest, one([-2160, -2124])),
                    (-745, Open, one([-2160, -2115])),
                    (-744, Open, two([-2160, -2115], [-2088, -1632])),
                    (-675, Open, one([-2160, -1605])),
                ],
            },
            Placed {
                position: Position::MiddleRight,
                area: above_left,
                scale: 1.5,
                pill: [-17, -723, 9, 96],
                card: [-555, -744, 510, 138],
                kumo: [-348, -840, 96, 96],
                panel: [-816, -1125, 780, 900],
                panel_envelope: [-864, -1173, 864, 996],
                rows: &[
                    (-700, Rest, one([-36, 0])),
                    (-745, Open, one([-45, 0])),
                    (-744, Open, two([-528, -72], [-45, 0])),
                    (-675, Open, one([-555, 0])),
                ],
            },
        ];
        for case in cases {
            let Placed {
                position,
                area,
                scale,
                ..
            } = case;
            let at = format!("{position:?} at {scale}");
            let (pill_radius, radius) = (3.0 * f64::from(scale), 22.0 * f64::from(scale));
            let shapes = position.peek_shapes(area, scale).expect("desktop fits");
            assert_eq!(
                shapes.pill(),
                RoundedRect {
                    rect: case.pill,
                    radius: pill_radius
                },
                "{at}"
            );
            assert_eq!(
                shapes.card(),
                RoundedRect {
                    rect: case.card,
                    radius
                },
                "{at}"
            );
            assert_eq!(shapes.kumo(), case.kumo, "{at}");
            assert_eq!(
                shapes.panel(),
                RoundedRect {
                    rect: case.panel,
                    radius
                },
                "{at}"
            );
            assert_eq!(
                shapes.panel_envelope(area, scale),
                case.panel_envelope,
                "{at}"
            );
            for &(y, visibility, spans) in case.rows {
                assert_eq!(
                    shapes.row_spans(y, visibility),
                    spans,
                    "{at}, row {y} {visibility:?}"
                );
            }
        }
    }

    struct Boundary {
        position: Position,
        refused: ([i32; 4], f32),
        accepted: ([i32; 4], f32),
        shape: fn(&Shapes) -> [i32; 4],
        expected: [i32; 4],
    }

    #[test]
    fn each_refusal_boundary_has_an_accepted_neighbour() {
        let card = |s: &Shapes| s.card().rect;
        let desk = [0, 0, 1440, 900];
        let (min, max) = (i32::MIN, i32::MAX);
        let cases = [
            // The card's 64 inset and the 12 margin take 76 of a top edge's depth.
            Boundary {
                position: Position::TopCenter,
                refused: ([0, 0, 1440, 76], 1.0),
                accepted: ([0, 0, 1440, 77], 1.0),
                shape: card,
                expected: [550, 64, 340, 1],
            },
            // Two 12 margins across.
            Boundary {
                position: Position::TopCenter,
                refused: ([0, 0, 24, 900], 1.0),
                accepted: ([0, 0, 25, 900], 1.0),
                shape: card,
                expected: [12, 64, 1, 92],
            },
            // The pill must be at least one pixel deep.
            Boundary {
                position: Position::TopCenter,
                refused: (desk, 0.08),
                accepted: (desk, 0.09),
                shape: |s| s.pill().rect,
                expected: [717, 0, 6, 1],
            },
            // The panel is never taller than the work area less 48.
            Boundary {
                position: Position::MiddleLeft,
                refused: ([0, 0, 1440, 48], 1.0),
                accepted: ([0, 0, 1440, 49], 1.0),
                shape: |s| s.panel().rect,
                expected: [24, 25, 520, 1],
            },
            // The work area's bottom must be a coordinate.
            Boundary {
                position: Position::TopCenter,
                refused: ([0, max - 899, 1440, 900], 1.0),
                accepted: ([0, max - 900, 1440, 900], 1.0),
                shape: card,
                expected: [550, max - 836, 340, 92],
            },
            // So must every side of Kumo's square, which is wider than a one-pixel card.
            Boundary {
                position: Position::TopCenter,
                refused: ([min + 18, 0, 25, 900], 1.0),
                accepted: ([min + 19, 0, 25, 900], 1.0),
                shape: Shapes::kumo,
                expected: [min, 0, 64, 64],
            },
            Boundary {
                position: Position::TopCenter,
                refused: ([max - 44, 0, 25, 900], 1.0),
                accepted: ([max - 45, 0, 25, 900], 1.0),
                shape: Shapes::kumo,
                expected: [max - 64, 0, 64, 64],
            },
        ];
        for case in cases {
            let ((refused, at), (accepted, scale)) = (case.refused, case.accepted);
            assert_eq!(
                case.position.peek_shapes(refused, at),
                None,
                "{refused:?} at {at}"
            );
            let shapes = case
                .position
                .peek_shapes(accepted, scale)
                .expect("the neighbour fits");
            assert_eq!(
                (case.shape)(&shapes),
                case.expected,
                "{accepted:?} at {scale}"
            );
        }
    }

    #[test]
    fn a_click_requires_matching_ends_and_only_contact_taps_the_bar() {
        let mouse = Press {
            hit: Hit::Bar,
            touch_or_pen: false,
        };
        let tap = Press {
            touch_or_pen: true,
            ..mouse
        };
        let peek = Press {
            hit: Hit::Peek,
            ..mouse
        };
        assert_eq!(mouse.released_on(Some(mouse)), None);
        assert_eq!(tap.released_on(Some(tap)), Some(Click::BarTapped));
        assert_eq!(peek.released_on(Some(peek)), Some(Click::OpenTyping));
        assert_eq!(peek.released_on(Some(mouse)), None);
        assert_eq!(tap.released_on(Some(mouse)), None);
        assert_eq!(peek.released_on(None), None);
    }

    #[test]
    fn saved_places_put_the_pill_on_an_edge_and_keep_the_card_inside() {
        let area = [0, 0, 1440, 900];
        let expected = [
            ([44, 5, 64, 6], [12, 64, 340, 92]),
            ([688, 5, 64, 6], [550, 64, 340, 92]),
            ([1332, 5, 64, 6], [1088, 64, 340, 92]),
            ([5, 418, 6, 64], [30, 404, 340, 92]),
            ([688, 5, 64, 6], [550, 64, 340, 92]),
            ([1429, 418, 6, 64], [1070, 404, 340, 92]),
            ([44, 889, 64, 6], [12, 778, 340, 92]),
            ([688, 889, 64, 6], [550, 778, 340, 92]),
            ([1332, 889, 64, 6], [1088, 778, 340, 92]),
        ];
        for (position, (pill, card)) in Position::ALL.into_iter().zip(expected) {
            let shapes = position.peek_shapes(area, 1.0).expect("desktop fits");
            assert_eq!(
                shapes.pill(),
                RoundedRect {
                    rect: pill,
                    radius: 3.0
                },
                "{position:?}"
            );
            assert_eq!(
                shapes.card(),
                RoundedRect {
                    rect: card,
                    radius: 22.0
                },
                "{position:?}"
            );
        }
    }

    #[test]
    fn side_edge_ends_keep_the_perch_in_the_work_area_without_moving_the_pill() {
        let desk = [0, 0, 1440, 900];
        let above_left = [-2160, -1350, 2160, 1350];
        for (area, scale, edge, permille, pill, kumo, card, envelope) in [
            (
                desk,
                1.0,
                DockEdge::Left,
                0,
                [5, 44, 6, 64],
                [168, 0, 64, 64],
                [30, 64, 340, 92],
                [0, 0, 402, 188],
            ),
            (
                desk,
                1.0,
                DockEdge::Right,
                DockPosition::MAX_PERMILLE,
                [1429, 792, 6, 64],
                [1208, 714, 64, 64],
                [1070, 778, 340, 92],
                [1038, 700, 402, 200],
            ),
            (
                above_left,
                1.5,
                DockEdge::Right,
                0,
                [-17, -1284, 9, 96],
                [-348, -1350, 96, 96],
                [-555, -1254, 510, 138],
                [-603, -1350, 603, 282],
            ),
            (
                above_left,
                1.5,
                DockEdge::Left,
                DockPosition::MAX_PERMILLE,
                [-2152, -162, 9, 96],
                [-1908, -279, 96, 96],
                [-2115, -183, 510, 138],
                [-2160, -300, 603, 300],
            ),
        ] {
            let shapes = Position::Along { edge, permille }
                .peek_shapes(area, scale)
                .expect("desktop fits");
            let at = format!("{edge:?} at {permille}, scale {scale}");
            assert_eq!(shapes.kumo(), kumo, "{at}");
            assert_eq!(shapes.card().rect, card, "{at}");
            assert_eq!(shapes.pill().rect, pill, "{at}");
            assert_eq!(shapes.envelope(area, scale), envelope, "{at}");
        }
    }

    #[test]
    fn fractional_side_edge_rows_leave_the_rounded_corner_gap_click_through() {
        let area = [-1800, -1125, 1800, 1125];
        for (position, pill, card, corner, middle, band, bounds, envelope) in [
            (
                Position::MiddleLeft,
                [-1794, -602, 8, 80],
                [-1762, -619, 425, 115],
                [Some([-1800, -1762]), Some([-1740, -1359]), None, None],
                [-1800, -1337],
                [-1800, -1770],
                [-1800, -622, 463, 120],
                [-1800, -717, 503, 255],
            ),
            (
                Position::MiddleRight,
                [-14, -602, 8, 80],
                [-463, -619, 425, 115],
                [Some([-441, -60]), Some([-38, 0]), None, None],
                [-463, 0],
                [-30, 0],
                [-463, -622, 463, 120],
                [-503, -717, 503, 255],
            ),
        ] {
            let shapes = position.peek_shapes(area, 1.25).expect("desktop fits");
            assert_eq!(shapes.bounds(), bounds, "{position:?}");
            assert_eq!(shapes.envelope(area, 1.25), envelope, "{position:?}");
            assert_eq!(
                shapes.pill(),
                RoundedRect {
                    rect: pill,
                    radius: 3.75
                },
                "{position:?}"
            );
            assert_eq!(
                shapes.card(),
                RoundedRect {
                    rect: card,
                    radius: 27.5
                },
                "{position:?}"
            );
            assert_eq!(
                shapes.row_spans(-619, Visibility::Open),
                corner,
                "{position:?}"
            );
            assert_eq!(
                shapes.row_spans(-562, Visibility::Open),
                [Some(middle), None, None, None],
                "{position:?}"
            );
            assert_eq!(
                shapes.row_spans(-562, Visibility::Rest),
                [Some(band), None, None, None],
                "{position:?}"
            );
        }
    }

    #[test]
    fn an_along_place_moves_the_pill_card_and_hit_rows_at_fractional_scale() {
        let shapes = Position::from(DockPosition::Along {
            edge: DockEdge::Left,
            permille: 237,
        })
        .peek_shapes([-1800, -1125, 1800, 1125], 1.25)
        .expect("desktop fits");
        assert_eq!(
            shapes.pill(),
            RoundedRect {
                rect: [-1794, -848, 8, 80],
                radius: 3.75
            }
        );
        assert_eq!(
            shapes.card(),
            RoundedRect {
                rect: [-1762, -865, 425, 115],
                radius: 27.5
            }
        );
        assert_eq!(
            shapes.row_spans(-865, Visibility::Open),
            [Some([-1800, -1762]), Some([-1740, -1359]), None, None]
        );
        assert_eq!(
            shapes.row_spans(-808, Visibility::Rest),
            [Some([-1800, -1770]), None, None, None]
        );
        assert_eq!(
            shapes.row_spans(-808, Visibility::Open),
            [Some([-1800, -1337]), None, None, None]
        );
        assert_eq!(shapes.hit([-1780, -865], Visibility::Open), Some(Hit::Bar));
        assert_eq!(shapes.hit([-1750, -865], Visibility::Open), None);
        assert_eq!(shapes.hit([-1720, -865], Visibility::Open), Some(Hit::Peek));
        assert_eq!(shapes.row_spans(-562, Visibility::Open), [None; 4]);
    }

    #[test]
    fn an_open_peek_takes_clicks_on_the_card_and_corridor_but_not_the_bar() {
        let shapes = Position::TopLeft
            .peek_shapes([0, 0, 1440, 900], 1.0)
            .expect("desktop fits");
        for (point, rest, open) in [
            ([76, 5], Some(Hit::Bar), Some(Hit::Bar)),
            ([76, 23], Some(Hit::Bar), Some(Hit::Bar)),
            ([76, 24], None, Some(Hit::Peek)),
            ([76, 63], None, Some(Hit::Peek)),
            ([76, 64], None, Some(Hit::Peek)),
            ([12, 64], None, None),
            ([182, 63], None, None),
            ([182, 155], None, Some(Hit::Peek)),
            ([182, 156], None, None),
        ] {
            assert_eq!(
                shapes.hit(point, Visibility::Rest),
                rest,
                "{point:?} at rest"
            );
            assert_eq!(
                shapes.hit(point, Visibility::Open),
                open,
                "{point:?} when open"
            );
        }
        assert_eq!(
            shapes.row_spans(63, Visibility::Open),
            [Some([28, 124]), None, None, None]
        );
        assert_eq!(
            shapes.row_spans(64, Visibility::Open),
            [Some([29, 335]), None, None, None]
        );
    }

    #[test]
    fn a_short_edge_centres_the_pill_and_limits_the_card_to_the_work_area() {
        let shapes = Position::TopLeft
            .peek_shapes([0, 0, 140, 110], 1.0)
            .expect("small area still fits");
        assert_eq!(shapes.pill().rect, [38, 5, 64, 6]);
        assert_eq!(
            shapes.card(),
            RoundedRect {
                rect: [12, 64, 116, 34],
                radius: 17.0
            }
        );
    }

    #[test]
    fn the_envelope_keeps_kumo_s_room_above_the_card_inside_the_work_area() {
        let area = [0, 0, 1600, 900];
        let envelope = |position: Position| {
            let shapes = position.peek_shapes(area, 1.0).expect("desktop fits");
            shapes.envelope(area, 1.0)
        };
        // 78 above a bottom card, whose top is 122 from the edge; a top card has only its 64.
        assert_eq!(envelope(Position::BottomCenter), [598, 700, 404, 200]);
        assert_eq!(envelope(Position::TopCenter), [598, 0, 404, 188]);
    }

    #[test]
    fn the_envelope_clips_padding_even_at_coordinate_limits() {
        let area = [i32::MIN, i32::MAX - 110, 140, 110];
        let shapes = Position::TopLeft.peek_shapes(area, 1.0).expect("fits");
        assert_eq!(shapes.bounds(), [i32::MIN + 12, i32::MAX - 110, 116, 98]);
        assert_eq!(shapes.envelope(area, 1.0), area);

        let area = [0, i32::MIN, 1440, 900];
        let shapes = Position::Along {
            edge: DockEdge::Left,
            permille: 0,
        }
        .peek_shapes(area, 1.0)
        .expect("fits");
        assert_eq!(shapes.kumo(), [168, i32::MIN, 64, 64]);
        assert_eq!(shapes.envelope(area, 1.0), [0, i32::MIN, 402, 188]);
    }

    #[test]
    fn unusable_work_areas_and_scales_cannot_own_pixels() {
        for (area, scale) in [
            ([i32::MAX - 1, 0, 2, 900], 1.0),
            ([0, 0, 0, 900], 1.0),
            ([0, 0, 1440, 76], 1.0),
            ([0, 0, 1440, 900], f32::NAN),
            ([0, 0, 1440, 900], 0.0),
        ] {
            assert_eq!(
                Position::TopCenter.peek_shapes(area, scale),
                None,
                "{area:?}, {scale}"
            );
        }
    }
}
