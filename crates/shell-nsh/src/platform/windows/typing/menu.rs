//! One panel opening's foreground evidence and ownership of its explicit tray menu.

use std::cell::Cell;
use std::time::{Duration, Instant};

use kumochi_shell_core::platform::presence::{TrayIcon, TrayMenu, TrayPick, WindowError};
use windows::Win32::Foundation::HWND;

use super::serving::{Claim, SERVING, Serving};
use super::{binding, focus, presence, transient};

#[derive(Clone, Copy, Default)]
pub(super) struct Handoff {
    since: u32,
    events: [HWND; 2],
}

impl Handoff {
    pub(super) fn new(since: u32) -> Self {
        Self {
            since,
            events: Default::default(),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Menu {
    #[default]
    Closed,
    Pressed(Instant),
    Open,
}

impl Menu {
    pub(super) fn keeps_taskbar(self, now: Instant, held_on_icon: impl FnOnce() -> bool) -> bool {
        self == Self::Open || matches!(self, Self::Pressed(until) if now < until) || held_on_icon()
    }
}

/// Consecutive foreground events for this opening; sampling the current window can skip an app.
pub(in super::super) fn foreground_event(window: HWND, at: u32) {
    if let Some(mut serving) = SERVING.get() {
        serving.observe(window, at);
        SERVING.set(Some(serving));
    }
}

pub(in super::super) fn reset_foregrounds() {
    if let Some(mut serving) = SERVING.get() {
        serving.handoff = Handoff::new(transient::event_clock());
        SERVING.set(Some(serving));
    }
}

pub(in super::super) fn tray_pressed() {
    if let Some(mut serving) = SERVING
        .get()
        .filter(|s| s.claim == Claim::FieldConfirmed && s.menu != Menu::Open)
    {
        // Cover release until Explorer delivers WM_CONTEXTMENU; a long hold needs the real button and icon.
        serving.menu = Menu::Pressed(Instant::now() + Duration::from_millis(250));
        SERVING.set(Some(serving));
    }
}

pub(in super::super) fn tray_menu(
    tray: &TrayIcon,
    labels: &TrayMenu<'_>,
    point: [i32; 2],
    proxy_gone: &Cell<bool>,
) -> Result<Option<TrayPick>, WindowError> {
    let Some(serving) = SERVING.get() else {
        return tray.menu(labels, point, proxy_gone);
    };
    if serving.menu == Menu::Open || proxy_gone.get() {
        return Ok(None);
    }
    let from = focus::foreground();
    let taskbar = transient::taskbar(from);
    let Some((panel, gone)) =
        binding::witnessed(binding::Kind::Panel).filter(|(w, _)| presence::shown(*w))
    else {
        return tray.menu(labels, point, proxy_gone);
    };
    let opening = serving.opening;
    let current = || {
        SERVING
            .get()
            .filter(|s| s.opening == opening && s.owns_menu(panel, from, |_| taskbar))
    };
    let Some(mut serving) = current() else {
        return tray.menu(labels, point, proxy_gone);
    };
    serving.menu = Menu::Open;
    SERVING.set(Some(serving));
    let answer = tray.panel_menu(labels, point, panel, from, &gone, || {
        let Some(mut admitted) = current().filter(|s| s.menu == Menu::Open && !proxy_gone.get())
        else {
            return false;
        };
        if from != panel {
            admitted.handoff.events[0] = HWND::default();
            SERVING.set(Some(admitted));
        }
        true
    });
    finish_menu(
        opening,
        panel,
        (!gone.get() && !proxy_gone.get()).then_some(answer),
    )
}

pub(super) fn finish_menu(
    opening: u64,
    panel: HWND,
    answer: Option<Result<Option<TrayPick>, WindowError>>,
) -> Result<Option<TrayPick>, WindowError> {
    let Some(mut serving) = SERVING.get().filter(|s| {
        s.opening == opening
            && s.menu == Menu::Open
            && s.active_window == Some(panel)
            && s.claim == Claim::FieldConfirmed
    }) else {
        return Ok(None);
    };
    serving.menu = Menu::Closed;
    SERVING.set(Some(serving));
    answer.unwrap_or(Ok(None))
}

impl Serving {
    pub(super) fn observe(&mut self, window: HWND, at: u32) {
        // Events already queued at the ticket boundary cannot grant this ticket a handoff.
        let age = at.wrapping_sub(self.handoff.since);
        if age == 0 || age >= (1 << 31) {
            self.handoff.events = Default::default();
        } else if self.handoff.events[1] != window {
            self.handoff.events = [self.handoff.events[1], window];
        }
    }

    pub(super) fn owns_menu(
        self,
        panel: HWND,
        from: HWND,
        taskbar: impl FnOnce(HWND) -> bool,
    ) -> bool {
        self.claim == Claim::FieldConfirmed
            && self.active_window == Some(panel)
            && (from == panel || (self.handoff.events == [panel, from] && taskbar(from)))
    }
}
