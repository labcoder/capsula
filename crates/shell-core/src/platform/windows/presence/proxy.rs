//! The dock's hit proxy: an invisible, non-activating per-pixel-alpha window that takes the
//! pointer only over its mask's owned pixels. Its owner answers every message the proxy itself
//! doesn't.

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use kumochi_protocol::constants::OBJECT_PREFIX;
use windows::Win32::Foundation::{
    ERROR_SUCCESS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, SetLastError, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClassInfoExW,
    GetMessageExtraInfo, GetWindowLongPtrW, HWND_TOPMOST, IDC_ARROW, LoadCursorW, MA_NOACTIVATE,
    RegisterClassExW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowLongPtrW,
    SetWindowPos, UnregisterClassW, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCDESTROY, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{HSTRING, PCWSTR};

use super::super::os_code;
use super::hit_mask::HitMask;
use super::window::hide;
use super::{CleanupFailure, WindowError, struct_size};
use crate::presence::line::machine::{MaskUpdate, RowSpans};

/// Answers one of the proxy's messages on its thread: `Some` is the answer, `None` leaves the
/// message to `DefWindowProcW`. A tray menu pumps messages, so it can be called again while it
/// runs.
pub type Messages = Box<dyn Fn(HWND, u32, WPARAM, LPARAM) -> Option<LRESULT>>;

/// One window's pointer boundary, tracked on its UI thread.
#[derive(Debug, Default)]
pub struct HoverBoundary {
    inside: Cell<bool>,
}

impl HoverBoundary {
    /// Whether an entry was reported without a matching leave.
    pub fn inside(&self) -> bool {
        self.inside.get()
    }

    /// Forgets the entry when the surface is hidden and no longer accepts the pointer.
    pub fn reset(&self) {
        self.inside.set(false);
    }

    /// Reports each enter (`true`) or leave (`false`) once. An enter requires Windows
    /// to accept leave tracking for this window; a later move retries a refused request.
    pub fn on_pointer(&self, hwnd: HWND, message: u32) -> Option<bool> {
        match message {
            WM_MOUSEMOVE if !self.inside() => {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: struct_size::<TRACKMOUSEEVENT>(),
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: `track` describes this message's window and is writable for the call.
                if let Err(error) = unsafe { TrackMouseEvent(&raw mut track) } {
                    tracing::debug!(code = %os_code(&error), "can't watch for the pointer leaving");
                    return None;
                }
                self.inside.set(true);
                Some(true)
            }
            WM_MOUSELEAVE if self.inside.replace(false) => Some(false),
            _ => None,
        }
    }
}

/// Whether the mouse message being dispatched carries Windows' [tablet pen or touch signature].
/// Read it in the mouse handler, before dispatching any nested messages.
///
/// [tablet pen or touch signature]: https://learn.microsoft.com/windows/win32/tablet/system-events-and-mouse-messages
pub fn is_promoted_mouse() -> bool {
    // SAFETY: reads only this thread's current message metadata.
    let extra = unsafe { GetMessageExtraInfo() };
    extra.0.cast_unsigned() & 0xffff_ff00 == 0xff51_5700
}

/// What the proxy's window procedure reads. Only the UI thread touches it.
struct Shared {
    destroyed: Rc<Cell<bool>>,
    /// Set on `WM_NCDESTROY`: from then on the handle may name another window.
    retired: Cell<bool>,
    messages: Messages,
}

/// The dock's hit-test proxy window, its class and its mask. Owned by the UI thread that created
/// it; dropping it destroys the window, which sets its destruction witness.
pub struct Proxy {
    instance: HINSTANCE,
    atom: u16,
    hwnd: HWND,
    mask: Option<HitMask>,
    state: *const Shared,
    reporter: Option<Box<dyn Fn(CleanupFailure)>>,
}

impl fmt::Debug for Proxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Proxy")
            .field("hwnd", &self.hwnd)
            .finish_non_exhaustive()
    }
}

impl Proxy {
    /// Creates the proxy, hidden until the first `show`, with a mask for proxies up to
    /// `mask_size` physical pixels. `destroyed` is set once the window is destroyed, and
    /// `messages` answers what the proxy doesn't. Cleanup failures go to `reporter` on this
    /// same thread; a caller that cannot wait hands them off rather than logging here.
    ///
    /// # Errors
    /// Fails when Windows refuses the mask, the window class or the window.
    pub fn new(
        mask_size: [i32; 2],
        destroyed: Rc<Cell<bool>>,
        messages: Messages,
        reporter: impl Fn(CleanupFailure) + 'static,
    ) -> Result<Self, WindowError> {
        let mask = HitMask::new(mask_size)?;
        let state = Rc::new(Shared {
            destroyed,
            retired: Cell::new(false),
            messages,
        });
        // Every field Drop cleans up starts empty, so a failure below undoes only what was done.
        let mut native = Self {
            instance: HINSTANCE::default(),
            atom: 0,
            hwnd: HWND::default(),
            mask: Some(mask),
            state: Rc::into_raw(state),
            reporter: Some(Box::new(reporter)),
        };
        // SAFETY: plain call for this executable's own module.
        let instance: HINSTANCE = unsafe { GetModuleHandleW(PCWSTR::null()) }?.into();
        native.instance = instance;
        // SAFETY: loads a shared system cursor, which is never destroyed.
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }?;

