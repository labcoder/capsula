//! The stage thread's host and wait, on this desktop: every window stays hidden, gets no input
//! and is destroyed before its test ends.

use std::{
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    },
};

use crate::{
    Opened,
    stage::{Signal, Timer, Window, Woke, dispatch, probe, refresh, wait},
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
            Opened { scale, size },
            false,
            (true, true)
        )
    );
    assert_eq!(gone, (true, false));
}

#[test]
fn a_destroyed_host_stays_gone_and_its_handle_is_never_touched_again() {
    let (mut window, hwnd) = open();
    let first = (window.destroy(), probe::exists(hwnd));
    let later = [window.destroy(), window.destroy()];
    let (mut second, _) = open();
    let opened_again = second.destroy();
    assert_eq!(
        (first, later, window.handle(), opened_again),
        ((true, false), [true, true], None, true)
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
fn a_timer_wake_read_a_millisecond_early_arms_again_and_fires() {
    let signal = Arc::new(Signal::new().expect("an event"));
    let mut timer = Timer::new().expect("a timer");
    let raiser = Arc::clone(&signal);
    let backstop = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        raiser.raise();
    });
    let now = Instant::now();
    let due = now + Duration::from_millis(5);
    timer.arm(Some(due), now);
    let first = wait(&signal, &mut timer);
    let early = due
        .checked_sub(Duration::from_millis(1))
        .expect("after the start");
    timer.arm(Some(due), early);
    let second = wait(&signal, &mut timer);
    backstop.join().expect("the backstop ends");
    assert_eq!((first, second), (Some(Woke::Timer), Some(Woke::Timer)));
}

#[test]
fn a_message_with_no_host_wakes_the_wait_once() {
    let signal = Signal::new().expect("an event");
    let mut timer = Timer::new().expect("a timer");
    dispatch();
    probe::post();
    let now = Instant::now();
    timer.arm(Some(now + Duration::from_millis(50)), now);
    let mut woke = Vec::new();
    while woke.len() < 8 && woke.last() != Some(&Some(Woke::Timer)) {
        woke.push(wait(&signal, &mut timer));
        dispatch();
    }
    assert_eq!(woke, [Some(Woke::Messages), Some(Woke::Timer)]);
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
