//! The stage thread's host on this desktop: every window stays hidden, gets no input and is
//! destroyed before its test ends.

use std::time::{Duration, Instant};

use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    },
};

use crate::{
    Opened,
    stage::{Window, dispatch, probe, refresh},
};

fn open() -> (Window, HWND) {
    let window = Window::open().expect("a host opens on this desktop");
    let hwnd = window.handle().expect("a live window");
    (window, hwnd)
}

#[test]
fn a_host_opens_hidden_over_the_primary_monitor_with_all_six_styles() {
    let (mut window, hwnd) = open();
    let styles = probe::styles(hwnd);
    let six = [
        WS_EX_NOREDIRECTIONBITMAP,
        WS_EX_LAYERED,
        WS_EX_TRANSPARENT,
        WS_EX_NOACTIVATE,
        WS_EX_TOPMOST,
        WS_EX_TOOLWINDOW,
    ];
    let [width, height] = probe::screen();
    let dpi = u16::try_from(probe::dpi(hwnd)).expect("a dpi");
    let seen = (
        probe::visible(hwnd),
        six.map(|style| styles & style.0 == style.0),
        probe::rect(hwnd),
        window.opened(),
        window.moved(),
        (window.visual().attach(), window.visual().blank()),
    );
    let gone = (window.destroy(), probe::exists(hwnd));
    let size = [width, height].map(|side| u32::try_from(side).expect("a size"));
    let scale = f32::from(dpi) / 96.0;
    assert_eq!(
        seen,
        (
            false,
            [true; 6],
            [0, 0, width, height],
            Opened {
                scale,
                size,
                excluded: None
            },
            false,
            (true, true)
        )
    );
    assert_eq!(gone, (true, false));
}

#[test]
fn a_destroyed_host_stays_gone_and_its_handle_is_never_touched_again() {
    let (mut window, hwnd) = open();
    let first = (window.destroy(), probe::exists(hwnd), dispatch().gone);
    let later = [window.destroy(), window.destroy()];
    let (mut second, _) = open();
    let opened_again = second.destroy();
    assert_eq!(
        (first, later, window.handle(), opened_again),
        ((true, false, false), [true, true], None, true)
    );
}

#[test]
fn a_host_closed_from_outside_is_noted_and_destroys_as_gone() {
    let (mut window, hwnd) = open();
    probe::close(hwnd);
    let seen = dispatch();
    let alive = probe::exists(hwnd);
    let gone = [window.destroy(), window.destroy()];
    assert_eq!(
        ((seen.display, seen.gone), alive, gone),
        ((false, true), false, [true, true])
    );
}

#[test]
fn a_destroy_keeps_a_display_change_it_did_not_note() {
    let (mut window, hwnd) = open();
    probe::display(hwnd);
    let gone = window.destroy();
    let seen = dispatch();
    assert_eq!((gone, seen.display, seen.gone), (true, true, false));
}

#[test]
fn the_next_refresh_is_ahead_and_within_one_period() {
    let now = Instant::now();
    let (next, period) = refresh(now).expect("the compositor's timing");
    assert!(next > now && next <= now + period, "{:?} ahead", next - now);
    assert!(
        period > Duration::from_millis(1) && period < Duration::from_millis(100),
        "{period:?}"
    );
}
