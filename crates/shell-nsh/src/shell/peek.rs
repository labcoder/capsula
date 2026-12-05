use std::num::NonZeroU64;
use std::time::Instant;

use kumochi_shell_core::presence::dock::Shown;
use kumochi_shell_core::presence::geometry::Position;
use kumochi_shell_core::presence::geometry::peek::{RoundedRect, Shapes, Visibility};
use kumochi_shell_core::presence::wanted::{
    DockState, Effect, Event, PanelReport, PanelStatus, PeekEvent, Surfaces, Tab,
};

use super::{Next, Owed, Shell, TypingAsk, TypingEvent};

/// One reducer decision: the picture to draw and the input the proxy may own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Presentation {
    pub panel: Option<u64>,
    pub peek: Option<Visibility>,
}

impl Presentation {
    pub(crate) fn place(self, mut g: DockGeometry) -> DockGeometry {
        (g.panel, g.visibility) = if g.preview.is_some() {
            (None, Some(Visibility::Rest))
        } else {
            (self.panel, self.peek)
        };
        g
    }
}

/// Asking for Chat does not grant its pixels until the live arrival takes the dock.
#[derive(Default)]
pub(crate) struct DockPicture {
    wanted: Presentation,
    admitted: Option<u64>,
}

impl DockPicture {
    pub(crate) fn request(&mut self, wanted: Presentation) {
        self.wanted = wanted;
        self.admitted = self.admitted.filter(|id| Some(*id) == wanted.panel);
    }

    pub(crate) fn admit(&mut self, ticket: u64) {
        if self.wanted.panel == Some(ticket) {
            self.admitted = Some(ticket);
        }
    }

    pub(crate) fn current(&self) -> Presentation {
        Presentation {
            panel: self.admitted,
            peek: self.wanted.peek,
        }
    }
}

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
    pub proxy: [i32; 4],
    /// The opening whose glass this confirmed overlay can draw.
    pub panel: Option<u64>,
    pub visibility: Option<Visibility>,
    /// A native-confirmed peek opening, held across refreshes but not a close.
    pub peek_opening: Option<NonZeroU64>,
}

impl DockGeometry {
    pub(crate) fn new(
        position: Position,
        area: [i32; 4],
        scale: f32,
        visibility: Option<Visibility>,
    ) -> Option<Self> {
        let shapes = position.peek_shapes(area, scale)?;
        let proxy = shapes.envelope(area, scale);
        Some(Self {
            position,
            preview: None,
            area,
            scale,
            shapes,
            envelope: shapes.panel_envelope(area, scale),
            proxy,
            panel: None,
            visibility,
            peek_opening: None,
        })
    }

    /// The peek's card is what shows: open, with no panel grown from it and no drag preview.
    pub(crate) fn peek_open(&self) -> bool {
        self.visibility == Some(Visibility::Open) && self.panel.is_none() && self.preview.is_none()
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
    hiding: Option<u64>,
}

#[derive(Debug)]
struct Mask {
    confirmed: Option<Visibility>,
    requested: Presentation,
}

impl Default for Peek {
    fn default() -> Self {
        Self {
            surfaces: Surfaces::unplaced(),
            mask: None,
            hiding: None,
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
                requested: Presentation {
                    panel: g.panel,
                    peek: g.visibility,
                },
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
        if matches!(
            event,
            Event::PeekClicked | Event::DoubleTap | Event::TrayClicked | Event::TrayOpen
        ) && (self.quit || self.dock.settled() || !matches!(position, Shown::At(_)))
        {
            return;
        }
        let [native, waited, wake] = peek.surfaces.step(now, event);
        if !self.quit
            && !self.dock.settled()
            && let Some(mask) = &mut peek.mask
        {
            let want = Presentation {
                panel: peek.surfaces.panel().map(|p| p.opening.id()),
                peek: peek.surfaces.wanted().peek,
            };
            if mask.requested != want {
                mask.requested = want;
                self.owed.push(Owed::Next(Next::Present(want)));
            }
        }
        for effect in [native, waited].into_iter().flatten() {
            let ask = match effect {
                Effect::AskPanel { opening, ask } => {
                    let Shown::At(position) = position else {
                        unreachable!("open requires a placed dock")
                    };
                    debug_assert_eq!(ask.tab, Tab::Chat, "the existing field serves Chat only");
                    self.capture.revoke();
                    peek.hiding = None;
                    TypingAsk::Open {
                        opening: opening.id(),
                        position,
                    }
                }
                Effect::HidePanel { opening, restore } => {
                    self.capture.revoke();
                    peek.hiding = Some(opening.id());
                    TypingAsk::Hide {
                        opening: opening.id(),
                        restore,
                    }
                }
                Effect::ShowWindow { .. } | Effect::HideWindow(_) | Effect::Wake(_) => {
                    unreachable!("this host requests only the Chat field")
                }
            };
            self.owed.push(Owed::Next(Next::Typing(ask)));
        }
        if !self.quit
            && !self.dock.settled()
            && peek.mask.is_some()
            && let Some(Effect::Wake(at)) = wake
        {
            self.owed.push(Owed::Next(Next::Wake(at)));
        }
    }

    pub(super) fn typed(&mut self, event: TypingEvent, now: Instant) {
        let (id, report) = match event {
            TypingEvent::Hidden(id) => {
                if let Some(peek) = &mut self.peek
                    && peek.hiding == Some(id)
                {
                    peek.hiding = None;
                }
                return;
            }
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

    pub(super) fn panel_hiding(&self) -> bool {
        self.peek.as_ref().is_some_and(|p| p.hiding.is_some())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_chat_preserves_the_last_presented_peek_in_screen_space() {
        let peek = DockGeometry::new(
            Position::TopCenter,
            [0, 0, 1440, 900],
            1.0,
            Some(Visibility::Open),
        )
        .expect("valid monitor");
        let presented = peek.local_shape(peek.shapes.card());
        let panel = Presentation {
            panel: Some(1),
            peek: None,
        }
        .place(peek);
        assert_eq!(
            presented.map(f32::to_bits),
            panel.local_shape(panel.shapes.card()).map(f32::to_bits)
        );
        assert_eq!(peek.envelope, panel.envelope);
    }

    #[test]
    fn the_picture_outgrows_the_proxy_without_expanding_its_input() {
        let dock = DockGeometry::new(
            Position::TopCenter,
            [0, 0, 1440, 900],
            1.0,
            Some(Visibility::Open),
        )
        .expect("valid monitor");
        assert_eq!(dock.proxy, [518, 0, 404, 188]);
        assert_eq!(dock.envelope, [428, 0, 584, 656]);
    }

    #[test]
    fn a_cancelled_arrival_cannot_draw_over_fullscreen_or_a_later_opening() {
        let mut picture = DockPicture::default();
        let panel = |id| Presentation {
            panel: Some(id),
            peek: Some(Visibility::Rest),
        };
        picture.request(panel(1));
        assert_eq!(
            picture.current(),
            Presentation {
                panel: None,
                peek: Some(Visibility::Rest)
            }
        );
        picture.request(Presentation::default());
        picture.admit(1);
        assert_eq!(picture.current(), Presentation::default());
        picture.request(panel(2));
        picture.admit(2);
        picture.admit(1);
        assert_eq!(picture.current(), panel(2));
    }
}
