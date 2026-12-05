//! The shared ground, its edge light and the peek's full-size, passive text.

use std::sync::{Arc, Weak};

use kumochi_protocol::constants::DEFAULT_ASSISTANT_NAME;
use kumochi_shell_core::presence::geometry::peek::{RETRY_HEIGHT, RETRY_TOP, RETRY_WIDTH};
use kumochi_shell_core::strings::{Strings, Text};
use nsh_base::theme;
use nsh_core::element::{
    Accessible, BoxShadow, FontWeight, Interactive, Memo, ParentElement, SharedString, Signal,
    Styled, View, cleanup, color, computed, effect, px, run_on_main_thread, text, view, when,
};
use nsh_core::{AccessibilityRole, WindowsBackdrop};

use crate::platform::shell::{DockGeometry, PeekCopy};
use crate::ui::motion::Reveal;
use crate::ui::theme::{Backdrop, Size, Tone};

fn surface(layer: View, reveal: Reveal) -> View {
    layer.absolute().style_with(move |s| {
        let Some([left, top, width, height, radius]) = reveal.bounds.get() else {
            return s.hidden();
        };
        s.left(px(left))
            .top(px(top))
            .w(px(width))
            .h(px(height))
            .rounded(px(radius))
    })
}

/// The peek's and the panel's one ground: the `glass` tint over the system's blur when Blurred is
/// asked for, the opaque `background` otherwise, both with a hairline. It must stay a plain
/// sibling: a filter, an offscreen layer or a rounded clip around it would lose or spill the blur.
pub(crate) fn ground(reveal: Reveal, backdrop: Memo<Backdrop>) -> View {
    let blurred = move || backdrop.get() == Backdrop::Blurred;
    // shortcut: Blurred is a request; a window whose blur NativeShell can't make shows the tint
    // over unblurred content and the app isn't told. Report a gap seen on a real machine upstream.
    let ground = view()
        .bg(move || {
            let t = theme();
            match t.color(Tone::Glass.token()) {
                Some(glass) if blurred() => glass,
                _ => t.background,
            }
        })
        .windows_backdrop(move || blurred().then(WindowsBackdrop::default))
        .border_1()
        .border_color(|| theme().border);
    surface(ground, reveal).opacity(move || {
        if reveal.reduced() {
            reveal.visible()
        } else {
            1.0
        }
    })
}

pub(crate) fn contact(geometry: Signal<Option<DockGeometry>>, reveal: Reveal) -> View {
    view()
        .absolute()
        .accessibility_elements_hidden(true)
        .rounded_full()
        .style_with(|s| {
            let t = theme();
            let tint = t.color(Tone::KumoMid.token()).unwrap_or(t.primary);
            s.bg(tint).shadow([BoxShadow {
                blur: px(5.0),
                color: color(tint).into(),
                ..BoxShadow::default()
            }])
        })
        .style_with(move |s| {
            let Some(g) = geometry.get().filter(|g| g.visibility.is_some()) else {
                return s.hidden();
            };
            let p = reveal.visible();
            let strength = if reveal.reduced() {
                p * 0.4
            } else {
                let beat = (p / 0.8).min(1.0);
                4.0 * beat * (1.0 - beat)
            };
            if strength <= 0.0 {
                return s.hidden();
            }
            let [left, top, width, height, _] = g.local_shape(g.shapes.pill());
            let (across, down) = if width >= height {
                (9.0, 2.0)
            } else {
                (2.0, 9.0)
            };
            s.left(px(left + (width - across) * 0.5))
                .top(px(top + (height - down) * 0.5))
                .w(px(across))
                .h(px(down))
                .opacity(strength)
        })
}

fn state_line(copy: Memo<PeekCopy>) -> nsh_core::element::Text {
    let detail = text(move || copy.with(|c| c.first_parts().1.to_owned()))
        .font_weight(FontWeight::NORMAL)
        .text_color(|| theme().muted_foreground);
    text(move || copy.with(|c| c.first_parts().0.to_owned()))
        .absolute()
        .top(px(27.0))
        .left(px(12.0))
        .right(px(12.0))
        .text_center()
        .truncate()
        .accessible(true)
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(|| px(theme().number(Size::TextBody.token()).unwrap_or(14.0)))
        .line_height(|| px(theme().number(Size::LeadingBody.token()).unwrap_or(20.0)))
        .text_color(move || {
            if copy.with(|c| c.destructive) {
                theme().destructive
            } else {
                theme().foreground
            }
        })
        .child(detail)
}

