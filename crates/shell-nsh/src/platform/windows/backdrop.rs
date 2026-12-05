//! The richest backdrop the system can draw behind the dock: Blurred on Windows 11 or later with
//! transparency effects on. The shell starts at Solid and learns otherwise only from this watch, so
//! any failure here leaves the dock Solid.

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use async_channel::Sender;
use windows::Foundation::TypedEventHandler;
use windows::UI::ViewManagement::UISettings;
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::core::{IInspectable, Ref};

use crate::platform::shell::NativeEvent;
use crate::ui::theme::Backdrop;

/// The first build whose windows have a host backdrop brush, the floor `NativeShell` keeps
/// privately for its per-view backdrop.
const FIRST_BUILD: u32 = 22_000;

thread_local! {
    /// The UI thread's subscription, from `start` to `stop`.
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

struct Watch {
    settings: UISettings,
    token: i64,
}

impl Drop for Watch {
    fn drop(&mut self) {
        // A handler Windows keeps only sends into a channel that the retired shell ignores.
        drop(
            self.settings
                .RemoveAdvancedEffectsEnabledChanged(self.token),
        );
    }
}

/// Why a system that has the brush isn't watched; the dock stays Solid.
#[derive(Debug, thiserror::Error)]
pub(super) enum Unwatched {
    #[error("can't read the transparency setting; the dock stays Solid")]
    Read,
    #[error("can't follow the transparency setting; the dock stays Solid")]
    Follow,
}

/// Tells `natives` the richest backdrop the system can draw, now and at each change. It subscribes before the
/// first read, so no change can fall between the two. Runs on the UI thread, which can't log, so
/// a failure goes back to the caller.
pub(super) fn start(natives: Sender<NativeEvent>) -> Result<(), Unwatched> {
    if os_build() < FIRST_BUILD {
        return Ok(());
    }
    let settings = UISettings::new().map_err(|_| Unwatched::Read)?;
    let gate = Arc::new(Mutex::new(natives));
    let heard = Arc::clone(&gate);
    let handler = TypedEventHandler::new(
        move |changed: Ref<'_, UISettings>, _: Ref<'_, IInspectable>| {
            if let (Some(settings), Ok(natives)) = (changed.as_ref(), heard.lock()) {
                tell(&natives, settings);
            }
            Ok(())
        },
    );
    let token = settings
        .AdvancedEffectsEnabledChanged(&handler)
        .map_err(|_| Unwatched::Follow)?;
    // A change being told holds the gate, and its read is at least as new as this one would be.
    if let Ok(natives) = gate.try_lock() {
        tell(&natives, &settings);
    }
    WATCH.with(|watch| *watch.borrow_mut() = Some(Watch { settings, token }));
    Ok(())
}

/// Ends the subscription.
pub(super) fn stop() {
    WATCH.with(|watch| drop(watch.borrow_mut().take()));
}

/// One read and its send, under the gate, so the shell hears the reads in the order they were made.
fn tell(natives: &Sender<NativeEvent>, settings: &UISettings) {
    let drawable = if settings.AdvancedEffectsEnabled().unwrap_or(false) {
        Backdrop::Blurred
    } else {
        Backdrop::Solid
    };
    // The channel is unbounded; it is closed only once the shell has gone.
    drop(natives.try_send(NativeEvent::Drawable(drawable)));
}

fn os_build() -> u32 {
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: u32::try_from(size_of::<OSVERSIONINFOW>())
            .expect("the version structure's size fits"),
        ..OSVERSIONINFOW::default()
    };
    // SAFETY: `info` is a live, writable structure whose size field is set, as the call requires.
    let status = unsafe { RtlGetVersion(&raw mut info) };
    if status.is_ok() {
        info.dwBuildNumber
    } else {
        0
    }
}
