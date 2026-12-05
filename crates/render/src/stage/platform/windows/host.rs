//! The stage thread's side of the system on Windows: its wake, its one timer and its one wait,
//! the messages it dispatches, the display and refresh it reads, and the host window.

use std::{
    cell::Cell,
    ptr,
    time::{Duration, Instant},
};

use kumochi_protocol::{constants::OBJECT_PREFIX, geometry::WindowRef};
use windows::{
    Win32::{
        Foundation::{
            COLORREF, CloseHandle, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM,
            LRESULT, POINT, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
        },
        Graphics::{
            Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo},
            Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint},
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Threading::{
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CancelWaitableTimer, CreateEventW,
                CreateWaitableTimerExW, INFINITE, SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS,
            },
        },
        UI::{
            HiDpi::{
                AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                GetDpiForMonitor, GetThreadDpiAwarenessContext, MDT_EFFECTIVE_DPI,
                SetThreadDpiAwarenessContext,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GW_HWNDPREV,
                GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowDisplayAffinity, GetWindowLongPtrW,
                HWND_TOPMOST, IsWindow, IsWindowVisible, LWA_ALPHA, MSG, MWMO_INPUTAVAILABLE,
                MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
                RegisterClassExW, SET_WINDOW_POS_FLAGS, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
                SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetLayeredWindowAttributes,
                SetWindowDisplayAffinity, SetWindowPos, WDA_EXCLUDEFROMCAPTURE,
                WINDOW_DISPLAY_AFFINITY, WINDOW_EX_STYLE, WM_DESTROY, WM_DISPLAYCHANGE,
                WM_DPICHANGED, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
                WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
                WS_POPUP,
            },
        },
    },
    core::{HSTRING, PCWSTR},
};

