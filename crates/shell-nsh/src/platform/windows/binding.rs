//! The hidden main window's binding, on the UI thread. The root mounts an invisible marker: a
//! window of its own class that `NativeShell` makes a child of the root's window. The marker keeps
//! the parent it has when the framework first hands it its props, which the pin does in the same
//! batch straight after adopting it; the bind takes that parent as the dock's window only while it
//! is still the marker's immediate parent and a top-level window of this thread and process.
//! Nothing else finds it. Nothing here shows, moves or styles a window.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::OnceLock;

use kumochi_shell_core::presence::surface::{Failure, Op, Outcome, Receipt, Request};
use nsh_core::JsonValue;
use nsh_platform_windows::{Components, NativeComponent};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GA_PARENT, GA_ROOT, GetAncestor,
    GetWindowThreadProcessId, RegisterClassExW, WINDOW_EX_STYLE, WM_CLOSE, WM_NCDESTROY,
    WNDCLASSEXW, WS_DISABLED, WS_POPUP,
};
use windows::core::{PCWSTR, w};

/// The marker's component name, which the root mounts.
pub(super) const MARKER: &str = "shell/marker";

/// The marker's one prop, which the root mounts with it, so the pin hands it its first props.
pub(super) const ADOPTED: &str = "adopted";

/// The marker's window class, registered in this process only.
const CLASS: PCWSTR = w!("ShellPresenceMarker");

/// The marker class's atom once this process registered it with `procedure`, or `None` if that
/// failed: then no marker gets a window.
static REGISTERED: OnceLock<Option<u16>> = OnceLock::new();

/// The one marker of this thread, from its making until its Rust owner drops.
#[derive(Clone, Copy)]
struct Life {
    /// Its window, until Windows destroys it.
    window: Option<HWND>,
    /// Its parent when it took its first props, right after the framework adopted it.
    adopted: Option<HWND>,
    /// A bind or a retire was asked of it: a marker binds once at most.
    used: bool,
}

thread_local! {
    static LIFE: Cell<Option<Life>> = const { Cell::new(None) };
}

/// Registers the marker with the app's native components.
pub(super) fn register(components: &Components) {
    components.register(MARKER, Rc::new(|_| Box::new(Marker::new())));
}

/// Applies `request` on the UI thread and answers it, once.
pub(super) fn apply(request: Request) -> Receipt {
    let outcome = match request.op {
        Op::Bind => bind(),
        Op::Retire => {
            spend();
            Outcome::Done
        }
    };
    request.answer(outcome)
}

/// Uses the marker up, and returns its life as it was.
fn spend() -> Option<Life> {
    let life = LIFE.get()?;
    LIFE.set(Some(Life { used: true, ..life }));
    Some(life)
}

/// Binds the marker's immediate parent, once, if it is still the parent the marker was adopted
/// under and a top-level window of this thread and process. A missing marker is gone, never
/// searched for.
fn bind() -> Outcome {
    let Some(life) = spend() else {
        return Outcome::Failed(Failure::Gone);
    };
    let Some(marker) = life.window else {
        return Outcome::Failed(Failure::Gone);
    };
    if life.used {
        return Outcome::Failed(Failure::Refused);
    }
    let Some(adopted) = life.adopted else {
        return Outcome::Failed(Failure::Refused);
    };
    // SAFETY: a read of a window of this thread that its witness says Windows hasn't destroyed.
    let parent = unsafe { GetAncestor(marker, GA_PARENT) };
    // SAFETY: as above.
    let root = unsafe { GetAncestor(marker, GA_ROOT) };
    // Where it was adopted, and a child whose root is its parent: the parent is top-level.
    if parent.is_invalid() || parent != adopted || parent != root {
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
    Outcome::Done
}

/// The marker: a disabled, untitled 0x0 window, made on the UI thread with nothing to draw.
struct Marker(Option<HWND>);

impl Marker {
    /// A second marker while one's owner lives gets no window, so only one is ever bound; so does
    /// one whose class isn't this module's own.
    fn new() -> Self {
        if LIFE.get().is_some() {
            return Self(None);
        }
        // SAFETY: a plain call naming this executable's module.
        let module = unsafe { GetModuleHandleW(PCWSTR::null()) };
        let Ok(module) = module else {
            return Self(None);
        };
        let module = HINSTANCE::from(module);
        let Some(atom) = *REGISTERED.get_or_init(|| class(module)) else {
            return Self(None);
        };
        // SAFETY: the class this process registered, named by its atom, and no parent, menu or
        // creation data.
        let made = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(std::ptr::without_provenance(usize::from(atom))),
                PCWSTR::null(),
                WS_POPUP | WS_DISABLED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(module),
                None,
            )
        }
        .ok();
        if made.is_some() {
            LIFE.set(Some(Life {
                window: made,
                adopted: None,
                used: false,
            }));
        }
        Self(made)
    }
}

