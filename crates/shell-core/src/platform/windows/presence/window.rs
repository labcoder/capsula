use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HWND_TOPMOST, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos,
};

/// Moves `hwnd` to `[x, y, width, height]` in physical pixels, topmost, and shows it without
/// activating it. `hwnd` must be the calling thread's own live window; this doesn't check.
///
/// # Errors
/// Fails when Windows refuses the move.
pub fn place(hwnd: HWND, [x, y, width, height]: [i32; 4]) -> windows::core::Result<()> {
    let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
    // SAFETY: `hwnd` is this thread's live window.
    unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, width, height, flags) }
}

/// Hides `hwnd` in place, without activating another window. `hwnd` must be the calling
/// thread's own live window; this doesn't check.
///
/// # Errors
/// Fails when Windows refuses.
pub fn hide(hwnd: HWND) -> windows::core::Result<()> {
    let flags = SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
    // SAFETY: `hwnd` is live; it is hidden without being moved, sized or activated.
    unsafe { SetWindowPos(hwnd, None, 0, 0, 0, 0, flags) }
}

/// Where the pointer is, `[x, y]` in physical screen pixels.
///
/// # Errors
/// Fails when Windows can't report it, such as while the secure desktop is up.
pub fn cursor_position() -> windows::core::Result<[i32; 2]> {
    let mut point = POINT::default();
    // SAFETY: `point` is writable for the call.
    unsafe { GetCursorPos(&raw mut point) }?;
    Ok([point.x, point.y])
}