use super::{Visual, Watch};
use crate::stage::{
    HostFailure, OpenFailure, Opened, Stack,
    platform::{Seen, Woke},
};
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

    /// The event itself, for Direct3D to raise.
    pub(super) fn handle(&self) -> HANDLE {
        self.0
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
/// set for, so asking again for that due sets nothing; a wake by the timer forgets it. A due the
/// system refused to set is kept as missed, for the wait's own timeout. It is `!Send` by design,
/// through its raw handle: the stage thread makes its own.
pub(crate) struct Timer {
    handle: HANDLE,
    due: Option<Instant>,
    missed: Option<Instant>,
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
        Some(Self {
            handle,
            due: None,
            missed: None,
        })
    }

    /// Sets the timer to fire at `due`, reckoned from `now`, or cancels it for none. A cancel
    /// leaves a timer that already fired signaled, so the next wait can still answer `Timer` with
    /// nothing due; the caller takes such a wake as a turn with nothing to do.
    pub(crate) fn arm(&mut self, due: Option<Instant>, now: Instant) {
        if due == self.due && self.missed.is_none() {
            return;
        }
        self.due = due;
        self.missed = None;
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
        if set.is_err() {
            self.due = None;
            self.missed = Some(due);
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

/// Sleeps until the signal is raised, the timer fires, the device `watch` watches reaches a
/// marker or is removed, or this thread's queue has a message, seen or not. A missed due is
/// waited for by the wait's own timeout, to the millisecond, and answers as the timer. A timer
/// wake forgets the timer's due, so asking for it again sets it again. None when the wait failed.
pub(crate) fn wait(signal: &Signal, timer: &mut Timer, watch: Option<&Watch>) -> Option<Woke> {
    let device = watch.map_or(signal.0, |watch| watch.wake().handle());
    let handles = [signal.0, timer.handle, device];
    let handles = if watch.is_some() {
        &handles[..]
    } else {
        &handles[..2]
    };
    let timeout = timer.missed.map_or(INFINITE, |due| {
        let left = due.saturating_duration_since(Instant::now()).as_micros();
        u32::try_from(left.div_ceil(1000)).map_or(INFINITE - 1, |left| left.min(INFINITE - 1))
    });
    // SAFETY: every handle is open for the length of the call, which only reads the slice.
    let woke = unsafe {
        MsgWaitForMultipleObjectsEx(Some(handles), timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
    };
    // The queue answers as the index one past the handles.
    let woke = match woke.0.wrapping_sub(WAIT_OBJECT_0.0) {
        0 => Woke::Signal,
        1 => Woke::Timer,
        2 if watch.is_some() => Woke::Device,
        2 | 3 => Woke::Messages,
        _ if woke == WAIT_TIMEOUT => Woke::Timer,
        _ => return None,
    };
    if woke == Woke::Timer {
        timer.due = None;
        timer.missed = None;
    }
    Some(woke)
}

thread_local! {
    /// What the host window's procedure noted since the last dispatch: `DISPLAY` and `GONE` bits.
    static SEEN: Cell<u8> = const { Cell::new(0) };
}

const DISPLAY: u8 = 1;
const GONE: u8 = 2;

/// The most messages one dispatch takes, so a flood can't hold the controls back. The wait
/// returns at once while any are left, so the next turn takes the rest.
const DISPATCH_CAP: usize = 256;

/// Removes and dispatches up to [`DISPATCH_CAP`] messages waiting for this thread, with or
/// without a window, and answers what the window procedure noted.
pub(crate) fn dispatch() -> Seen {
    let mut message = MSG::default();
    for _ in 0..DISPATCH_CAP {
        // SAFETY: `message` is writable; the thread's own messages and its windows' are taken.
        if !unsafe { PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            break;
        }
        // SAFETY: a message `PeekMessageW` just filled in.
        unsafe { DispatchMessageW(&raw const message) };
    }
    let bits = SEEN.replace(0);
    Seen {
        display: bits & DISPLAY != 0,
        gone: bits & GONE != 0,
    }
}

/// The host window's procedure: it notes a display change or the window's end for the next
/// dispatch, and passes every message, these included, to the default, which validates a paint.
extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let seen = match message {
        WM_DISPLAYCHANGE | WM_DPICHANGED => DISPLAY,
        WM_DESTROY => GONE,
        _ => 0,
    };
    SEEN.set(SEEN.get() | seen);
    // SAFETY: passes this window's own message on unchanged, on the window's own thread; the
    // default may call this procedure again, which touches only this thread's `SEEN`.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// The primary monitor's size in pixels and its scale, or none when a read fails or is empty.
fn display() -> Option<Opened> {
    // SAFETY: takes a point by value; (0, 0) is on the primary monitor.
    let monitor = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
    let (mut dpi, mut unused) = (0, 0);
    // SAFETY: a monitor handle and two writable integers.
    unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi, &raw mut unused) }.ok()?;
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).ok()?,
        ..MONITORINFO::default()
    };
    // SAFETY: `info` is writable and carries its own size.
    unsafe { GetMonitorInfoW(monitor, &raw mut info) }
        .ok()
        .ok()?;
    let area = info.rcMonitor;
    let size = [
        u32::try_from(area.right - area.left).ok()?,
        u32::try_from(area.bottom - area.top).ok()?,
    ];
    let scale = f32::from(u16::try_from(dpi).ok()?) / 96.0;
    (dpi != 0 && size[0] != 0 && size[1] != 0).then_some(Opened {
        scale,
        size,
        excluded: None,
    })
}

