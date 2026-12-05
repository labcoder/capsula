//! The transparent Chat content above the dock's glass. Its composer reports committed edits
//! only; the owner keeps the draft across window lifetimes. Enter never submits it.

use crate::ui::{motion::ComposerFrame, theme::Size};
use kumochi_shell_core::strings::{Strings, Text};
use nsh_base::theme;
use nsh_core::desktop::{WindowAttributes, WindowFrameStyle};
use nsh_core::element::{
    Accessible, Element, ElementRef, Interactive, IntoElement, ParentElement, Styled, color,
    computed, input, px, view,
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

pub(crate) fn composer_layer(
    frame: impl Fn() -> Option<ComposerFrame> + 'static,
    content: impl IntoElement,
) -> impl IntoElement {
    // shortcut: the clip is local to the field's frame until glass and editor share a presentation.
    let frame = computed(frame);
    view()
        .absolute()
        .overflow_hidden()
        .style_with(move |s| {
            let Some(f) = frame.get() else {
                return s.opacity(0.0);
            };
            let [x, y, width, height, radius] = f.glass;
            s.left(px(x - f.panel[0]))
                .top(px(y - f.panel[1]))
                .w(px(width))
                .h(px(height))
                .rounded(px(radius))
                .opacity(f.opacity)
        })
        .child(
            view()
                .absolute()
                .style_with(move |s| {
                    let Some(f) = frame.get() else { return s };
                    let [x, y, width, height, _] = f.panel;
                    s.left(px(x - f.glass[0]))
                        .top(px(y - f.glass[1]))
                        .w(px(width))
                        .h(px(height))
                })
                .child(content),
        )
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
    let hint = Strings::english().get(Text::ChatEmpty);
    view().size_full().child(
        input()
            .element_ref(&field)
            // The name a screen reader says as Chat opens and focuses it.
            .label(hint.clone())
            .placeholder(hint)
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
            // Muted text falls under 4.5:1 on Dusk glass over a light desktop; three quarters of the ink holds it.
            .placeholder_color(|| color(theme().foreground.opacity(0.75)))
            .rounded(|| px(theme().number(Size::RadiusBox.token()).unwrap_or(8.0)))
            .bg(|| theme().muted)
            .text_color(|| theme().foreground)
            .focus(|s| {
                s.outline(px(2.0))
                    .outline_offset(px(2.0))
                    .outline_color(|| theme().primary)
            }),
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

    struct Withdrawing;

    impl Component for Withdrawing {
        type Props = ();
        type Event = NoEvent;

        fn view((): (), _: Scope<NoEvent>) -> impl IntoElement {
            view().size_full().child(composer_layer(
                || {
                    Some(ComposerFrame {
                        glass: [50.0, 22.0, 484.0, 553.0, 21.5],
                        panel: [32.0, 24.0, 520.0, 600.0, 22.0],
                        opacity: 0.8,
                    })
                },
                field(element_ref(), String::new(), |_| {}, || {}, || {}),
            ))
        }
    }

    #[test]
    fn the_moving_glass_clips_the_final_size_composer_in_panel_coordinates() {
        let mut core = Core::new(
            DWriteTextEngine::default(),
            Extent::new(Points(520.0), Points(600.0)),
        );
        core.set_tokens(palette::tokens().expect("the product theme"));
        core.mount_root(&Root::new::<Withdrawing>(|| ()));
        let items = core.commit().expect("the composer mounted").items;
        let input = items
            .iter()
            .find_map(|i| match i {
                MountItem::Input { id, .. } => Some(*id),
                _ => None,
            })
            .expect("the editor stays mounted");
        let mut id = input;
        let mut origin = nsh_core::Point::new(Points::ZERO, Points::ZERO);
        let mut clipped = None;
        loop {
            let frame = items.iter().rev().find_map(|i| match i {
                MountItem::Frame { id: node, frame } if *node == id => Some(frame),
                _ => None,
            });
            if let Some(f) = frame {
                origin.x += f.origin.x;
                origin.y += f.origin.y;
                if let Some(style) = items.iter().rev().find_map(|i| match i {
                    MountItem::ViewStyle { id: node, style } if *node == id => Some(style),
                    _ => None,
                }) && style.overflow_hidden
                    && id != input
                {
                    clipped = Some((f.origin, f.size, style.border_radius));
                }
            }
            let Some(parent) = items.iter().rev().find_map(|i| match i {
                MountItem::Insert { parent, child, .. } if *child == id => Some(*parent),
                _ => None,
            }) else {
                break;
            };
            id = parent;
        }
        assert_eq!(
            origin,
            nsh_core::Point::new(Points(20.0), Points(536.0)),
            "the editor does not travel with the mask"
        );
        assert_eq!(
            clipped,
            Some((
                nsh_core::Point::new(Points(18.0), Points(-2.0)),
                Extent::new(Points(484.0), Points(553.0)),
                Points(21.5)
            )),
            "part of the editor would otherwise paint below the rounded glass"
        );
    }

    impl Component for Composer {
        type Props = ();
        type Event = NoEvent;

        fn view((): (), _: Scope<NoEvent>) -> impl IntoElement {
            let frame = [0.0, 0.0, 520.0, 600.0, 22.0];
            composer_layer(
                move || {
                    Some(ComposerFrame {
                        glass: frame,
                        panel: frame,
                        opacity: 1.0,
                    })
                },
                field(element_ref(), "Ag".into(), |_| {}, || {}, || {}),
            )
        }
    }

    #[test]
    fn chat_opens_on_a_composer_a_screen_reader_can_name() {
        let mut core = Core::new(
            DWriteTextEngine::default(),
            Extent::new(Points(520.0), Points(600.0)),
        );
        core.set_tokens(palette::tokens().expect("the product theme"));
        core.mount_root(&Root::new::<Composer>(|| ()));
        let items = core.commit().expect("the composer mounted").items;
        let input = items
            .iter()
            .find_map(|i| match i {
                MountItem::Input { id, .. } => Some(*id),
                _ => None,
            })
            .expect("the editor");
        let label = items.iter().rev().find_map(|i| match i {
            MountItem::ViewProps { id, props } if *id == input => props.accessibility.label.clone(),
            _ => None,
        });
        assert_eq!(
            label.as_deref(),
            Some("Start a conversation."),
            "Narrator says only \"Edit\" for a field without a name"
        );
    }

    #[test]
    fn the_focused_composer_draws_a_two_point_outline_with_a_two_point_gap() {
        let mut core = Core::new(
            DWriteTextEngine::default(),
            Extent::new(Points(520.0), Points(600.0)),
        );
        core.set_tokens(palette::tokens().expect("the product theme"));
        core.set_appearance(Look::Day.appearance());
        core.mount_root(&Root::new::<Composer>(|| ()));
        let initial = core.commit().expect("the composer mounted");
        let fields: Vec<_> = initial
            .items
            .iter()
            .filter_map(|item| match item {
                MountItem::Input { id, .. } => Some(*id),
                _ => None,
            })
            .collect();
        let [input] = fields.as_slice() else {
            panic!("the composer should be the only input");
        };
        let input = *input;
        assert!(
            !initial.items.iter().any(|item| {
                let id = match item {
                    MountItem::ViewProps { id, .. } | MountItem::Events { id, .. }
                        if *id != input =>
                    {
                        id
                    }
                    _ => return false,
                };
                let press = initial.items.iter().any(|item| {
                    matches!(
                        item, MountItem::Events { id: node, events }
                            if node == id && events.contains(nsh_core::EventKind::Press)
                    )
                });
                initial
                    .items
                    .iter()
                    .rev()
                    .find_map(|item| match item {
                        MountItem::ViewProps { id: node, props } if node == id => {
                            Some(props.focus_stop(press))
                        }
                        _ => None,
                    })
                    .unwrap_or(press)
            }),
            "the composer must have no additional Tab stop"
        );
        core.set_states(input, nsh_core::tailwind::state::FOCUSED);
        let focused = core.commit().expect("the focused style");
        let outline = focused
            .items
            .iter()
            .rev()
            .find_map(|item| match item {
                MountItem::ViewStyle { id, style } if *id == input => Some(style.outline),
                _ => None,
            })
            .expect("the editor's outline");
        assert_eq!((outline.width, outline.offset), (Points(2.0), Points(2.0)));
        assert_eq!(outline.color.0, 0x4F48_C9FF);

        core.set_states(input, 0);
        core.run_frame(nsh_core::time::now());
        let unfocused = core.commit().expect("the unfocused style");
        assert!(unfocused.items.iter().any(|item| matches!(
            item, MountItem::ViewStyle { id, style } if *id == input && !style.outline.is_visible()
        )));
    }

    #[test]
    fn composer_mounts_readable_centered_native_text_at_96_and_144_dpi() {
        for ratio in [1.0, 1.5] {
            for (look, ink, hint) in [
                (Look::Day, 0x1B1A_2BFF, 0x1B1A_2BBF),
                (Look::Dusk, 0xF5F3_FFFF, 0xF5F3_FFBF),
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
