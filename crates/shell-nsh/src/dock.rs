//! The pill, the bare peek and Kumo on it share the overlay and its confirmed placement.

use kumochi_shell_core::presence::geometry::peek::{RoundedRect, Visibility};
use nsh_base::theme;
use nsh_core::element::{NativeView, ParentElement, Signal, Styled, View, px, view};

use crate::platform::shell::{DockGeometry, Told};
use crate::ui::card;
use crate::ui::kumo::{self, Preset};
use crate::ui::theme::Tone;

pub(super) fn content(
    marker: NativeView,
    geometry: Signal<Option<DockGeometry>>,
    facts: Signal<Told>,
    preset: Option<Preset>,
) -> View {
    let placed = |surface: View, select: fn(DockGeometry) -> Option<RoundedRect>| {
        surface.absolute().style_with(move |s| {
            let bounds = geometry
                .get()
                .and_then(|g| select(g).map(|shape| g.local_shape(shape)));
            let Some([x, y, w, h, radius]) = bounds else {
                return s.hidden();
            };
            s.left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .rounded(px(radius))
        })
    };
    let pill = view().bg(|| {
        let theme = theme();
        theme.color(Tone::Mark.token()).unwrap_or(theme.primary)
    });
    view()
        .child(marker.absolute().w(px(0.)).h(px(0.)))
        .children([
            placed(pill, |g| g.visibility.map(|_| g.shapes.pill())),
            placed(card::solid(), |g| {
                (g.visibility == Some(Visibility::Open)).then(|| g.shapes.card())
            }),
        ])
        .children(kumo::view::on_peek(facts, geometry, preset))
}