/// The compositor's next refresh after `now` and the refresh period, counted from its last
/// vertical blank, or none when either can't be read. It takes no window.
pub(crate) fn refresh(now: Instant) -> Option<(Instant, Duration)> {
    let mut info = DWM_TIMING_INFO {
        cbSize: u32::try_from(size_of::<DWM_TIMING_INFO>()).ok()?,
        ..DWM_TIMING_INFO::default()
    };
    // SAFETY: `info` is writable and carries its own size; Windows 8.1 on takes no window.
    unsafe { DwmGetCompositionTimingInfo(HWND::default(), &raw mut info) }.ok()?;
    let (mut counter, mut frequency) = (0, 0);
    // SAFETY: a writable integer.
    unsafe { QueryPerformanceCounter(&raw mut counter) }.ok()?;
    // SAFETY: a writable integer.
    unsafe { QueryPerformanceFrequency(&raw mut frequency) }.ok()?;
    let frequency = Some(i128::from(frequency)).filter(|frequency| *frequency > 0)?;
    let period = i64::try_from(info.qpcRefreshPeriod)
        .ok()
        .filter(|period| *period > 0)?;
    let behind = counter.checked_sub(i64::try_from(info.qpcVBlank).ok()?)?;
    let ahead = period - behind.rem_euclid(period);
    let span = |ticks: i64| {
        let nanos = i128::from(ticks) * 1_000_000_000 / frequency;
        Some(Duration::from_nanos(u64::try_from(nanos).ok()?))
    };
    Some((now.checked_add(span(ahead)?)?, span(period)?))
}

/// No redirection bitmap, layered, transparent to input, never activated, topmost, tool window.
const STYLES: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
    WS_EX_NOREDIRECTIONBITMAP.0
        | WS_EX_LAYERED.0
        | WS_EX_TRANSPARENT.0
        | WS_EX_NOACTIVATE.0
        | WS_EX_TOPMOST.0
        | WS_EX_TOOLWINDOW.0,
);

/// No window or target was made, or none is left.
const WINDOW: OpenFailure = OpenFailure {
    kind: HostFailure::Window,
    gone: true,
};

/// A stage thread's host: a popup over the whole primary monitor, made hidden, click-through and
/// never activated, with the compositor target its visual is bound to. It is made, used and
/// destroyed on one thread, and the thread's end frees one that is left.
pub(crate) struct Window {
    visual: Visual,
    hwnd: Option<HWND>,
    opened: Opened,
}