/// Registers the marker's class with `procedure`: its atom, or `None` when that fails, a name
/// already taken included.
fn class(module: HINSTANCE) -> Option<u16> {
    let class = WNDCLASSEXW {
        cbSize: u32::try_from(size_of::<WNDCLASSEXW>()).expect("a class is a few dozen bytes"),
        lpfnWndProc: Some(procedure),
        hInstance: module,
        lpszClassName: CLASS,
        ..WNDCLASSEXW::default()
    };
    // SAFETY: `class` is valid for the call.
    let atom = unsafe { RegisterClassExW(&raw const class) };
    (atom != 0).then_some(atom)
}

impl NativeComponent for Marker {
    fn window(&self) -> Option<HWND> {
        self.0
    }

    /// Its first props come in the batch that adopted it, straight after: its parent then is the
    /// one it was adopted under. Later props change nothing.
    fn set_prop(&mut self, _name: &str, _value: Option<&JsonValue>) {
        if self.0.is_none() {
            return;
        }
        let Some(life) = LIFE.get() else { return };
        let (Some(window), None) = (life.window, life.adopted) else {
            return;
        };
        // SAFETY: a read of a window of this thread that its witness says Windows hasn't destroyed.
        let parent = unsafe { GetAncestor(window, GA_PARENT) };
        LIFE.set(Some(Life {
            adopted: Some(parent),
            ..life
        }));
    }
}

impl Drop for Marker {
    fn drop(&mut self) {
        // One without a window owns no life; the one with a window owns this thread's.
        if self.0.is_none() {
            return;
        }
        // Only while its witness says it lives: a handle Windows destroyed with its parent may
        // name another window by now.
        if let Some(window) = LIFE.get().and_then(|life| life.window) {
            // SAFETY: a window this thread made that Windows hasn't destroyed.
            unsafe { DestroyWindow(window) }.ok();
        }
        LIFE.set(None);
    }
}

