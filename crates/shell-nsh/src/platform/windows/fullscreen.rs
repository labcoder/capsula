//! Primary-display fullscreen observation, owned by the Win32 message loop.

use std::cell::RefCell;
use std::num::NonZeroU32;
use std::time::Instant;

use kumochi_protocol::constants::GATE_IDENTITY;
use kumochi_shell_core::platform::presence::{focus, struct_size};
use kumochi_shell_core::presence::wanted::Primary;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_CLOAKED, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE,
    EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, GetDesktopWindow, GetShellWindow,
    GetWindowInfo, OBJID_WINDOW, WINDOWINFO, WINEVENT_OUTOFCONTEXT, WS_CHILD, WS_EX_TOOLWINDOW,
    WS_MAXIMIZE, WS_MINIMIZE, WS_VISIBLE,
};

use super::{binding, dock};
use crate::platform::shell::NativeEvent;

const EVENTS: [(u32, u32); 5] = [
    (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
    (EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_DESKTOPSWITCH),
    (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
    (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
    (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
];

#[derive(Clone, Copy)]
struct External {
    window: HWND,
    process: NonZeroU32,
}

#[derive(Clone, Copy, Default)]
struct Foreground {
    current: HWND,
    external: Option<External>,
}

#[derive(Default)]
struct LocationHook {
    process: Option<NonZeroU32>,
    handle: HWINEVENTHOOK,
}

impl LocationHook {
    fn follow(&mut self, process: Option<NonZeroU32>) -> bool {
        if self.process.is_some() && self.process == process {
            return true;
        }
        if !self.retire() {
            return false;
        }
        let Some(process) = process else {
            return true;
        };
        self.handle = hook(
            EVENT_OBJECT_LOCATIONCHANGE,
            EVENT_OBJECT_LOCATIONCHANGE,
            process.get(),
        );
        if self.handle.is_invalid() {
            return false;
        }
        self.process = Some(process);
        true
    }

    fn accepts(&self, handle: HWINEVENTHOOK) -> bool {
        self.process.is_some() && self.handle == handle
    }

    fn retire(&mut self) -> bool {
        self.process = None;
        !unhook(std::slice::from_mut(&mut self.handle))
    }
}

impl Drop for LocationHook {
    fn drop(&mut self) {
        self.retire();
    }
}

#[derive(Default)]
struct Watch {
    hooks: [HWINEVENTHOOK; EVENTS.len()],
    location: LocationHook,
    live: bool,
    revision: u64,
    foreground: Foreground,
    last: Option<Primary>,
    cleanup_refused: bool,
    gate: GateStats,
}

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

pub(super) fn start() {
    let mut hooks = EVENTS.map(|(first, last)| hook(first, last, 0));
    let live = hooks.iter().all(|hook| !hook.is_invalid());
    let cleanup_refused = !live && unhook(&mut hooks);
    WATCH.replace(Some(Watch {
        hooks,
        live,
        cleanup_refused,
        ..Watch::default()
    }));
    report();
}

fn hook(first: u32, last: u32, process: u32) -> HWINEVENTHOOK {
    // SAFETY: the callback is static and Windows calls it on this thread's message loop.
    unsafe {
        SetWinEventHook(
            first,
            last,
            None,
            Some(on_event),
            process,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    }
}

pub(super) fn stop() -> Option<Summary> {
    super::typing::reset_foregrounds();
    let mut watch = WATCH.take()?;
    let location_refused = !watch.location.retire();
    let cleanup_refused = unhook(&mut watch.hooks) || location_refused || watch.cleanup_refused;
    let gate = GATE_IDENTITY.then(|| {
        let mut gate = watch.gate;
        gate.unknown_at_stop = gate.unknown_from.is_some();
        gate.end_unknown(Instant::now());
        gate
    });
    (cleanup_refused || gate.is_some()).then_some(Summary {
        cleanup_refused,
        gate,
    })
}

fn unhook(hooks: &mut [HWINEVENTHOOK]) -> bool {
    let mut refused = false;
    for hook in hooks.iter_mut().filter(|hook| !hook.is_invalid()) {
        // SAFETY: this is the thread that installed the hook; the callback is still live code.
        if unsafe { UnhookWinEvent(*hook) }.as_bool() {
            *hook = HWINEVENTHOOK::default();
        } else {
            refused = true;
        }
    }
    refused
}

unsafe extern "system" fn on_event(
    hook: HWINEVENTHOOK,
    event: u32,
    window: HWND,
    object: i32,
    child: i32,
    _: u32,
    event_time: u32,
) {
    let invalidated = WATCH.with_borrow_mut(|slot| {
        let Some(watch) = slot.as_mut().filter(|watch| watch.live) else {
            return false;
        };
        if event == EVENT_SYSTEM_DESKTOPSWITCH {
            watch.foreground = Foreground::default();
            return true;
        }
        if event == EVENT_SYSTEM_FOREGROUND {
            return true;
        }
        if (event == EVENT_OBJECT_LOCATIONCHANGE && !watch.location.accepts(hook))
            || window.is_invalid()
            || object != OBJID_WINDOW.0
            || child != 0
            || (window != watch.foreground.current
                && watch
                    .foreground
                    .external
                    .is_none_or(|last| window != last.window))
        {
            return false;
        }
        if event == EVENT_OBJECT_DESTROY
            && watch
                .foreground
                .external
                .is_some_and(|last| last.window == window)
        {
            watch.foreground.external = None;
        }
        true
    });
    if invalidated {
        if event == EVENT_SYSTEM_FOREGROUND {
            super::typing::foreground_event(window, event_time);
        } else if event == EVENT_SYSTEM_DESKTOPSWITCH {
            super::typing::reset_foregrounds();
        }
        report();
    }
}

pub(super) fn report() {
    let Some((revision, live, mut foreground)) = WATCH.with_borrow_mut(|slot| {
        let watch = slot.as_mut()?;
        watch.revision = watch.revision.wrapping_add(1);
        Some((watch.revision, watch.live, watch.foreground))
    }) else {
        return;
    };
    let available = live && refresh_foreground(&mut foreground).is_some();
    let Some(location_live) = WATCH.with_borrow_mut(|slot| {
        let watch = slot.as_mut().filter(|watch| watch.revision == revision)?;
        watch.foreground = foreground;
        let candidate = foreground.external.filter(|_| available);
        Some(watch.location.follow(candidate.map(|ext| ext.process)))
    }) else {
        return;
    };
    let primary = if available && location_live {
        foreground
            .external
            .map_or(Some(Primary::Clear), |ext| classify(ext.window))
            .filter(|_| focus::foreground() == foreground.current)
            .unwrap_or(Primary::Unknown)
    } else {
        Primary::Unknown
    };
    let changed = WATCH.with_borrow_mut(|slot| {
        // A WinEvent can reenter an OS query; an older sample must not undo the newer one.
        let Some(watch) = slot.as_mut().filter(|watch| watch.revision == revision) else {
            return false;
        };
        if GATE_IDENTITY {
            watch.gate.sample(primary, Instant::now());
        }
        watch.last.replace(primary) != Some(primary)
    });
    if changed {
        binding::tell(NativeEvent::Fullscreen(primary));
    }
}

fn refresh_foreground(foreground: &mut Foreground) -> Option<()> {
    let current = focus::foreground();
    foreground.current = current;
    let process = NonZeroU32::new(focus::process_of(current))?;
    if process.get() == std::process::id() {
        let tray = dock::PROXY.with_borrow(|proxy| proxy.as_ref().is_some_and(|p| p.0 == current));
        if !tray && binding::panel() != Some(current) {
            foreground.external = None;
        }
    } else {
        foreground.external = Some(External {
            window: current,
            process,
        });
    }
    if let Some(External { window, process }) = foreground.external
        && focus::process_of(window) != process.get()
    {
        foreground.external = None;
        return (window != current).then_some(());
    }
    Some(())
}

fn classify(window: HWND) -> Option<Primary> {
    // SAFETY: these read the desktop and shell handles; neither is acquired or used afterward.
    let desktop = unsafe { GetDesktopWindow() };
    // SAFETY: as above; this can be null if there is no shell.
    let shell = unsafe { GetShellWindow() };
    if window == desktop || window == shell {
        return Some(Primary::Clear);
    }
    let mut window_info = WINDOWINFO {
        cbSize: struct_size::<WINDOWINFO>(),
        ..WINDOWINFO::default()
    };
    // SAFETY: the output is writable and names its size; an invalid HWND fails the query.
    unsafe { GetWindowInfo(window, &raw mut window_info) }.ok()?;
    // SAFETY: this is a read; Windows supplies the primary monitor if the point isn't on a display.
    let monitor = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO {
        cbSize: struct_size::<MONITORINFO>(),
        ..MONITORINFO::default()
    };
    // SAFETY: the output is writable and names its size.
    if !unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        return None;
    }
    if !fills_primary(window_info, info.rcMonitor) {
        return Some(Primary::Clear);
    }
    let mut cloaked = 0u32;
    // SAFETY: DWMWA_CLOAKED writes a DWORD of the specified size.
    unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            struct_size::<u32>(),
        )
    }
    .ok()?;
    Some(if cloaked == 0 {
        Primary::Fullscreen
    } else {
        Primary::Clear
    })
}

fn fills_primary(window: WINDOWINFO, primary: RECT) -> bool {
    // shortcut: windowless exclusive modes need a fullscreen signal that names their display.
    window.dwStyle.contains(WS_VISIBLE)
        && (window.dwStyle & (WS_CHILD | WS_MINIMIZE)).0 == 0
        && !window.dwExStyle.contains(WS_EX_TOOLWINDOW)
        && primary.left < primary.right
        && primary.top < primary.bottom
        && window.rcClient == primary
        && (!window.dwStyle.contains(WS_MAXIMIZE) || window.rcWindow == primary)
}

#[derive(Default)]
struct GateStats {
    first: Option<Primary>,
    samples: u64,
    unknown_samples: u64,
    unknown_episodes: u64,
    unknown_from: Option<Instant>,
    unknown_at_stop: bool,
    startup_unknown_ms: u128,
    longest_unknown_ms: u128,
}

impl GateStats {
    fn sample(&mut self, report: Primary, now: Instant) {
        self.first.get_or_insert(report);
        self.samples += 1;
        if report == Primary::Unknown {
            self.unknown_samples += 1;
            if self.unknown_from.is_none() {
                self.unknown_from = Some(now);
                self.unknown_episodes += 1;
            }
        } else {
            self.end_unknown(now);
        }
    }

    fn end_unknown(&mut self, now: Instant) {
        if let Some(from) = self.unknown_from.take() {
            let ms = (now - from).as_millis();
            if self.first == Some(Primary::Unknown) && self.unknown_episodes == 1 {
                self.startup_unknown_ms = ms;
            }
            self.longest_unknown_ms = self.longest_unknown_ms.max(ms);
        }
    }
}

pub(super) struct Summary {
    cleanup_refused: bool,
    gate: Option<GateStats>,
}

impl Summary {
    pub(super) fn log(self) {
        if self.cleanup_refused {
            tracing::warn!("a fullscreen hook couldn't be uninstalled");
        }
        if let Some(gate) = self.gate {
            tracing::info!(
                first = ?gate.first,
                samples = gate.samples,
                unknown_samples = gate.unknown_samples,
                unknown_episodes = gate.unknown_episodes,
                startup_unknown_ms = gate.startup_unknown_ms,
                longest_unknown_ms = gate.longest_unknown_ms,
                unknown_at_stop = gate.unknown_at_stop,
                "primary fullscreen observation"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{WS_CAPTION, WS_POPUP, WS_THICKFRAME};

    #[test]
    fn location_events_are_observed_again_after_leaving_the_candidate() {
        let mut location = LocationHook::default();
        let process = NonZeroU32::new(std::process::id());
        assert!(location.follow(process));
        let old = location.handle;
        assert!(location.accepts(old));

        assert!(location.follow(None));
        assert!(!location.accepts(old));
        // SAFETY: the original registration was made on this thread.
        assert!(!unsafe { UnhookWinEvent(old) }.as_bool());

        assert!(location.follow(process));
        assert!(location.accepts(location.handle));
    }

    #[test]
    fn location_cleanup_refusals_reach_the_shutdown_summary() {
        let mut location = LocationHook::default();
        assert!(location.follow(NonZeroU32::new(std::process::id())));
        let retired = location.handle;
        assert!(location.retire());
        location.handle = retired;
        WATCH.replace(Some(Watch {
            location,
            ..Watch::default()
        }));

        let summary = stop().expect("scoped hook cleanup refusal");
        assert!(summary.cleanup_refused);
    }

    #[test]
    fn fullscreen_requires_a_visible_client_that_fills_the_primary() {
        let primary = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };
        let full = WINDOWINFO {
            dwStyle: WS_VISIBLE,
            rcClient: primary,
            rcWindow: primary,
            ..WINDOWINFO::default()
        };
        assert!(fills_primary(full, primary));
        assert!(!fills_primary(
            WINDOWINFO {
                rcClient: RECT {
                    left: 2560,
                    right: 5120,
                    ..primary
                },
                ..full
            },
            primary
        ));
        assert!(!fills_primary(
            WINDOWINFO {
                rcWindow: primary,
                rcClient: RECT { top: 32, ..primary },
                ..full
            },
            primary
        ));
    }

    #[test]
    fn primary_fullscreen_distinguishes_browser_modes_from_maximized_windows() {
        let primary = RECT {
            right: 2560,
            bottom: 1440,
            ..RECT::default()
        };
        let maximized_frame = RECT {
            left: -8,
            top: -8,
            right: 2568,
            bottom: 1448,
        };
        for (case, style, frame, client, expected) in [
            (
                "browser fullscreen from restored",
                WS_VISIBLE,
                primary,
                primary,
                true,
            ),
            (
                "browser fullscreen from maximized",
                WS_VISIBLE | WS_MAXIMIZE,
                primary,
                primary,
                true,
            ),
            (
                "ordinary maximized",
                WS_VISIBLE | WS_MAXIMIZE | WS_CAPTION | WS_THICKFRAME,
                RECT {
                    bottom: 1408,
                    ..maximized_frame
                },
                RECT {
                    top: 32,
                    bottom: 1400,
                    ..primary
                },
                false,
            ),
            (
                "frameless maximized with taskbar auto-hide",
                WS_VISIBLE | WS_MAXIMIZE | WS_THICKFRAME,
                maximized_frame,
                primary,
                false,
            ),
            (
                "exclusive game with a fullscreen window",
                WS_VISIBLE | WS_POPUP,
                primary,
                primary,
                true,
            ),
        ] {
            assert_eq!(
                fills_primary(
                    WINDOWINFO {
                        dwStyle: style,
                        rcWindow: frame,
                        rcClient: client,
                        ..WINDOWINFO::default()
                    },
                    primary,
                ),
                expected,
                "{case}",
            );
        }
    }
}
