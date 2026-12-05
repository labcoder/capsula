//! The UI thread places the dock's mask before its overlay, then publishes the confirmed geometry.
//! `NativeShell` can pump posted work inside `WM_SIZE`; the placement turn owns nested display changes.

use std::cell::{Cell, RefCell};
use std::num::NonZeroU64;
use std::rc::Rc;

use async_channel::Sender;
use kumochi_protocol::geometry::WindowRef;

use kumochi_shell_core::platform::presence::{self, CleanupFailure, Proxy, WindowError};
use kumochi_shell_core::presence::geometry::Position;
use kumochi_shell_core::presence::geometry::peek::Visibility;
use kumochi_shell_core::presence::line::machine::ROW_SPANS;
mod pointer;
use kumochi_shell_core::presence::surface::{Failure, Outcome, SurfaceId};
use pointer::Pointer;
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::WindowsAndMessaging::{WM_CLOSE, WM_NCDESTROY};

use super::binding;
use super::keys::KeysUi;
use super::tray::TrayState;
use super::watch::Display;
use crate::drawing::Anchor;
use crate::platform::shell::{DockGeometry, DockPicture, NativeEvent, Presentation};

/// The dock's native half for one bound surface, made at its first placement.
struct DockUi {
    display: Rc<Display>,
    surface: SurfaceId,
    /// Made before the proxy, whose messages they read first.
    keys: Option<Rc<KeysUi>>,
    proxy: Proxy,
    pointer: Rc<Pointer>,
    picture: DockPicture,
    confirmed: Option<DockGeometry>,
    /// A pass placed the window, which another topmost window may since have come between, so the
    /// drawing host goes behind it again.
    placed: bool,
    wanted: Option<Position>,
    /// Set once the proxy's window is destroyed.
    destroyed: Rc<Cell<bool>>,
    tray: Rc<TrayState>,
}

/// Where this thread's dock turn is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Turn {
    Idle,
    /// A placement or hide holds the dock out of `DOCK`.
    Open,
    /// The binding retired inside the turn: the dock drops and hides as it ends.
    Retired,
    /// The marker's window went inside the turn: the dock drops as it ends.
    Forgotten,
}

#[derive(Clone, Copy)]
enum Change {
    Display,
    Present(Presentation),
    Admit(u64, Position),
    Preview(Option<u64>),
}

thread_local! {
    /// The dock between turns.
    static DOCK: Cell<Option<DockUi>> = const { Cell::new(None) };
    static TURN: Cell<Turn> = const { Cell::new(Turn::Idle) };
    static DISPLAY_CHANGED: Cell<bool> = const { Cell::new(false) };
    static PENDING_PREVIEW: Cell<Option<Change>> = const { Cell::new(None) };
    static PENDING_PRESENTATION: Cell<Option<Presentation>> = const { Cell::new(None) };
    static LAST_PEEK_OPENING: Cell<u64> = const { Cell::new(0) };
    static CLEANUPS: RefCell<Option<Sender<CleanupFailure>>> = const { RefCell::new(None) };
    /// The proxy's window and destruction witness while its dock lives, for capture receipts,
    /// which a dock turn doesn't hold up.
    pub(super) static PROXY: RefCell<Option<(HWND, Rc<Cell<bool>>)>> = const { RefCell::new(None) };
}

pub(super) fn watch_cleanup(reports: Sender<CleanupFailure>) {
    CLEANUPS.set(Some(reports));
}

/// Stop admitting producers; a dock still held by an open turn keeps its sender through drop.
pub(super) fn finish_cleanup() {
    drop(CLEANUPS.take());
}

impl DockUi {
    /// The proxy for `surface`, hidden, with a mask sized for the dock envelope, and the tray
    /// icon on it, and the keys, unarmed. It ignores a close sent from anywhere; its window's
    /// destruction from outside is told to the pump as the surface's end.
    fn new(surface: SurfaceId, mask_size: [i32; 2]) -> Result<Self, WindowError> {
        let reports = CLEANUPS.with_borrow(Clone::clone);
        let destroyed = Rc::new(Cell::new(false));
        let tray = Rc::new(TrayState::new());
        let keys = KeysUi::new().map(Rc::new);
        let display = Rc::new(Display::default());
        let pointer = Rc::new(Pointer::new(surface, keys.as_deref()));
        let messages: presence::Messages = {
            let pointer = Rc::clone(&pointer);
            let display = Rc::clone(&display);
            let (tray, destroyed, keys) = (Rc::clone(&tray), Rc::clone(&destroyed), keys.clone());
            Box::new(move |hwnd, message, wparam, lparam| {
                display.message(message);
                if let Some(answer) = pointer.message(hwnd, message, wparam, lparam) {
                    return Some(answer);
                }
                if keys
                    .as_ref()
                    .is_some_and(|keys| keys.on_message(hwnd, message, wparam, lparam))
                {
                    return Some(LRESULT(0));
                }
                if message == WM_CLOSE {
                    return Some(LRESULT(0));
                }
                if message == WM_NCDESTROY {
                    binding::tell(NativeEvent::Destroyed(surface));
                }
                tray.on_message(message, wparam, lparam, &destroyed)
            })
        };
        let proxy = Proxy::new(mask_size, Rc::clone(&destroyed), messages, move |failure| {
            if let Some(route) = &reports {
                let _sent = route.try_send(failure);
            }
        })?;
        tray.install(proxy.hwnd());
        PROXY.set(Some((proxy.hwnd(), Rc::clone(&destroyed))));
        Ok(Self {
            display,
            surface,
            keys,
            proxy,
            pointer,
            picture: DockPicture::default(),
            confirmed: None,
            placed: false,
            wanted: None,
            destroyed,
            tray,
        })
    }
}

impl Drop for DockUi {
    /// The keys stop first, then the icon goes, while the proxy's window they name still lives.
    fn drop(&mut self) {
        // shortcut: a nested retire can leave the dock out of its slot until the open turn
        // ends; that owner still has to disarm the keys and forget the tray.
        self.pointer.set(None);
        self.display.end();
        if self.confirmed.is_some() {
            binding::tell(NativeEvent::DockPlaced(None));
        }
        if let Some(keys) = &self.keys {
            keys.disarm(self.proxy.hwnd());
        }
        self.tray.forget();
        // Only its own: a dock rebuilt for another surface names its new proxy before this drops.
        PROXY.with_borrow_mut(|proxy| proxy.take_if(|(hwnd, _)| *hwnd == self.proxy.hwnd()));
    }
}

impl DockUi {
    fn read_shown(&mut self, window: HWND) -> bool {
        let shown = presence::shown(window);
        if !shown && let Some(g) = self.confirmed.as_mut() {
            g.peek_opening = None;
        }
        shown
    }

    fn confirm(&mut self, mut g: DockGeometry) {
        g.peek_opening = if g.peek_open() {
            self.confirmed.and_then(|old| old.peek_opening).or_else(|| {
                let next = LAST_PEEK_OPENING.get().checked_add(1)?;
                LAST_PEEK_OPENING.set(next);
                NonZeroU64::new(next)
            })
        } else {
            None
        };
        self.confirmed = Some(g);
        self.pointer.set(Some(g));
    }

