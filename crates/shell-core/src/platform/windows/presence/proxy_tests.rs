use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard, PoisonError};

use kumochi_protocol::constants::OBJECT_PREFIX;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, FindWindowW, GetClassInfoExW, IsWindow, RegisterClassExW,
    SendMessageW, UnregisterClassW, WM_APP, WM_MOUSEACTIVATE, WM_QUERYOPEN, WNDCLASSEXW,
};
use windows::core::{HSTRING, PCWSTR};

use super::{Messages, Proxy};
use crate::platform::presence::{WindowError, struct_size};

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
fn a_dropped_proxy_leaves_no_window_class_or_callback() {
    let _turn = turn();
    let destroyed = Rc::new(Cell::new(false));
    let calls = Rc::new(Cell::new(0));
    let proxy = Proxy::new([8, 8], Rc::clone(&destroyed), counting(Rc::clone(&calls)))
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
    let calls = Rc::new(Cell::new(0));
    let proxy = Proxy::new([8, 8], Rc::clone(&destroyed), counting(Rc::clone(&calls)))
        .expect("the proxy is created");
    // SAFETY: destroys the proxy's window from outside its owner, on the thread that created it.
    unsafe { DestroyWindow(proxy.hwnd()) }.expect("Windows destroys the proxy's window");
    assert!(destroyed.get(), "the procedure witnessed WM_NCDESTROY");
    drop(proxy);
    assert!(!registered(), "the owner still unregisters the class");
    assert_eq!(Rc::strong_count(&calls), 1, "and frees the callback");
}

#[test]
fn a_refused_construction_leaves_nothing_registered() {
    let _turn = turn();
    let destroyed = Rc::new(Cell::new(false));
    let calls = Rc::new(Cell::new(0));
    assert!(
        matches!(
            Proxy::new([0, 0], Rc::clone(&destroyed), counting(Rc::clone(&calls))),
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
    let refused = Proxy::new([8, 8], Rc::clone(&destroyed), counting(Rc::clone(&calls)));
    // SAFETY: looks a top-level window up by its class name.
    let found = unsafe { FindWindowW(&name, PCWSTR::null()) };
    let survived = registered();
    // SAFETY: the class is the test's own and has no window.
    let unregistered = unsafe { UnregisterClassW(&name, Some(module())) };
    assert!(
        matches!(refused, Err(WindowError::Os(_))),
        "a taken class name is refused"
    );
    assert!(found.is_err(), "no window of that class was made");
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
    let seen = Rc::new(Cell::new(None::<[bool; 4]>));
    let probe = Rc::new(());
    let weak = Rc::downgrade(&probe);
    let messages: Messages = {
        let (owner, calls, seen, destroyed) = (
            Rc::clone(&owner),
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
                Rc::clone(&owner),
                Rc::clone(&calls),
                Rc::clone(&seen),
                Rc::clone(&destroyed),
            );
            let probe = Rc::downgrade(&probe);
            calls.set(calls.get() + 1);
            let nested = send(hwnd, NESTED) == LRESULT(1);
            let taken = owner.borrow_mut().take();
            drop(taken);
            let before = calls.get();
            let refused = send(hwnd, NESTED) == LRESULT(0) && calls.get() == before;
            seen.set(Some([
                nested,
                probe.upgrade().is_some(),
                destroyed.get(),
                refused,
            ]));
            Some(LRESULT(7))
        })
    };
    let proxy = Proxy::new([8, 8], Rc::clone(&destroyed), messages).expect("the proxy is created");
    let hwnd = proxy.hwnd();
    *owner.borrow_mut() = Some(proxy);
    assert_eq!(
        send(hwnd, DROP_OWNER),
        LRESULT(7),
        "the outer call returns the callback's answer"
    );
    let [nested, kept, witnessed, refused] = seen.get().expect("the callback ran to its end");
    assert!(nested, "a nested call reached the callback while it ran");
    assert!(kept, "the callback's state outlived its owner's drop");
    assert!(
        witnessed,
        "the drop destroyed the window and set the witness"
    );
    assert!(
        refused,
        "the destroyed window's messages never reach the callback"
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
