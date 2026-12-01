//! The typing panel's field, the one surface that takes typing. The draft lives in the field
//! alone: Enter keeps it, nothing reads or logs it, and Escape outside a composition dismisses the
//! panel.

use kumochi_shell_core::strings::{Strings, Text};
use nsh_core::element::{Element, ElementRef, IntoElement, Styled, input};

/// The field filling its panel, carrying `field` for the focus, with `dismiss` run on Escape.
pub(crate) fn field(field: ElementRef, dismiss: impl Fn() + 'static) -> impl IntoElement {
    input()
        .element_ref(&field)
        .placeholder(Strings::english().get(Text::ChatEmpty))
        .on_key_press(move |key: &str| {
            if key == "Escape" {
                dismiss();
            }
        })
        .size_full()
}
