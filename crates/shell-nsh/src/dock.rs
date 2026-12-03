//! The dock's physical line in window-local points, empty until Windows confirms its placement.

use nsh_base::theme;
use nsh_core::element::{IntoElement, Signal, Styled, px, view};

use crate::platform::shell::DockGeometry;
use crate::ui::theme::Tone;

pub(super) fn line(geometry: Signal<Option<DockGeometry>>) -> impl IntoElement {
    let edge = move |i: usize| px(geometry.get().map_or(0.0, |g| g.local_paint()[i]));
    let theme = theme();
    view()
        .absolute()
        .left(move || edge(0))
        .top(move || edge(1))
        .w(move || edge(2))
        .h(move || edge(3))
        .bg(theme.color(Tone::Mark.token()).unwrap_or(theme.primary))
}
