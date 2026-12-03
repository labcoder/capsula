//! Settled placement and pointer ownership for the bare dock peek.

use kumochi_protocol::message::{DockEdge, DockPosition};

use super::{Position, along_center, rounded};
use crate::presence::line::machine::RowSpans;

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
/// input shapes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shapes {
    pill: RoundedRect,
    card: RoundedRect,
    band: [i32; 4],
    corridor: [i32; 4],
}

impl Position {
    /// Place the bare peek in a physical work area at its current scale. Returns `None` if
    /// the inputs are invalid or the edge insets leave no room for the pill and card.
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
        if pill_depth == 0 || pill_inset > card_inset - pill_depth {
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
        Some(Shapes {
            pill: RoundedRect::new(
                rect([start(pill_span, 0), pill_inset, pill_span, pill_depth]),
                3.0 * scale,
            ),
            card: RoundedRect::new(
                rect([start(card_span, margin), card_inset, card_span, card_depth]),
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
        } else if self
            .row_spans(y, visibility)
            .into_iter()
            .flatten()
            .any(contains)
        {
            Some(Hit::Peek)
        } else {
            None
        }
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
    use super::{Click, DockEdge, DockPosition, Hit, Position, Press, RoundedRect, Visibility};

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
