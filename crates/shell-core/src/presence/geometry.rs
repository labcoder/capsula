//! Physical work-area geometry shared by the dock, its overlay and its panel.

use kumochi_protocol::message::{DockEdge, DockPosition};

pub mod peek;

/// A named work-area anchor or a point along one edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Position {
    TopLeft,
    #[default]
    TopCenter,
    TopRight,
    MiddleLeft,
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
    Along {
        edge: DockEdge,
        permille: u16,
    },
}

impl Position {
    pub const ALL: [Self; 9] = [
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::MiddleLeft,
        Self::Center,
        Self::MiddleRight,
        Self::BottomLeft,
        Self::BottomCenter,
        Self::BottomRight,
    ];

    fn standard_axes(self) -> (i32, i32) {
        match self {
            Self::TopLeft => (0, 0),
            Self::TopCenter => (1, 0),
            Self::TopRight => (2, 0),
            Self::MiddleLeft => (0, 1),
            Self::Center => (1, 1),
            Self::MiddleRight => (2, 1),
            Self::BottomLeft => (0, 2),
            Self::BottomCenter => (1, 2),
            Self::BottomRight => (2, 2),
            Self::Along { edge, permille } => {
                let column = match permille {
                    0..=250 => 0,
                    251..=750 => 1,
                    _ => 2,
                };
                match edge {
                    DockEdge::Top => (column, 0),
                    DockEdge::Bottom => (column, 2),
                    DockEdge::Left => (0, 1),
                    DockEdge::Right => (2, 1),
                }
            }
        }
    }

    /// The nearest named position on the same edge, with ties toward the lower permille.
    pub fn standard_index(self) -> usize {
        let (column, row) = self.standard_axes();
        usize::try_from(row * 3 + column).expect("the position grid has nine nonnegative indexes")
    }

    /// Places the dock's slot, its panel, and the overlay the dock draws in: the slot grown by
    /// `extent` on every side, inside the work area.
    pub fn layout(
        self,
        area: [i32; 4],
        dock: [i32; 2],
        panel: [i32; 2],
        extent: i32,
        scale: f32,
    ) -> Layout {
        let [left, top, width, height] = area;
        let dock_width = dock[0].min(width);
        let dock_height = dock[1].min(height);
        let [dx, dy] = match self {
            Self::Along { edge, permille } => {
                let start = |span, size: i32| {
                    (along_center(span, f64::from(scale), permille) - size / 2)
                        .clamp(0, span - size)
                };
                match edge {
                    DockEdge::Top => [start(width, dock_width), 0],
                    DockEdge::Bottom => [start(width, dock_width), height - dock_height],
                    DockEdge::Left => [0, start(height, dock_height)],
                    DockEdge::Right => [width - dock_width, start(height, dock_height)],
                }
            }
            _ => {
                let (column, row) = self.standard_axes();
                [
                    (width - dock_width) * column / 2,
                    (height - dock_height) * row / 2,
                ]
            }
        };
        let (x, y) = (left + dx, top + dy);
        let panel = anchored_panel([x, y, dock_width, dock_height], area, panel);
        let overlay_x = (x - extent).max(left);
        let overlay_y = (y - extent).max(top);
        let overlay_right = (x + dock_width + extent).min(left + width);
        let overlay_bottom = (y + dock_height + extent).min(top + height);
        Layout {
            dock: [x, y, dock_width, dock_height],
            panel,
            overlay: [
                overlay_x,
                overlay_y,
                overlay_right - overlay_x,
                overlay_bottom - overlay_y,
            ],
        }
    }
}

impl From<DockPosition> for Position {
    fn from(position: DockPosition) -> Self {
        match position {
            DockPosition::TopLeft => Self::TopLeft,
            DockPosition::TopCenter => Self::TopCenter,
            DockPosition::TopRight => Self::TopRight,
            DockPosition::MiddleLeft => Self::MiddleLeft,
            DockPosition::Center => Self::Center,
            DockPosition::MiddleRight => Self::MiddleRight,
            DockPosition::BottomLeft => Self::BottomLeft,
            DockPosition::BottomCenter => Self::BottomCenter,
            DockPosition::BottomRight => Self::BottomRight,
            DockPosition::Along { edge, permille } => Self::Along { edge, permille },
        }
    }
}

