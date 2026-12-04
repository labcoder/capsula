//! The panel's confirmed physical rectangle and its native rounded input region.

use kumochi_shell_core::presence::geometry::peek::RoundedRect;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateRectRgn, CreateRoundRectRgn, DeleteObject, EqualRgn, GetWindowRgn, HRGN, RGN_ERROR,
    SetWindowRgn,
};
use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongPtrW, GetWindowRect, WS_EX_LAYERED, WS_EX_TRANSPARENT};

struct Region(HRGN);

impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: this region is still owned by the caller.
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

#[expect(clippy::cast_possible_truncation, clippy::as_conversions,
    reason = "the diameter is bounded by both sides of the validated physical rectangle")]
fn rounded(shape: RoundedRect) -> Option<Region> {
    let [_, _, width, height] = shape.rect;
    let diameter = (shape.radius * 2.0).round() as i32;
    // SAFETY: the dimensions specify a new GDI region; no buffers are involved.
    let region = unsafe { CreateRoundRectRgn(0, 0, width, height, diameter, diameter) };
    (!region.is_invalid()).then(|| Region(region))
}

pub(super) fn passive(hwnd: HWND) -> bool {
    // SAFETY: only reads the identified panel's extended style.
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let bits = isize::try_from((WS_EX_TRANSPARENT | WS_EX_LAYERED).0).expect("the style bits fit");
    ex & bits == bits
}

pub(super) fn fits(hwnd: HWND, shape: RoundedRect) -> bool {
    let mut actual = RECT::default();
    // SAFETY: the marker identifies the window, and the output lives for this call.
    unsafe { GetWindowRect(hwnd, &raw mut actual) }.is_ok()
        && [actual.left, actual.top, actual.right - actual.left, actual.bottom - actual.top] == shape.rect
}

pub(super) fn install(hwnd: HWND, shape: RoundedRect) -> bool {
    let (Some(region), Some(expected)) = (rounded(shape), rounded(shape)) else {
        return false;
    };
    // SAFETY: a successful call takes ownership of region; a failure leaves it with us.
    if unsafe { SetWindowRgn(hwnd, Some(region.0), true) } == 0 {
        return false;
    }
    std::mem::forget(region);
    // SAFETY: an empty region receives the installed region's copy below.
    let copy = unsafe { CreateRectRgn(0, 0, 0, 0) };
    if copy.is_invalid() {
        return false;
    }
    let copy = Region(copy);
    // SAFETY: both handles are live, and Windows writes into the caller-owned region.
    let kind = unsafe { GetWindowRgn(hwnd, copy.0) };
    // SAFETY: both regions are caller-owned and live here.
    kind != RGN_ERROR && unsafe { EqualRgn(copy.0, expected.0) }.as_bool()
}
