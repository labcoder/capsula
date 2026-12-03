//! Pointer input for the dock's per-pixel proxy. Only confirmed geometry owns a press.

use std::cell::Cell;

use kumochi_shell_core::platform::presence::{HoverBoundary, is_promoted_mouse, signed_words};
use kumochi_shell_core::presence::geometry::peek::{Click, Hit, Press};
use kumochi_shell_core::presence::wanted::PeekEvent;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::{
    WM_CANCELMODE, WM_CAPTURECHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
};

use super::binding;
use crate::platform::shell::{DockGeometry, NativeEvent};

/// Left button held in a mouse move's `wParam`.
const MK_LBUTTON: usize = 1;

#[derive(Default)]
pub(super) struct Pointer {
    geometry: Cell<Option<DockGeometry>>,
    pressed: Cell<Option<Press>>,
    tracked: HoverBoundary,
    // A promoted press also needs leave tracking, but doesn't hold the peek open.
    hovered: Cell<bool>,
}

impl Pointer {
    pub(super) fn set(&self, geometry: Option<DockGeometry>) {
        let geometry = geometry.filter(|g| g.visibility.is_some());
        let previous = self.geometry.replace(geometry);
        if previous != geometry {
            self.pressed.set(None);
        }
        if previous.map(|g| g.envelope) != geometry.map(|g| g.envelope) {
            self.leave();
        }
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the pointer is either inside or outside the owned rows"
    )]
    fn hover(&self, inside: bool) {
        // A Gate preset holds its peek open, so a pointer that leaves it tells nothing.
        let held = !inside && super::super::KUMO.get().is_some();
        if self.hovered.replace(inside) != inside && !held {
            binding::tell(NativeEvent::Pointer(if inside {
                PeekEvent::HoverEntered
            } else {
                PeekEvent::HoverLeft
            }));
        }
    }

    fn leave(&self) {
        self.pressed.set(None);
        self.tracked.reset();
        self.hover(false);
    }

    fn hit(&self, lparam: LPARAM) -> Option<Hit> {
        let g = self.geometry.get()?;
        let [x, y] = signed_words(lparam.0.cast_unsigned());
        let [left, top, ..] = g.envelope;
        g.shapes
            .hit([left.checked_add(x)?, top.checked_add(y)?], g.visibility?)
    }

    fn button(&self, msg: u32, target: Option<Press>) -> Option<NativeEvent> {
        if msg == WM_LBUTTONDOWN {
            self.pressed.set(target);
            return None;
        }
        Some(match self.pressed.take()?.released_on(target)? {
            Click::OpenTyping => NativeEvent::OpenTyping,
            Click::BarTapped => NativeEvent::Pointer(PeekEvent::BarTapped),
        })
    }

    pub(super) fn message(
        &self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        match msg {
            WM_MOUSELEAVE => {
                self.pressed.set(None);
                if self.tracked.on_pointer(hwnd, msg) == Some(false) {
                    self.hover(false);
                }
                return Some(LRESULT(0));
            }
            WM_CANCELMODE | WM_CAPTURECHANGED => {
                self.pressed.set(None);
                return None;
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {}
            _ => return None,
        }
        let g = self.geometry.get()?;
        if super::busy() {
            self.pressed.set(None);
            return Some(LRESULT(0));
        }
        if binding::bounds(hwnd) != Some(g.envelope) {
            self.leave();
            return Some(LRESULT(0));
        }
        let promoted = is_promoted_mouse();
        let target = self.hit(lparam).map(|hit| Press {
            hit,
            touch_or_pen: promoted,
        });
        let needs_track =
            target.is_some() && (msg == WM_LBUTTONDOWN || (msg == WM_MOUSEMOVE && !promoted));
        let tracked = self.tracked.inside()
            || (needs_track && self.tracked.on_pointer(hwnd, WM_MOUSEMOVE) == Some(true));
        if msg == WM_MOUSEMOVE {
            if self.pressed.get() != target || wparam.0 & MK_LBUTTON == 0 {
                self.pressed.set(None);
            }
            self.hover(tracked && !promoted && target.is_some());
        } else if let Some(event) = self.button(msg, target.filter(|_| tracked)) {
            binding::tell(event);
        }
        Some(LRESULT(0))
    }
}

#[cfg(test)]
mod tests {
    use kumochi_shell_core::presence::geometry::{Position, peek::Visibility};

    use super::*;

    #[test]
    fn only_a_matching_click_on_the_confirmed_shape_acts() {
        let pointer = Pointer::default();
        let g = DockGeometry::new(
            Position::TopCenter,
            [-1440, -900, 1440, 900],
            1.0,
            Some(Visibility::Open),
        )
        .expect("the test desktop fits");
        pointer.set(Some(g));
        let point = |x: i16, y: i16| LPARAM(isize::from(x) | (isize::from(y) << 16));
        let (bar, corridor, card, corner) =
            (point(202, 4), point(202, 40), point(62, 94), point(32, 64));
        let button = |message, at, promoted| {
            pointer.button(
                message,
                pointer.hit(at).map(|hit| Press {
                    hit,
                    touch_or_pen: promoted,
                }),
            )
        };
        let click = |down, up, promoted| {
            assert!(button(WM_LBUTTONDOWN, down, promoted).is_none());
            button(WM_LBUTTONUP, up, promoted)
        };
        assert!(click(bar, bar, false).is_none());
        assert!(matches!(
            click(bar, bar, true),
            Some(NativeEvent::Pointer(PeekEvent::BarTapped))
        ));
        assert!(matches!(
            click(card, card, true),
            Some(NativeEvent::OpenTyping)
        ));
        assert!(matches!(
            click(corridor, corridor, false),
            Some(NativeEvent::OpenTyping)
        ));
        assert!(click(corner, corner, false).is_none());
        assert!(click(bar, card, true).is_none());
        assert!(button(WM_LBUTTONUP, bar, true).is_none());
        assert!(button(WM_LBUTTONDOWN, card, false).is_none());
        assert!(button(WM_LBUTTONUP, card, true).is_none());
        for lost in [WM_MOUSELEAVE, WM_CANCELMODE, WM_CAPTURECHANGED] {
            assert!(button(WM_LBUTTONDOWN, card, false).is_none());
            assert_eq!(
                pointer.message(HWND::default(), lost, WPARAM(0), LPARAM(0)),
                (lost == WM_MOUSELEAVE).then_some(LRESULT(0))
            );
            assert!(button(WM_LBUTTONUP, card, false).is_none());
        }
        assert!(button(WM_LBUTTONDOWN, card, false).is_none());
        pointer.set(None);
        pointer.set(Some(g));
        assert!(button(WM_LBUTTONUP, card, false).is_none());
    }
}