fn along_center(span: i32, scale: f64, permille: u16) -> i32 {
    let span = f64::from(span);
    let end_margin = (76.0 * scale).min(span / 2.0);
    let along =
        f64::from(permille.min(DockPosition::MAX_PERMILLE)) / f64::from(DockPosition::MAX_PERMILLE);
    rounded(end_margin + along * (span - 2.0 * end_margin))
}

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "physical coordinates are rounded to whole pixels; oversize dimensions saturate before fitting"
)]
fn rounded(value: f64) -> i32 {
    value.round() as i32
}

/// The two surfaces share an edge, so the pointer never crosses an unowned gap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelVisibility {
    Hidden,
    Visible,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    /// The resting dock's slot, which holds the line and its trigger band.
    pub dock: [i32; 4],
    pub panel: [i32; 4],
    /// The click-through dock window: the slot, plus any room something drawn from it needs.
    pub overlay: [i32; 4],
}

impl Layout {
    /// Places another interactive surface against the dock, clamped to the work area.
    pub fn anchored_panel(self, area: [i32; 4], panel: [i32; 2]) -> [i32; 4] {
        anchored_panel(self.dock, area, panel)
    }

    /// Whether the pointer is over the panel. Over the dock is the line's question.
    pub fn panel_contains(self, point: [i32; 2], panel: PanelVisibility) -> bool {
        panel == PanelVisibility::Visible && contains(self.panel, point)
    }
}

fn anchored_panel(
    [x, y, dock_width, dock_height]: [i32; 4],
    [left, top, width, height]: [i32; 4],
    panel: [i32; 2],
) -> [i32; 4] {
    let panel_width = panel[0].min(width);
    let panel_height = panel[1].min(height);
    let panel_x = (x + (dock_width - panel_width) / 2).clamp(left, left + width - panel_width);
    let below = y + dock_height;
    let panel_y = if below + panel_height <= top + height {
        below
    } else {
        (y - panel_height).max(top)
    };
    [panel_x, panel_y, panel_width, panel_height]
}

fn contains([x, y, width, height]: [i32; 4], [px, py]: [i32; 2]) -> bool {
    px >= x && py >= y && px < x + width && py < y + height
}

#[cfg(test)]
mod tests {
    use super::{DockEdge, PanelVisibility, Position};

    #[test]
    fn every_saved_position_maps_to_its_tray_and_geometry_entry() {
        use crate::strings::Text;
        use kumochi_protocol::message::DockPosition;

        let expected = [
            (Text::TopLeft, [-1000, 40, 100, 40]),
            (Text::TopCenter, [-600, 40, 100, 40]),
            (Text::TopRight, [-200, 40, 100, 40]),
            (Text::MiddleLeft, [-1000, 320, 100, 40]),
            (Text::Center, [-600, 320, 100, 40]),
            (Text::MiddleRight, [-200, 320, 100, 40]),
            (Text::BottomLeft, [-1000, 600, 100, 40]),
            (Text::BottomCenter, [-600, 600, 100, 40]),
            (Text::BottomRight, [-200, 600, 100, 40]),
        ];
        for (index, (label, dock)) in expected.into_iter().enumerate() {
            let position = Position::from(DockPosition::ALL[index]);
            assert_eq!(position, Position::ALL[index]);
            assert_eq!(Text::POSITIONS[index], label);
            assert_eq!(
                position
                    .layout([-1000, 40, 900, 600], [100, 40], [300, 120], 0, 1.0)
                    .dock,
                dock
            );
        }
    }

    #[test]
    fn a_larger_threads_surface_uses_the_same_anchor_and_stays_in_the_work_area() {
        let area = [30, -600, 900, 600];
        let threads =
            [Position::TopLeft, Position::Center, Position::BottomRight].map(|position| {
                position
                    .layout(area, [100, 40], [300, 120], 0, 1.0)
                    .anchored_panel(area, [760, 540])
            });
        assert_eq!(
            threads,
            [
                [30, -560, 760, 540],
                [100, -600, 760, 540],
                [170, -580, 760, 540],
            ]
        );
        let tiny = Position::BottomRight.layout([10, 20, 80, 30], [100, 40], [300, 120], 0, 1.0);
        assert_eq!(
            tiny.anchored_panel([10, 20, 80, 30], [760, 540]),
            [10, 20, 80, 30]
        );
    }