impl Window {
    /// Makes the window hidden over the primary monitor and binds a new visual to it. It first
    /// sets this thread's DPI context to per-monitor-v2 and answers `Dpi` when that doesn't hold.
    ///
    /// # Errors
    /// What failed, and whether a window is left of it.
    pub(crate) fn open() -> Result<Self, OpenFailure> {
        let aware = DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2;
        // SAFETY: sets only this thread's context, to one the system defines; read back below.
        unsafe { SetThreadDpiAwarenessContext(aware) };
        // SAFETY: takes nothing and reads this thread's context.
        let context = unsafe { GetThreadDpiAwarenessContext() };
        // SAFETY: compares two awareness contexts by value.
        if !unsafe { AreDpiAwarenessContextsEqual(context, aware) }.as_bool() {
            return Err(OpenFailure {
                kind: HostFailure::Dpi,
                gone: true,
            });
        }
        let opened = display().ok_or(WINDOW)?;
        let visual = Visual::new().ok_or(WINDOW)?;
        // SAFETY: takes no name, so it reads this executable's handle.
        let module = unsafe { GetModuleHandleW(PCWSTR::null()) }.map_err(|_| WINDOW)?;
        let name = HSTRING::from(format!("{OBJECT_PREFIX}-stage-host"));
        let class = WNDCLASSEXW {
            cbSize: u32::try_from(size_of::<WNDCLASSEXW>()).map_err(|_| WINDOW)?,
            lpfnWndProc: Some(procedure),
            hInstance: module.into(),
            lpszClassName: PCWSTR(name.as_ptr()),
            ..WNDCLASSEXW::default()
        };
        // SAFETY: `class` and the name it points to outlive the call.
        if unsafe { RegisterClassExW(&raw const class) } == 0 {
            // SAFETY: takes nothing and reads this thread's last error.
            if unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
                return Err(WINDOW);
            }
        }
        let [Ok(width), Ok(height)] = opened.size.map(i32::try_from) else {
            return Err(WINDOW);
        };
        // SAFETY: the class is registered for `module` and its name outlives the call; there is no
        // parent, menu or creation data, and no visible style, so the window stays hidden. It
        // joins this thread's queue, which `dispatch` pumps.
        let hwnd = unsafe {
            CreateWindowExW(
                STYLES,
                &name,
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                width,
                height,
                None,
                None,
                Some(module.into()),
                None,
            )
        }
        .map_err(|_| WINDOW)?;
        let mut window = Self {
            visual,
            hwnd: Some(hwnd),
            opened,
        };
        // A layered window stays invisible, shown or not, until its attributes are set.
        // SAFETY: a layered window this thread made, made fully opaque.
        let layered = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) };
        if layered.is_ok() && window.visual.bind(hwnd) {
            return Ok(window);
        }
        Err(OpenFailure {
            kind: HostFailure::Window,
            gone: window.destroy(),
        })
    }

    /// The visual bound to the window.
    pub(crate) fn visual(&self) -> &Visual {
        &self.visual
    }

    /// The display the window opened over.
    pub(crate) fn opened(&self) -> Opened {
        self.opened
    }

    /// Whether the primary monitor no longer reads as it did at open. It costs three system reads,
    /// so the stage asks only after a dispatch noted a display change or a wait slept.
    pub(crate) fn moved(&self) -> bool {
        display() != Some(self.opened)
    }

    /// Places the window directly behind `behind`, or topmost with none, without activating it,
    /// then reads the place back. An anchor that names no window changes nothing.
    pub(crate) fn place(&self, behind: Option<WindowRef>) -> Stack {
        let (Some(hwnd), Some(after)) = (self.hwnd, behind.map_or(Some(HWND_TOPMOST), anchor))
        else {
            return Stack::Wrong;
        };
        let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
        // SAFETY: this thread made `hwnd`; `after` is the topmost sentinel or named a window just
        // now, and one destroyed since is refused.
        if unsafe { SetWindowPos(hwnd, Some(after), 0, 0, 0, 0, flags) }.is_err() {
            return Stack::Wrong;
        }
        self.stack(behind)
    }

    /// Where the window reads as against `behind`: topmost, and directly behind it when given.
    pub(crate) fn stack(&self, behind: Option<WindowRef>) -> Stack {
        let Some(hwnd) = self.hwnd else {
            return Stack::Wrong;
        };
        // SAFETY: reads one value of a window this thread made.
        let styles = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        if !u32::try_from(styles).is_ok_and(|styles| styles & WS_EX_TOPMOST.0 != 0) {
            return Stack::Wrong;
        }
        let Some(behind) = behind else {
            return Stack::Unanchored;
        };
        // SAFETY: reads the window above one this thread made; none at the top.
        let mut above = unsafe { GetWindow(hwnd, GW_HWNDPREV) }.ok();
        // Windows the host owns, such as its thread's IME window, always sit just above it.
        while let Some(window) = above {
            // SAFETY: reads the owner of a window that was just above; none when it has none.
            if unsafe { GetWindow(window, GW_OWNER) }.ok() != Some(hwnd) {
                break;
            }
            // SAFETY: reads the window above that one.
            above = unsafe { GetWindow(window, GW_HWNDPREV) }.ok();
        }
        if above.is_some() && above == anchor(behind) {
            Stack::Behind
        } else {
            Stack::Wrong
        }
    }

    /// Shows the window without activating it or changing its place; whether it reads shown.
    pub(crate) fn show(&self) -> bool {
        self.visible(SWP_SHOWWINDOW)
    }

    /// Hides the window without changing its place; whether it reads hidden. A window already
    /// destroyed reads hidden.
    pub(crate) fn hide(&self) -> bool {
        self.visible(SWP_HIDEWINDOW)
    }

    /// Keeps the window out of every capture and reads it back: the affinity it had before. A
    /// cover that isn't confirmed puts that affinity back and fails, carrying it only when the
    /// put-back isn't confirmed either, since the window may still be covered.
    pub(crate) fn exclude(&self) -> Result<u32, Option<u32>> {
        let prior = self.affinity().ok_or(None)?;
        if self.set(WDA_EXCLUDEFROMCAPTURE.0) {
            return Ok(prior);
        }
        Err((!self.set(prior)).then_some(prior))
    }

    /// Puts `prior` back and reads it back; a window already destroyed has nothing left on it.
    pub(crate) fn restore(&self, prior: u32) -> bool {
        self.hwnd.is_none() || self.set(prior)
    }

    fn affinity(&self) -> Option<u32> {
        let hwnd = self.hwnd?;
        let mut affinity = 0;
        // SAFETY: a window this thread made, and a writable answer.
        unsafe { GetWindowDisplayAffinity(hwnd, &raw mut affinity) }.ok()?;
        Some(affinity)
    }

    /// Sets the affinity, then whether it reads back as set.
    fn set(&self, affinity: u32) -> bool {
        let Some(hwnd) = self.hwnd else {
            return false;
        };
        // SAFETY: a window this thread made, and a value.
        let set = unsafe { SetWindowDisplayAffinity(hwnd, WINDOW_DISPLAY_AFFINITY(affinity)) };
        set.is_ok() && self.affinity() == Some(affinity)
    }

    fn visible(&self, flag: SET_WINDOW_POS_FLAGS) -> bool {
        let shown = flag == SWP_SHOWWINDOW;
        let Some(hwnd) = self.hwnd else {
            return !shown;
        };
        let flags = flag | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER;
        // SAFETY: this thread made `hwnd`, and no other window is named.
        let set = unsafe { SetWindowPos(hwnd, None, 0, 0, 0, 0, flags) };
        // SAFETY: reads one style bit of a window this thread made.
        set.is_ok() && unsafe { IsWindowVisible(hwnd) }.as_bool() == shown
    }

    /// Destroys the window, then reads once whether the handle still names one. Gone is final:
    /// the handle is let go, and every later call answers true without touching it. Not gone keeps
    /// the handle, and a later call tries again.
    pub(crate) fn destroy(&mut self) -> bool {
        let Some(hwnd) = self.hwnd.take() else {
            return true;
        };
        // SAFETY: this thread made `hwnd`, and only the thread that made a window may destroy it.
        let destroyed = unsafe { DestroyWindow(hwnd) };
        // SAFETY: reads only whether the handle names a window; it may name none. Read once,
        // straight after the destroy, because handle values are recycled.
        let alive = unsafe { IsWindow(Some(hwnd)) }.as_bool();
        // A window closed from outside fails the destroy and is gone: only the read proves it.
        drop(destroyed);
        // Our own destroy noted the window's end; a display change it didn't note stays.
        SEEN.set(SEEN.get() & !GONE);
        if alive {
            self.hwnd = Some(hwnd);
        }
        !alive
    }
}

