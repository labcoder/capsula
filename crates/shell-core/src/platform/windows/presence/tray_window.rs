use std::cell::Cell;
use std::ptr;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SetWindowPos, WM_NCDESTROY, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{Error, PCWSTR, Result, w};

use super::os_code;

/// A popup menu needs an activatable owner, not the non-activating tray callback receiver.
pub(super) struct MenuWindow {
    hwnd: HWND,
    live: Rc<Cell<bool>>,
}

impl MenuWindow {
    pub(super) fn new() -> Result<Self> {
        // SAFETY: a hidden top-level window of a system class, with no parent, menu or data.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
        }?;
        let owner = Self {
            hwnd,
            live: Rc::new(Cell::new(true)),
        };
        let state = Rc::into_raw(Rc::clone(&owner.live));
        // SAFETY: `hwnd` is new and on this thread. A successful subclass keeps this reference.
        if !unsafe { SetWindowSubclass(hwnd, Some(witness), 1, state.expose_provenance()) }
            .as_bool()
        {
            let error = Error::from_thread();
            // SAFETY: the subclass did not take this reference.
            drop(unsafe { Rc::from_raw(state) });
            return Err(error);
        }
        Ok(owner)
    }

    pub(super) fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub(super) fn live(&self) -> bool {
        self.live.get()
    }

    pub(super) fn show(&self) -> Result<()> {
        let flags = SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER;
        // SAFETY: this thread owns the window, and it has not entered the menu's nested loop.
        unsafe { SetWindowPos(self.hwnd, None, 0, 0, 0, 0, flags) }
    }
}

impl Drop for MenuWindow {
    fn drop(&mut self) {
        if self.live() {
            // SAFETY: the destruction witness says this is still this thread's own window.
            if let Err(error) = unsafe { DestroyWindow(self.hwnd) } {
                tracing::debug!(code = %os_code(&error), "can't destroy the tray menu owner");
            }
        }
    }
}

unsafe extern "system" fn witness(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    state: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        // SAFETY: this is the exact subclass registered on this thread's window.
        let detached = unsafe { RemoveWindowSubclass(hwnd, Some(witness), id) }.as_bool();
        let state = ptr::with_exposed_provenance::<Cell<bool>>(state);
        // SAFETY: the installed subclass owns this cell through this callback.
        unsafe { &*state }.set(false);
        if detached {
            // SAFETY: successful detach is the one operation that releases this raw reference.
            drop(unsafe { Rc::from_raw(state) });
        }
    }
    // SAFETY: these are the parameters of the current subclass call.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}
