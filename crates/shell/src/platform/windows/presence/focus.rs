use kumochi_shell_core::platform::presence::focus;
use raw_window_handle::HasWindowHandle;

use super::{PresenceError, hwnd_of};

pub(crate) use focus::Foreground;
#[cfg(test)]
pub(super) use focus::focus_input;
pub(in crate::platform::windows) use focus::process_of;

/// Brings a text surface to the front so it takes typing, as [`focus::activate`] does. Returns
/// the window it replaced, or `None` when this window already had the front. Call it once per
/// open.
///
/// # Errors
/// Fails when the window has no Win32 handle or Windows keeps the current foreground.
pub(crate) fn activate_presence_window(
    window: &impl HasWindowHandle,
) -> Result<Option<Foreground>, PresenceError> {
    #[cfg(test)]
    if HasWindowHandle::window_handle(window).is_err() {
        return Ok(None);
    }
    focus::activate(hwnd_of(window)?).map_err(|_| PresenceError::Activate)
}

/// Gives the front back to `previous` as [`focus::restore`] does: only while `window` still has
/// it and `previous` is still the same process's window.
pub(crate) fn restore_foreground(window: &impl HasWindowHandle, previous: Foreground) {
    if let Ok(hwnd) = hwnd_of(window) {
        focus::restore(hwnd, previous);
    }
}