        let class_name = HSTRING::from(format!("{OBJECT_PREFIX}-presence"));
        let class = WNDCLASSEXW {
            cbSize: struct_size::<WNDCLASSEXW>(),
            lpfnWndProc: Some(proxy_proc),
            hInstance: instance,
            hCursor: cursor,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        // SAFETY: `class` and the name it points to outlive the call.
        native.atom = unsafe { RegisterClassExW(&raw const class) };
        if native.atom == 0 {
            let refused = windows::core::Error::from_thread();
            if !stale(instance, &class_name) {
                return Err(refused.into());
            }
            // SAFETY: the class is this module's own proxy class; it goes only once no window of
            // it is left, so a live proxy keeps it.
            unsafe { UnregisterClassW(&class_name, Some(instance)) }?;
            // SAFETY: as the first registration.
            native.atom = unsafe { RegisterClassExW(&raw const class) };
            if native.atom == 0 {
                return Err(windows::core::Error::from_thread().into());
            }
        }

        let style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
        // SAFETY: the class is registered for `instance`; no parent, menu or creation data.
        native.hwnd = unsafe {
            CreateWindowExW(
                style,
                native.class(),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )
        }?;
        let state = native.state.expose_provenance().cast_signed();
        // SAFETY: clears this thread's error slot, so a zero previous value tells apart a failure.
        unsafe { SetLastError(ERROR_SUCCESS) };
        // SAFETY: `hwnd` is live; the slot holds the state, which Drop detaches before freeing.
        let previous = unsafe { SetWindowLongPtrW(native.hwnd, GWLP_USERDATA, state) };
        // SAFETY: reads this thread's error slot straight after the call.
        let error = unsafe { GetLastError() };
        if previous == 0 && error != ERROR_SUCCESS {
            // Dropped, the proxy destroys its window, which never saw the state.
            return Err(windows::core::Error::from_hresult(error.to_hresult()).into());
        }
        Ok(native)
    }

    /// Gives the proxy its owned pixels, where `spans` names a screen row's owned columns as up
    /// to [`ROW_SPANS`](crate::presence::line::machine::ROW_SPANS) `[left, right)` spans, and
    /// moves it to `window` when that changed.
    ///
    /// # Errors
    /// Fails when `window` outgrows the mask or Windows refuses the update.
    pub fn reshape(
        &mut self,
        window: [i32; 4],
        spans: impl Fn(i32) -> RowSpans,
    ) -> Result<MaskUpdate, WindowError> {
        let (hwnd, bitmap) = self.surface()?;
        bitmap.update(hwnd, window, spans)
    }

    /// Replaces the bitmap and uploads its band without replacing the proxy window.
    /// The old bitmap stays current if allocation or upload fails.
    ///
    /// # Errors
    /// Fails when the dimensions are invalid or Windows refuses the update.
    pub fn replace_mask(
        &mut self,
        window: [i32; 4],
        spans: impl Fn(i32) -> RowSpans,
    ) -> Result<MaskUpdate, WindowError> {
        let (hwnd, bitmap) = self.surface()?;
        let mut replacement = HitMask::new([window[2], window[3]])?;
        let updated = replacement.update(hwnd, window, spans);
        let released = if updated.is_ok() {
            std::mem::replace(bitmap, replacement)
        } else {
            replacement
        };
        self.report(released.release());
        updated
    }

    fn surface(&mut self) -> Result<(HWND, &mut HitMask), WindowError> {
        let hwnd = self.window()?;
        let mask = self.mask.as_mut().ok_or(WindowError::NotWin32)?;
        Ok((hwnd, mask))
    }

