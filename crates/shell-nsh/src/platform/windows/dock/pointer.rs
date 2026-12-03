//! Pointer input for the dock's per-pixel proxy. Only confirmed geometry owns a press.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use kumochi_shell_core::platform::input::{Button, Input, input};
use kumochi_shell_core::platform::keys::dispatch::{EscapeHotkey, Keys};
use kumochi_shell_core::platform::presence::{HoverBoundary, is_promoted_mouse, signed_words};
use kumochi_shell_core::presence::drag::{
    Event,
    bar::{Action, BarDrag},
};
use kumochi_shell_core::presence::geometry::{
    Position,
    peek::{Click, Press},
};
use kumochi_shell_core::presence::wanted::PeekEvent;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::{
    WM_CANCELMODE, WM_CAPTURECHANGED, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY, WM_RBUTTONUP, WM_XBUTTONUP,
};

use super::{KeysUi, binding};
use crate::platform::shell::{DockGeometry, NativeEvent};

/// Left button held in a mouse move's `wParam`.
const MK_LBUTTON: usize = 1;

pub(super) struct Pointer {
    geometry: Cell<Option<DockGeometry>>,
    pressed: Cell<Option<Press>>,
    tracked: HoverBoundary,
    // A promoted press also needs leave tracking, but doesn't hold the peek open.
    hovered: Cell<bool>,
    drag: RefCell<BarDrag>,
    keys: Rc<Keys>,
    lease: Cell<Option<(HWND, EscapeHotkey)>>,
    promoted: Cell<bool>,
}

impl Pointer {
    pub(super) fn new(keys: Option<&KeysUi>) -> Self {
        Self {
            keys: keys.map_or_else(
                || Rc::new(Keys::new(|| false, None)),
                |ui| Rc::clone(&ui.keys),
            ),
            geometry: Cell::default(),
            pressed: Cell::default(),
            tracked: HoverBoundary::default(),
            hovered: Cell::default(),
            drag: RefCell::default(),
            lease: Cell::default(),
            promoted: Cell::default(),
        }
    }

