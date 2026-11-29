//! Win32 presence windows, input proxy, tray, capture exclusion and focus.

mod capture;
mod focus;
mod proxy;
mod window;

#[cfg(test)]
mod tests;

use async_channel::Sender;

pub(crate) use crate::platform::{PresenceError, PresenceEvent, PresenceLabels, PresenceSurface};
pub(crate) use kumochi_shell_core::platform::presence::performance_counter;
#[cfg(any(test, feature = "gate-recorder"))]
pub(super) use kumochi_shell_core::platform::presence::signed_words;
pub(super) use kumochi_shell_core::platform::presence::struct_size;

pub(crate) use capture::{Affinity, exclude_window, restore_window_affinity, window_affinity};
pub(super) use focus::process_of;
pub(crate) use focus::{Foreground, activate_presence_window, restore_foreground};
pub(crate) use proxy::PresenceNative;
pub(crate) use window::{
    configure_presence_window, cursor_position, hide_presence_window, place_presence_window,
    work_area,
};
pub(super) use window::{foreground_owns_escape, hwnd_of};

/// Queues an event for the UI thread; the queue is unbounded, so this never blocks.
pub(super) fn send(events: &Sender<PresenceEvent>, event: PresenceEvent) {
    if events.try_send(event).is_err() {
        tracing::debug!("the UI stopped listening to presence events");
    }
}
