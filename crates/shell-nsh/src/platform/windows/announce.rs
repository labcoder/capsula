//! Announcements on Windows: a UI Automation system alert raised from the dock's own window.
//! The peek never takes focus. Measured with Narrator on Windows 11: from a shown window without
//! focus, a UIA notification, a polite live region change and a tooltip opening reached UI
//! Automation clients but weren't spoken, while a system alert was, as "Alert, <status>".
//! `NativeShell` 0.8's `announce_for_accessibility` raises a notification from the app's hidden
//! host window, which is also silent. Other screen readers are unverified.

use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering, fence};
use std::time::Instant;

use async_channel::Sender;
use kumochi_shell_core::link::LinkHandle;
use nsh_core::element::{Owner, blocking, spawn};
use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, HWND, S_OK};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, IRawElementProviderSimple_Vtbl, ProviderOptions,
    ProviderOptions_ServerSideProvider, ProviderOptions_UseComThreading, UIA_ControlTypePropertyId,
    UIA_E_ELEMENTNOTAVAILABLE, UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID,
    UIA_SystemAlertEventId, UIA_TextControlTypeId, UiaClientsAreListening, UiaHostProviderFromHwnd,
    UiaRaiseAutomationEvent,
};
use windows::core::{BSTR, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, Result};

use super::binding;
use super::dock::{PeekOpening, peek_opening};
use crate::platform::shell::{ANSWER, Announcement};

pub(super) fn start(link: Option<LinkHandle>, root: Owner) -> Sender<(Announcement, Instant)> {
    let (send, receive) = async_channel::unbounded::<(Announcement, Instant)>();
    root.run(|| {
        spawn(async move {
            while let Ok((said, due)) = receive.recv().await {
                if Instant::now() >= due {
                    continue;
                }
                let said = Arc::new(said);
                let link = link.clone();
                let (answered, reply) = async_channel::bounded(1);
                super::ask(
                    move || deliver(&said, link.as_ref(), due, say),
                    Some(due),
                    root,
                    move |answer| {
                        answered.try_send(answer).ok();
                    },
                );
                if reply.recv().await != Ok(Some(Some(true))) {
                    drop(blocking(|| {
                        tracing::warn!("can't announce the peek's status");
                    }));
                }
            }
        })
    });
    send
}

pub(super) fn post(speech: &Sender<(Announcement, Instant)>, said: Announcement) {
    speech.try_send((said, Instant::now() + ANSWER)).ok();
}

pub(super) fn deliver(
    said: &Announcement,
    link: Option<&LinkHandle>,
    due: Instant,
    raise: impl FnOnce(HWND, &str) -> Result<()>,
) -> Option<bool> {
    if Instant::now() >= due || link.is_some_and(|link| link.is_quitting() || link.restarting()) {
        return Some(true);
    }
    let opening = match peek_opening() {
        PeekOpening::Busy => return None,
        PeekOpening::Closed => return Some(true),
        PeekOpening::Shown(id) => id,
    };
    if !said.is_current(Some(opening)) {
        return Some(true);
    }
    Some(binding::bound().is_none_or(|window| raise(window, said.text()).is_ok()))
}

fn say(window: HWND, text: &str) -> Result<()> {
    // SAFETY: a plain query with no arguments.
    if !unsafe { UiaClientsAreListening() }.as_bool() {
        return Ok(());
    }
    let alert = Alert::provider(window, BSTR::from(text));
    // SAFETY: the provider outlives the call; UI Automation keeps its own reference.
    unsafe { UiaRaiseAutomationEvent(&alert, UIA_SystemAlertEventId) }
}

/// The alert's source: a text element named by the status and hosted by the dock's window. UI
/// Automation delivers nothing raised on the window's host provider itself, and the window's own
/// tree stays the framework's. Written by hand because windows-rs's `#[implement]` answers an
/// unsupported pattern with `S_OK` and leaves the out pointer unwritten. It isn't agile, so COM
/// calls it on the UI thread that made it.
#[repr(C)]
struct Alert {
    vtable: &'static IRawElementProviderSimple_Vtbl,
    refs: AtomicU32,
    window: HWND,
    text: BSTR,
}

static VTABLE: IRawElementProviderSimple_Vtbl = IRawElementProviderSimple_Vtbl {
    base__: IUnknown_Vtbl {
        QueryInterface: query,
        AddRef: add_ref,
        Release: release,
    },
    ProviderOptions: options,
    GetPatternProvider: pattern,
    GetPropertyValue: property,
    HostRawElementProvider: host,
};

impl Alert {
    fn provider(window: HWND, text: BSTR) -> IRawElementProviderSimple {
        let alert = Box::into_raw(Box::new(Self {
            vtable: &VTABLE,
            refs: AtomicU32::new(1),
            window,
            text,
        }));
        // SAFETY: `alert` begins with the interface's vtable and carries the one reference counted.
        unsafe { IRawElementProviderSimple::from_raw(alert.cast()) }
    }

