use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::{Mutex, MutexGuard, PoisonError};

use kumochi_protocol::constants::OBJECT_PREFIX;
use windows::Win32::Foundation::{
    ERROR_CLASS_HAS_WINDOWS, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, GetClassInfoExW, IsWindow, RegisterClassExW, SendMessageW,
    UnregisterClassW, WM_APP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCDESTROY, WM_QUERYOPEN,
    WNDCLASSEXW,
};
use windows::core::{HSTRING, PCWSTR};

use super::{CleanupFailure, HoverBoundary, Messages, Proxy};
use crate::platform::presence::{WindowError, struct_size};
use crate::presence::line::machine::{MaskUpdate, ROW_SPANS};

/// [`counting`] answers this one with 42.
const ANSWERED: u32 = WM_APP + 7;
/// The guard test's callback answers this one with 1.
const NESTED: u32 = WM_APP + 8;
/// The guard test's callback drops the proxy's owner on this one.
const DROP_OWNER: u32 = WM_APP + 9;

/// The proxy's class name is one per process, so its tests take turns.
fn turn() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn class_name() -> HSTRING {
    HSTRING::from(format!("{OBJECT_PREFIX}-presence"))
}

fn module() -> HINSTANCE {
    // SAFETY: reads the test executable's own module handle.
    unsafe { GetModuleHandleW(PCWSTR::null()) }
        .expect("the test's module")
        .into()
}

fn registered() -> bool {
    let mut class = WNDCLASSEXW {
        cbSize: struct_size::<WNDCLASSEXW>(),
        ..Default::default()
    };
    // SAFETY: `class` is writable and the name outlives the call.
    unsafe { GetClassInfoExW(Some(module()), &class_name(), &raw mut class) }.is_ok()
}

fn alive(hwnd: HWND) -> bool {
    // SAFETY: only asks whether the handle names a window.
    unsafe { IsWindow(Some(hwnd)) }.as_bool()
}

/// Sends `message` to a window of this thread, or to one already destroyed.
fn send(hwnd: HWND, message: u32) -> LRESULT {
    // SAFETY: a plain message with no pointers.
    unsafe { SendMessageW(hwnd, message, None, None) }
}

/// Counts every message it's handed and answers [`ANSWERED`] with 42.
fn counting(calls: Rc<Cell<u32>>) -> Messages {
    Box::new(move |_: HWND, message: u32, _: WPARAM, _: LPARAM| {
        calls.set(calls.get() + 1);
        (message == ANSWERED).then_some(LRESULT(42))
    })
}

