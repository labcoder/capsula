use raw_window_handle::HasWindowHandle;

pub(crate) use kumochi_shell_core::platform::presence::Affinity;

use super::PresenceError;
use super::window::{hwnd_of, window_life};

pub(crate) fn window_affinity(window: &impl HasWindowHandle) -> Result<Affinity, PresenceError> {
    let hwnd = hwnd_of(window)?;
    Ok(Affinity::snapshot(hwnd, window_life(hwnd)?)?)
}

pub(crate) fn exclude_window(
    window: &impl HasWindowHandle,
    prior: &Affinity,
) -> Result<(), PresenceError> {
    let hwnd = hwnd_of(window)?;
    Ok(prior.exclude(hwnd, &window_life(hwnd)?)?)
}

pub(crate) fn restore_window_affinity(
    window: &impl HasWindowHandle,
    prior: &Affinity,
) -> Result<(), PresenceError> {
    if prior.gone() {
        return Ok(());
    }
    let hwnd = hwnd_of(window)?;
    Ok(prior.restore(hwnd, &window_life(hwnd)?)?)
}