    pub(super) fn set(&self, geometry: Option<DockGeometry>) {
        let geometry = geometry.filter(|g| g.visibility.is_some());
        let previous = self.geometry.replace(geometry);
        if geometry.is_none() {
            self.cancel();
        }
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
        let held = !inside && super::super::KUMO.get().is_some_and(|preset| !preset.bar);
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

    fn point(g: DockGeometry, lparam: LPARAM) -> Option<[i32; 2]> {
        let [x, y] = signed_words(lparam.0.cast_unsigned());
        let [left, top, ..] = g.envelope;
        Some([left.checked_add(x)?, top.checked_add(y)?])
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

    fn release(&self) -> bool {
        let Some((hwnd, escape)) = self.lease.take() else {
            return false;
        };
        drop(escape);
        native::owner() == hwnd && native::release() && self.keys.escape_trusted()
    }

    pub(super) fn preview(&self) -> Option<Position> {
        self.drag.borrow().preview()
    }

    pub(super) fn settle(&self, stamp: u64) -> bool {
        self.drag.borrow_mut().settle(stamp)
    }

    pub(super) fn cancel(&self) -> bool {
        let moved = self.drag.borrow_mut().cancel();
        self.pressed.set(None);
        self.release();
        moved
    }

    fn interrupt(&self) {
        if self.cancel() {
            super::preview(None);
        }
    }

    fn lost(&self) {
        self.pressed.set(None);
        self.release();
        super::preview(None);
    }

    fn begin(&self, hwnd: HWND, point: [i32; 2], g: DockGeometry, press: Press) {
        let begun = self
            .drag
            .borrow_mut()
            .press(point, g.area, g.scale, input(Input::stamp));
        if begun
            && native::owner().is_invalid()
            && let Some(escape) = native::escape(hwnd, &self.keys)
        {
            self.promoted.set(press.touch_or_pen);
            self.lease.set(Some((hwnd, escape)));
            native::take(hwnd);
            if native::owner() == hwnd && self.drag.borrow().held() {
                return;
            }
        }
        self.interrupt();
    }

    fn dragging(
        &self,
        msg: u32,
        wparam: WPARAM,
        point: [i32; 2],
        target: Option<Press>,
        g: DockGeometry,
    ) {
        let event = match msg {
            WM_MOUSEMOVE => Event::Move {
                at: point,
                pressed: (wparam.0 & MK_LBUTTON != 0).then_some(Button::Left),
            },
            WM_LBUTTONUP => Event::Up {
                at: point,
                button: Button::Left,
            },
            _ => Event::Preempt,
        };
        let action = self.drag.borrow_mut().handle(event);
        let (effect, release) = match action {
            Action::None => {
                if self.pressed.get() != target {
                    self.pressed.set(None);
                }
                return;
            }
            Action::Preview(_) => {
                self.pressed.set(None);
                super::preview(None);
                return;
            }
            Action::Click => (self.button(WM_LBUTTONUP, target), None),
            Action::Save { stamp, position } => (
                Some(NativeEvent::BarReleased {
                    from: g.position,
                    position,
                    stamp,
                }),
                Some(stamp),
            ),
            Action::Lost => {
                self.lost();
                return;
            }
        };
        self.pressed.set(None);
        let delivered = self.release()
            && self.geometry.get() == Some(g)
            && self.drag.borrow().awaiting_replay() == release
            && effect.is_some_and(binding::try_tell);
        // A delivered drop is settled by replay, including a snap to the saved place.
        if !delivered && release.is_some_and(|stamp| self.settle(stamp)) {
            super::preview(None);
        }
    }

    pub(super) fn message(
        &self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        let held = self.drag.borrow().held();
        if held && self.keys.plain_escape(msg, wparam) {
            self.interrupt();
            return Some(LRESULT(0));
        }
        match msg {
            WM_MOUSELEAVE => {
                self.pressed.set(None);
                if self.tracked.on_pointer(hwnd, msg) == Some(false) {
                    self.hover(false);
                    if held && native::owner() != hwnd {
                        self.interrupt();
                    }
                }
                return Some(LRESULT(0));
            }
            WM_CAPTURECHANGED => {
                self.pressed.set(None);
                let loss = Event::CaptureLost {
                    seq: input(Input::stamp),
                    released: None,
                };
                let action = self.drag.borrow_mut().handle(loss);
                if action == Action::Lost {
                    self.lost();
                }
                return None;
            }
            WM_CANCELMODE | WM_NCDESTROY | WM_DISPLAYCHANGE | WM_DPICHANGED | WM_MBUTTONUP
            | WM_RBUTTONUP | WM_XBUTTONUP => {
                self.interrupt();
                return None;
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {}
            _ => return None,
        }
        let g = self.geometry.get()?;
        if self.drag.borrow().awaiting_replay().is_some() {
            return Some(LRESULT(0));
        }
        let promoted = is_promoted_mouse();
        if super::busy() {
            if msg != WM_MOUSEMOVE || !held || wparam.0 & MK_LBUTTON == 0 {
                self.interrupt();
            }
            return Some(LRESULT(0));
        }
        if binding::bounds(hwnd) != Some(g.envelope) {
            self.interrupt();
            self.leave();
            return Some(LRESULT(0));
        }
        let Some(point) = Self::point(g, lparam) else {
            self.interrupt();
            return Some(LRESULT(0));
        };
        let target = g.shapes.hit(point, g.visibility?).map(|hit| Press {
            hit,
            touch_or_pen: promoted,
        });
        if held {
            if native::owner() == hwnd && self.promoted.get() == promoted {
                self.dragging(msg, wparam, point, target, g);
            } else {
                self.interrupt();
            }
            return Some(LRESULT(0));
        }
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
        } else if msg == WM_LBUTTONDOWN
            && tracked
            && g.shapes.bar_or_corridor(point)
            && let Some(press) = target
        {
            self.begin(hwnd, point, g, press);
        }
        Some(LRESULT(0))
    }
}

#[cfg(not(test))]
#[expect(
    unsafe_code,
    reason = "only the owning proxy may take, verify and release mouse capture"
)]
mod native {
    use super::{EscapeHotkey, HWND, Keys};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};

    pub(super) fn owner() -> HWND {
        // SAFETY: a plain query for the calling thread's own capture.
        unsafe { GetCapture() }
    }
    pub(super) fn take(hwnd: HWND) {
        // SAFETY: the message's own non-activating proxy; the return is the previous owner.
        unsafe { SetCapture(hwnd) };
    }
    pub(super) fn release() -> bool {
        // SAFETY: the calling thread checked that its proxy still owns capture.
        unsafe { ReleaseCapture() }.is_ok()
    }
    pub(super) fn escape(hwnd: HWND, keys: &Keys) -> Option<EscapeHotkey> {
        EscapeHotkey::register(hwnd, keys).ok()
    }
}

// Hidden-window tests dispatch their own messages; never divert the desktop's pointer or Esc.
#[cfg(test)]
mod native {
    use super::{Cell, EscapeHotkey, HWND, Keys};
    thread_local! { static OWNER: Cell<HWND> = Cell::default(); }
    pub(super) fn owner() -> HWND {
        OWNER.get()
    }
    pub(super) fn take(hwnd: HWND) {
        OWNER.set(hwnd);
    }
    pub(super) fn release() -> bool {
        !OWNER.take().is_invalid()
    }
    pub(super) fn escape(_: HWND, keys: &Keys) -> Option<EscapeHotkey> {
        EscapeHotkey::register(HWND::default(), keys).ok()
    }
}

#[cfg(test)]
mod tests {
    use kumochi_shell_core::presence::geometry::{Position, peek::Visibility};

    use super::*;

    #[test]
    fn only_a_matching_click_on_the_confirmed_shape_acts() {
        let pointer = Pointer::new(None);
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
                pointer
                    .geometry
                    .get()
                    .and_then(|g| g.shapes.hit(Pointer::point(g, at)?, g.visibility?))
                    .map(|hit| Press {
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
