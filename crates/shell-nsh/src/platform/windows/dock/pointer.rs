//! Pointer input for the dock's per-pixel proxy. Only confirmed geometry owns a press.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use kumochi_shell_core::platform::input::{Button, Input, input};
use kumochi_shell_core::platform::keys::dispatch::{DESKTOP_SWITCHED, EscapeHotkey, Keys};
use kumochi_shell_core::platform::presence::{HoverBoundary, is_promoted_mouse, signed_words};
use kumochi_shell_core::presence::drag::{
    Event,
    bar::{Action, BarDrag, within_tap},
};
use kumochi_shell_core::presence::geometry::{
    Position,
    peek::{Click, Press, Visibility},
};
use kumochi_shell_core::presence::surface::SurfaceId;
use kumochi_shell_core::presence::wanted::PeekEvent;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::{
    MSG, PM_NOREMOVE, PeekMessageW, WM_CANCELMODE, WM_CAPTURECHANGED, WM_DISPLAYCHANGE,
    WM_DPICHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY,
    WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WM_WTSSESSION_CHANGE, WM_XBUTTONUP,
};

use super::{KeysUi, binding};
use crate::platform::shell::{DockGeometry, NativeEvent, Pick};

thread_local! {
    pub(super) static RETRY: RefCell<std::sync::Weak<u64>> = const { RefCell::new(std::sync::Weak::new()) };
}

/// Left button held in a mouse move's `wParam`.
const MK_LBUTTON: usize = 1;

struct Hold {
    hwnd: HWND,
    escape: EscapeHotkey,
    timer: usize,
    deferred_up: bool,
}

fn timer_id(stamp: u64) -> Option<usize> {
    // Input stamps start at one; timer one belongs to the proxy's keyboard dispatcher.
    usize::try_from(stamp).ok()?.checked_add(1)
}

#[expect(
    unsafe_code,
    reason = "peeks only a specified message on the proxy or its own dock"
)]
fn peek(window: HWND, kind: u32) -> Option<MSG> {
    let mut message = MSG::default();
    // SAFETY: inspect this message on our own window without removing it.
    unsafe { PeekMessageW(&raw mut message, Some(window), kind, kind, PM_NOREMOVE) }
        .as_bool()
        .then_some(message)
}

pub(super) struct Pointer {
    surface: SurfaceId,
    geometry: Cell<Option<DockGeometry>>,
    pressed: Cell<Option<(Press, Option<[i32; 2]>)>>,
    tracked: HoverBoundary,
    // A promoted press also needs leave tracking, but doesn't hold the peek open.
    hovered: Cell<bool>,
    drag: RefCell<BarDrag>,
    keys: Rc<Keys>,
    lease: RefCell<Option<Hold>>,
}

impl Pointer {
    pub(super) fn new(surface: SurfaceId, keys: Option<&KeysUi>) -> Self {
        Self {
            surface,
            keys: keys.map_or_else(
                || Rc::new(Keys::new(|| false, None)),
                |ui| Rc::clone(&ui.keys),
            ),
            geometry: Cell::default(),
            pressed: Cell::default(),
            tracked: HoverBoundary::default(),
            hovered: Cell::default(),
            drag: RefCell::default(),
            lease: RefCell::default(),
        }
    }

