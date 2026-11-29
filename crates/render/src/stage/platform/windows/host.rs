//! The stage thread's side of the system on Windows: its wake, its one timer and its one wait,
//! and the messages it dispatches.

use std::{cell::Cell, time::Instant};

use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
        System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CancelWaitableTimer, CreateEventW,
            CreateWaitableTimerExW, INFINITE, SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS,
        },
        UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
            PeekMessageW, QS_ALLINPUT,
        },
    },
    core::PCWSTR,
};

use crate::stage::platform::{Seen, Woke};

/// The stage thread's wake: an auto-reset event any thread may raise. One wait takes every raise
/// made before it, so a send between the stage's last look and its wait is never lost.
pub(crate) struct Signal(HANDLE);

// SAFETY: an event handle names the same kernel object on every thread, and only `Drop` closes it.
unsafe impl Send for Signal {}
// SAFETY: the kernel orders raises and waits on one event from any number of threads.
unsafe impl Sync for Signal {}

impl Signal {
    /// A new event, or none when the system gives none.
    pub(crate) fn new() -> Option<Self> {
        // SAFETY: no attributes and no name; the new handle is owned by the value made.
        unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .ok()
            .map(Self)
    }

    /// Raises the event for the next wait.
    pub(crate) fn raise(&self) {
        // SAFETY: `self.0` is an open event until `Drop` closes it.
        let raised = unsafe { SetEvent(self.0) };
        debug_assert!(raised.is_ok(), "an open event can be raised");
    }
}

impl Drop for Signal {
    fn drop(&mut self) {
        // SAFETY: the one place this handle is closed.
        let closed = unsafe { CloseHandle(self.0) };
        debug_assert!(closed.is_ok(), "an open event can be closed");
    }
}

/// The stage thread's one timer, armed only while something is due. It keeps the due it was last
/// set for, so asking again for that due sets nothing; a wake by the timer forgets it. It is
/// `!Send` by design, through its raw handle: the stage thread makes its own.
pub(crate) struct Timer {
    handle: HANDLE,
    due: Option<Instant>,
}

impl Timer {
    /// A high-resolution timer, or a plain one, whose granularity is the system tick, where
    /// Windows has none (before 10, version 1803). None when neither can be made.
    pub(crate) fn new() -> Option<Self> {
        let flags = CREATE_WAITABLE_TIMER_HIGH_RESOLUTION;
        // SAFETY: no attributes and no name; the new handle is owned by the value made.
        let fine =
            unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), flags, TIMER_ALL_ACCESS.0) };
        let handle = fine
            .or_else(|_| {
                // SAFETY: as above, without the flag an older Windows refuses.
                unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0) }
            })
            .ok()?;
        Some(Self { handle, due: None })
    }

    /// Sets the timer to fire at `due`, reckoned from `now`, or cancels it for none. A cancel
    /// leaves a timer that already fired signaled, so the next wait can still answer `Timer` with
    /// nothing due; the caller takes such a wake as a turn with nothing to do.
    pub(crate) fn arm(&mut self, due: Option<Instant>, now: Instant) {
        if due == self.due {
            return;
        }
        self.due = due;
        let Some(due) = due else {
            // SAFETY: `self.handle` is an open timer until `Drop` closes it.
            let cancelled = unsafe { CancelWaitableTimer(self.handle) };
            debug_assert!(cancelled.is_ok(), "an open timer can be cancelled");
            return;
        };
        let ticks = due.saturating_duration_since(now).as_nanos() / 100;
        let relative = -i64::try_from(ticks).unwrap_or(i64::MAX).max(1);
        // SAFETY: an open timer and a due time that outlives the call; no period, no routine.
        let set =
            unsafe { SetWaitableTimer(self.handle, &raw const relative, 0, None, None, false) };
        debug_assert!(set.is_ok(), "an open timer can be set");
        if set.is_err() {
            self.due = None;
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        // SAFETY: the one place this handle is closed.
        let closed = unsafe { CloseHandle(self.handle) };
        debug_assert!(closed.is_ok(), "an open timer can be closed");
    }
}

/// Sleeps until the signal is raised, the timer fires or this thread's queue has a message, seen
/// or not. A timer wake forgets the timer's due, so asking for it again sets it again. None when
/// the wait failed.
pub(crate) fn wait(signal: &Signal, timer: &mut Timer) -> Option<Woke> {
    let handles = [signal.0, timer.handle];
    // SAFETY: both handles are open for the length of the call, which only reads the slice.
    let woke = unsafe {
        MsgWaitForMultipleObjectsEx(Some(&handles), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
    };
    let woke = match woke.0.wrapping_sub(WAIT_OBJECT_0.0) {
        0 => Woke::Signal,
        1 => Woke::Timer,
        2 => Woke::Messages,
        _ => return None,
    };
    if woke == Woke::Timer {
        timer.due = None;
    }
    Some(woke)
}

thread_local! {
    /// What the host window's procedure noted since the last dispatch: `DISPLAY` and `GONE` bits.
    static SEEN: Cell<u8> = const { Cell::new(0) };
}

const DISPLAY: u8 = 1;
const GONE: u8 = 2;

/// Removes and dispatches every message waiting for this thread, with or without a window, so a
/// wait never returns again for one it saw, and answers what the window procedure noted.
pub(crate) fn dispatch() -> Seen {
    let mut message = MSG::default();
    // SAFETY: `message` is writable; the thread's own messages and its windows' are taken.
    while unsafe { PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
        // SAFETY: a message `PeekMessageW` just filled in.
        unsafe { DispatchMessageW(&raw const message) };
    }
    let bits = SEEN.replace(0);
    Seen {
        display: bits & DISPLAY != 0,
        gone: bits & GONE != 0,
    }
}

/// What a test does to this thread's queue.
#[cfg(test)]
pub(crate) mod probe {
    use windows::Win32::{
        Foundation::{LPARAM, WPARAM},
        System::Threading::GetCurrentThreadId,
        UI::WindowsAndMessaging::{
            MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP, WM_USER,
        },
    };

    /// Looks at this thread's queue without removing anything, so what is there counts as seen;
    /// true when a message is there.
    pub(crate) fn peek() -> bool {
        let mut message = MSG::default();
        // SAFETY: `message` is writable, and nothing is removed from the queue.
        unsafe { PeekMessageW(&raw mut message, None, 0, 0, PM_NOREMOVE) }.as_bool()
    }

    /// Posts a message to this thread, for no window, after making sure the thread has a queue.
    pub(crate) fn post() {
        let mut message = MSG::default();
        // SAFETY: `message` is writable; a peek that removes nothing gives the thread its queue.
        let _any = unsafe { PeekMessageW(&raw mut message, None, WM_USER, WM_USER, PM_NOREMOVE) };
        // SAFETY: takes nothing and reads this thread's id.
        let thread = unsafe { GetCurrentThreadId() };
        // SAFETY: posts a message with no pointers in it to a thread that has a queue.
        unsafe { PostThreadMessageW(thread, WM_APP, WPARAM(0), LPARAM(0)) }.expect("posted");
    }
}
