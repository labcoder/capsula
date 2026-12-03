use std::time::Instant;

use kumochi_shell_core::presence::geometry::Position;
use kumochi_shell_core::presence::geometry::peek::{RoundedRect, Shapes, Visibility};
use kumochi_shell_core::presence::wanted::{Ending, PeekEvent, PeekHolders};

use super::{KeysRole, Next, Owed, Panel};

/// Physical geometry and input ownership accepted together by the UI thread.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DockGeometry {
    /// Replay and the tray use the saved place, even when the shapes are a drag preview.
    pub position: Position,
    pub preview: Option<Position>,
    pub area: [i32; 4],
    pub scale: f32,
    pub shapes: Shapes,
    pub envelope: [i32; 4],
    pub visibility: Option<Visibility>,
}

impl DockGeometry {
    pub(crate) fn new(
        position: Position,
        area: [i32; 4],
        scale: f32,
        visibility: Option<Visibility>,
    ) -> Option<Self> {
        let shapes = position.peek_shapes(area, scale)?;
        Some(Self {
            position,
            preview: None,
            area,
            scale,
            shapes,
            envelope: shapes.envelope(area, scale),
            visibility,
        })
    }

    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::as_conversions,
        reason = "window-local device pixels and their bounded radius fit in layout points"
    )]
    pub(crate) fn local_shape(self, shape: RoundedRect) -> [f32; 5] {
        let [x, y, width, height] = shape.rect;
        let [left, top, ..] = self.envelope;
        [
            (x - left) as f32,
            (y - top) as f32,
            width as f32,
            height as f32,
            shape.radius as f32,
        ]
        .map(|value| value / self.scale)
    }
}

/// Keeps intent separate from what the native placement has confirmed.
#[derive(Debug, Default)]
pub(super) struct Peek {
    holders: PeekHolders,
    live: bool,
    requested: Option<Visibility>,
    wake: Option<Instant>,
}

impl Peek {
    pub(super) fn placed(&mut self, geometry: Option<DockGeometry>) {
        if let Some(g) = geometry {
            if g.preview.is_some() {
                self.holders = PeekHolders::default();
            }
            if !self.live {
                self.requested = g.visibility;
            }
            self.live = true;
        } else {
            *self = Self::default();
        }
    }

    pub(super) fn input(&mut self, event: PeekEvent, now: Instant) {
        if self.live {
            self.holders.update(event, now);
        }
    }

    pub(super) fn apply(
        &mut self,
        now: Instant,
        keys: KeysRole,
        panel: Panel,
        owed: &mut Vec<Owed>,
    ) {
        if !self.live {
            return;
        }
        let panel_shown = matches!(panel, Panel::Shown(_));
        if panel_shown {
            self.holders = PeekHolders::default();
        }
        self.holders.update(
            if !keys.failed && keys.current.is_some() {
                PeekEvent::TurnBegan
            } else {
                PeekEvent::TurnEnded(Ending::Dropped)
            },
            now,
        );
        let want = (!panel_shown).then(|| self.holders.visibility(now));
        if self.requested != want {
            self.requested = want;
            owed.push(Owed::Next(Next::Peek(want)));
        }
        let due = self.holders.deadline(now);
        if self.wake != due {
            self.wake = due;
            if let Some(at) = due {
                owed.push(Owed::Next(Next::Wake(at)));
            }
        }
    }
}