    fn upload(&mut self, g: DockGeometry) -> Result<(), WindowError> {
        let spans = |y| {
            g.visibility
                .map_or([None; ROW_SPANS], |v| g.shapes.row_spans(y, v))
        };
        let bounds = g.proxy;
        match self.proxy.reshape(bounds, spans) {
            Ok(_) if binding::bounds(self.proxy.hwnd()) == Some(bounds) => Ok(()),
            Ok(_) | Err(WindowError::MaskSize) => self.proxy.replace_mask(bounds, spans).map(drop),
            Err(error) => Err(error),
        }
    }

    fn close(&mut self, window: HWND) -> Outcome {
        self.display.end();
        self.confirmed = None;
        self.pointer.set(None);
        let hidden = presence::hide(window).is_ok() && !presence::shown(window);
        let proxy = self.proxy.hwnd();
        if (self.proxy.hide().is_err() || presence::shown(proxy))
            && !binding::bounds(proxy).is_some_and(|bounds| {
                self.proxy
                    .replace_mask(bounds, |_| [None; ROW_SPANS])
                    .is_ok()
            })
        {
            return Outcome::Failed(Failure::Refused);
        }
        if hidden {
            Outcome::Done
        } else {
            Outcome::Failed(Failure::Os)
        }
    }

    fn place(&mut self, window: HWND, g: DockGeometry) -> Outcome {
        for _ in 0..3 {
            self.read_shown(window);
            if self.upload(g).is_err() {
                continue;
            }
            if (binding::bounds(window) != Some(g.envelope) || !presence::shown_topmost(window))
                && presence::place(window, g.envelope).is_err()
            {
                continue;
            }
            if self.proxy.show().is_ok()
                && !self.destroyed.get()
                && presence::shown_topmost(window)
                && presence::shown_topmost(self.proxy.hwnd())
                && binding::bounds(window) == Some(g.envelope)
                && binding::bounds(self.proxy.hwnd()) == Some(g.proxy)
            {
                self.placed = true;
                self.confirm(g);
                self.tray.position.set(g.position.standard_index());
                return Outcome::Done;
            }
        }
        self.failed(window)
    }

    fn failed(&mut self, window: HWND) -> Outcome {
        match self.close(window) {
            Outcome::Done => Outcome::Failed(Failure::Os),
            failed @ Outcome::Failed(_) => failed,
        }
    }
}

/// Moves `surface`'s window, the dock, to `position` in the primary work area and shows it
/// topmost with its proxy, unless the surface is no longer bound.
pub(super) fn place(surface: SurfaceId, position: Position) -> Outcome {
    match binding::window(surface) {
        Some(window) => place_in(window, surface, position),
        None => Outcome::Failed(Failure::Gone),
    }
}

fn place_in(window: HWND, surface: SurfaceId, position: Position) -> Outcome {
    with_dock(surface, window, |held| {
        if held.as_ref().is_none_or(|ui| ui.surface != surface) {
            *held = DockUi::new(surface, [1, 1]).ok();
            // Armed once the dock it replaced has dropped and disarmed.
            if let Some(ui) = held.as_ref()
                && let Some(keys) = &ui.keys
            {
                keys.arm(ui.proxy.hwnd());
            }
        }
        let Some(ui) = held.as_mut() else {
            return Outcome::Failed(Failure::Os);
        };
        if ui.destroyed.get() {
            return Outcome::Failed(Failure::Gone);
        }
        ui.wanted = Some(position);
        ui.pointer.cancel();
        refresh(held, window)
    })
}

fn geometry(
    window: HWND,
    position: Position,
    visibility: Option<Visibility>,
) -> Option<DockGeometry> {
    DockGeometry::new(
        position,
        presence::primary_work_area().ok()?,
        presence::scale(window).ok()?,
        visibility,
    )
}

pub(super) fn present(want: Presentation) {
    if busy() {
        PENDING_PRESENTATION.set(Some(want));
        return;
    }
    current(Change::Present(want));
}

pub(super) fn admit_panel(ticket: u64, position: Position) -> Option<DockGeometry> {
    current(Change::Admit(ticket, position));
    panel_geometry(ticket).filter(|g| g.position == position)
}

