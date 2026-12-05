//! The UI thread's half of the panel: the opening it serves, its one foreground claim, the shape
//! it installs and where the foreground went.

use std::cell::Cell;
use std::time::Instant;

use kumochi_shell_core::platform::presence::focus::{self, Foreground};
use kumochi_shell_core::platform::presence::{self, WindowError};
use kumochi_shell_core::presence::geometry::Position;
use windows::Win32::Foundation::HWND;

use super::menu::{Handoff, Menu};
use super::{Placement, Shaped, TypingAsk, TypingEvent, binding, dock, shape, transient};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Claim {
    #[default]
    Ready,
    ChangingForeground,
    Tried,
    FieldConfirmed,
}

/// The opening the UI thread serves.
#[derive(Clone, Copy, Default)]
pub(super) struct Serving {
    pub(super) opening: u64,
    pub(super) claim: Claim,
    pub(super) active_window: Option<HWND>,
    pub(super) menu: Menu,
    pub(super) handoff: Handoff,
    /// The window in front before it.
    pub(super) previous: Option<Foreground>,
}

thread_local! {
    pub(super) static SERVING: Cell<Option<Serving>> = const { Cell::new(None) };
}

/// Serves `opening` from now, and gives its frame in points against the dock placed at
/// `position` in the primary work area, at the dock's scale; `NotWin32` without the dock to
/// measure, and `None` inside a dock turn, to ask again.
pub(super) fn frame(opening: u64, position: Position) -> Option<Result<Placement, WindowError>> {
    if dock::busy()
        || SERVING
            .get()
            .is_some_and(|s| s.claim == Claim::ChangingForeground || s.active_window.is_some())
    {
        return None;
    }
    SERVING.set(Some(Serving {
        opening,
        handoff: Handoff::new(transient::event_clock()),
        ..Serving::default()
    }));
    Some(
        dock::admit_panel(opening, position)
            .map(Placement::from)
            .ok_or(WindowError::NotWin32),
    )
}

/// Installs the region of the placement the dock confirms for `opening` now, once the panel is
/// shown, passive and moved to it; `None` to ask again.
pub(super) fn ensure_shape(opening: u64, due: Instant) -> Option<Shaped> {
    if Instant::now() >= due || SERVING.get().is_none_or(|s| s.opening != opening) {
        return Some(Shaped::Gone);
    }
    if dock::busy() {
        return None;
    }
    let Some(place) = Placement::confirmed(opening) else {
        return Some(Shaped::Gone);
    };
    let window = binding::panel()?;
    if !presence::shown(window) || !shape::fits(window, place.shape) || !shape::passive(window) {
        return None;
    }
    Some(if shape::install(window, place.shape) {
        Shaped::Installed(place)
    } else {
        Shaped::Gone
    })
}

pub(super) fn confirm_field(opening: u64) -> bool {
    let Some(s) = SERVING.get().filter(|s| s.opening == opening) else {
        return false;
    };
    if s.return_owner(binding::panel(), focus::foreground())
        .is_none_or(|w| !presence::shown(w))
    {
        return false;
    }
    let Some(mut current) = SERVING.get().filter(|c| {
        c.opening == opening && c.active_window == s.active_window && c.claim == Claim::Tried
    }) else {
        return false;
    };
    current.claim = Claim::FieldConfirmed;
    SERVING.set(Some(current));
    true
}

/// Takes the foreground for the visible panel, once for the opening it serves: `Activated` once
/// `front` reads it back in front, else `Refused`, as when its window isn't identified or shown.
/// `Shown`, nothing new, for another opening or one already tried, and `None` inside a dock turn.
pub(super) fn show(
    opening: u64,
    activate: impl FnOnce(HWND) -> Result<Option<Foreground>, WindowError>,
    front: impl FnOnce() -> HWND,
) -> Option<TypingEvent> {
    if dock::busy() {
        return None;
    }
    let Some(mut serving) = SERVING
        .get()
        .filter(|s| s.opening == opening && s.claim == Claim::Ready)
    else {
        return Some(TypingEvent::Shown(opening));
    };
    serving.claim = Claim::ChangingForeground;
    SERVING.set(Some(serving));
    let window =
        binding::panel().filter(|&window| presence::shown(window) && shape::passive(window));
    let activated = window.map(|window| (window, activate(window)));
    let active_window = activated
        .as_ref()
        .and_then(|(window, result)| (result.is_ok() && front() == *window).then_some(*window));
    if let Some(mut serving) = SERVING.get().filter(|s| s.opening == opening) {
        serving.claim = Claim::Tried;
        serving.previous = activated
            .as_ref()
            .and_then(|(_, activation)| activation.as_ref().ok().copied().flatten());
        serving.active_window = active_window;
        SERVING.set(Some(serving));
    }
    Some(if active_window.is_some() {
        TypingEvent::Activated(opening)
    } else {
        TypingEvent::Refused(opening)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Location {
    Panel,
    Transient,
    Unknown,
    Elsewhere(usize),
}

pub(super) fn location(window: HWND, front: HWND, proxy: Option<HWND>, menu: Menu) -> Location {
    if binding::panel() != Some(window) || !presence::shown(window) {
        return Location::Elsewhere(0);
    }
    if front == window {
        return if menu == Menu::Open {
            Location::Transient
        } else {
            Location::Panel
        };
    }
    if front.is_invalid() || focus::process_of(front) == 0 {
        return Location::Unknown;
    }
    if Some(front) == proxy {
        return if menu == Menu::Open {
            Location::Transient
        } else {
            Location::Elsewhere(front.0.addr())
        };
    }
    if transient::taskbar(front)
        && menu.keeps_taskbar(Instant::now(), super::super::tray::secondary_held)
    {
        return Location::Transient;
    }
    match transient::owns(window, front) {
        Some(true) => Location::Transient,
        Some(false) => Location::Elsewhere(front.0.addr()),
        None => Location::Unknown,
    }
}

pub(super) fn departure(opening: u64) -> Option<Location> {
    let serving = SERVING.get().filter(|s| s.opening == opening)?;
    Some(location(
        serving.active_window?,
        focus::foreground(),
        dock::proxy_window(),
        serving.menu,
    ))
}

/// Stops serving the hide's opening, giving the foreground back first for its `restore` while the
/// panel still holds it: `Some(true)` then, `Some(false)` for another opening or ask, `None`
/// inside a dock turn.
pub(super) fn hide(ask: TypingAsk) -> Option<bool> {
    if dock::busy() {
        return None;
    }
    let TypingAsk::Hide { opening, restore } = ask else {
        return Some(false);
    };
    let Some(serving) = SERVING.get().filter(|s| s.opening == opening) else {
        return Some(false);
    };
    if serving.claim == Claim::ChangingForeground {
        return None;
    }
    if restore
        && let Some(previous) = serving.previous
        && let Some(window) = serving.return_owner(binding::panel(), focus::foreground())
    {
        SERVING.set(Some(Serving {
            claim: Claim::ChangingForeground,
            ..serving
        }));
        focus::restore(window, previous);
    }
    SERVING.set(None);
    Some(true)
}

impl Serving {
    pub(super) fn return_owner(self, panel: Option<HWND>, front: HWND) -> Option<HWND> {
        self.active_window
            .filter(|window| Some(*window) == panel && *window == front)
    }
}
