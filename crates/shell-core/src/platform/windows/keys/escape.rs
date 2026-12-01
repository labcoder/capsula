//! The native half of the Esc lease: hotkey ids, registration and the `WM_HOTKEY` match. The
//! shell keeps which lease holds which id.

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::WM_HOTKEY;

thread_local! {
    static NEXT_ESCAPE: Cell<i32> = const { Cell::new(0) };
}

/// This thread's next hotkey id, never handed out again, or `None` past the last id an
/// application may register.
pub fn next_id() -> Option<i32> {
    let id = NEXT_ESCAPE
        .get()
        .checked_add(1)
        .filter(|id| *id <= 0xBFFF)?;
    NEXT_ESCAPE.set(id);
    Some(id)
}

/// Holds Esc with `modifiers` system-wide for `hwnd` under `id`, until [`unregister`].
///
/// # Errors
/// Fails when another app, or this one, already holds that chord.
pub fn register(hwnd: HWND, id: i32, modifiers: HOT_KEY_MODIFIERS) -> windows::core::Result<()> {
    // SAFETY: plain values; Windows checks the window and the id itself.
    unsafe { RegisterHotKey(Some(hwnd), id, modifiers, u32::from(VK_ESCAPE.0)) }
}

/// Gives back hotkey `id` held for `hwnd`. False means Windows refused, so whether it's still
/// held is unknown.
pub fn unregister(hwnd: HWND, id: i32) -> bool {
    // SAFETY: plain values; Windows checks the window and the id itself.
    unsafe { UnregisterHotKey(Some(hwnd), id) }.is_ok()
}

/// Whether `message` is hotkey `id` firing. Id 0 is never a lease.
pub fn fired(message: u32, wparam: WPARAM, id: i32) -> bool {
    message == WM_HOTKEY && id != 0 && wparam.0 == usize::try_from(id).unwrap_or(0)
}

#[cfg(test)]
#[path = "escape_tests.rs"]
mod tests;