/// The window an anchor names; none when the value names no window, such as 0 or one of
/// `SetWindowPos`'s sentinels (`HWND_BOTTOM` is 1, `HWND_TOPMOST` all ones), which would move
/// the host rather than fail.
fn anchor(behind: WindowRef) -> Option<HWND> {
    let hwnd = HWND(ptr::with_exposed_provenance_mut(
        usize::try_from(behind.0).ok()?,
    ));
    // SAFETY: reads only whether the value names a window.
    unsafe { IsWindow(Some(hwnd)) }.as_bool().then_some(hwnd)
}

/// What a test does to this thread's queue, and what it reads of a window straight from the
/// system.
#[cfg(test)]
pub(crate) mod probe {
    use std::{ptr, time::Instant};

    use kumochi_protocol::constants::OBJECT_PREFIX;
    use windows::{
        Win32::{
            Foundation::{COLORREF, HANDLE, HWND, LPARAM, RECT, WPARAM},
            Graphics::Gdi::{GetUpdateRect, InvalidateRect},
            System::{
                Threading::{GetCurrentThread, GetCurrentThreadId},
                WindowsProgramming::QueryThreadCycleTime,
            },
            UI::{
                HiDpi::GetDpiForWindow,
                WindowsAndMessaging::{
                    CreateWindowExW, DestroyWindow, EnumThreadWindows, GW_HWNDPREV, GWL_EXSTYLE,
                    GetClassNameW, GetLayeredWindowAttributes, GetSystemMetrics, GetWindow,
                    GetWindowDisplayAffinity, GetWindowLongPtrW, GetWindowRect, HWND_NOTOPMOST,
                    IsWindow, IsWindowVisible, LAYERED_WINDOW_ATTRIBUTES_FLAGS, MSG, PM_NOREMOVE,
                    PM_REMOVE, PeekMessageW, PostMessageW, PostThreadMessageW, SM_CXSCREEN,
                    SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageW,
                    SetWindowDisplayAffinity, SetWindowPos, WINDOW_DISPLAY_AFFINITY,
                    WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_DISPLAYCHANGE, WM_USER, WS_EX_NOACTIVATE,
                    WS_EX_TOOLWINDOW, WS_POPUP,
                },
            },
        },
        core::{BOOL, HSTRING, PCWSTR, w},
    };

