//! The opaque Solid surface for the peek.

use nsh_base::theme;
use nsh_core::element::{Styled, View, view};

pub(crate) fn solid() -> View {
    view().bg(|| theme().background)
}
