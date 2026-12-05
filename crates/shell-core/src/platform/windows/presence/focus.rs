//! Taking the foreground for a typing surface and giving it back, for every shell.

use kumochi_protocol::constants::FOCUS_INPUT_MARKER;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSEINPUT, SendInput,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
};

use super::WindowError;

/// The window that was in front before Kumochi activated one of its own, with its process, so
/// a handle Windows reused for another app's window is never brought forward.
#[derive(Clone, Copy, Debug)]
pub struct Foreground(HWND, u32);

/// The process of `hwnd`'s window, or 0 for a handle that names none.
pub fn process_of(hwnd: HWND) -> u32 {
    let mut process = 0;
    // SAFETY: `process` is writable; a handle that names no window leaves it 0.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut process)) };
    process
}

/// The window in front now.
pub fn foreground() -> HWND {
    // SAFETY: reads the foreground handle without taking ownership.
    unsafe { GetForegroundWindow() }
}

pub(super) fn remember(hwnd: HWND) -> Option<Foreground> {
    let pid = process_of(hwnd);
    (pid != 0).then_some(Foreground(hwnd, pid))
}

/// The one input Kumochi sends: a mouse event with no motion, buttons, wheel or keys, tagged
/// so the gate harness can tell it from the user's input.
pub fn focus_input() -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwExtraInfo: FOCUS_INPUT_MARKER,
                ..MOUSEINPUT::default()
            },
        },
    }
}

/// Brings `hwnd`, a text surface of the calling thread, to the front so it takes typing. Returns
/// the window it replaced, or `None` when `hwnd` already had the front. Call it once per open.
///
/// Windows lets the process that received the last input event set the foreground, and the
/// user's keys went to the app in front, so Kumochi first sends [`focus_input`]. With an
/// elevated app in front, UIPI drops it and the activation fails.
///
/// # Errors
/// [`WindowError::Activate`] when Windows keeps the current foreground.
pub fn activate(hwnd: HWND) -> Result<Option<Foreground>, WindowError> {
    let previous = foreground();
    let size = i32::try_from(size_of::<INPUT>()).expect("INPUT's size fits in i32");
    // SAFETY: one initialized INPUT, with its exact size.
    if unsafe { SendInput(&[focus_input()], size) } != 1 {
        tracing::debug!("the focus input was refused");
    }
    // SAFETY: `hwnd` is this thread's live window.
    if !unsafe { SetForegroundWindow(hwnd) }.as_bool() {
        return Err(WindowError::Activate);
    }
    Ok((previous != hwnd && !previous.is_invalid())
        .then(|| Foreground(previous, process_of(previous))))
}

/// Whether `previous` may have the front back from `hwnd`: only while `hwnd` still has it and
/// `previous` is still the same process's window, so a window the user chose since is kept.
fn returns_to(hwnd: HWND, previous: Foreground) -> bool {
    foreground() == hwnd && previous.1 != 0 && process_of(previous.0) == previous.1
}

/// Gives the front back from `hwnd` to `previous`, if [`returns_to`] allows it.
pub fn restore(hwnd: HWND, previous: Foreground) {
    if !returns_to(hwnd, previous) {
        return;
    }
    // SAFETY: we hold the foreground, so handing it back is allowed.
    if !unsafe { SetForegroundWindow(previous.0) }.as_bool() {
        tracing::debug!("can't give the foreground back");
    }
}

pub(super) fn restore_visible(hwnd: HWND, previous: Foreground) {
    if super::shown(previous.0) {
        restore(hwnd, previous);
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_DISABLED, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::*;

    #[test]
    fn the_front_goes_back_only_to_the_same_process_window() {
        // SAFETY: a hidden, disabled window of a system class, with no parent, menu or data.
        let made = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_DISABLED,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
        }
        .expect("a hidden window");
        // Whatever is in front stands in for the surface; nothing here moves the front.
        let front = foreground();
        let process = process_of(made);
        assert_eq!(process, std::process::id());
        assert!(returns_to(front, Foreground(made, process)), "unchanged");
        assert!(
            !returns_to(front, Foreground(made, process.wrapping_add(1))),
            "the handle now names another process's window"
        );
        assert!(!returns_to(front, Foreground(made, 0)), "no process known");
        assert!(
            !returns_to(made, Foreground(made, process)),
            "the surface no longer has the front"
        );
        // SAFETY: the window this test made.
        unsafe { DestroyWindow(made) }.expect("destroyed");
    }
}