pub(crate) fn lines(
    card: Memo<Option<[f32; 3]>>,
    copy: Memo<PeekCopy>,
    reveal: Reveal,
    publish: fn(Weak<u64>),
) -> View {
    let strings = Strings::english();
    let open = strings.with_app(Text::OpenApp);
    let open_hint = strings.with_app(Text::PeekKeyboardOpen);
    let retry_name = SharedString::from(strings.get(Text::Retry));
    let retry_hint = SharedString::from(strings.get(Text::PeekKeyboardRetry));
    let first = when(
        move || {
            let Some([x, y, width]) = card.get() else {
                return false;
            };
            let Some([left, top, across, down, _]) = reveal.bounds.get() else {
                return false;
            };
            reveal.words() > 0.0
                && (left..left + across).contains(&(x + width * 0.5))
                && (top..top + down).contains(&(y + 37.0))
        },
        move || state_line(copy),
    );
    let retry = computed(move || {
        let id = copy.with(|c| (!c.second.is_empty()).then_some(c.retry).flatten())?;
        let [_, _, width, height, _] = reveal.bounds.get()?;
        (reveal.open()
            && reveal.words() >= 1.0
            && width >= RETRY_WIDTH
            && height >= RETRY_TOP + RETRY_HEIGHT)
            .then_some(id)
    });
    let row = when(
        move || copy.with(|c| !c.second.is_empty() && (c.retry.is_none() || retry.get().is_some())),
        move || {
            effect(move || {
                if let Some(id) = retry.get() {
                    let visible = Arc::new(id);
                    let offer = Arc::downgrade(&visible);
                    cleanup(move || drop(visible));
                    drop(run_on_main_thread(move || publish(offer)));
                }
            });
            let retry_name = retry_name.clone();
            let retry_hint = retry_hint.clone();
            let second = text(move || copy.with(|c| c.second.clone()))
                .role(AccessibilityRole::Text)
                .optional_label(move || retry.get().map(|_| retry_name.clone()))
                .optional_hint(move || retry.get().map(|_| retry_hint.clone()))
                .text_center()
                .truncate()
                .text_size(|| px(theme().number(Size::TextCaption.token()).unwrap_or(12.0)))
                .line_height(|| px(theme().number(Size::LeadingCaption.token()).unwrap_or(16.0)))
                .style_with(move |s| {
                    if copy.with(|c| c.retry.is_some()) {
                        s.text_color(theme().primary).underline()
                    } else {
                        s.text_color(theme().muted_foreground)
                    }
                });
            view()
                .absolute()
                .top(px(RETRY_TOP))
                .h(px(RETRY_HEIGHT))
                .justify_center()
                .style_with(move |s| {
                    if copy.with(|c| c.retry.is_some()) {
                        let width = card.get().map_or(0.0, |[_, _, width]| width);
                        s.left(px((width - RETRY_WIDTH) * 0.5)).w(px(RETRY_WIDTH))
                    } else {
                        s.left(px(12.0)).right(px(12.0))
                    }
                })
                .child(second)
        },
    );
    let canvas = view()
        .absolute()
        .role(AccessibilityRole::Group)
        .label(open)
        .hint(open_hint)
        .style_with(move |s| {
            let Some([x, y, width]) = card.get() else {
                return s.hidden();
            };
            let Some([left, top, ..]) = reveal.bounds.get() else {
                return s.hidden();
            };
            s.left(px(x - left))
                .top(px(y - top))
                .w(px(width))
                .h(px(RETRY_TOP + RETRY_HEIGHT))
        })
        .child(first)
        .child(row);
    surface(view(), reveal)
        .overflow_hidden()
        .role(AccessibilityRole::Group)
        .label(DEFAULT_ASSISTANT_NAME)
        .accessibility_elements_hidden(move || !reveal.open())
        .opacity(move || reveal.words())
        .child(canvas)
}
