//! The hidden main window's binding, on the UI thread. The root mounts an invisible marker: a
//! window of its own class that `NativeShell` makes a child of the root's window. The bind takes
//! the marker's immediate parent as the dock's window once it has checked it is a top-level window
//! of this thread and process; nothing else finds it. Nothing here shows, moves or styles a window.

use std::cell::Cell;
use std::rc::Rc;

use kumochi_shell_core::presence::surface::{Failure, Op, Outcome, Receipt, Request, SurfaceId};
use nsh_core::JsonValue;
use nsh_platform_windows::{Components, NativeComponent};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GA_PARENT, GA_ROOT, GetAncestor,
    GetWindowThreadProcessId, RegisterClassExW, WINDOW_EX_STYLE, WM_NCDESTROY, WNDCLASSEXW,
    WS_DISABLED, WS_POPUP,
};
use windows::core::{PCWSTR, w};

/// The marker's component name, which the root mounts.
pub(super) const MARKER: &str = "shell/marker";

/// The marker's window class, registered in this process only.
const CLASS: PCWSTR = w!("ShellPresenceMarker");

thread_local! {
    /// The marker's window while it lives: set as it is made, cleared as Windows destroys it.
    static LIVE: Cell<Option<HWND>> = const { Cell::new(None) };
    /// The surface bound to the marker's parent, until it retires or the marker goes.
    static BOUND: Cell<Option<SurfaceId>> = const { Cell::new(None) };
}

/// Registers the marker with the app's native components.
pub(super) fn register(components: &Components) {
    components.register(MARKER, Rc::new(|_| Box::new(Marker::new())));
}

/// Applies `request` on the UI thread and answers it, once.
pub(super) fn apply(request: Request) -> Receipt {
    let outcome = match request.op {
        Op::Bind => bind(request.surface),
        Op::Retire => {
            if BOUND.get() == Some(request.surface) {
                BOUND.set(None);
            }
            Outcome::Done
        }
    };
    request.answer(outcome)
}

/// Binds `surface` to the marker's immediate parent, if that is a top-level window of this
/// thread and process. One binding at a time; a missing marker is gone, never searched for.
fn bind(surface: SurfaceId) -> Outcome {
    if BOUND.get().is_some() {
        return Outcome::Failed(Failure::Refused);
    }
    let Some(marker) = LIVE.get() else {
        return Outcome::Failed(Failure::Gone);
    };
    // SAFETY: a read of a window of this thread that its witness says Windows hasn't destroyed.
    let parent = unsafe { GetAncestor(marker, GA_PARENT) };
    // SAFETY: as above.
    let root = unsafe { GetAncestor(marker, GA_ROOT) };
    // A child whose root is its parent: the parent is top-level.
    if parent.is_invalid() || parent != root {
        return Outcome::Failed(Failure::Refused);
    }
    let mut process = 0;
    // SAFETY: a read of a window handle Windows just returned; `process` outlives the call.
    let thread = unsafe { GetWindowThreadProcessId(parent, Some(&raw mut process)) };
    // SAFETY: a read of the calling thread's id.
    let current = unsafe { GetCurrentThreadId() };
    if thread != current || process != std::process::id() {
        return Outcome::Failed(Failure::Refused);
    }
    BOUND.set(Some(surface));
    Outcome::Done
}

/// The marker: a disabled, untitled 0x0 window, made on the UI thread with nothing to draw.
struct Marker(Option<HWND>);

impl Marker {
    /// A second marker while one lives gets no window, so only one is ever bound.
    fn new() -> Self {
        if LIVE.get().is_some() {
            return Self(None);
        }
        // SAFETY: a plain call naming this executable's module.
        let module = unsafe { GetModuleHandleW(PCWSTR::null()) }
            .ok()
            .map(HINSTANCE::from);
        let class = WNDCLASSEXW {
            cbSize: u32::try_from(size_of::<WNDCLASSEXW>()).expect("a class is a few dozen bytes"),
            lpfnWndProc: Some(procedure),
            hInstance: module.unwrap_or_default(),
            lpszClassName: CLASS,
            ..WNDCLASSEXW::default()
        };
        // SAFETY: `class` is valid for the call. Registering it again fails and changes nothing,
        // and a class that isn't there fails the window below, which is what's checked.
        let _atom = unsafe { RegisterClassExW(&raw const class) };
        // SAFETY: a registered class and no parent, menu or creation data.
        let made = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                PCWSTR::null(),
                WS_POPUP | WS_DISABLED,
                0,
                0,
                0,
                0,
                None,
                None,
                module,
                None,
            )
        }
        .ok();
        LIVE.set(made);
        Self(made)
    }
}

impl NativeComponent for Marker {
    fn window(&self) -> Option<HWND> {
        self.0
    }

    fn set_prop(&mut self, _name: &str, _value: Option<&JsonValue>) {}
}

impl Drop for Marker {
    fn drop(&mut self) {
        // Only while its witness says it lives: a handle Windows destroyed with its parent may
        // name another window by now.
        if let Some(hwnd) = self.0
            && LIVE.get() == Some(hwnd)
        {
            // SAFETY: a window this thread made that Windows hasn't destroyed.
            unsafe { DestroyWindow(hwnd) }.ok();
        }
    }
}

/// The marker's procedure: its destruction ends the binding, so nothing uses its handle after.
extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_NCDESTROY && LIVE.get() == Some(hwnd) {
        LIVE.set(None);
        BOUND.set(None);
    }
    // SAFETY: the arguments Windows passed to this procedure.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}
