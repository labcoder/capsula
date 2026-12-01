//! The dispatcher's seams and the cases the moved tests don't reach. None registers anything.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{WM_HOTKEY, WM_INPUT};

use super::tests::{TestWindow, raw};
use super::{EscapeHotkey, EventTime, Keys, KeysError};
use crate::escape::SpeechEscapeOwner;
use crate::input::{Edge, Event, Key};

#[test]
fn wm_input_always_goes_on_to_def_window_proc() {
    let keys = Keys::default();
    let proxy = || keys.on_message(HWND::default(), WM_INPUT, WPARAM(0), LPARAM(0));
    assert!(!proxy(), "unarmed");
    assert!(keys.deliver.set(Box::new(|_, _| None)).is_ok());
    assert!(!proxy(), "armed");
}

#[test]
fn an_uncertain_escape_release_stays_refused_after_a_clean_pair() {
    let keys = Keys::default();
    let lease = EscapeHotkey::register_with_talk_keys(HWND::default(), &keys).unwrap();
    keys.escapes.retire(lease.3, lease.1, || false);
    let up = super::RI_KEY_BREAK;
    for (make, flags) in [(0x1D, 0), (0x38, 0), (0x1D, up), (0x38, up)] {
        assert_eq!(raw(&keys, 1, make, flags).unwrap().0, Event::Reset);
    }
    assert!(!keys.escape_trusted());
    assert!(matches!(
        EscapeHotkey::register_with_talk_keys(HWND::default(), &keys),
        Err(KeysError::EscapeLease)
    ));
}

#[test]
fn a_loss_forgets_another_devices_held_modifier_and_a_language_change_keeps_it() {
    let down = Event::Key {
        key: Key::LeftControl,
        edge: Edge::Down,
    };
    let suspend = usize::try_from(super::PBT_APMSUSPEND).unwrap();
    for (message, wparam, second) in [
        (super::WM_WTSSESSION_CHANGE, 0, down),
        (super::DESKTOP_SWITCHED, 0, down),
        (super::WM_NCDESTROY, 0, down),
        (super::WM_POWERBROADCAST, suspend, down),
        (super::WM_INPUTLANGCHANGE, 0, Event::Reset),
    ] {
        let keys = Keys::default();
        assert_eq!(raw(&keys, 1, 0x1D, 0).unwrap().0, down);
        keys.on_message(HWND::default(), message, WPARAM(wparam), LPARAM(0));
        assert_eq!(
            raw(&keys, 2, 0x1D, 0).unwrap().0,
            second,
            "message {message:#x}"
        );
    }
}

#[test]
fn a_plain_escape_is_the_panels_only_for_a_live_window_with_a_panel_in_front() {
    let live = HWND(std::ptr::without_provenance_mut(1));
    let panel: fn() -> bool = || true;
    let outside: fn() -> bool = || false;
    for (owns, hwnd, owner) in [
        (panel, live, SpeechEscapeOwner::Panel),
        (outside, live, SpeechEscapeOwner::Outside),
        (panel, HWND::default(), SpeechEscapeOwner::Outside),
    ] {
        let keys = Keys::new(owns, None);
        let seen = Rc::new(Cell::new(None));
        let record = Rc::clone(&seen);
        assert!(
            keys.deliver
                .set(Box::new(move |event, at| {
                    record.set(Some((event, at.speech_escape_owner)));
                    None
                }))
                .is_ok()
        );
        keys.escapes.plain.set(7);
        assert!(keys.on_message(hwnd, WM_HOTKEY, WPARAM(7), LPARAM(0)));
        assert_eq!(seen.get(), Some((Event::Escape, owner)));
    }
}

#[test]
fn a_second_arm_on_the_thread_is_refused_before_it_registers() {
    let keys = Keys::default();
    super::PROXY.set(HWND(std::ptr::without_provenance_mut(1)));
    let armed = super::arm(HWND::default(), &keys, Box::new(|_, _| None));
    super::PROXY.set(HWND::default());
    assert!(matches!(armed, Err(KeysError::Armed)));
    assert!(keys.deliver.get().is_none());
}

#[test]
fn a_talk_escape_is_given_back_only_after_its_event_is_delivered() {
    let window = TestWindow::new();
    let up = Event::Key {
        key: Key::LeftControl,
        edge: Edge::Up,
    };
    for (event, delivered) in [
        (Event::Reset, vec![(Event::Reset, true)]),
        (up, vec![(up, true), (Event::Reset, false)]),
    ] {
        let keys = Keys::default();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let (record, escapes) = (Rc::clone(&seen), Rc::clone(&keys.escapes));
        assert!(
            keys.deliver
                .set(Box::new(move |event, _| {
                    record.borrow_mut().push((event, !escapes.uncertain.get()));
                    None
                }))
                .is_ok()
        );
        // Never registered, so giving it back fails and the release is uncertain.
        keys.escapes.talk.set(5);
        keys.forward(window.0, event, None, EventTime::new(Instant::now()));
        assert_eq!(*seen.borrow(), delivered);
        assert!(!keys.escape_trusted());
    }
}