pub(super) fn panel_geometry(ticket: u64) -> Option<DockGeometry> {
    let held = DOCK.take();
    let geometry = held.as_ref().and_then(|ui| ui.confirmed);
    DOCK.set(held);
    geometry.filter(|g| g.panel == Some(ticket) && g.preview.is_none())
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PeekOpening {
    Busy,
    Closed,
    Shown(NonZeroU64),
}

pub(super) fn peek_opening() -> PeekOpening {
    if busy() {
        return PeekOpening::Busy;
    }
    let mut held = DOCK.take();
    let opening = held
        .as_mut()
        .filter(|ui| !ui.destroyed.get())
        .and_then(|ui| {
            let window = binding::window(ui.surface)?;
            ui.read_shown(window).then_some(ui.confirmed).flatten()
        })
        .and_then(|g| g.peek_opening);
    DOCK.set(held);
    opening.map_or(PeekOpening::Closed, PeekOpening::Shown)
}

pub(super) fn preview(settle: Option<u64>) {
    if busy() {
        let stamp = match PENDING_PREVIEW.get() {
            Some(Change::Preview(old)) => old.max(settle),
            _ => settle,
        };
        PENDING_PREVIEW.set(Some(Change::Preview(stamp)));
    } else {
        current(Change::Preview(settle));
    }
}

fn current(change: Change) {
    let held = DOCK.take();
    let surface = held
        .as_ref()
        .filter(|ui| ui.wanted.is_some())
        .map(|ui| ui.surface);
    DOCK.set(held);
    if let Some(surface) = surface
        && let Some(window) = binding::window(surface)
    {
        update(surface, window, change);
    }
}

/// Re-place only a requested dock. A display message nested in a placement belongs to
/// that same turn, after its current native calls return.
pub(super) fn display_changed(surface: SurfaceId, window: HWND) {
    if busy() {
        DISPLAY_CHANGED.set(true);
        return;
    }
    update(surface, window, Change::Display);
}

fn apply(held: &mut Option<DockUi>, window: HWND, change: Change) -> Outcome {
    if let Some(ui) = held.as_mut() {
        match change {
            Change::Display => {
                ui.pointer.cancel();
                return refresh(held, window);
            }
            Change::Present(want) => {
                ui.picture.request(want);
                if want.peek.is_none() {
                    ui.pointer.cancel();
                }
            }
            Change::Admit(ticket, position) => {
                if ui.wanted == Some(position) && ui.pointer.preview().is_none() {
                    ui.picture.admit(ticket);
                }
            }
            Change::Preview(Some(stamp)) => {
                ui.pointer.settle(stamp);
            }
            Change::Preview(None) => {}
        }
        let shown = ui.read_shown(window);
        if let (Some(old), Some(position)) = (ui.confirmed, ui.wanted) {
            let preview = ui.pointer.preview();
            let Some(mut g) = DockGeometry::new(
                preview.unwrap_or(position),
                old.area,
                old.scale,
                ui.picture.current().peek,
            ) else {
                return ui.failed(window);
            };
            g.position = position;
            g.preview = preview;
            let mut g = ui.picture.current().place(g);
            g.peek_opening = old.peek_opening.filter(|_| g.peek_open());
            if shown && old == g && !matches!(change, Change::Present(_)) {
                return Outcome::Done;
            }
            if shown
                && binding::bounds(window) == Some(g.envelope)
                && binding::bounds(ui.proxy.hwnd()) == Some(g.proxy)
                && ui.upload(g).is_ok()
                && ui.read_shown(window)
            {
                ui.confirm(g);
                return Outcome::Done;
            }
            return ui.place(window, g);
        }
    }
    refresh(held, window)
}

fn update(surface: SurfaceId, window: HWND, change: Change) {
    let result = with_dock(surface, window, |held| apply(held, window, change));
    if result == Outcome::Failed(Failure::Refused) && binding::window(surface) == Some(window) {
        binding::lose(surface);
    }
}

fn refresh(held: &mut Option<DockUi>, window: HWND) -> Outcome {
    let Some(ui) = held.as_mut() else {
        return Outcome::Done;
    };
    let Some(position) = ui.wanted else {
        return Outcome::Done;
    };
    if ui.destroyed.get() {
        return Outcome::Failed(Failure::Gone);
    }
    ui.display.end();
    if let Some(want) = PENDING_PRESENTATION.take() {
        ui.picture.request(want);
    }
    let picture = ui.picture.current();
    match geometry(window, position, picture.peek) {
        Some(g) => ui.place(window, picture.place(g)),
        None => ui.failed(window),
    }
}

/// Hides `surface`'s dock and its proxy in place, then reads the dock back; a dock never placed
/// is hidden already.
pub(super) fn hide(surface: SurfaceId) -> Outcome {
    let Some(window) = binding::window(surface) else {
        return Outcome::Failed(Failure::Gone);
    };
    with_dock(surface, window, |held| {
        let Some(ui) = held.as_mut().filter(|ui| ui.surface == surface) else {
            return Outcome::Done;
        };
        ui.wanted = None;
        ui.picture = DockPicture::default();
        ui.close(window)
    })
}

/// Runs `run` on the dock held out of `DOCK` for one turn on `surface`'s `window`; a turn already
/// open answers `Os` and touches nothing. The dock goes back unless a retire or the marker's end
/// marked the turn, the surface is no longer bound or the answer is `Refused`, a proxy that may
/// still take clicks. Otherwise it drops, so its proxy's window goes, and the dock hides unless its
/// marker went.
fn with_dock(
    surface: SurfaceId,
    window: HWND,
    run: impl FnOnce(&mut Option<DockUi>) -> Outcome,
) -> Outcome {
    if TURN.get() != Turn::Idle {
        return Outcome::Failed(Failure::Os);
    }
    TURN.set(Turn::Open);
    let mut held = DOCK.take();
    let before = held.as_ref().and_then(|ui| ui.confirmed);
    let mut outcome = run(&mut held);
    while TURN.get() == Turn::Open
        && outcome == Outcome::Done
        && held.as_ref().is_some_and(|ui| ui.wanted.is_some())
    {
        let change = if DISPLAY_CHANGED.replace(false) {
            Change::Display
        } else if let Some(want) = PENDING_PRESENTATION.take() {
            Change::Present(want)
        } else if let Some(change) = PENDING_PREVIEW.take() {
            change
        } else {
            break;
        };
        outcome = apply(&mut held, window, change);
    }
    DISPLAY_CHANGED.set(false);
    PENDING_PREVIEW.set(None);
    PENDING_PRESENTATION.set(None);
    let turn = TURN.replace(Turn::Idle);
    if turn == Turn::Open
        && outcome != Outcome::Failed(Failure::Refused)
        && binding::window(surface).is_some()
    {
        let after = held.as_ref().and_then(|ui| {
            let geometry = ui.confirmed?;
            ui.display.ensure_placed();
            Some(geometry)
        });
        let placed = held
            .as_mut()
            .is_some_and(|ui| std::mem::take(&mut ui.placed));
        if after != before {
            binding::tell(NativeEvent::DockPlaced(after));
        }
        if placed
            && after.is_some()
            && let Some(window) = binding::window(surface)
            && let Ok(id) = u64::try_from(window.0.addr())
        {
            binding::tell(NativeEvent::Anchored(Anchor(WindowRef(id))));
        }
        DOCK.set(held);
    } else {
        if before.is_some() && held.as_ref().is_some_and(|ui| ui.confirmed.is_none()) {
            binding::tell(NativeEvent::DockPlaced(None));
        }
        if held.take().is_some() && turn != Turn::Forgotten {
            presence::hide(window).ok();
        }
    }
    outcome
}

/// A turn holds the dock, so a request now would answer without touching it.
pub(super) fn busy() -> bool {
    TURN.get() != Turn::Idle
}

pub(super) fn proxy_window() -> Option<HWND> {
    PROXY.with_borrow(|bound| {
        bound
            .as_ref()
            .and_then(|(window, gone)| (!gone.get()).then_some(*window))
    })
}

pub(super) fn peek_retry(offer: std::sync::Weak<u64>) {
    if offer.strong_count() != 0 {
        pointer::RETRY.with_borrow_mut(|slot| *slot = offer);
    }
}

/// Enables Retry in the dock's tray for the engine's offer `id`, or greys it out for `None`, and
/// says whether its menu can offer it: the dock has its proxy and an icon that isn't lost. `None`
/// while a turn holds the dock, to ask again.
pub(super) fn offer(id: Option<u64>) -> Option<bool> {
    if busy() {
        return None;
    }
    let held = DOCK.take();
    let shown = held
        .as_ref()
        .is_some_and(|ui| ui.tray.offer(id) && !ui.destroyed.get());
    DOCK.set(held);
    Some(shown)
}

/// The marker's window went, and the dock with it: its proxy goes too, now or as the open turn
/// ends, so nothing takes clicks over a line nobody draws. The proxy's owner detaches it before
/// destroying its window, so that sends no notice of its own.
pub(super) fn forget() {
    if TURN.get() == Turn::Idle {
        drop(DOCK.try_with(Cell::take).ok().flatten());
    } else {
        TURN.set(Turn::Forgotten);
    }
}

/// The binding retires: its proxy goes with its owner, now or as the open turn ends, so it takes no
/// more clicks, and `window`, the dock it placed, hides if Windows lets it.
pub(super) fn retire(window: Option<HWND>) {
    match TURN.get() {
        Turn::Idle => {
            if DOCK.take().is_some()
                && let Some(window) = window
            {
                presence::hide(window).ok();
            }
        }
        Turn::Open => TURN.set(Turn::Retired),
        Turn::Retired | Turn::Forgotten => {}
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use async_channel::TryRecvError;
    use kumochi_protocol::message::GestureId;
    use kumochi_shell_core::presence::exclusion::machine::Slot;
    use windows::Win32::UI::Shell::{NIM_ADD, NIM_DELETE, NOTIFY_ICON_MESSAGE, NOTIFYICONDATAW};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, IsWindow, IsWindowVisible, RegisterWindowMessageW,
        SendMessageW, WINDOW_EX_STYLE, WS_DISABLED, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::super::keys::tests as keys;
    use super::super::tray::tests::NOTIFY;
    use super::*;
    use crate::platform::shell::{KeyEffect, Pick};

    pub(super) const DOCK_SURFACE: SurfaceId = SurfaceId {
        slot: Slot::Dock,
        life: 1,
    };

    /// The proxy's class name is one per process, so the tests that make a proxy take turns.
    pub(in crate::platform::windows) fn turn() -> MutexGuard<'static, ()> {
        static TURN: Mutex<()> = Mutex::new(());
        TURN.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A hidden, disabled top-level window of the test's thread, never shown.
    fn hidden() -> HWND {
        // SAFETY: a system class and no parent, menu or creation data.
        let made = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_DISABLED,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
        };
        made.expect("a hidden window")
    }

    /// `surface`'s dock, made as its first placement makes it: its proxy's window.
    pub(in crate::platform::windows) fn made(surface: SurfaceId) -> HWND {
        let ui = DockUi::new(surface, [58, 21]).expect("a hidden proxy");
        let proxy = ui.proxy.hwnd();
        DOCK.set(Some(ui));
        proxy
    }

    /// Runs `nested` inside an open turn on `surface`'s dock, as the framework's resize wait runs a
    /// posted task inside a placement, and has the turn answer `answer`.
    pub(in crate::platform::windows) fn inside(
        surface: SurfaceId,
        window: HWND,
        answer: Outcome,
        nested: impl FnOnce(),
    ) -> Outcome {
        with_dock(surface, window, |_| {
            nested();
            answer
        })
    }

    pub(in crate::platform::windows) fn alive(window: HWND) -> bool {
        // SAFETY: a plain query of a handle this test holds.
        unsafe { IsWindow(Some(window)) }.as_bool()
    }

    fn destroy(window: HWND) {
        // SAFETY: a window this test made, on its thread.
        unsafe { DestroyWindow(window) }.expect("destroyed");
    }

    fn shown(window: HWND) -> bool {
        // SAFETY: a plain query.
        unsafe { IsWindowVisible(window) }.as_bool()
    }

    #[test]
    fn the_confirmed_peek_ticket_survives_refresh_but_not_a_drag_or_reopen() {
        let _turn = turn();
        let mut ui = DockUi::new(DOCK_SURFACE, [58, 21]).expect("a hidden proxy");
        let open = DockGeometry::new(
            Position::TopCenter,
            [0, 0, 1920, 1080],
            1.0,
            Some(Visibility::Open),
        )
        .expect("a placed peek");
        ui.confirm(open);
        let first = ui.confirmed.unwrap().peek_opening.expect("first opening");
        ui.confirm(open);
        assert_eq!(ui.confirmed.unwrap().peek_opening, Some(first));
        ui.confirm(DockGeometry {
            preview: Some(Position::Center),
            ..open
        });
        assert_eq!(ui.confirmed.unwrap().peek_opening, None);
        ui.confirm(open);
        assert_eq!(
            ui.confirmed.unwrap().peek_opening.map(NonZeroU64::get),
            Some(first.get() + 1)
        );
    }

    #[test]
    fn a_live_dock_can_upload_its_band_through_each_scale_without_recreating_the_proxy() {
        let _turn = turn();
        let mut ui = DockUi::new(DOCK_SURFACE, [58, 21]).expect("a hidden proxy");
        let original_proxy = ui.proxy.hwnd();
        let window = hidden();
        for (scale, envelope) in [
            (1.0, [-1002, -900, 404, 188]),
            (1.25, [-1052, -900, 505, 235]),
            (1.5, [-1103, -900, 606, 282]),
            (1.0, [-1002, -900, 404, 188]),
        ] {
            let geometry = DockGeometry::new(
                Position::TopCenter,
                [-1600, -900, 1600, 900],
                scale,
                Some(Visibility::Open),
            )
            .expect("desktop fits");
            ui.upload(geometry)
                .expect("the live proxy accepts the envelope");
            assert_eq!(binding::bounds(original_proxy), Some(envelope));
        }
        destroy(window);
    }

    pub(in crate::platform::windows) fn on_private_desktop<T>(run: impl FnOnce() -> T) -> T {
        use windows::Win32::System::StationsAndDesktops::{
            CloseDesktop, CreateDesktopW, DESKTOP_CONTROL_FLAGS, DESKTOP_CREATEWINDOW,
            DESKTOP_READOBJECTS, DESKTOP_WRITEOBJECTS, GetThreadDesktop, SetThreadDesktop,
        };
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::core::HSTRING;

        let _turn = turn();
        // SAFETY: queries the calling thread.
        let thread = unsafe { GetCurrentThreadId() };
        // SAFETY: the current thread's borrowed desktop remains live for the test.
        let original = unsafe { GetThreadDesktop(thread) }.expect("current desktop");
        let name = HSTRING::from(format!("kumochi-dock-test-{}", std::process::id()));
        // SAFETY: private test desktop; the access mask deliberately excludes switching the display.
        let desktop = unsafe {
            CreateDesktopW(
                &name,
                PCWSTR::null(),
                None,
                DESKTOP_CONTROL_FLAGS::default(),
                DESKTOP_CREATEWINDOW.0 | DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0,
                None,
            )
        }
        .expect("private desktop");
        // SAFETY: only attaches this windowless thread; the input desktop never changes.
        unsafe { SetThreadDesktop(desktop) }.expect("test thread attached");
        let result = run();
        // SAFETY: the test windows have dropped; the original thread desktop remains live.
        unsafe { SetThreadDesktop(original) }.expect("thread restored");
        // SAFETY: the test created this desktop and no thread is attached now.
        unsafe { CloseDesktop(desktop) }.expect("private desktop released");
        result
    }

    #[test]
    fn a_stationary_proxy_gives_windows_the_current_mask_at_every_placement() {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::UI::WindowsAndMessaging::WindowFromPoint;

        let hits = on_private_desktop(|| {
            let mut ui = DockUi::new(DOCK_SURFACE, [1, 1]).expect("test proxy");
            [
                (0, None),
                (0, Some(Visibility::Rest)),
                (24, Some(Visibility::Rest)),
                (24, Some(Visibility::Open)),
                (24, Some(Visibility::Rest)),
            ]
            .map(|(offset, visibility)| {
                let g =
                    DockGeometry::new(Position::TopCenter, [offset, 0, 800, 600], 1.0, visibility)
                        .expect("fits");
                ui.upload(g).expect("uploaded");
                if visibility.is_none() {
                    ui.proxy.show().expect("shown only on the private desktop");
                }
                [(400, 8), (400, 40), (400, 100), (240, 65)].map(|(x, y)| {
                    // SAFETY: a hit test on the private desktop, without moving the pointer.
                    (unsafe { WindowFromPoint(POINT { x: x + offset, y }) }) == ui.proxy.hwnd()
                })
            })
        });
        assert_eq!(
            hits,
            [
                [false, false, false, false],
                [true, false, false, false],
                [true, false, false, false],
                [true, true, true, false],
                [true, false, false, false],
            ]
        );
    }

    fn with_peek(run: impl FnOnce(HWND, Presentation, NonZeroU64)) {
        use kumochi_shell_core::presence::role::{Report, Role};
        use kumochi_shell_core::presence::surface::Binding;

        on_private_desktop(|| {
            let window = binding::tests::Window::top_level();
            let _marker = binding::tests::dock_under(window.0);
            let mut bind = Binding::new(Slot::Dock);
            let request = bind
                .bind(Report::wired(&[Role::Surfaces]), Instant::now())
                .expect("wired");
            assert_eq!(request.surface, DOCK_SURFACE);
            assert_eq!(
                binding::run(request, None).map(|r| r.outcome),
                Some(Outcome::Done)
            );
            let geometry = DockGeometry::new(
                Position::TopCenter,
                [0, 0, 800, 600],
                1.0,
                Some(Visibility::Open),
            )
            .expect("fits");
            let want = Presentation {
                panel: None,
                peek: Some(Visibility::Open),
            };
            assert_eq!(
                with_dock(DOCK_SURFACE, window.0, |held| {
                    let mut ui = DockUi::new(DOCK_SURFACE, [1, 1]).expect("test proxy");
                    ui.wanted = Some(geometry.position);
                    ui.picture.request(want);
                    let outcome = ui.place(window.0, geometry);
                    *held = Some(ui);
                    outcome
                }),
                Outcome::Done
            );
            run(window.0, want, shown_opening());
            let request = bind.retire().expect("bound");
            assert_eq!(
                binding::run(request, None).map(|r| r.outcome),
                Some(Outcome::Done)
            );
        });
    }

    fn shown_opening() -> NonZeroU64 {
        let PeekOpening::Shown(opening) = peek_opening() else {
            panic!("expected a shown peek");
        };
        opening
    }

    #[test]
    fn a_busy_turn_defers_speech_for_the_live_opening_but_not_for_a_closed_one() {
        use std::sync::Arc;

        use super::super::announce::deliver;
        use crate::platform::shell::Announcement;

        with_peek(|window, _, opening| {
            let owner = Arc::new(());
            let said = Announcement::fixture(opening, &owner);
            let calls = Cell::new(0);
            let now = Instant::now();
            let try_delivery = || {
                deliver(
                    &said,
                    None,
                    now + Duration::from_secs(60),
                    |target, word| {
                        assert_eq!((target, word), (window, "Ready"));
                        calls.set(calls.get() + 1);
                        Ok(())
                    },
                )
            };
            assert_eq!(
                inside(DOCK_SURFACE, window, Outcome::Done, || {
                    assert_eq!(try_delivery(), None);
                }),
                Outcome::Done
            );
            assert_eq!((try_delivery(), calls.get()), (Some(true), 1));
            assert_eq!(
                inside(DOCK_SURFACE, window, Outcome::Done, || {
                    assert_eq!(try_delivery(), None);
                    present(Presentation::default());
                }),
                Outcome::Done
            );
            assert_eq!((try_delivery(), calls.get()), (Some(true), 1));
        });
    }

    #[test]
    fn hiding_a_still_bound_overlay_retires_its_opening_at_readback_and_placement() {
        with_peek(|window, want, first| {
            let bounds = binding::bounds(window);
            presence::hide(window).expect("hidden without moving");
            assert_eq!(binding::bounds(window), bounds);
            assert_eq!(peek_opening(), PeekOpening::Closed);
            present(want);
            let second = shown_opening();
            assert_ne!(first, second);

            presence::hide(window).expect("hidden without moving");
            present(want);
            let third = shown_opening();
            assert_ne!(second, third);
            assert_eq!(binding::bounds(window), bounds);
        });
    }

    #[test]
    fn an_accepted_root_quit_drops_a_queued_alert_before_native_teardown() {
        use kumochi_shell_core::link::LinkHandle;
        use std::sync::Arc;

        use super::super::announce::deliver;
        use crate::platform::backstop::{Backstop, Limit};
        use crate::platform::shell::{Announcement, Begun, Quit};

        with_peek(|_, _, opening| {
            let live = Arc::new(());
            let said = Announcement::fixture(opening, &live);
            let now = Instant::now();
            let long = Duration::from_secs(60);
            let backstop = Backstop::arm(Limit::Start(now), long, long, |_| {}).expect("backstop");
            let link = LinkHandle::detached();
            let quit = Quit::new(backstop, Some(link.clone()));
            assert_eq!(
                deliver(&said, Some(&link), now, |_, _| panic!("expired alert")),
                Some(true)
            );
            assert!(matches!(quit.begin(), Some(Begun::Finish(_))));
            assert_eq!(peek_opening(), PeekOpening::Shown(opening));
            assert_eq!(
                deliver(&said, Some(&link), now + long, |_, _| panic!("quit alert")),
                Some(true)
            );

            let link = LinkHandle::detached();
            link.mark_restarting();
            assert!(!link.is_quitting());
            assert_eq!(
                deliver(&said, Some(&link), now + long, |_, _| panic!(
                    "restart alert"
                )),
                Some(true)
            );
        });
    }

    #[test]
    fn the_hidden_proxy_routes_only_confirmed_idle_pointer_input() {
        use kumochi_shell_core::presence::wanted::PeekEvent::{BarTapped, HoverEntered, HoverLeft};
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::Controls::WM_MOUSELEAVE;
        use windows::Win32::UI::WindowsAndMessaging::{
            SetMessageExtraInfo, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
        };

        let _turn = turn();
        let mut ui = DockUi::new(DOCK_SURFACE, [404, 188]).expect("a hidden proxy");
        let geometry = |left| {
            DockGeometry::new(
                Position::TopCenter,
                [left, -900, 1440, 900],
                1.0,
                Some(Visibility::Open),
            )
            .expect("the desktop fits")
        };
        let g = geometry(-1440);
        ui.upload(g).expect("mask uploaded without showing");
        ui.pointer.set(Some(g));
        let proxy = ui.proxy.hwnd();
        assert!(!shown(proxy));
        let (notices, told) = async_channel::unbounded();
        binding::watch(notices);
        let point = |x: isize, y: isize| LPARAM(x | (y << 16));
        let bar = point(202, 4);
        let card = point(62, 94);
        let send = |message, point| {
            // SAFETY: an integer-only message to this thread's hidden test proxy.
            unsafe { SendMessageW(proxy, message, None, Some(point)) };
        };
        let pointer = |expected| {
            assert!(matches!(told.try_recv(), Ok(NativeEvent::Pointer(got)) if got == expected));
        };
        let empty = || assert_eq!(told.try_recv().err(), Some(TryRecvError::Empty));
        send(WM_MOUSEMOVE, bar);
        send(WM_MOUSEMOVE, bar);
        send(WM_LBUTTONDOWN, card);
        send(WM_LBUTTONUP, card);
        send(WM_MOUSELEAVE, LPARAM(0));
        pointer(HoverEntered);
        assert!(matches!(told.try_recv(), Ok(NativeEvent::PeekClicked)));
        pointer(HoverLeft);
        empty();

        let link = point(202, 124);
        let first = std::sync::Arc::new(7);
        let stale = std::sync::Arc::downgrade(&first);
        peek_retry(std::sync::Weak::clone(&stale));
        send(WM_MOUSEMOVE, link);
        pointer(HoverEntered);
        send(WM_LBUTTONDOWN, link);
        drop(first);
        let next = std::sync::Arc::new(8);
        peek_retry(std::sync::Arc::downgrade(&next));
        peek_retry(stale);
        send(WM_LBUTTONUP, link);
        empty();
        send(WM_LBUTTONDOWN, link);
        send(WM_LBUTTONUP, link);
        assert!(matches!(
            told.try_recv(),
            Ok(NativeEvent::Picked(Pick::Retry(8)))
        ));
        drop(next);
        send(WM_MOUSELEAVE, LPARAM(0));
        pointer(HoverLeft);

        // Give the handler the metadata Windows attaches to a promoted touch message.
        for message in [WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_LBUTTONUP] {
            // SAFETY: a thread-local integer tag; the previous value is restored below.
            let prior = unsafe { SetMessageExtraInfo(LPARAM(0xff51_5780_usize.cast_signed())) };
            let handled = ui.pointer.message(proxy, message, WPARAM(1), bar);
            // SAFETY: restores this same thread's previous tag before checking the answer.
            unsafe { SetMessageExtraInfo(prior) };
            assert_eq!(handled, Some(LRESULT(0)));
        }
        pointer(BarTapped);
        empty();

        drag_from_hidden_proxy(&ui, &told);
        watchdog_from_hidden_proxy(&ui, &told);

        send(WM_LBUTTONDOWN, card);
        inside(DOCK_SURFACE, proxy, Outcome::Done, || {
            send(WM_MOUSEMOVE, bar);
            send(WM_LBUTTONUP, card);
            send(WM_LBUTTONDOWN, card);
        });
        send(WM_LBUTTONUP, card);
        empty();

        let moved = geometry(-1500);
        ui.upload(moved).expect("moved before confirmation");
        send(WM_MOUSEMOVE, bar);
        send(WM_LBUTTONDOWN, card);
        send(WM_LBUTTONUP, card);
        empty();
        ui.pointer.set(Some(moved));
        send(WM_LBUTTONDOWN, card);
        send(WM_LBUTTONUP, card);
        assert!(matches!(told.try_recv(), Ok(NativeEvent::PeekClicked)));
        empty();
        assert!(!shown(proxy));
    }

    fn drag_from_hidden_proxy(ui: &DockUi, told: &async_channel::Receiver<NativeEvent>) {
        use kumochi_protocol::message::{DockEdge, DockPosition};
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::Controls::WM_MOUSELEAVE;
        use windows::Win32::UI::WindowsAndMessaging::{
            WM_CANCELMODE, WM_CAPTURECHANGED, WM_DISPLAYCHANGE, WM_LBUTTONDOWN, WM_LBUTTONUP,
            WM_MOUSEMOVE, WM_RBUTTONUP,
        };
        let send = |msg: u32, x: isize, y: isize| {
            ui.pointer.message(
                ui.proxy.hwnd(),
                msg,
                WPARAM(usize::from(msg == WM_MOUSEMOVE)),
                LPARAM(x | (y << 16)),
            )
        };
        send(WM_LBUTTONDOWN, 202, 40); // the corridor
        let timer = pointer::native::TIMER
            .get()
            .expect("mouse press armed its timer");
        send(WM_MOUSEMOVE, 208, 40);
        assert_eq!(
            ui.pointer.preview(),
            Some(Position::Along {
                edge: DockEdge::Top,
                permille: 505
            })
        );
        send(WM_MOUSELEAVE, 0, 0);
        send(WM_MOUSEMOVE, 202, 896);
        send(WM_LBUTTONUP, 202, 896);
        let Ok(NativeEvent::BarReleased {
            from: Position::TopCenter,
            position: DockPosition::BottomCenter,
            stamp,
        }) = told.try_recv()
        else {
            panic!("expected the initiating release")
        };
        assert_eq!(
            pointer::native::TIMER.get(),
            None,
            "release disarmed its timer"
        );
        send(WM_CAPTURECHANGED, 0, 0);
        assert_eq!(
            ui.pointer.preview(),
            Some(Position::Along {
                edge: DockEdge::Bottom,
                permille: 500
            })
        );
        ui.pointer.settle(stamp);
        assert_eq!(ui.pointer.preview(), None);
        send(WM_LBUTTONDOWN, 202, 4);
        assert_ne!(
            pointer::native::TIMER.get(),
            Some(timer),
            "a newer press never reuses the timer"
        );
        send(WM_MOUSEMOVE, 208, 4);
        pointer::native::CANCEL_QUEUED.set(true);
        send(WM_LBUTTONUP, 202, 896);
        pointer::native::CANCEL_QUEUED.set(false);
        assert_eq!(ui.pointer.preview(), None);
        assert_eq!(pointer::native::TIMER.get(), None);
        for loss in [
            WM_CANCELMODE,
            WM_CAPTURECHANGED,
            WM_DISPLAYCHANGE,
            WM_RBUTTONUP,
            windows::Win32::UI::WindowsAndMessaging::WM_WTSSESSION_CHANGE,
            kumochi_shell_core::platform::keys::dispatch::DESKTOP_SWITCHED,
        ] {
            send(WM_LBUTTONDOWN, 202, 4);
            send(WM_MOUSEMOVE, 208, 4);
            send(loss, 0, 0);
            send(WM_LBUTTONUP, 202, 4);
            assert_eq!(pointer::native::TIMER.get(), None);
            assert_eq!(ui.pointer.preview(), None);
        }
        assert_eq!(
            told.try_recv().err(),
            Some(TryRecvError::Empty),
            "no click or lost save"
        );
    }

    fn watchdog_from_hidden_proxy(ui: &DockUi, told: &async_channel::Receiver<NativeEvent>) {
        use pointer::native::{REAL_MOUSE, SAMPLE, TIMER};
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            MSG, PM_REMOVE, PeekMessageW, PostMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
            WM_TIMER,
        };
        let send = |msg, w, x: isize, y: isize| {
            ui.pointer
                .message(ui.proxy.hwnd(), msg, WPARAM(w), LPARAM(x | (y << 16)))
        };
        let tick = || send(WM_TIMER, TIMER.get().expect("timer armed"), 0, 0);
        let proxy = ui.proxy.hwnd();
        let queue_up = |x: isize, y: isize| {
            // SAFETY: integer-only message queued to this test's hidden proxy, never desktop input.
            unsafe { PostMessageW(Some(proxy), WM_LBUTTONUP, WPARAM(0), LPARAM(x | (y << 16))) }
                .expect("queued");
        };
        let dispatch_up = || {
            let mut msg = MSG::default();
            // SAFETY: take only our queued up, which the watchdog must have left in the queue.
            let found = unsafe {
                PeekMessageW(
                    &raw mut msg,
                    Some(proxy),
                    WM_LBUTTONUP,
                    WM_LBUTTONUP,
                    PM_REMOVE,
                )
            }
            .as_bool();
            assert!(found && msg.hwnd == proxy && msg.message == WM_LBUTTONUP);
            ui.pointer
                .message(proxy, msg.message, msg.wParam, msg.lParam)
        };
        for reading in [None, Some(false)] {
            SAMPLE.set(reading);
            send(WM_LBUTTONDOWN, 1, 202, 40);
            assert_eq!(TIMER.get(), None, "ineligible press never starts a drag");
            send(WM_LBUTTONUP, 0, 202, 40);
            assert!(matches!(told.try_recv(), Ok(NativeEvent::PeekClicked)));
            assert_eq!(told.try_recv().err(), Some(TryRecvError::Empty));
        }
        let press = |y| {
            SAMPLE.set(Some(true));
            send(WM_LBUTTONDOWN, 1, 202, y);
            SAMPLE.set(Some(false));
        };
        press(40);
        queue_up(202, 40);
        tick();
        dispatch_up();
        assert!(
            matches!(told.try_recv(), Ok(NativeEvent::PeekClicked)),
            "the queued corridor up remains its original click"
        );
        assert_eq!(TIMER.get(), None);
        press(4);
        send(WM_MOUSEMOVE, 1, 208, 4);
        queue_up(202, 896);
        tick();
        dispatch_up();
        let Ok(NativeEvent::BarReleased {
            from: Position::TopCenter,
            position: kumochi_protocol::message::DockPosition::BottomCenter,
            stamp,
        }) = told.try_recv()
        else {
            panic!("a queued captured up saves its exact drop");
        };
        assert_eq!(TIMER.get(), None);
        ui.pointer.settle(stamp);
        send(WM_LBUTTONUP, 0, 202, 896);
        assert_eq!(told.try_recv().err(), Some(TryRecvError::Empty));
        for (queued, posted) in [(false, false), (true, false), (true, true)] {
            press(4);
            send(WM_MOUSEMOVE, 1, 208, 4);
            if queued {
                queue_up(202, 896);
            }
            tick();
            if queued {
                if posted {
                    REAL_MOUSE.set(false);
                    dispatch_up();
                    REAL_MOUSE.set(true);
                } else {
                    tick();
                    dispatch_up();
                }
            }
            assert_eq!(TIMER.get(), None, "no compositor frame needed to disarm");
            assert_eq!(ui.pointer.preview(), None);
            send(WM_LBUTTONUP, 0, 202, 896);
        }
        assert_eq!(
            told.try_recv().err(),
            Some(TryRecvError::Empty),
            "no fabricated or late save"
        );
        SAMPLE.set(Some(true));
    }

    #[test]
    fn a_proxy_that_cannot_hide_or_accept_an_empty_mask_is_refused() {
        let _turn = turn();
        let mut ui = DockUi::new(DOCK_SURFACE, [8, 8]).expect("a hidden proxy");
        let window = hidden();
        let detached = Proxy::detached(None, Rc::default(), Box::new(|_, _, _, _| None));
        let live = std::mem::replace(&mut ui.proxy, detached);
        let outcome = ui.close(window);
        ui.proxy = live;
        assert_eq!(outcome, Outcome::Failed(Failure::Refused));
        assert!(!shown(window) && !shown(ui.proxy.hwnd()));
        destroy(window);
    }

    #[test]
    fn a_dock_that_refuses_every_move_fails_after_all_its_attempts_and_its_proxy_never_shows() {
        let _turn = turn();
        let gone = hidden();
        destroy(gone);
        let mut ui = DockUi::new(DOCK_SURFACE, [58, 21]).expect("a hidden proxy");
        let g = DockGeometry::new(
            Position::TopCenter,
            [0, 0, 800, 600],
            1.0,
            Some(Visibility::Rest),
        )
        .expect("desktop fits");
        assert_eq!(ui.place(gone, g), Outcome::Failed(Failure::Os));
        assert_eq!(ui.confirmed, None, "no placement was published");
        assert!(!shown(ui.proxy.hwnd()), "the proxy was never shown");
    }

    #[test]
    fn a_close_sent_to_the_proxy_leaves_it_and_tells_nothing() {
        let _turn = turn();
        let (notices, told) = async_channel::unbounded();
        binding::watch(notices);
        let proxy = made(DOCK_SURFACE);
        // SAFETY: a message to this thread's live window, handled before the call returns.
        unsafe { SendMessageW(proxy, WM_CLOSE, None, None) };
        assert!(alive(proxy), "a close from elsewhere does nothing");
        assert_eq!(told.try_recv().err(), Some(TryRecvError::Empty));
        drop(DOCK.take());
        assert!(!alive(proxy), "its owner's drop destroys it");
    }

    #[test]
    fn a_proxy_destroyed_from_outside_is_told_once_and_the_next_place_finds_it_gone() {
        let _turn = turn();
        let (notices, told) = async_channel::unbounded();
        binding::watch(notices);
        let ui = DockUi::new(DOCK_SURFACE, [58, 21]).expect("a hidden proxy");
        let proxy = ui.proxy.hwnd();
        DOCK.set(Some(ui));
        destroy(proxy);
        assert!(
            matches!(
                told.try_recv(),
                Ok(NativeEvent::Destroyed(surface)) if surface == DOCK_SURFACE
            ),
            "the surface's end is told"
        );
        assert_eq!(told.try_recv().err(), Some(TryRecvError::Empty), "once");
        let window = hidden();
        assert_eq!(
            place_in(window, DOCK_SURFACE, Position::TopCenter),
            Outcome::Failed(Failure::Gone)
        );
        assert!(!shown(window), "nothing was moved or shown");
        destroy(window);
        // Before the turn ends: the class goes with the proxy's owner.
        drop(DOCK.take());
    }

    #[test]
    fn cleanup_reports_stay_open_until_a_nested_retire_drops_its_dock() {
        let _turn = turn();
        let (reports, read) = async_channel::unbounded();
        watch_cleanup(reports);
        let proxy = made(DOCK_SURFACE);
        let window = hidden();
        let outcome = inside(DOCK_SURFACE, window, Outcome::Done, || {
            retire(Some(window));
            finish_cleanup();
            assert!(alive(proxy), "the outer turn still holds its proxy");
            assert_eq!(read.try_recv(), Err(TryRecvError::Empty));
        });
        destroy(window);
        assert_eq!(outcome, Outcome::Done);
        assert!(!alive(proxy), "the outer turn dropped the retired proxy");
        assert_eq!(read.try_recv(), Err(TryRecvError::Closed));
    }

    thread_local! {
        /// Whether the proxy's window lived when the tests' notification area deleted its icon.
        static DELETED: Cell<Option<bool>> = const { Cell::new(None) };
        /// The tests' notification area refuses every add from now on.
        static REFUSES: Cell<bool> = const { Cell::new(false) };
    }

    /// The tests' notification area: it records its deletes, and takes everything else but adds
    /// while `REFUSES` is set.
    fn notify(message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> bool {
        if message == NIM_DELETE {
            DELETED.set(Some(alive(data.hWnd)));
        }
        message != NIM_ADD || !REFUSES.get()
    }

    /// Explorer's restart notice, sent only to the test's own proxy.
    fn taskbar_created(proxy: HWND) {
        // SAFETY: a plain call with a literal name.
        let message = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        // SAFETY: a message with no pointers to this thread's live window.
        unsafe { SendMessageW(proxy, message, None, None) };
    }

    #[test]
    fn a_docks_drop_forgets_its_tray_while_the_proxy_lives() {
        let _turn = turn();
        NOTIFY.set(notify);
        let proxy = made(DOCK_SURFACE);
        drop(DOCK.take());
        assert!(!alive(proxy), "the proxy went");
        assert_eq!(DELETED.get(), Some(true), "its icon went first");
    }

    #[test]
    fn a_docks_drop_ends_its_hold_and_gives_its_escape_back() {
        let _turn = turn();
        let told = keys::wired(keys::ready());
        made(DOCK_SURFACE);
        let held = DOCK.take().expect("made");
        keys::hold(held.keys.as_deref().expect("wired"), Instant::now());
        assert!(keys::talk_held());
        drop(held);
        assert!(!keys::talk_held(), "given back as it dropped");
        assert_eq!(
            keys::heard(&told),
            [
                (1, KeyEffect::Recognized(GestureId(1))),
                (1, KeyEffect::Ended(GestureId(1)))
            ]
        );
    }

    #[test]
    fn a_dropped_dock_clears_only_its_own_proxy_for_capture() {
        let _turn = turn();
        let ui = DockUi::new(DOCK_SURFACE, [58, 21]).expect("a hidden proxy");
        let other = hidden();
        PROXY.set(Some((other, Rc::default())));
        drop(ui);
        let named = PROXY.with_borrow(|proxy| proxy.as_ref().map(|(hwnd, _)| *hwnd));
        assert_eq!(named, Some(other), "another proxy's entry stays");
        drop(DockUi::new(DOCK_SURFACE, [58, 21]).expect("a hidden proxy"));
        assert!(PROXY.with_borrow(Option::is_none), "its own goes");
        destroy(other);
    }

    #[test]
    fn a_rebuilt_docks_holds_stay_newer_under_its_own_stamp() {
        let _turn = turn();
        let told = keys::wired(keys::ready());
        made(DOCK_SURFACE);
        let first = DOCK.take().expect("made");
        let first_keys = first.keys.as_deref().expect("wired");
        let due = keys::hold(first_keys, Instant::now());
        keys::release(first_keys, due);
        drop(first);
        made(DOCK_SURFACE);
        let second = DOCK.take().expect("made");
        keys::hold(
            second.keys.as_deref().expect("wired"),
            due + Duration::from_secs(5),
        );
        drop(second);
        // The fence ends its last hold again on each reset, the first dock's disarm included.
        assert_eq!(
            keys::heard(&told),
            [
                (1, KeyEffect::Recognized(GestureId(1))),
                (1, KeyEffect::Ended(GestureId(1))),
                (1, KeyEffect::Ended(GestureId(1))),
                (2, KeyEffect::Recognized(GestureId(2))),
                (2, KeyEffect::Ended(GestureId(2)))
            ]
        );
    }

    #[test]
    fn an_offer_is_shown_only_for_a_live_reachable_tray() {
        let _turn = turn();
        let (notices, told) = async_channel::unbounded();
        binding::watch(notices);
        NOTIFY.set(notify);
        assert_eq!(offer(Some(1)), Some(false), "no dock");
        REFUSES.set(true);
        made(DOCK_SURFACE);
        assert!(
            matches!(told.try_recv(), Ok(NativeEvent::TrayLost(_))),
            "a refused icon is told"
        );
        assert_eq!(offer(Some(1)), Some(false), "and offers nothing");
        drop(DOCK.take());
        REFUSES.set(false);
        let proxy = made(DOCK_SURFACE);
        assert_eq!(offer(Some(1)), Some(true), "a live tray");
        REFUSES.set(true);
        taskbar_created(proxy);
        assert!(
            matches!(told.try_recv(), Ok(NativeEvent::TrayLost(_))),
            "a refused re-add is told"
        );
        assert_eq!(offer(Some(1)), Some(false), "a lost icon offers nothing");
        drop(DOCK.take());
        assert_eq!(offer(Some(1)), Some(false), "nor a dropped dock");
        REFUSES.set(false);
        let proxy = made(DOCK_SURFACE);
        destroy(proxy);
        assert_eq!(offer(Some(1)), Some(false), "nor a dock whose proxy went");
        drop(DOCK.take());
    }

    #[test]
    fn a_tray_message_inside_a_turn_still_reaches_the_pump() {
        let _turn = turn();
        let (notices, told) = async_channel::unbounded();
        binding::watch(notices);
        NOTIFY.set(notify);
        let proxy = made(DOCK_SURFACE);
        REFUSES.set(true);
        let window = hidden();
        inside(DOCK_SURFACE, window, Outcome::Done, || {
            taskbar_created(proxy);
            assert_eq!(offer(Some(1)), None, "the turn holds the dock");
        });
        assert!(
            matches!(told.try_recv(), Ok(NativeEvent::TrayLost(_))),
            "the tray told the pump inside the turn"
        );
        destroy(window);
    }

    pub(in crate::platform::windows) fn confirm_hidden(
        surface: SurfaceId,
        window: HWND,
    ) -> DockGeometry {
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};

        let geometry = DockGeometry::new(
            Position::TopCenter,
            [0, 0, 800, 600],
            1.0,
            Some(Visibility::Rest),
        )
        .expect("fixture area fits");
        let [x, y, width, height] = geometry.envelope;
        // SAFETY: only moves and sizes the fixture's hidden window, without activating or showing it.
        unsafe {
            SetWindowPos(
                window,
                None,
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
        .expect("hidden overlay sized");
        assert_eq!(binding::bounds(window), Some(geometry.envelope));
        assert_eq!(
            with_dock(surface, window, |held| {
                let ui = held.as_mut().expect("made dock");
                let geometry = ui.picture.current().place(geometry);
                ui.upload(geometry).expect("hidden proxy mask");
                assert_eq!(binding::bounds(ui.proxy.hwnd()), Some(geometry.proxy));
                ui.wanted = Some(geometry.position);
                ui.confirmed = Some(geometry);
                Outcome::Done
            }),
            Outcome::Done
        );
        geometry
    }

    /// One more turn that placed the hidden dock where it already was, as a pass whose
    /// `DockUi::place` confirmed does, without showing it.
    pub(in crate::platform::windows) fn placed_again(surface: SurfaceId, window: HWND) {
        let placed = with_dock(surface, window, |held| {
            held.as_mut().expect("made dock").placed = true;
            Outcome::Done
        });
        assert_eq!(placed, Outcome::Done);
    }
}