    /// Shows the proxy topmost without activating it. Call after `reshape`.
    ///
    /// # Errors
    /// Fails when Windows refuses the change.
    pub fn show(&mut self) -> Result<(), WindowError> {
        let hwnd = self.window()?;
        #[cfg(any(test, feature = "test-support"))]
        if self.mask.is_none() {
            return Err(WindowError::NotWin32);
        }
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
        // SAFETY: `hwnd` is this thread's live window; only its z-order and visibility change.
        unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags) }?;
        Ok(())
    }

    /// The proxy's window. Once the window is destroyed the handle names nothing, and Windows may
    /// give its value to another window.
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Hides the proxy, so it takes no pointer input; Raw Input and the tray keep working.
    ///
    /// # Errors
    /// Fails when Windows refuses the change.
    pub fn hide(&mut self) -> Result<(), WindowError> {
        let hwnd = self.window()?;
        #[cfg(any(test, feature = "test-support"))]
        if self.mask.is_none() {
            return Err(WindowError::NotWin32);
        }
        Ok(hide(hwnd)?)
    }

    /// A proxy with no window, for the shells' tests: `mask` is its only native part. Nothing
    /// that needs the window may be called on it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn detached(mask: Option<HitMask>, destroyed: Rc<Cell<bool>>, messages: Messages) -> Self {
        Self {
            instance: HINSTANCE::default(),
            atom: 0,
            hwnd: HWND::default(),
            mask,
            state: Rc::into_raw(Rc::new(Shared {
                destroyed,
                retired: Cell::new(false),
                messages,
            })),
            reporter: None,
        }
    }

    fn report<const N: usize>(&self, failures: [Option<CleanupFailure>; N]) {
        if let Some(report) = &self.reporter {
            for failure in failures.into_iter().flatten() {
                report(failure);
            }
        }
    }

    /// The window, refused once retired: every use of the handle goes through here.
    fn window(&self) -> Result<HWND, WindowError> {
        if self.state().retired.get() {
            return Err(WindowError::NotWin32);
        }
        Ok(self.hwnd)
    }

    fn state(&self) -> &Shared {
        // SAFETY: this owner retains the original Rc strong reference until Drop.
        unsafe { &*self.state }
    }

    fn class(&self) -> PCWSTR {
        PCWSTR(std::ptr::without_provenance(usize::from(self.atom)))
    }
    fn release(&mut self) -> [Option<CleanupFailure>; 4] {
        let mut destroy = None;
        if let Ok(hwnd) = self.window()
            && !hwnd.is_invalid()
        {
            // Detached first, so the state is never read after the free below.
            // SAFETY: `hwnd` is our live window, as it isn't retired; the slot holds our pointer.
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            // SAFETY: this thread created `hwnd`; not retired means nothing has destroyed it.
            match unsafe { DestroyWindow(hwnd) } {
                Ok(()) => self.state().destroyed.set(true),
                Err(error) => destroy = Some(CleanupFailure::DestroyProxy(error.code())),
            }
        }
        // SAFETY: consumes this owner's original Rc::into_raw reference. A live window's slot was
        // cleared above; a retired window gets no more messages, and a running call holds its own.
        drop(unsafe { Rc::from_raw(self.state) });
        let unregister = if self.atom == 0 {
            None
        } else {
            // SAFETY: the class is ours; Windows refuses while one of its windows lives.
            unsafe { UnregisterClassW(self.class(), Some(self.instance)) }
                .err()
                .map(|error| CleanupFailure::UnregisterProxyClass(error.code()))
        };
        let [bitmap, dc] = self.mask.take().map_or([None, None], HitMask::release);
        [destroy, unregister, bitmap, dc]
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        // shortcut: construction or a nested window callback can drop the owner before an
        // explicit retire is possible.
        let failures = self.release();
        self.report(failures);
    }
}

/// Whether `name` is still registered with the proxy's procedure: a proxy dropped inside its own
/// `WM_NCDESTROY` can't unregister it, since its window still exists then.
fn stale(instance: HINSTANCE, name: &HSTRING) -> bool {
    let mut class = WNDCLASSEXW {
        cbSize: struct_size::<WNDCLASSEXW>(),
        ..Default::default()
    };
    let ours: Procedure = proxy_proc;
    // SAFETY: `class` is writable and the name outlives the call.
    unsafe { GetClassInfoExW(Some(instance), name, &raw mut class) }.is_ok()
        && class
            .lpfnWndProc
            .is_some_and(|procedure| std::ptr::fn_addr_eq(procedure, ours))
}

/// The type of a window procedure.
type Procedure = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

/// The proxy's window procedure: refuses activation, witnesses destruction and hands every
/// other message to its owner's [`Messages`].
///
/// # Safety
/// Windows calls it with the proxy's own messages, on the thread that created the proxy.
pub unsafe extern "system" fn proxy_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE.try_into().unwrap_or(isize::MAX));
    }
    // SAFETY: on the window's thread; the slot holds 0 or the state `Proxy` owns.
    let slot = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    let state = std::ptr::with_exposed_provenance::<Shared>(slot.cast_unsigned());
    if !state.is_null() {
        // A tray menu pumps messages; keep its labels alive even if Quit drops the owner.
        // SAFETY: the UI-thread slot names the Rc allocation held by Proxy until detached.
        unsafe { Rc::increment_strong_count(state) };
        // SAFETY: consumes the strong reference added immediately above, not the owner's reference.
        let state = unsafe { Rc::from_raw(state) };
        if message == WM_NCDESTROY {
            state.retired.set(true);
            state.destroyed.set(true);
        }
        if let Some(result) = (state.messages)(hwnd, message, wparam, lparam) {
            return result;
        }
    }
    // SAFETY: forwards the unmodified message.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
#[path = "proxy_tests.rs"]
mod tests;
