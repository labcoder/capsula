//! The native half of the Esc lease: hotkey ids, registration and the `WM_HOTKEY` match. The
//! dispatcher keeps which lease holds which id.

use std::cell::Cell;
use std::ops::RangeInclusive;

use windows::Win32::Foundation::{E_INVALIDARG, HWND, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::WM_HOTKEY;

/// The ids [`next_id`] hands out: an application's hotkey range, without 0.
const IDS: RangeInclusive<i32> = 1..=0xBFFF;

thread_local! {
    static NEXT_ESCAPE: Cell<i32> = const { Cell::new(0) };
}

/// This thread's next hotkey id, never handed out again, or `None` past the last id an
/// application may register.
pub(super) fn next_id() -> Option<i32> {
    let id = NEXT_ESCAPE
        .get()
        .checked_add(1)
        .filter(|id| IDS.contains(id))?;
    NEXT_ESCAPE.set(id);
    Some(id)
}

/// Holds Esc with `modifiers` system-wide for `hwnd` under `id`, until [`unregister`] gives the
/// same pair back. `hwnd` must be a live window of the calling thread, and `id` must come from
/// [`next_id`], so no two holds share one.
///
/// # Errors
/// Refuses a null window or an id outside `1..=0xBFFF` with `E_INVALIDARG`, without asking
/// Windows. Fails when another app or thread already holds that chord, or when the window belongs
/// to another thread or is gone.
pub(super) fn register(
    hwnd: HWND,
    id: i32,
    modifiers: HOT_KEY_MODIFIERS,
) -> windows::core::Result<()> {
    if hwnd.is_invalid() || !IDS.contains(&id) {
        return Err(E_INVALIDARG.into());
    }
    // SAFETY: every argument is a plain value and the call takes no pointer; a stale or foreign
    // window only fails the call.
    unsafe { RegisterHotKey(Some(hwnd), id, modifiers, u32::from(VK_ESCAPE.0)) }
}

/// Gives back hotkey `id` held for `hwnd`. False means it was refused: a null window or an id
/// outside `1..=0xBFFF` without asking Windows, or Windows itself, so whether it's still held is
/// unknown.
pub(super) fn unregister(hwnd: HWND, id: i32) -> bool {
    if hwnd.is_invalid() || !IDS.contains(&id) {
        return false;
    }
    // SAFETY: every argument is a plain value and the call takes no pointer; a stale or foreign
    // window only fails the call.
    unsafe { UnregisterHotKey(Some(hwnd), id) }.is_ok()
}

/// Whether `message` is hotkey `id` firing. Id 0 is never a lease.
pub fn fired(message: u32, wparam: WPARAM, id: i32) -> bool {
    message == WM_HOTKEY && id != 0 && wparam.0 == usize::try_from(id).unwrap_or(0)
}

#[cfg(test)]
#[path = "escape_tests.rs"]
mod tests;
