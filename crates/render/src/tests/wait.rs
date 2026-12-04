//! The stage thread's wait on this thread's own queue and handles; no window is made.

use std::{
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use crate::stage::{Signal, Timer, Woke, dispatch, probe, wait};

/// Raises `signal` once, `after` from now, so a wait that nothing else ends still ends.
fn backstop(signal: &Arc<Signal>, after: Duration) -> thread::JoinHandle<()> {
    let signal = Arc::clone(signal);
    thread::spawn(move || {
        thread::sleep(after);
        signal.raise();
    })
}

#[test]
fn a_cancelled_timer_does_not_wake_the_wait() {
    let signal = Arc::new(Signal::new().expect("an event"));
    let mut timer = Timer::new().expect("a timer");
    let raised = backstop(&signal, Duration::from_millis(500));
    let now = Instant::now();
    timer.arm(Some(now + Duration::from_millis(10)), now);
    timer.arm(None, now);
    let woke = wait(&signal, &mut timer, None);
    raised.join().expect("the backstop ends");
    assert_eq!(woke, Some(Woke::Signal));
}

#[test]
fn a_due_already_past_fires_at_once() {
    let signal = Arc::new(Signal::new().expect("an event"));
    let mut timer = Timer::new().expect("a timer");
    let raised = backstop(&signal, Duration::from_millis(500));
    let now = Instant::now();
    let past = now
        .checked_sub(Duration::from_millis(5))
        .expect("after the start");
    timer.arm(Some(past), now);
    let woke = wait(&signal, &mut timer, None);
    raised.join().expect("the backstop ends");
    assert_eq!(woke, Some(Woke::Timer));
}

#[test]
fn a_message_seen_and_left_in_the_queue_still_wakes_the_wait_once() {
    let signal = Signal::new().expect("an event");
    let mut timer = Timer::new().expect("a timer");
    probe::post();
    let seen = probe::peek();
    let now = Instant::now();
    timer.arm(Some(now + Duration::from_millis(50)), now);
    let mut woke = Vec::new();
    while woke.len() < 8 && woke.last() != Some(&Some(Woke::Timer)) {
        woke.push(wait(&signal, &mut timer, None));
        dispatch();
    }
    assert_eq!(
        (seen, woke),
        (true, vec![Some(Woke::Messages), Some(Woke::Timer)])
    );
}

#[test]
fn a_raise_before_the_wait_is_kept_and_two_raises_wake_it_once() {
    let signal = Signal::new().expect("an event");
    let mut timer = Timer::new().expect("a timer");
    let due = Instant::now() + Duration::from_millis(100);
    let mut woke = Vec::new();
    for raises in [1, 2, 0] {
        for _ in 0..raises {
            signal.raise();
        }
        timer.arm(Some(due), Instant::now());
        woke.push(wait(&signal, &mut timer, None));
    }
    assert_eq!(
        woke,
        [Some(Woke::Signal), Some(Woke::Signal), Some(Woke::Timer)]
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
    let first = wait(&signal, &mut timer, None);
    let early = due
        .checked_sub(Duration::from_millis(1))
        .expect("after the start");
    timer.arm(Some(due), early);
    let second = wait(&signal, &mut timer, None);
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
        woke.push(wait(&signal, &mut timer, None));
        dispatch();
    }
    assert_eq!(woke, [Some(Woke::Messages), Some(Woke::Timer)]);
}

#[test]
fn a_due_the_system_refused_to_set_is_kept_by_the_waits_own_timeout() {
    let signal = Arc::new(Signal::new().expect("an event"));
    let mut timer = Timer::new().expect("a timer");
    let raised = backstop(&signal, Duration::from_millis(500));
    timer.miss(Instant::now() + Duration::from_millis(20));
    let woke = wait(&signal, &mut timer, None);
    raised.join().expect("the backstop ends");
    assert_eq!(woke, Some(Woke::Timer));
}

#[test]
fn a_missed_due_cancelled_before_the_wait_leaves_only_the_signal_to_end_it() {
    let signal = Arc::new(Signal::new().expect("an event"));
    let mut timer = Timer::new().expect("a timer");
    let raised = backstop(&signal, Duration::from_millis(300));
    let now = Instant::now();
    timer.miss(now + Duration::from_millis(20));
    timer.arm(None, now);
    let woke = wait(&signal, &mut timer, None);
    raised.join().expect("the backstop ends");
    assert_eq!(woke, Some(Woke::Signal));
}