/// The window procedure of a class the test registers itself.
unsafe extern "system" fn plain(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: forwards the unmodified message.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

#[test]
fn hover_reports_only_tracked_enters_and_their_matching_leaves() {
    let _turn = turn();
    let proxy = Proxy::new(
        [1, 1],
        Rc::new(Cell::new(false)),
        Box::new(|_, _, _, _| None),
        drop,
    )
    .expect("the test's hidden proxy");
    let hwnd = proxy.hwnd();
    let hover = HoverBoundary::default();
    assert_eq!(hover.on_pointer(HWND::default(), WM_MOUSEMOVE), None);
    assert_eq!(hover.on_pointer(hwnd, WM_MOUSELEAVE), None);
    assert_eq!(hover.on_pointer(hwnd, WM_MOUSEMOVE), Some(true));
    assert_eq!(hover.on_pointer(hwnd, WM_MOUSEMOVE), None);
    assert_eq!(hover.on_pointer(hwnd, WM_QUERYOPEN), None);
    assert_eq!(hover.on_pointer(hwnd, WM_MOUSELEAVE), Some(false));
    assert_eq!(hover.on_pointer(hwnd, WM_MOUSELEAVE), None);
    assert_eq!(hover.on_pointer(hwnd, WM_MOUSEMOVE), Some(true));
    hover.reset();
    assert_eq!(hover.on_pointer(hwnd, WM_MOUSELEAVE), None);
    assert_eq!(hover.on_pointer(hwnd, WM_MOUSEMOVE), Some(true));
}

#[test]
fn a_dropped_proxy_leaves_no_window_class_or_callback() {
    let _turn = turn();
    let destroyed = Rc::new(Cell::new(false));
    let calls = Rc::new(Cell::new(0));
    let proxy = Proxy::new(
        [8, 8],
        Rc::clone(&destroyed),
        counting(Rc::clone(&calls)),
        drop,
    )
    .expect("the proxy is created");
    let hwnd = proxy.hwnd();
    assert!(
        alive(hwnd) && registered(),
        "the window and its class exist"
    );
    assert!(!destroyed.get(), "a live proxy isn't witnessed destroyed");
    assert_eq!(
        Rc::strong_count(&calls),
        2,
        "the callback holds its own reference"
    );
    drop(proxy);
    assert!(!alive(hwnd), "the window is gone");
    assert!(destroyed.get(), "the witness saw it go");
    assert!(!registered(), "the class is gone");
    assert_eq!(Rc::strong_count(&calls), 1, "the callback is freed");
}

#[test]
fn an_outside_destruction_is_witnessed_and_the_owner_still_cleans_up() {
    let _turn = turn();
    let destroyed = Rc::new(Cell::new(false));
    let owner: Rc<RefCell<Option<Proxy>>> = Rc::new(RefCell::new(None));
    let refused_first = Rc::new(Cell::new(None::<bool>));
    let messages: Messages = {
        let (owner, refused_first) = (Rc::downgrade(&owner), Rc::clone(&refused_first));
        Box::new(move |_: HWND, message: u32, _: WPARAM, _: LPARAM| {
            if message == WM_NCDESTROY
                && let Some(owner) = owner.upgrade()
                && let Some(proxy) = owner.borrow_mut().as_mut()
            {
                refused_first.set(Some(matches!(proxy.hide(), Err(WindowError::NotWin32))));
            }
            None
        })
    };
    let proxy =
        Proxy::new([8, 8], Rc::clone(&destroyed), messages, drop).expect("the proxy is created");
    let hwnd = proxy.hwnd();
    *owner.borrow_mut() = Some(proxy);
    let nothing = |_: i32| [None; ROW_SPANS];
    let bounds = [0, 0, 8, 8];
    let first = owner
        .borrow_mut()
        .as_mut()
        .map(|proxy| proxy.reshape(bounds, nothing));
    assert!(
        matches!(first, Some(Ok(MaskUpdate::Moved))),
        "the live proxy takes its first shape"
    );
    // SAFETY: destroys the proxy's window from outside its owner, on the thread that created it.
    unsafe { DestroyWindow(hwnd) }.expect("Windows destroys the proxy's window");
    assert!(destroyed.get(), "the procedure witnessed WM_NCDESTROY");
    assert_eq!(
        refused_first.get(),
        Some(true),
        "the callback already finds the window retired"
    );
    let mut proxy = owner
        .borrow_mut()
        .take()
        .expect("the owner holds the proxy");
    assert!(
        matches!(proxy.reshape(bounds, nothing), Err(WindowError::NotWin32)),
        "the same shape isn't answered from the mask's cache"
    );
    assert!(
        matches!(proxy.show(), Err(WindowError::NotWin32)),
        "a retired window isn't shown"
    );
    assert!(
        matches!(proxy.hide(), Err(WindowError::NotWin32)),
        "nor hidden"
    );
    drop(proxy);
    assert!(!registered(), "the owner still unregisters the class");
    assert_eq!(
        Rc::strong_count(&refused_first),
        1,
        "and frees the callback"
    );
}

#[test]
fn a_refused_construction_leaves_nothing_registered() {
    let _turn = turn();
    let destroyed = Rc::new(Cell::new(false));
    let calls = Rc::new(Cell::new(0));
    assert!(
        matches!(
            Proxy::new(
                [0, 0],
                Rc::clone(&destroyed),
                counting(Rc::clone(&calls)),
                drop
            ),
            Err(WindowError::MaskSize)
        ),
        "an empty mask is refused first"
    );
    assert!(!registered(), "before any class is registered");
    let name = class_name();
    let class = WNDCLASSEXW {
        cbSize: struct_size::<WNDCLASSEXW>(),
        lpfnWndProc: Some(plain),
        hInstance: module(),
        lpszClassName: PCWSTR(name.as_ptr()),
        ..Default::default()
    };
    // SAFETY: `class` and the name it points to outlive the call.
    let taken = unsafe { RegisterClassExW(&raw const class) };
    assert_ne!(taken, 0, "the test holds the proxy's class name");
    let refused = Proxy::new(
        [8, 8],
        Rc::clone(&destroyed),
        counting(Rc::clone(&calls)),
        drop,
    );
    let survived = registered();
    // SAFETY: the class is the test's own and has no window.
    let unregistered = unsafe { UnregisterClassW(&name, Some(module())) };
    assert!(
        matches!(refused, Err(WindowError::Os(_))),
        "a taken class name is refused"
    );
    assert!(survived, "the test's own class was left alone");
    assert!(unregistered.is_ok(), "and the test removes it");
    assert!(!destroyed.get(), "nothing was destroyed");
    assert_eq!(
        Rc::strong_count(&calls),
        1,
        "both refusals freed the callback"
    );
}

#[test]
fn the_callbacks_answer_replaces_default_processing_and_activation_is_refused_first() {
    let _turn = turn();
    let calls = Rc::new(Cell::new(0));
    let proxy = Proxy::new(
        [8, 8],
        Rc::new(Cell::new(false)),
        counting(Rc::clone(&calls)),
        drop,
    )
    .expect("the proxy is created");
    assert_eq!(calls.get(), 0, "creation reaches no callback");
    assert_eq!(
        send(proxy.hwnd(), ANSWERED),
        LRESULT(42),
        "the callback's answer is the result"
    );
    assert_eq!(
        send(proxy.hwnd(), WM_QUERYOPEN),
        LRESULT(1),
        "a message it leaves gets DefWindowProcW's TRUE"
    );
    assert_eq!(calls.get(), 2, "both reached the callback");
    assert_eq!(
        send(proxy.hwnd(), WM_MOUSEACTIVATE),
        LRESULT(3),
        "activation is refused with MA_NOACTIVATE"
    );
    assert_eq!(calls.get(), 2, "before the callback sees it");
}

#[test]
fn a_callback_that_drops_its_owner_keeps_its_state_until_it_returns() {
    let _turn = turn();
    let destroyed = Rc::new(Cell::new(false));
    let owner: Rc<RefCell<Option<Proxy>>> = Rc::new(RefCell::new(None));
    let calls = Rc::new(Cell::new(0_u32));
    let seen = Rc::new(Cell::new(None::<[bool; 3]>));
    let probe = Rc::new(());
    let weak = Rc::downgrade(&probe);
    let messages: Messages = {
        let (owner, calls, seen, destroyed) = (
            Rc::downgrade(&owner),
            Rc::clone(&calls),
            Rc::clone(&seen),
            Rc::clone(&destroyed),
        );
        Box::new(move |hwnd: HWND, message: u32, _: WPARAM, _: LPARAM| {
            if message == NESTED {
                calls.set(calls.get() + 1);
                return Some(LRESULT(1));
            }
            if message != DROP_OWNER {
                return None;
            }
            // Locals only from here: the drop below may free what this closure holds.
            let (owner, calls, seen, destroyed) = (
                Weak::upgrade(&owner),
                Rc::clone(&calls),
                Rc::clone(&seen),
                Rc::clone(&destroyed),
            );
            let probe = Rc::downgrade(&probe);
            calls.set(calls.get() + 1);
            let nested = send(hwnd, NESTED) == LRESULT(1);
            let taken = owner.and_then(|owner| owner.borrow_mut().take());
            drop(taken);
            seen.set(Some([nested, probe.upgrade().is_some(), destroyed.get()]));
            Some(LRESULT(7))
        })
    };
    let proxy =
        Proxy::new([8, 8], Rc::clone(&destroyed), messages, drop).expect("the proxy is created");
    let hwnd = proxy.hwnd();
    *owner.borrow_mut() = Some(proxy);
    assert_eq!(
        send(hwnd, DROP_OWNER),
        LRESULT(7),
        "the outer call returns the callback's answer"
    );
    let [nested, kept, witnessed] = seen.get().expect("the callback ran to its end");
    assert!(nested, "a nested call reached the callback while it ran");
    assert!(kept, "the callback's state outlived its owner's drop");
    assert!(
        witnessed,
        "the drop destroyed the window and set the witness"
    );
    assert!(
        weak.upgrade().is_none(),
        "the state is freed once the outer call returns"
    );
    assert!(owner.borrow().is_none(), "the owner was dropped");
    assert!(!alive(hwnd), "no window is left");
    assert!(!registered(), "nor its class");
    assert_eq!(
        calls.get(),
        2,
        "the drop and the nested call, nothing after"
    );
}
#[test]
fn a_proxy_dropped_in_its_own_destroy_leaves_the_next_one_free() {
    let _turn = turn();
    let owner: Rc<RefCell<Option<Proxy>>> = Rc::new(RefCell::new(None));
    let messages: Messages = {
        let owner = Rc::downgrade(&owner);
        Box::new(move |_: HWND, message: u32, _: WPARAM, _: LPARAM| {
            if message == WM_NCDESTROY {
                let taken = owner.upgrade().and_then(|owner| owner.borrow_mut().take());
                drop(taken);
            }
            None
        })
    };
    let cleanups = Rc::new(RefCell::new(Vec::new()));
    let report = Rc::clone(&cleanups);
    let proxy = Proxy::new(
        [8, 8],
        Rc::new(Cell::new(false)),
        messages,
        move |failure| report.borrow_mut().push(failure),
    )
    .expect("the proxy is created");
    let hwnd = proxy.hwnd();
    *owner.borrow_mut() = Some(proxy);
    let logs = crate::scratch::dir("proxy-cleanup");
    let subscriber = crate::logging::file_subscriber(&logs, "proxy").expect("a test log");
    tracing::subscriber::with_default(subscriber, || {
        // SAFETY: destroys the proxy's window from outside its owner, on its creating thread.
        unsafe { DestroyWindow(hwnd) }.expect("Windows destroys the proxy's window");
    });
    assert!(owner.borrow().is_none(), "the callback dropped the owner");
    assert!(registered(), "the class outlived its proxy");
    let next = Proxy::new(
        [8, 8],
        Rc::new(Cell::new(false)),
        counting(Rc::new(Cell::new(0))),
        drop,
    )
    .expect("the next proxy takes the stale class over");
    drop(next);
    assert!(!registered(), "and its drop frees it");
    assert_eq!(
        *cleanups.borrow(),
        [CleanupFailure::UnregisterProxyClass(
            ERROR_CLASS_HAS_WINDOWS.to_hresult()
        )]
    );
    let logged: String = std::fs::read_dir(&logs)
        .expect("the test logs")
        .map(|file| std::fs::read_to_string(file.expect("a log file").path()).expect("log text"))
        .collect();
    assert!(
        logged.is_empty(),
        "cleanup logged on its UI thread: {logged}"
    );
}