    #[test]
    fn nine_anchors_use_work_area_edges_and_center() {
        let actual = Position::ALL.map(|position| {
            position
                .layout([-1000, 40, 900, 600], [100, 40], [300, 120], 0, 1.0)
                .dock
        });
        assert_eq!(
            actual,
            [
                [-1000, 40, 100, 40],
                [-600, 40, 100, 40],
                [-200, 40, 100, 40],
                [-1000, 320, 100, 40],
                [-600, 320, 100, 40],
                [-200, 320, 100, 40],
                [-1000, 600, 100, 40],
                [-600, 600, 100, 40],
                [-200, 600, 100, 40],
            ]
        );
    }

    #[test]
    fn the_legacy_slot_tracks_the_along_edge_center_at_its_scale() {
        for (edge, expected) in [
            (DockEdge::Top, [-1363, -1125, 80, 24]),
            (DockEdge::Bottom, [-1363, -24, 80, 24]),
            (DockEdge::Left, [-1800, -820, 80, 24]),
            (DockEdge::Right, [-80, -820, 80, 24]),
        ] {
            let position = Position::Along {
                edge,
                permille: 237,
            };
            assert_eq!(
                position
                    .layout([-1800, -1125, 1800, 1125], [80, 24], [0, 0], 0, 1.25)
                    .dock,
                expected,
                "{edge:?}"
            );
        }
        let short = Position::Along {
            edge: DockEdge::Bottom,
            permille: 1000,
        };
        assert_eq!(
            short
                .layout([0, 0, 170, 200], [80, 24], [0, 0], 0, 1.25)
                .dock,
            [45, 176, 80, 24]
        );
    }

    #[test]
    fn every_panel_fits_and_touches_its_dock() {
        for position in Position::ALL {
            let layout = position.layout([30, -600, 900, 600], [100, 40], [300, 120], 0, 1.0);
            let [x, y, width, height] = layout.panel;
            assert!(x >= 30 && y >= -600 && x + width <= 930 && y + height <= 0);
            assert!(y == layout.dock[1] + 40 || y + height == layout.dock[1]);
            assert!(!layout.panel_contains([x, y], PanelVisibility::Hidden));
            assert!(layout.panel_contains([x, y], PanelVisibility::Visible));
            assert!(!layout.panel_contains([x - 1, y - 1], PanelVisibility::Visible));
        }
    }

    #[test]
    fn tiny_work_area_clamps_both_surfaces() {
        let layout = Position::BottomRight.layout([10, 20, 80, 30], [100, 40], [300, 120], 50, 1.0);
        assert_eq!(layout.dock, [10, 20, 80, 30]);
        assert_eq!(layout.panel, [10, 20, 80, 30]);
        assert_eq!(layout.overlay, [10, 20, 80, 30]);
    }

    #[test]
    fn panel_is_not_owned_when_hidden_and_far_edge_is_outside() {
        let layout = Position::TopCenter.layout([0, 0, 900, 600], [100, 40], [300, 120], 0, 1.0);
        assert!(!layout.panel_contains([300, 60], PanelVisibility::Hidden));
        assert!(layout.panel_contains([300, 60], PanelVisibility::Visible));
        assert!(!layout.panel_contains([600, 160], PanelVisibility::Visible));
    }

    #[test]
    fn the_overlay_grows_the_slot_inside_the_work_area() {
        let top = Position::TopCenter.layout([0, 0, 900, 600], [100, 40], [300, 120], 110, 1.0);
        assert_eq!(top.dock, [400, 0, 100, 40]);
        assert_eq!(top.overlay, [290, 0, 320, 150]);
        let middle = Position::Center.layout([0, 0, 900, 600], [100, 40], [300, 120], 110, 1.0);
        assert_eq!(middle.overlay, [290, 170, 320, 260]);
        for position in Position::ALL {
            let layout = position.layout([-1000, 40, 900, 600], [100, 40], [300, 120], 110, 1.0);
            let [x, y, width, height] = layout.overlay;
            let [dock_x, dock_y, dock_width, dock_height] = layout.dock;
            assert!(x >= -1000 && y >= 40 && x + width <= -100 && y + height <= 640);
            assert!(x <= dock_x && y <= dock_y);
            assert!(x + width >= dock_x + dock_width && y + height >= dock_y + dock_height);
        }
    }
}
