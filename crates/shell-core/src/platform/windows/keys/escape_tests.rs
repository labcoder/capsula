use windows::Win32::Foundation::{E_INVALIDARG, HWND, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS;
use windows::Win32::UI::WindowsAndMessaging::{WM_HOTKEY, WM_TIMER};

use super::{NEXT_ESCAPE, fired, next_id, register, unregister};

/// Every modifier plus an undefined bit, so a refusal that slipped through to Windows could at
/// worst hold a chord nobody types, on a thread that ends with the test.
const UNTYPED: HOT_KEY_MODIFIERS = HOT_KEY_MODIFIERS(0x401F);

#[test]
fn escape_ids_rise_and_stop_at_the_application_ceiling() {
    NEXT_ESCAPE.set(0);
    assert_eq!(
        (next_id(), next_id()),
        (Some(1), Some(2)),
        "ids start at 1 and never repeat"
    );
    NEXT_ESCAPE.set(0xBFFE);
    assert_eq!(next_id(), Some(0xBFFF), "0xBFFF is the last application id");
    assert_eq!(next_id(), None, "nothing past the ceiling");
    assert_eq!(next_id(), None, "a refusal stays refused");
}

#[test]
fn a_null_window_is_refused_without_asking_windows() {
    assert_eq!(
        register(HWND::default(), 1, UNTYPED).map_err(|error| error.code()),
        Err(E_INVALIDARG),
        "a null window would bind Esc to this thread's queue"
    );
    assert!(!unregister(HWND::default(), 1), "nor is one given back");
}

#[test]
fn ids_next_id_never_hands_out_are_refused_without_asking_windows() {
    // Not a window of this thread, so even a call that reached Windows couldn't hold anything.
    let foreign = HWND(std::ptr::without_provenance_mut(0x1234));
    for id in [0, -1, 0xC000, i32::MAX] {
        assert_eq!(
            register(foreign, id, UNTYPED).map_err(|error| error.code()),
            Err(E_INVALIDARG),
            "id {id} is outside 1..=0xBFFF"
        );
        assert!(!unregister(foreign, id), "id {id} is outside 1..=0xBFFF");
    }
}

#[test]
fn fired_matches_only_its_own_hotkey_message() {
    assert!(fired(WM_HOTKEY, WPARAM(7), 7), "its own id fires");
    assert!(!fired(WM_HOTKEY, WPARAM(8), 7), "another id doesn't");
    assert!(!fired(WM_HOTKEY, WPARAM(0), 0), "id 0 is never a lease");
    assert!(!fired(WM_TIMER, WPARAM(7), 7), "another message doesn't");
}