    use super::{Timer, Window};
    use crate::stage::Opened;

    impl Timer {
        /// Leaves the timer as a `SetWaitableTimer` the system refused for `due` leaves it.
        pub(crate) fn miss(&mut self, due: Instant) {
            self.due = None;
            self.missed = Some(due);
        }
    }

    impl Window {
        /// The window's handle while it has one.
        pub(crate) fn handle(&self) -> Option<HWND> {
            self.hwnd
        }

        /// Points the window at `hwnd`, a window another thread made, so its destroy fails and it
        /// still reads as alive; answers the handle it had.
        pub(crate) fn adopt(&mut self, hwnd: HWND) -> Option<HWND> {
            self.hwnd.replace(hwnd)
        }

        /// Lets the visual's target go, so every later blank or attach fails.
        pub(crate) fn unbind(&mut self) {
            self.visual.target = None;
        }

        /// Makes the window remember another display than the one it opened over.
        pub(crate) fn pretend(&mut self, opened: Opened) {
            self.opened = opened;
        }
    }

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

    /// Removes every message left for this thread without dispatching it; how many there were.
    pub(crate) fn taken() -> usize {
        let mut message = MSG::default();
        let mut taken = 0;
        // SAFETY: `message` is writable; nothing taken is dispatched.
        while unsafe { PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            taken += 1;
        }
        taken
    }

