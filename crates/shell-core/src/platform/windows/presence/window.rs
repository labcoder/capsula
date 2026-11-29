use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetCursorPos, GetWindowLongPtrW, HWND_TOPMOST, IsWindowVisible, SWP_HIDEWINDOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos,
    WS_EX_TOPMOST,
};

use super::{WindowError, struct_size};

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

/// Whether Windows reads `hwnd` back as shown.
pub fn shown(hwnd: HWND) -> bool {
    // SAFETY: a plain query; a handle that names no window answers false.
    unsafe { IsWindowVisible(hwnd) }.as_bool()
}

/// Whether Windows reads `hwnd` back as shown and topmost.
pub fn shown_topmost(hwnd: HWND) -> bool {
    // SAFETY: a plain query; a handle that names no window answers 0.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    shown(hwnd) && isize::try_from(WS_EX_TOPMOST.0).is_ok_and(|topmost| style & topmost != 0)
}

/// The physical pixels per logical pixel `hwnd` is laid out at: its own DPI over 96.
///
/// # Errors
/// `NotWin32` when `hwnd` names no window.
pub fn scale(hwnd: HWND) -> Result<f32, WindowError> {
    // SAFETY: a plain query; a handle that names no window answers 0.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    match u16::try_from(dpi) {
        Ok(dpi) if dpi > 0 => Ok(f32::from(dpi) / 96.0),
        _ => Err(WindowError::NotWin32),
    }
}

/// The primary monitor's work area, `[x, y, width, height]` in physical pixels.
///
/// # Errors
/// Fails when Windows can't report it.
pub fn primary_work_area() -> windows::core::Result<[i32; 4]> {
    // SAFETY: a plain query; there is always a primary monitor.
    let monitor = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO {
        cbSize: struct_size::<MONITORINFO>(),
        ..MONITORINFO::default()
    };
    // SAFETY: `info` is writable for the call and names its own size.
    unsafe { GetMonitorInfoW(monitor, &raw mut info) }.ok()?;
    let RECT {
        left,
        top,
        right,
        bottom,
    } = info.rcWork;
    Ok([left, top, right - left, bottom - top])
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

#[cfg(test)]
mod tests {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_DISABLED, WS_EX_TOPMOST, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::{shown, shown_topmost};

    #[test]
    fn a_hidden_or_destroyed_window_reads_back_as_not_shown() {
        // SAFETY: creates a hidden, disabled, topmost window of the system STATIC class on this
        // thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST,
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_DISABLED,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
        }
        .expect("Windows creates a hidden test window");
        assert_eq!((shown(hwnd), shown_topmost(hwnd)), (false, false), "hidden");
        // SAFETY: the window this test made, on its thread.
        unsafe { DestroyWindow(hwnd) }.expect("destroyed");
        assert_eq!(
            (shown(hwnd), shown_topmost(hwnd)),
            (false, false),
            "destroyed"
        );
    }
}
