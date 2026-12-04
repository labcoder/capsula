//! The transparent Chat content above the dock's glass. Its composer reports committed edits
//! only; the owner keeps the draft across window lifetimes. Enter never submits it.

use crate::ui::theme::Size;
use kumochi_shell_core::strings::{Strings, Text};
use nsh_base::theme;
use nsh_core::desktop::{WindowAttributes, WindowFrameStyle};
use nsh_core::element::{
    Element, ElementRef, Interactive, IntoElement, ParentElement, Styled, input, px, view,
};

/// The overlay owns the one glass. The text window contributes no backdrop, shadow or chrome.
pub(crate) fn panel_window_attributes() -> WindowAttributes {
    let mut attrs = WindowAttributes::default();
    attrs.transparent = Some(true);
    attrs.shadow = Some(false);
    attrs.frame = Some(WindowFrameStyle::None);
    attrs.closable = Some(false);
    attrs.resizable = Some(false);
    attrs.movable = Some(false);
    attrs
}

/// The composer in the empty conversation; the backdrop and Kumo belong to the overlay.
pub(crate) fn field(
    field: ElementRef,
    draft: String,
    changed: impl Fn(&str) + 'static,
    focused: impl Fn() + 'static,
    dismiss: impl Fn() + 'static,
) -> impl IntoElement {
    let inset = || px(theme().number(Size::PadPanel.token()).unwrap_or(16.0));
    view().size_full().child(
        input()
            .element_ref(&field)
            .placeholder(Strings::english().get(Text::ChatEmpty))
            .default_value(draft)
            .on_change(changed)
            .on_focus(focused)
            .on_key_press(move |key: &str| {
                if key == "Escape" {
                    dismiss();
                }
            })
            .absolute()
            .left(inset)
            .right(inset)
            .bottom(inset)
            .h(px(44.0))
            .px(px(12.0))
            .rounded(|| px(theme().number(Size::RadiusBox.token()).unwrap_or(8.0)))
            .bg(|| theme().muted)
            .text_color(|| theme().foreground),
    )
}