    /// A hidden popup of this thread for a host to sit behind, with `styles` added.
    pub(crate) fn anchor(styles: WINDOW_EX_STYLE) -> HWND {
        // SAFETY: a system class, and no pointer but its name, which is static.
        let made = unsafe {
            CreateWindowExW(
                styles | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
        };
        made.expect("an anchor window")
    }

    /// The window directly above `hwnd` in the order; none at the top.
    pub(crate) fn above(hwnd: HWND) -> Option<HWND> {
        // SAFETY: reads the window above a live one.
        unsafe { GetWindow(hwnd, GW_HWNDPREV) }.ok()
    }

    /// The window's display affinity.
    pub(crate) fn affinity(hwnd: HWND) -> u32 {
        let mut affinity = 0;
        // SAFETY: a live window of this process, and a writable answer.
        let read = unsafe { GetWindowDisplayAffinity(hwnd, &raw mut affinity) };
        read.expect("an affinity");
        affinity
    }

    /// Sets the display affinity of a window of this thread, as a test's fixture.
    pub(crate) fn exclude(hwnd: HWND, affinity: u32) {
        // SAFETY: a live window of this thread, and a value.
        let set = unsafe { SetWindowDisplayAffinity(hwnd, WINDOW_DISPLAY_AFFINITY(affinity)) };
        set.expect("an affinity set");
    }

    /// Moves the window out of the topmost band, as another program could.
    pub(crate) fn untop(hwnd: HWND) {
        place(hwnd, HWND_NOTOPMOST);
    }

    /// Places a window of this thread directly behind `after`, or where a sentinel says.
    pub(crate) fn place(hwnd: HWND, after: HWND) {
        let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
        // SAFETY: a live window of this thread, and a live window or a sentinel for where it goes.
        let moved = unsafe { SetWindowPos(hwnd, Some(after), 0, 0, 0, 0, flags) };
        moved.expect("placed");
    }

    /// The window's layered attributes, alpha and flags; none when they were never set.
    pub(crate) fn layered(hwnd: HWND) -> Option<(u8, u32)> {
        let (mut key, mut alpha, mut flags) = (COLORREF(0), 0, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
        // SAFETY: a live window and three writable answers.
        let read = unsafe {
            GetLayeredWindowAttributes(
                hwnd,
                Some(&raw mut key),
                Some(&raw mut alpha),
                Some(&raw mut flags),
            )
        };
        read.ok().map(|()| (alpha, flags.0))
    }

    /// Marks the whole window as needing a paint.
    pub(crate) fn invalidate(hwnd: HWND) {
        // SAFETY: a live window, and no rectangle.
        let marked = unsafe { InvalidateRect(Some(hwnd), None, false) };
        assert!(marked.as_bool(), "the window is marked");
    }

    /// Whether the window has a paint pending.
    pub(crate) fn painting(hwnd: HWND) -> bool {
        // SAFETY: a live window, and no rectangle to fill.
        unsafe { GetUpdateRect(hwnd, None, false) }.as_bool()
    }

    /// Whether `hwnd` names a window.
    pub(crate) fn exists(hwnd: HWND) -> bool {
        // SAFETY: reads only whether the handle names a window.
        unsafe { IsWindow(Some(hwnd)) }.as_bool()
    }

    /// Whether the window has the visible style.
    pub(crate) fn visible(hwnd: HWND) -> bool {
        // SAFETY: reads one style bit of a window, or false for none.
        unsafe { IsWindowVisible(hwnd) }.as_bool()
    }

    /// The window's extended styles.
    pub(crate) fn styles(hwnd: HWND) -> u32 {
        // SAFETY: reads one value of a live window.
        let styles = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        u32::try_from(styles).expect("extended styles fit 32 bits")
    }

    /// The window's rectangle on the screen: left, top, right, bottom.
    pub(crate) fn rect(hwnd: HWND) -> [i32; 4] {
        let mut rect = RECT::default();
        // SAFETY: a live window and a writable rectangle.
        unsafe { GetWindowRect(hwnd, &raw mut rect) }.expect("a live window's rectangle");
        [rect.left, rect.top, rect.right, rect.bottom]
    }

    /// The primary monitor's size, read another way than the host reads it.
    pub(crate) fn screen() -> [i32; 2] {
        // SAFETY: reads a system metric.
        let width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        // SAFETY: reads a system metric.
        let height = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        [width, height]
    }

    /// The window's dots per inch.
    pub(crate) fn dpi(hwnd: HWND) -> u32 {
        // SAFETY: reads a live window's dpi.
        unsafe { GetDpiForWindow(hwnd) }
    }

    /// Posts a close to the window, as another process could.
    pub(crate) fn close(hwnd: HWND) {
        // SAFETY: posts a message with no pointers in it.
        unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.expect("posted");
    }

    /// How many host windows this thread holds, read from the system.
    pub(crate) fn hosts() -> usize {
        enumerate().0
    }

    /// The last host window of this thread the system names.
    pub(crate) fn host() -> Option<HWND> {
        enumerate().1
    }

    fn enumerate() -> (usize, Option<HWND>) {
        extern "system" fn count(hwnd: HWND, seen: LPARAM) -> BOOL {
            let host = HSTRING::from(format!("{OBJECT_PREFIX}-stage-host"));
            let mut name = [0_u16; 64];
            // SAFETY: a window the enumeration passes, and a writable buffer of its own length.
            let len = unsafe { GetClassNameW(hwnd, &mut name) };
            if usize::try_from(len).is_ok_and(|len| name[..len] == *host) {
                let seen = ptr::with_exposed_provenance_mut::<(usize, Option<HWND>)>(
                    seen.0.cast_unsigned(),
                );
                // SAFETY: `seen` is the pair `enumerate` holds alive for the whole enumeration.
                let seen = unsafe { &mut *seen };
                *seen = (seen.0 + 1, Some(hwnd));
            }
            true.into()
        }
        let mut seen = (0_usize, None);
        let at = LPARAM((&raw mut seen).expose_provenance().cast_signed());
        // SAFETY: takes nothing and reads this thread's id.
        let thread = unsafe { GetCurrentThreadId() };
        // SAFETY: the callback reads class names and counts through `at`, alive for the call.
        let _all = unsafe { EnumThreadWindows(thread, Some(count), at) };
        seen
    }

    /// This process's committed (private) and resident bytes, then its GPU bytes on node 0 of
    /// every adapter: local (dedicated) and non-local (shared), as DXGI charges them to the
    /// process.
    pub(crate) fn memory() -> [u64; 4] {
        use windows::{
            Win32::{
                Graphics::Dxgi::{
                    CreateDXGIFactory1, DXGI_ERROR_NOT_FOUND, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
                    DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
                    IDXGIAdapter3, IDXGIFactory1,
                },
                System::{
                    ProcessStatus::{
                        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
                    },
                    Threading::GetCurrentProcess,
                },
            },
            core::Interface as _,
        };
        let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS_EX>()).expect("a small struct");
        // SAFETY: takes nothing and answers this process's pseudo handle.
        let process = unsafe { GetCurrentProcess() };
        let at = (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>();
        // SAFETY: a writable struct of the size passed, which the extended form starts with.
        unsafe { GetProcessMemoryInfo(process, at, size) }.expect("this process's memory");
        // SAFETY: takes nothing and makes a factory.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.expect("a DXGI factory");
        let mut gpu = [0; 2];
        for index in 0.. {
            // SAFETY: an index; past the last adapter it answers not found.
            let adapter = match unsafe { factory.EnumAdapters1(index) } {
                Ok(adapter) => adapter,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(error) => panic!("adapter {index} unreadable: {error}"),
            };
            let adapter = adapter
                .cast::<IDXGIAdapter3>()
                .expect("every adapter answers its memory budget");
            let groups = [
                DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
                DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
            ];
            for (sum, group) in gpu.iter_mut().zip(groups) {
                let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                // SAFETY: node 0, which every adapter has, and a writable answer.
                unsafe { adapter.QueryVideoMemoryInfo(0, group, &raw mut info) }
                    .expect("the adapter's charge to this process");
                *sum += info.CurrentUsage;
            }
        }
        let bytes = |count: usize| u64::try_from(count).expect("a byte count");
        [
            bytes(counters.PrivateUsage),
            bytes(counters.WorkingSetSize),
            gpu[0],
            gpu[1],
        ]
    }

    /// The cycles `thread` has run, or this thread when none.
    pub(crate) fn cycles(thread: Option<&std::thread::JoinHandle<()>>) -> u64 {
        use std::os::windows::io::AsRawHandle;
        let handle = match thread {
            Some(thread) => HANDLE(thread.as_raw_handle()),
            // SAFETY: takes nothing and answers this thread's pseudo handle.
            None => unsafe { GetCurrentThread() },
        };
        let mut cycles = 0;
        // SAFETY: a live thread's handle, which the caller's `JoinHandle` keeps open, and a
        // writable count.
        unsafe { QueryThreadCycleTime(handle, &raw mut cycles) }.expect("a thread's cycles");
        cycles
    }

    /// Destroys a window of this thread whose `Window` no longer holds it; whether it is gone.
    pub(crate) fn destroy(hwnd: HWND) -> bool {
        // SAFETY: a window this thread made; the read after it answers whether that worked.
        let destroyed = unsafe { DestroyWindow(hwnd) };
        destroyed.is_ok() && !exists(hwnd)
    }

    /// Sends the window a display change, and returns once its thread has taken it.
    pub(crate) fn display(hwnd: HWND) {
        // SAFETY: a message with no pointers in it, to a window that outlives the call.
        let _answer = unsafe { SendMessageW(hwnd, WM_DISPLAYCHANGE, None, None) };
    }
}