    /// The alert behind `this`.
    ///
    /// # Safety
    /// `this` came from [`Alert::provider`] and its caller holds a reference.
    unsafe fn at<'a>(this: *mut c_void) -> &'a Self {
        // SAFETY: as the caller promises, it points at a live `Alert`.
        unsafe { &*this.cast::<Self>() }
    }

    /// The alert while the dock it was raised from is still bound: a window handle outlives its
    /// window and can come to name another.
    fn live(&self) -> Option<HWND> {
        (binding::bound() == Some(self.window)).then_some(self.window)
    }
}

unsafe extern "system" fn query(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: `out` is the caller's slot for one pointer, written on every return.
    unsafe { out.write(ptr::null_mut()) };
    if iid.is_null() {
        return E_POINTER;
    }
    // SAFETY: a non-null IID from COM points at one GUID.
    let iid = unsafe { iid.read() };
    if iid != IUnknown::IID && iid != IRawElementProviderSimple::IID {
        return E_NOINTERFACE;
    }
    // SAFETY: the caller holds `this`, so it's live.
    unsafe { add_ref(this) };
    // SAFETY: as above, and the reference just counted goes with it.
    unsafe { out.write(this) };
    S_OK
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: the caller holds `this`, so it's live.
    let alert = unsafe { Alert::at(this) };
    let old = alert.refs.fetch_add(1, Ordering::Relaxed);
    // A count that could wrap would free the alert with references left, as `Arc` guards too.
    if old > u32::MAX / 2 {
        std::process::abort();
    }
    old + 1
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: the caller holds `this`, so it's live until this count drops.
    let alert = unsafe { Alert::at(this) };
    let left = alert.refs.fetch_sub(1, Ordering::Release) - 1;
    if left == 0 {
        fence(Ordering::Acquire);
        // SAFETY: the last reference went, so this is the box `Alert::provider` leaked and nothing
        // reads it again.
        drop(unsafe { Box::from_raw(this.cast::<Alert>()) });
    }
    left
}

unsafe extern "system" fn options(_this: *mut c_void, out: *mut ProviderOptions) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: `out` is the caller's slot for one value.
    unsafe { out.write(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading) };
    S_OK
}

/// No pattern: null, as UI Automation's contract asks.
unsafe extern "system" fn pattern(
    _this: *mut c_void,
    _pattern: UIA_PATTERN_ID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: `out` is the caller's slot for one pointer.
    unsafe { out.write(ptr::null_mut()) };
    S_OK
}

unsafe extern "system" fn property(
    this: *mut c_void,
    property: UIA_PROPERTY_ID,
    out: *mut VARIANT,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller holds `this`, so it's live.
    let alert = unsafe { Alert::at(this) };
    let value = if alert.live().is_none() {
        None
    } else if property == UIA_NamePropertyId {
        Some(VARIANT::from(alert.text.clone()))
    } else if property == UIA_ControlTypePropertyId {
        Some(VARIANT::from(UIA_TextControlTypeId.0))
    } else {
        Some(VARIANT::default())
    };
    let answer = if value.is_some() { S_OK } else { gone() };
    // SAFETY: `out` is the caller's slot for one VARIANT, uninitialized, which takes the value.
    unsafe { out.write(value.unwrap_or_default()) };
    answer
}

unsafe extern "system" fn host(this: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: `out` is the caller's slot for one pointer, written on every return.
    unsafe { out.write(ptr::null_mut()) };
    // SAFETY: the caller holds `this`, so it's live.
    let Some(window) = unsafe { Alert::at(this) }.live() else {
        return gone();
    };
    // SAFETY: a plain call on this thread's bound dock window.
    match unsafe { UiaHostProviderFromHwnd(window) } {
        Ok(host) => {
            // SAFETY: as above; the caller takes the provider's reference.
            unsafe { out.write(host.into_raw()) };
            S_OK
        }
        Err(error) => error.code(),
    }
}

fn gone() -> HRESULT {
    HRESULT(UIA_E_ELEMENTNOTAVAILABLE.cast_signed())
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::Accessibility::UIA_InvokePatternId;

    use super::*;

    #[test]
    fn an_unsupported_pattern_is_answered_with_null() {
        let alert = Alert::provider(HWND::default(), BSTR::from("Ready"));
        let mut out = ptr::NonNull::<c_void>::dangling().as_ptr();
        // SAFETY: the alert is live and `out` is a slot for one pointer.
        let code = unsafe {
            (alert.vtable().GetPatternProvider)(alert.as_raw(), UIA_InvokePatternId, &raw mut out)
        };
        assert_eq!((code, out), (S_OK, ptr::null_mut()));
    }

    #[test]
    fn an_alert_whose_dock_is_no_longer_bound_names_nothing() {
        let alert = Alert::provider(HWND::default(), BSTR::from("Ready"));
        // An integer, which owns nothing the write over it could leak.
        let mut value = VARIANT::from(7);
        // SAFETY: the alert is live and `value` is a slot for one VARIANT.
        let code = unsafe {
            (alert.vtable().GetPropertyValue)(alert.as_raw(), UIA_NamePropertyId, &raw mut value)
        };
        assert_eq!((code, value), (gone(), VARIANT::default()));
    }
}