    pub(super) fn set(&self, geometry: Option<DockGeometry>) {
        let geometry = geometry.filter(|g| g.visibility.is_some());
        let previous = self.geometry.replace(geometry);
        if !geometry.is_some_and(|g| g.visibility == Some(Visibility::Open)) {
            RETRY.with_borrow_mut(|offer| *offer = std::sync::Weak::new());
        }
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
            self.pressed.set(target.map(|press| (press, None)));
            return None;
        }
        Some(match self.pressed.take()?.0.released_on(target)? {
            Click::OpenTyping => NativeEvent::PeekClicked,
            Click::Retry(id) => NativeEvent::Picked(Pick::Retry(id)),
            Click::BarTapped => NativeEvent::Pointer(PeekEvent::BarTapped),
        })
    }

    fn release(&self) -> bool {
        let Some(Hold {
            hwnd,
            escape,
            timer,
            ..
        }) = self.lease.take()
        else {
            return false;
        };
        let stopped = native::stop_timer(hwnd, timer);
        drop(escape);
        let released = native::owner() == hwnd && native::release() && self.keys.escape_trusted();
        if !stopped {
            self.refuse_live_proxy(hwnd);
        }
        stopped && released
    }

    fn refuse_live_proxy(&self, hwnd: HWND) {
        if super::PROXY.with_borrow(|proxy| {
            proxy
                .as_ref()
                .is_some_and(|(live, gone)| *live == hwnd && !gone.get())
        }) {
            binding::lose(self.surface);
        }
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
        if !press.touch_or_pen && !native::mouse_message() {
            self.pressed.set(None);
            return;
        }
        self.pressed.set(Some((press, Some(point))));
        if press.touch_or_pen
            || !native::admitted(&self.keys)
            || native::primary_down(HWND::default()) != Some(true)
        {
            return;
        }
        let Some(escape) = native::escape(hwnd, &self.keys) else {
            return;
        };
        let stamp = input(Input::stamp);
        let Some(timer) = timer_id(stamp) else { return };
        if !self.drag.borrow_mut().press(point, g.area, g.scale, stamp) {
            return;
        }
        let armed = native::start_timer(hwnd, timer);
        if self.drag.borrow().held_stamp() != Some(stamp) {
            drop(escape);
            if armed && !native::stop_timer(hwnd, timer) {
                self.refuse_live_proxy(hwnd);
            }
            return;
        }
        if !armed {
            self.drag.borrow_mut().cancel();
            return;
        }
        self.lease.replace(Some(Hold {
            hwnd,
            escape,
            timer,
            deferred_up: false,
        }));
        native::take(hwnd);
        if self.drag.borrow().held_stamp() != Some(stamp) {
            return;
        }
        if native::owner() != hwnd {
            self.drag.borrow_mut().cancel();
            self.release();
        }
    }

    fn tick(
        &self,
        stamp: u64,
        sample: impl FnOnce() -> Option<bool>,
        queued_up: impl FnOnce() -> bool,
    ) {
        if self.drag.borrow().held_stamp() != Some(stamp) {
            return;
        }
        let deferred = self
            .lease
            .borrow()
            .as_ref()
            .is_some_and(|hold| hold.deferred_up);
        let state = if deferred { None } else { sample() };
        if self.drag.borrow().held_stamp() != Some(stamp) {
            return;
        }
        if state == Some(true) {
            return;
        }
        let defer = state == Some(false) && queued_up();
        // Peeking may dispatch sent messages, including a loss and a newer press.
        if self.drag.borrow().held_stamp() != Some(stamp) {
            return;
        }
        if defer && let Some(hold) = self.lease.borrow_mut().as_mut() {
            hold.deferred_up = true;
            return;
        }
        self.interrupt();
    }

    fn retain_tap(&self, target: Option<Press>, point: [i32; 2], g: DockGeometry) {
        if self.pressed.get().is_some_and(|(press, start)| {
            Some(press) != target
                || start.is_some_and(|at| {
                    !g.shapes.bar_or_corridor(point) || !within_tap(at, point, g.scale)
                })
        }) {
            self.pressed.set(None);
        }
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
            Action::None => return,
            Action::Preview => {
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

    fn timer(&self, hwnd: HWND, id: usize) -> bool {
        let Some(stamp) = self.drag.borrow().held_stamp() else {
            return false;
        };
        if timer_id(stamp) != Some(id) {
            return false;
        }
        self.tick(
            stamp,
            || native::primary_down(hwnd),
            || {
                peek(hwnd, WM_LBUTTONUP)
                    .is_some_and(|msg| msg.message == WM_LBUTTONUP && msg.hwnd == hwnd)
            },
        );
        true
    }

    pub(super) fn message(
        &self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        let stamp = self.drag.borrow().held_stamp();
        let held = stamp.is_some();
        if held && self.keys.plain_escape(msg, wparam) {
            self.interrupt();
            return Some(LRESULT(0));
        }
        match msg {
            WM_TIMER if self.timer(hwnd, wparam.0) => return Some(LRESULT(0)),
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
            | WM_WTSSESSION_CHANGE | DESKTOP_SWITCHED | WM_SETTINGCHANGE | WM_RBUTTONUP
            | WM_XBUTTONUP => {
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
        let point = Self::point(g, lparam).filter(|_| binding::bounds(hwnd) == Some(g.envelope));
        let Some(point) = point else {
            self.interrupt();
            self.leave();
            return Some(LRESULT(0));
        };
        let target = g
            .shapes
            .hit_with_retry(
                point,
                g.visibility?,
                g.scale,
                RETRY.with_borrow(|offer| offer.upgrade().as_deref().copied()),
            )
            .map(|hit| Press {
                hit,
                touch_or_pen: promoted,
            });
        if msg != WM_LBUTTONDOWN {
            self.retain_tap(target, point, g);
        }
        if held {
            let current =
                msg != WM_LBUTTONUP || (native::mouse_message() && native::can_release(hwnd));
            if self.drag.borrow().held_stamp() != stamp || self.geometry.get() != Some(g) {
                return Some(LRESULT(0));
            }
            if native::owner() == hwnd && !promoted && current {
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
            if wparam.0 & MK_LBUTTON == 0 {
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
    reason = "capture, message provenance and drag-scoped desktop and physical primary-button checks"
)]
mod native {
    use super::{DESKTOP_SWITCHED, EscapeHotkey, HWND, Keys, binding, peek};
    use kumochi_shell_core::platform::presence::{cursor_position, struct_size};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::StationsAndDesktops::{
        GetThreadDesktop, GetUserObjectInformationW, UOI_IO,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, GetCapture, ReleaseCapture, SetCapture, VK_LBUTTON, VK_RBUTTON,
    };
    use windows::Win32::UI::Input::{
        GetCurrentInputMessageSource, IMDT_MOUSE, IMDT_TOUCHPAD, IMO_HARDWARE, IMO_INJECTED,
        INPUT_MESSAGE_SOURCE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, KillTimer, SM_SWAPBUTTON, SetTimer, WM_CANCELMODE, WM_DISPLAYCHANGE,
        WM_DPICHANGED, WM_HOTKEY, WM_SETTINGCHANGE, WM_WTSSESSION_CHANGE,
    };
    use windows::core::BOOL;

    pub(super) fn mouse_message() -> bool {
        let mut source = INPUT_MESSAGE_SOURCE::default();
        // SAFETY: reads this dispatch's device class and origin into a local structure.
        unsafe { GetCurrentInputMessageSource(&raw mut source) }.is_ok()
            && matches!(source.deviceType, IMDT_MOUSE | IMDT_TOUCHPAD)
            && matches!(source.originId, IMO_HARDWARE | IMO_INJECTED)
    }

    pub(super) fn admitted(keys: &Keys) -> bool {
        keys.watches_desktop()
    }

    fn input_desktop() -> bool {
        // SAFETY: identifies the calling UI thread, not another app's thread.
        let tid = unsafe { GetCurrentThreadId() };
        // SAFETY: this thread's desktop is borrowed, not opened or switched.
        let Ok(desktop) = (unsafe { GetThreadDesktop(tid) }) else {
            return false;
        };
        let mut active = BOOL::default();
        // SAFETY: UOI_IO writes one BOOL: whether this desktop is receiving user input.
        unsafe {
            GetUserObjectInformationW(
                HANDLE(desktop.0),
                UOI_IO,
                Some((&raw mut active).cast()),
                struct_size::<BOOL>(),
                None,
            )
        }
        .is_ok()
            && active.as_bool()
    }

    pub(super) fn start_timer(hwnd: HWND, id: usize) -> bool {
        // SAFETY: a fresh ID on this thread's proxy. No callback: WM_TIMER is below pointer input.
        unsafe { SetTimer(Some(hwnd), id, 16, None) != 0 }
    }

    pub(super) fn stop_timer(hwnd: HWND, id: usize) -> bool {
        // SAFETY: only the terminal owner returns its own timer on this window.
        unsafe { KillTimer(Some(hwnd), id) }.is_ok()
    }

    pub(super) fn primary_down(expected_capture: HWND) -> Option<bool> {
        if owner() != expected_capture || !input_desktop() || cursor_position().is_err() {
            return None;
        }
        // SAFETY: reads only the system's physical-to-logical primary-button mapping.
        let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
        let primary = if swapped { VK_RBUTTON } else { VK_LBUTTON };
        // SAFETY: one physical button during this press only. Zero never certifies a release.
        Some(unsafe { GetAsyncKeyState(i32::from(primary.0)) < 0 })
    }

    pub(super) fn can_release(hwnd: HWND) -> bool {
        ![
            WM_CANCELMODE,
            WM_HOTKEY,
            WM_WTSSESSION_CHANGE,
            DESKTOP_SWITCHED,
            WM_SETTINGCHANGE,
            WM_DISPLAYCHANGE,
            WM_DPICHANGED,
        ]
        .into_iter()
        .any(|kind| peek(hwnd, kind).is_some())
            && binding::dock().is_some_and(|dock| {
                ![WM_SETTINGCHANGE, WM_DISPLAYCHANGE, WM_DPICHANGED]
                    .into_iter()
                    .any(|kind| peek(dock, kind).is_some())
            })
            && input_desktop()
    }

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
pub(super) mod native {
    use super::{Cell, EscapeHotkey, HWND, Keys};
    thread_local! { static OWNER: Cell<HWND> = Cell::default(); }
    thread_local! { pub(in crate::platform::windows::dock) static CANCEL_QUEUED: Cell<bool> = const { Cell::new(false) }; }
    thread_local! {
        pub(in crate::platform::windows::dock) static TIMER: Cell<Option<usize>> = const { Cell::new(None) };
        pub(in crate::platform::windows::dock) static SAMPLE: Cell<Option<bool>> = const { Cell::new(Some(true)) };
        pub(in crate::platform::windows::dock) static REAL_MOUSE: Cell<bool> = const { Cell::new(true) };
    }
    pub(super) fn mouse_message() -> bool {
        REAL_MOUSE.get()
    }
    pub(super) fn admitted(_: &Keys) -> bool {
        true
    }
    pub(super) fn start_timer(_: HWND, id: usize) -> bool {
        TIMER.replace(Some(id)).is_none()
    }
    pub(super) fn stop_timer(_: HWND, id: usize) -> bool {
        TIMER.take() == Some(id)
    }
    pub(super) fn primary_down(expected_capture: HWND) -> Option<bool> {
        if owner() == expected_capture {
            SAMPLE.get()
        } else {
            None
        }
    }
    pub(super) fn can_release(_: HWND) -> bool {
        !CANCEL_QUEUED.get()
    }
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
    use super::super::tests::DOCK_SURFACE;
    use kumochi_shell_core::presence::geometry::peek::Hit;
    use kumochi_shell_core::presence::geometry::{Position, peek::Visibility};

    use super::*;

    #[test]
    fn an_unreadable_or_up_sample_only_cancels_and_stale_timers_never_sample() {
        let pointer = Pointer::new(DOCK_SURFACE, None);
        let press = |stamp| {
            pointer
                .drag
                .borrow_mut()
                .press([300, 4], [0, 0, 800, 600], 1.0, stamp)
        };
        assert!(press(7));
        pointer.drag.borrow_mut().handle(Event::Move {
            at: [799, 310],
            pressed: Some(Button::Left),
        });
        pointer.tick(7, || Some(true), || panic!("a down never peeks for an up"));
        assert_eq!(pointer.drag.borrow().held_stamp(), Some(7));
        pointer.tick(
            7,
            || None,
            || panic!("an unreadable desktop cannot release"),
        );
        assert_eq!(pointer.preview(), None);
        assert_eq!(
            pointer.drag.borrow_mut().handle(Event::Up {
                button: Button::Left,
                at: [799, 310]
            }),
            Action::None
        );
        pointer.tick(
            7,
            || panic!("no input sampled at rest"),
            || panic!("no queue peek at rest"),
        );
        assert!(press(8));
        pointer.tick(
            7,
            || panic!("the old timer cannot sample a newer press"),
            || panic!("no stale peek"),
        );
        assert_eq!(pointer.drag.borrow().held_stamp(), Some(8));
        pointer.tick(
            8,
            || Some(false),
            || {
                pointer.cancel();
                assert!(press(9));
                true
            },
        );
        assert_eq!(pointer.drag.borrow().held_stamp(), Some(9));
        pointer.tick(
            9,
            || {
                pointer.cancel();
                assert!(press(10));
                Some(false)
            },
            || panic!("the previous press must not peek a newer queue"),
        );
        assert_eq!(pointer.drag.borrow().held_stamp(), Some(10));
    }

    #[test]
    fn refused_drag_keeps_only_a_matching_stationary_click() {
        let pointer = Pointer::new(DOCK_SURFACE, None);
        let g = DockGeometry::new(
            Position::TopCenter,
            [0, 0, 800, 600],
            1.0,
            Some(Visibility::Open),
        )
        .expect("fits");
        pointer.set(Some(g));
        let _taken = native::escape(HWND::default(), &pointer.keys).expect("test takes Esc first");
        for (press, y, click) in [
            (
                Press {
                    hit: Hit::Peek,
                    touch_or_pen: false,
                },
                40,
                Click::OpenTyping,
            ),
            (
                Press {
                    hit: Hit::Bar,
                    touch_or_pen: true,
                },
                4,
                Click::BarTapped,
            ),
        ] {
            let start = [400, y];
            pointer.begin(HWND::default(), start, g, press);
            assert_eq!(pointer.drag.borrow().held_stamp(), None);
            pointer.retain_tap(Some(press), [405, y], g);
            assert!(matches!(
                (pointer.button(WM_LBUTTONUP, Some(press)), click),
                (Some(NativeEvent::PeekClicked), Click::OpenTyping)
                    | (
                        Some(NativeEvent::Pointer(PeekEvent::BarTapped)),
                        Click::BarTapped
                    )
            ));
            pointer.begin(HWND::default(), start, g, press);
            pointer.retain_tap(Some(press), [406, y], g);
            assert!(
                pointer.button(WM_LBUTTONUP, Some(press)).is_none(),
                "moving out and back is not a tap"
            );
        }
        let corridor = Press {
            hit: Hit::Peek,
            touch_or_pen: false,
        };
        pointer.begin(HWND::default(), [400, 63], g, corridor);
        pointer.retain_tap(Some(corridor), [400, 64], g);
        assert!(
            pointer.button(WM_LBUTTONUP, Some(corridor)).is_none(),
            "the card is not the corridor"
        );
    }

    #[test]
    fn only_a_matching_click_on_the_confirmed_shape_acts() {
        let pointer = Pointer::new(DOCK_SURFACE, None);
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
            Some(NativeEvent::PeekClicked)
        ));
        assert!(matches!(
            click(corridor, corridor, false),
            Some(NativeEvent::PeekClicked)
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
