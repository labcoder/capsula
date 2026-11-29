//! The dock's line, the smallest stand-in for the dock's view: the window is the line's slot, so
//! the line covers the slot's own device pixels at the window's scale, the ones the core cut the
//! hit band from.

use kumochi_shell_core::presence::line::machine::{LineFrame, slot};
use nsh_base::theme;
use nsh_core::element::{
    Component, IntoElement, NoEvent, Props, Scope, Styled, pixel_ratio, px, view,
};

use crate::ui::theme::Tone;

#[derive(Clone, PartialEq, Props)]
pub(crate) struct DockLineProps {}

/// The line, in the window's points: its device pixels over the scale the window had when the
/// root mounted, which the band is cut at too.
pub(crate) struct DockLine;

impl Component for DockLine {
    type Props = DockLineProps;
    type Event = NoEvent;

    fn view(_: DockLineProps, _: Scope<NoEvent>) -> impl IntoElement {
        let scale = pixel_ratio();
        let [width, height] = slot(scale);
        let [x, y, w, h] = LineFrame::in_slot([0, 0, width, height], scale)
            .paint
            .map(|pixels| px(f32::from(i16::try_from(pixels).unwrap_or_default()) / scale));
        let theme = theme();
        view()
            .absolute()
            .left(x)
            .top(y)
            .w(w)
            .h(h)
            .bg(theme.color(Tone::Mark.token()).unwrap_or(theme.primary))
    }
}
