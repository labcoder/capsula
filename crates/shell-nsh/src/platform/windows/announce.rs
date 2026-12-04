//! Announcements on Windows: a UI Automation system alert raised from the dock's own window.
//! The peek never takes focus, and Narrator speaks a notification or a live region only from the
//! foreground window: `NativeShell` 0.8's `announce_for_accessibility` raises its notification
//! from the app's hidden host window, and even from the shown dock nothing is said. A system alert
//! is the one event Narrator reads from a window without focus, as "Alert, <status>".

use nsh_core::element::{blocking, run_on_main_thread};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, IRawElementProviderSimple_Impl, ProviderOptions,
    ProviderOptions_ServerSideProvider, ProviderOptions_UseComThreading, UIA_ControlTypePropertyId,
    UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID, UIA_SystemAlertEventId,
    UIA_TextControlTypeId, UiaHostProviderFromHwnd, UiaRaiseAutomationEvent,
};
use windows::core::{BSTR, Error, IUnknown, Result};
use windows_core::implement;

use super::binding;
use crate::platform::shell::Announcement;

/// Says `said` on the UI thread, which owns the dock's window; a failure is logged off it.
pub(super) fn post(said: Announcement) {
    drop(run_on_main_thread(move || {
        if say(&said).is_err() {
            drop(blocking(|| {
                tracing::warn!("can't announce the peek's status")
            }));
        }
    }));
}

/// Has a screen reader say `said` from the dock's window; nothing while no dock is bound.
fn say(said: &Announcement) -> Result<()> {
    let Some(window) = binding::dock() else {
        return Ok(());
    };
    let alert: IRawElementProviderSimple = Alert {
        window,
        text: BSTR::from(said.text()),
    }
    .into();
    // SAFETY: the provider outlives the call; UI Automation keeps its own reference.
    unsafe { UiaRaiseAutomationEvent(&alert, UIA_SystemAlertEventId) }
}

/// The alert's source: a text element named by the status and hosted by the dock's window. UI
/// Automation delivers nothing raised on the window's host provider itself, and the window's own
/// tree stays the framework's.
#[implement(IRawElementProviderSimple)]
#[derive(Debug)]
struct Alert {
    window: HWND,
    text: BSTR,
}

impl IRawElementProviderSimple_Impl for Alert_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }

    fn GetPatternProvider(&self, _pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
        Err(Error::empty())
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> Result<VARIANT> {
        Ok(if property == UIA_NamePropertyId {
            VARIANT::from(self.text.clone())
        } else if property == UIA_ControlTypePropertyId {
            VARIANT::from(UIA_TextControlTypeId.0)
        } else {
            VARIANT::default()
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        // SAFETY: a plain call; a window destroyed since answers an error, not a provider.
        unsafe { UiaHostProviderFromHwnd(self.window) }
    }
}
