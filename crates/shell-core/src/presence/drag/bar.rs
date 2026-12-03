//! One bar press in its confirmed work area. Moving only previews; only its release can save.

use kumochi_protocol::message::{DockEdge, DockPosition};

use super::{DragOwner, End, Event, Outcome};
use crate::platform::input::Button;
use crate::presence::geometry::{Position, permille};

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Preview(Position),
    Click,
    Save(DockPosition),
    Cancel,
}

#[derive(Default)]
pub struct BarDrag {
    owner: DragOwner,
    start: [i32; 2],
    area: [i32; 4],
    scale: f32,
    dragged: bool,
}

impl BarDrag {
    pub fn press(&mut self, at: [i32; 2], area: [i32; 4], scale: f32, stamp: u64) -> bool {
        if area[2] <= 0
            || area[3] <= 0
            || !scale.is_finite()
            || scale <= 0.0
            || self.owner.press(Button::Left, stamp).is_none()
        {
            return false;
        }
        self.start = at;
        self.area = area;
        self.scale = scale;
        self.dragged = false;
        true
    }

    pub fn held(&self) -> bool {
        self.owner.live().is_some()
    }

    pub fn handle(&mut self, event: Event<[i32; 2]>) -> Action {
        let (at, released) = match self.owner.handle_at(event) {
            Outcome::Moved(_, at) => (at, false),
            Outcome::Ended(_, End::Released(at)) => (at, true),
            Outcome::Ended(..) => return Action::Cancel,
            Outcome::Ignored => return Action::None,
        };
        let [px, py] = at.map(f64::from);
        let scale = f64::from(self.scale);
        self.dragged |=
            (px - f64::from(self.start[0])).hypot(py - f64::from(self.start[1])) >= 6.0 * scale;
        if !self.dragged {
            return if released {
                Action::Click
            } else {
                Action::None
            };
        }
        let [x, y, w, h] = self.area.map(i64::from);
        let [dx, dy] = [
            (i64::from(at[0]) - x).clamp(0, w),
            (i64::from(at[1]) - y).clamp(0, h),
        ];
        let (_, edge, axis) = [
            (dy, DockEdge::Top, 0),
            (h - dy, DockEdge::Bottom, 0),
            (dx, DockEdge::Left, 1),
            (w - dx, DockEdge::Right, 1),
        ]
        .into_iter()
        .min_by_key(|&(distance, _, _)| distance)
        .expect("four edges");
        if released {
            Position::snapped(edge, at[axis], self.area, self.scale)
                .map_or(Action::Cancel, Action::Save)
        } else {
            let along = f64::from(at[axis]) - f64::from(self.area[axis]);
            Action::Preview(Position::Along {
                edge,
                permille: permille(along, self.area[axis + 2], scale),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pressed() -> BarDrag {
        let mut drag = BarDrag::default();
        assert!(drag.press([-1080, -1344], [-2160, -1350, 2160, 1350], 1.5, 1));
        drag
    }
    fn moved(at: [i32; 2]) -> Event<[i32; 2]> {
        Event::Move {
            at,
            pressed: Some(Button::Left),
        }
    }
    fn up(at: [i32; 2]) -> Event<[i32; 2]> {
        Event::Up {
            at,
            button: Button::Left,
        }
    }

    #[test]
    fn six_logical_pixels_latch_and_only_release_snaps() {
        let mut drag = pressed();
        assert_eq!(drag.handle(moved([-1072, -1344])), Action::None);
        assert_eq!(
            drag.handle(moved([-1071, -1344])),
            Action::Preview(Position::Along {
                edge: DockEdge::Top,
                permille: 505
            })
        );
        assert_eq!(
            drag.handle(up([-1080, -1344])),
            Action::Save(DockPosition::TopCenter)
        );
        assert_eq!(drag.handle(up([-1080, -1344])), Action::None);
        let mut drag = pressed();
        assert_eq!(
            drag.handle(moved([-1073, -1338])),
            Action::Preview(Position::Along {
                edge: DockEdge::Top,
                permille: 504
            })
        );
        assert_eq!(
            drag.handle(up([-3, -638])),
            Action::Save(DockPosition::Along {
                edge: DockEdge::Right,
                permille: 533
            })
        );
        assert_eq!(pressed().handle(up([-1072, -1344])), Action::Click);
    }

    #[test]
    fn no_lost_drag_can_click_or_save_on_a_later_release() {
        for event in [
            Event::Escape,
            Event::Preempt,
            Event::SourceClosed,
            Event::Move {
                at: [0, 0],
                pressed: None,
            },
            Event::CaptureLost {
                seq: 2,
                released: None,
            },
            Event::Up {
                at: [0, 0],
                button: Button::Right,
            },
        ] {
            let mut drag = pressed();
            assert_eq!(
                drag.handle(moved([-1080, -4])),
                Action::Preview(Position::Along {
                    edge: DockEdge::Bottom,
                    permille: 500
                })
            );
            assert_eq!(drag.handle(event), Action::Cancel);
            assert_eq!(drag.handle(up([-1080, -4])), Action::None);
        }
    }
}