/// The marker's procedure. Only its owner's drop destroys it, so a close from anywhere else does
/// nothing; if Windows destroys it anyway, with its parent, its life loses the window and nothing
/// here uses the handle after, while the life keeps the one marker's place until its owner drops.
extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_CLOSE {
        return LRESULT(0);
    }
    if message == WM_NCDESTROY
        && let Some(life) = LIFE.get()
        && life.window == Some(hwnd)
    {
        LIFE.set(Some(Life {
            window: None,
            ..life
        }));
    }
    // SAFETY: the arguments Windows passed to this procedure.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use kumochi_shell_core::presence::exclusion::machine::Slot;
    use kumochi_shell_core::presence::role::{Report, Role};
    use kumochi_shell_core::presence::surface::Binding;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, IsWindow, SendMessageW, SetParent, SetWindowLongPtrW, WINDOW_STYLE, WS_CHILD,
    };

    use super::*;

    /// A hidden, disabled window of the test's thread, destroyed as it drops.
    struct Window(HWND);

    impl Window {
        fn new(style: WINDOW_STYLE, parent: Option<HWND>) -> Self {
            // SAFETY: a system class and no menu or creation data.
            let made = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    PCWSTR::null(),
                    style | WS_DISABLED,
                    0,
                    0,
                    0,
                    0,
                    parent,
                    None,
                    None,
                    None,
                )
            };
            Self(made.expect("a hidden window"))
        }

        fn top_level() -> Self {
            Self::new(WS_POPUP, None)
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            // SAFETY: a window this test made; its children drop before it.
            unsafe { DestroyWindow(self.0) }.ok();
        }
    }

    /// Makes `window` a child of `parent`, as the pin's adoption does.
    fn move_under(window: HWND, parent: HWND) {
        let style = isize::try_from((WS_CHILD | WS_DISABLED).0).expect("a style fits");
        // SAFETY: a style change of this thread's live window, a child before it is reparented,
        // as `SetParent` requires.
        unsafe { SetWindowLongPtrW(window, GWL_STYLE, style) };
        // SAFETY: two live windows of this thread.
        unsafe { SetParent(window, Some(parent)) }.expect("reparented");
    }

    /// The marker, adopted under `parent`, then given its first props, as the pin mounts it.
    fn adopted(parent: HWND) -> Marker {
        let mut marker = Marker::new();
        move_under(marker.window().expect("the one marker"), parent);
        marker.set_prop(ADOPTED, Some(&JsonValue::Bool(true)));
        marker
    }

    /// The dock's bind and the retire behind it, as the pump asks them.
    fn requests() -> (Request, Request) {
        let mut dock = Binding::new(Slot::Dock);
        let bind = dock
            .bind(Report::wired(&[Role::Surfaces]), Instant::now())
            .expect("wired");
        (bind, dock.retire().expect("the bind is out"))
    }

    fn outcome(request: Request) -> Outcome {
        apply(request).outcome
    }

    #[test]
    fn a_marker_still_under_its_adopter_binds_once() {
        let parent = Window::top_level();
        let _marker = adopted(parent.0);
        let (bind, _) = requests();
        assert_eq!(outcome(bind), Outcome::Done);
        assert_eq!(
            outcome(bind),
            Outcome::Failed(Failure::Refused),
            "one bind a marker"
        );
    }

    #[test]
    fn a_marker_moved_to_another_top_level_window_is_refused() {
        let (first, second) = (Window::top_level(), Window::top_level());
        let marker = adopted(first.0);
        move_under(marker.window().expect("the one marker"), second.0);
        assert_eq!(outcome(requests().0), Outcome::Failed(Failure::Refused));
    }

    #[test]
    fn a_retired_marker_never_binds() {
        let parent = Window::top_level();
        let _marker = adopted(parent.0);
        let (bind, retire) = requests();
        assert_eq!(outcome(retire), Outcome::Done);
        assert_eq!(outcome(bind), Outcome::Failed(Failure::Refused));
    }

    #[test]
    fn no_marker_is_gone() {
        assert_eq!(outcome(requests().0), Outcome::Failed(Failure::Gone));
    }

    #[test]
    fn a_marker_under_a_child_window_is_refused() {
        let parent = Window::top_level();
        let child = Window::new(WS_CHILD, Some(parent.0));
        let _marker = adopted(child.0);
        assert_eq!(outcome(requests().0), Outcome::Failed(Failure::Refused));
    }

    #[test]
    fn only_its_owner_ends_the_marker_and_frees_its_place() {
        let parent = Window::top_level();
        let marker = adopted(parent.0);
        let window = marker.window().expect("the one marker");
        // SAFETY: a message to this thread's live window, handled before the call returns.
        unsafe { SendMessageW(window, WM_CLOSE, None, None) };
        // SAFETY: a read of a handle this test holds.
        let alive = unsafe { IsWindow(Some(window)) }.as_bool();
        assert!(alive, "a close from elsewhere");
        // SAFETY: this thread's live window, destroyed as its parent's end would.
        unsafe { DestroyWindow(window) }.expect("destroyed");
        assert_eq!(outcome(requests().0), Outcome::Failed(Failure::Gone));
        assert_eq!(
            Marker::new().window(),
            None,
            "its owner still holds its place"
        );
        drop(marker);
        assert!(Marker::new().window().is_some(), "freed as its owner drops");
    }
}
