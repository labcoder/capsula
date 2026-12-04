//! The transparent Chat content above the dock's glass. Its composer reports committed edits
//! only; the owner keeps the draft across window lifetimes. Enter never submits it.

use crate::ui::theme::Size;
use kumochi_shell_core::strings::{Strings, Text};
use nsh_base::theme;
use nsh_core::desktop::{WindowAttributes, WindowFrameStyle};
use nsh_core::element::{
    Element, ElementRef, Interactive, IntoElement, ParentElement, Styled, color, input, px, view,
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
            .min_h(px(44.0))
            .p(px(12.0))
            .text_size(|| px(theme().number(Size::TextBody.token()).unwrap_or(14.0)))
            .line_height(|| px(theme().number(Size::LeadingBody.token()).unwrap_or(20.0)))
            .placeholder_color(|| color(theme().muted_foreground))
            .rounded(|| px(theme().number(Size::RadiusBox.token()).unwrap_or(8.0)))
            .bg(|| theme().muted)
            .text_color(|| theme().foreground),
    )
}

#[cfg(test)]
mod tests {
    use nsh_core::element::{Component, Environment, NoEvent, Root, Scope, element_ref};
    use nsh_core::{Core, MountItem, Points, Size as Extent};
    use nsh_platform_windows::DWriteTextEngine;

    use super::*;
    use crate::ui::theme::{self as palette, Look};

    struct Composer;

    impl Component for Composer {
        type Props = ();
        type Event = NoEvent;

        fn view((): (), _: Scope<NoEvent>) -> impl IntoElement {
            field(element_ref(), "Ag".into(), |_| {}, || {}, || {})
        }
    }

    #[test]
    fn composer_mounts_readable_centered_native_text_at_96_and_144_dpi() {
        for ratio in [1.0, 1.5] {
            for (look, ink, hint) in [
                (Look::Day, 0x1B1A_2BFF, 0x5553_6BFF),
                (Look::Dusk, 0xF5F3_FFFF, 0xB4B1_C9FF),
            ] {
                let mut core = Core::new(
                    DWriteTextEngine::default(),
                    Extent::new(Points(520.0), Points(600.0)),
                );
                core.set_environment(Environment {
                    pixel_ratio: ratio,
                    ..Default::default()
                });
                core.set_tokens(palette::tokens().expect("the product theme"));
                core.set_appearance(look.appearance());
                core.mount_root(&Root::new::<Composer>(|| ()));
                let items = core.commit().expect("the field mounted").items;
                let (id, config) = items
                    .iter()
                    .rev()
                    .find_map(|item| match item {
                        MountItem::Input { id, config } => Some((*id, config)),
                        _ => None,
                    })
                    .expect("one native editor");
                let frame = items
                    .iter()
                    .rev()
                    .find_map(|item| match item {
                        MountItem::Frame { id: placed, frame } if *placed == id => Some(frame),
                        _ => None,
                    })
                    .expect("the field's hit box");
                let content = items
                    .iter()
                    .rev()
                    .find_map(|item| match item {
                        MountItem::InputContent {
                            id: placed,
                            content,
                        } if *placed == id => Some(content),
                        _ => None,
                    })
                    .expect("the editing rectangle");
                let top = content.origin.y.0;
                let height = content.size.height.0;
                let bottom = frame.size.height.0 - top - height;
                assert_eq!(
                    (top, height, bottom),
                    (12.0, 20.0, 12.0),
                    "native editing area in points at {ratio}x"
                );
                assert_eq!(
                    (config.style.font_size, config.style.line_height),
                    (Points(14.0), Points(20.0)),
                    "native font in points at {ratio}x"
                );
                assert_eq!(config.style.color.0, ink, "{look:?} at {ratio}x");
                assert_eq!(
                    config.placeholder_color.map(|c| c.0),
                    Some(hint),
                    "{look:?} at {ratio}x"
                );
            }
        }
    }
}
