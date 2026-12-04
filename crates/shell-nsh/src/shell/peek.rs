use std::time::Instant;

use kumochi_shell_core::presence::dock::Shown;
use kumochi_shell_core::presence::geometry::Position;
use kumochi_shell_core::presence::geometry::peek::{RoundedRect, Shapes, Visibility};
use kumochi_shell_core::presence::wanted::{
    DockState, Effect, Event, PanelReport, PanelStatus, PeekEvent, Surfaces, Tab,
};

use super::{Next, Owed, Shell, TypingAsk, TypingEvent};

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

/// Native geometry confirms input ownership; only `Surfaces` decides intent.
#[derive(Debug)]
pub(super) struct Peek {
    surfaces: Surfaces,
    mask: Option<Mask>,
}

#[derive(Debug)]
struct Mask {
    confirmed: Option<Visibility>,
    requested: Option<Visibility>,
}

impl Default for Peek {
    fn default() -> Self {
        Self {
            surfaces: Surfaces::unplaced(),
            mask: None,
        }
    }
}

impl Peek {
    pub(super) fn placed(&mut self, geometry: Option<DockGeometry>) -> Event {
        let Some(g) = geometry else {
            self.mask = None;
            return Event::Dock(DockState::Gone);
        };
        self.mask
            .get_or_insert(Mask {
                confirmed: g.visibility,
                requested: g.visibility,
            })
            .confirmed = g.visibility;
        Event::Dock(if g.preview.is_some() {
            DockState::Dragging
        } else {
            DockState::Placed
        })
    }
}

impl Shell {
    pub(super) fn panel(&self) -> Option<PanelStatus> {
        self.peek.as_ref()?.surfaces.panel()
    }

    pub(super) fn surface(&mut self, event: Event, now: Instant) {
        let Some(peek) = &mut self.peek else { return };
        let position = self.placing.shown();
        let pixels = peek.mask.as_ref().and_then(|mask| mask.confirmed);
        match event {
            Event::PeekClicked if pixels != Some(Visibility::Open) => return,
            Event::Peek(PeekEvent::HoverEntered | PeekEvent::BarTapped) if pixels.is_none() => {
                return;
            }
            _ => {}
        }
        if matches!(event, Event::PeekClicked | Event::DoubleTap)
            && (self.quit || self.dock.settled() || !matches!(position, Shown::At(_)))
        {
            return;
        }
        let [native, waited, wake] = peek.surfaces.step(now, event);
        for effect in [native, waited].into_iter().flatten() {
            let ask = match effect {
                Effect::AskPanel { opening, ask } => {
                    let Shown::At(position) = position else {
                        unreachable!("open requires a placed dock")
                    };
                    debug_assert_eq!(ask.tab, Tab::Chat, "the existing field serves Chat only");
                    self.capture.revoke();
                    TypingAsk::Open {
                        opening: opening.id(),
                        position,
                    }
                }
                Effect::HidePanel { opening, restore } => TypingAsk::Hide {
                    opening: opening.id(),
                    restore,
                },
                Effect::ShowWindow { .. } | Effect::HideWindow(_) | Effect::Wake(_) => {
                    unreachable!("this host requests only the Chat field")
                }
            };
            self.owed.push(Owed::Next(Next::Typing(ask)));
        }
        if !self.quit
            && !self.dock.settled()
            && let Some(mask) = &mut peek.mask
        {
            let want = peek.surfaces.wanted().peek;
            if mask.requested != want {
                mask.requested = want;
                self.owed.push(Owed::Next(Next::Peek(want)));
            }
            if let Some(Effect::Wake(at)) = wake {
                self.owed.push(Owed::Next(Next::Wake(at)));
            }
        }
    }

    pub(super) fn typed(&mut self, event: TypingEvent, now: Instant) {
        let (id, report) = match event {
            TypingEvent::Shown(id) => (id, PanelReport::Shown),
            TypingEvent::Activated(id) => (id, PanelReport::Activated),
            TypingEvent::Refused(id) => (id, PanelReport::Refused),
            TypingEvent::Deactivated(id, front) => (id, PanelReport::Left(front)),
            TypingEvent::Dismissed(id) => (id, PanelReport::Dismissed),
        };
        if let Some(panel) = self.panel().filter(|p| p.opening.id() == id) {
            self.surface(Event::Panel(panel.opening, report), now);
        }
    }

    /// Ends the host once; late receipts and requests cannot revive it.
    pub(super) fn close_panel(&mut self) -> Option<Next> {
        let panel = self.peek.take()?.surfaces.panel()?;
        Some(Next::Typing(TypingAsk::Hide {
            opening: panel.opening.id(),
            restore: false,
        }))
    }
}
