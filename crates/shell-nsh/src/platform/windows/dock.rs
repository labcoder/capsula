//! The dock on the UI thread: the bound main window is the dock, and the core's hit proxy takes
//! the pointer over its line. The core's `Line` brings both to a placement in its order, the
//! proxy's mask, then the window, then the proxy, with all its attempts in one turn; each answer
//! says what Windows read back. Nothing here waits, but the framework's `WM_SIZE` does: it waits up
//! to 16 ms for the engine's layout and runs every posted task that arrives meanwhile, so a request
//! can run inside a placement. Each turn takes the dock out for its duration, and a request that
//! finds it out answers or marks the turn instead of touching the dock.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use kumochi_shell_core::platform::presence::{self, Proxy, WindowError};
use kumochi_shell_core::presence::geometry::Position;
use kumochi_shell_core::presence::line::machine::{
    Attempt, Line, LineFrame, ROW_SPANS, Surfaces, slot,
};
use kumochi_shell_core::presence::surface::{Failure, Outcome, SurfaceId};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::WindowsAndMessaging::{WM_CLOSE, WM_NCDESTROY};

use super::binding;
use super::keys::KeysUi;
use super::tray::TrayState;
use super::watch::Display;
use crate::platform::shell::{DockGeometry, NativeEvent};

/// The dock's native half for one bound surface, made at its first placement.
struct DockUi {
    display: Rc<Display>,
    surface: SurfaceId,
    /// Made before the proxy, whose messages they read first.
    keys: Option<Rc<KeysUi>>,
    proxy: Proxy,
    line: Line,
    confirmed: Option<DockGeometry>,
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

thread_local! {
    /// The dock between turns.
    static DOCK: Cell<Option<DockUi>> = const { Cell::new(None) };
    static TURN: Cell<Turn> = const { Cell::new(Turn::Idle) };
    static DISPLAY_CHANGED: Cell<bool> = const { Cell::new(false) };
    /// The proxy's window and destruction witness while its dock lives, for capture receipts,
    /// which a dock turn doesn't hold up.
    pub(super) static PROXY: RefCell<Option<(HWND, Rc<Cell<bool>>)>> = const { RefCell::new(None) };
}

impl DockUi {
    /// The proxy for `surface`, hidden, with a mask for the line's band at `scale`, and the tray
    /// icon on it, and the keys, unarmed. It ignores a close sent from anywhere; its window's
    /// destruction from outside is told to the pump as the surface's end.
    fn new(surface: SurfaceId, scale: f32) -> Result<Self, WindowError> {
        let destroyed = Rc::new(Cell::new(false));
        let tray = Rc::new(TrayState::new());
        let keys = KeysUi::new().map(Rc::new);
        let display = Rc::new(Display::default());
        let messages: presence::Messages = {
            let display = Rc::clone(&display);
            let (tray, destroyed, keys) = (Rc::clone(&tray), Rc::clone(&destroyed), keys.clone());
            Box::new(move |hwnd, message, wparam, lparam| {
                display.message(message);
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
        let proxy = Proxy::new(slot(scale), Rc::clone(&destroyed), messages)?;
        tray.install(proxy.hwnd());
        PROXY.set(Some((proxy.hwnd(), Rc::clone(&destroyed))));
        Ok(Self {
            display,
            surface,
            keys,
            proxy,
            line: Line::default(),
            confirmed: None,
            wanted: None,
            destroyed,
            tray,
        })
    }
}

impl Drop for DockUi {
    /// The keys stop first, then the icon goes, while the proxy's window they name still lives.
    fn drop(&mut self) {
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

/// What a placement brings into line: the proxy, and `window`, the dock.
struct Desktop<'proxy> {
    proxy: &'proxy mut Proxy,
    window: HWND,
}

impl Surfaces for Desktop<'_> {
    type Error = WindowError;

    fn upload(&mut self, frame: &LineFrame) -> Result<(), WindowError> {
        let spans = |y| frame.row_spans(y);
        match self.proxy.reshape(frame.hit, spans) {
            Ok(_) if binding::bounds(self.proxy.hwnd()) == Some(frame.hit) => Ok(()),
            Ok(_) | Err(WindowError::MaskSize) => {
                self.proxy.replace_mask(frame.hit, spans).map(drop)
            }
            Err(error) => Err(error),
        }
    }

    fn move_overlay(&mut self, overlay: [i32; 4]) -> Result<(), WindowError> {
        Ok(presence::place(self.window, overlay)?)
    }

    fn show(&mut self, _index: usize) -> Result<(), WindowError> {
        self.proxy.show()
    }

    fn hide_overlay(&mut self) -> Result<(), WindowError> {
        Ok(presence::hide(self.window)?)
    }

    fn hide_proxy(&mut self) -> Result<(), WindowError> {
        self.proxy.hide()
    }

    fn clear_mask(&mut self, hit: [i32; 4]) -> Result<(), WindowError> {
        self.proxy.reshape(hit, |_| [None; ROW_SPANS]).map(drop)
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
        let Ok(scale) = presence::scale(window) else {
            return Outcome::Failed(Failure::Os);
        };
        if held.as_ref().is_none_or(|ui| ui.surface != surface) {
            *held = DockUi::new(surface, scale).ok();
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
        place_line(ui, window, position, scale)
    })
}

fn place_line(ui: &mut DockUi, window: HWND, position: Position, scale: f32) -> Outcome {
    let Ok(area) = presence::primary_work_area() else {
        return Outcome::Failed(Failure::Os);
    };
    let geometry = DockGeometry::new(position, area, scale);
    ui.line.request(geometry.placement);
    let result = attempt(ui, window);
    ui.confirmed = if result == Outcome::Done {
        Some(geometry)
    } else {
        ui.confirmed
            .filter(|old| ui.line.accepted_frame() == Some(old.placement.frame))
    };
    result
}

/// Re-place only an already visible line. A display message nested in a placement belongs to
/// that same turn, after its current native calls return.
pub(super) fn display_changed(surface: SurfaceId, window: HWND) {
    if busy() {
        DISPLAY_CHANGED.set(true);
        return;
    }
    let result = with_dock(surface, window, |held| refresh(held, window));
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
    if let Some(old) = ui.confirmed
        && binding::bounds(ui.proxy.hwnd()) != Some(old.placement.frame.hit)
    {
        ui.line.pull_mask(old.placement.frame.hit);
    }
    ui.line.pull_overlay();
    ui.line.reclaim();
    let result = presence::scale(window).map_or(Outcome::Failed(Failure::Os), |scale| {
        place_line(ui, window, position, scale)
    });
    if result != Outcome::Done {
        ui.confirmed = None;
        if ui
            .line
            .close(&mut Desktop {
                proxy: &mut ui.proxy,
                window,
            })
            .is_err()
        {
            return Outcome::Failed(Failure::Refused);
        }
    }
    result
}

/// The line's attempts at its request, then a readback of both windows: a placement Windows
/// doesn't show topmost is closed and failed.
fn attempt(ui: &mut DockUi, window: HWND) -> Outcome {
    let mut desktop = Desktop {
        proxy: &mut ui.proxy,
        window,
    };
    let placed = loop {
        // shortcut: `Line` logs its failures on the UI thread through a synchronous writer, and so
        // do `Proxy`'s and `HitMask`'s drops (fixed text and a code) as `retire` and `forget` drop
        // the dock; upgrade when OSC-1214 returns them through `Attempt` and the drops report.
        match ui.line.attempt(&mut desktop) {
            Attempt::Placed(placement) => break placement,
            Attempt::Failed { retry: true, .. } => {}
            Attempt::Failed { .. } | Attempt::Idle => return Outcome::Failed(Failure::Os),
            Attempt::Stranded(_) => return Outcome::Failed(Failure::Refused),
        }
    };
    if presence::shown_topmost(window)
        && !ui.destroyed.get()
        && presence::shown_topmost(desktop.proxy.hwnd())
        && binding::bounds(window) == Some(placed.layout.overlay)
        && binding::bounds(desktop.proxy.hwnd()) == Some(placed.frame.hit)
    {
        ui.tray.position.set(placed.index);
        return Outcome::Done;
    }
    match ui.line.close(&mut desktop) {
        Ok(()) => Outcome::Failed(Failure::Os),
        Err(_) => Outcome::Failed(Failure::Refused),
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
        let mut desktop = Desktop {
            proxy: &mut ui.proxy,
            window,
        };
        ui.confirmed = None;
        ui.wanted = None;
        match ui.line.close(&mut desktop) {
            Ok(()) if !presence::shown(window) => Outcome::Done,
            Ok(()) => Outcome::Failed(Failure::Os),
            Err(_) => Outcome::Failed(Failure::Refused),
        }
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
    if let Some(ui) = &held {
        ui.display.end();
    }
    let mut outcome = run(&mut held);
    while DISPLAY_CHANGED.replace(false) && TURN.get() == Turn::Open && outcome == Outcome::Done {
        outcome = refresh(&mut held, window);
    }
    let turn = TURN.replace(Turn::Idle);
    if turn == Turn::Open
        && outcome != Outcome::Failed(Failure::Refused)
        && binding::window(surface).is_some()
    {
        let after = held.as_ref().and_then(|ui| {
            let geometry = ui.confirmed?;
            ui.display.placed();
            Some(geometry)
        });
        if after != before {
            binding::tell(NativeEvent::DockPlaced(after));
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
    use kumochi_shell_core::presence::line::machine::Placement;
    use windows::Win32::UI::Shell::{NIM_ADD, NIM_DELETE, NOTIFY_ICON_MESSAGE, NOTIFYICONDATAW};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, IsWindow, IsWindowVisible, RegisterWindowMessageW,
        SendMessageW, WINDOW_EX_STYLE, WS_DISABLED, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::super::keys::tests as keys;
    use super::super::tray::tests::NOTIFY;
    use super::*;
    use crate::platform::shell::KeyEffect;

    const DOCK_SURFACE: SurfaceId = SurfaceId {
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
        let ui = DockUi::new(surface, 1.0).expect("a hidden proxy");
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
    fn a_live_dock_can_upload_its_band_through_each_scale_without_recreating_the_proxy() {
        let _turn = turn();
        let mut ui = DockUi::new(DOCK_SURFACE, 1.0).expect("a hidden proxy");
        let original_proxy = ui.proxy.hwnd();
        let window = hidden();
        let mut desktop = Desktop {
            proxy: &mut ui.proxy,
            window,
        };
        for (scale, band) in [
            (1.0, [-828, -899, 56, 19]),
            (1.25, [-835, -899, 70, 24]),
            (1.5, [-842, -899, 84, 29]),
            (1.0, [-828, -899, 56, 19]),
        ] {
            let geometry = DockGeometry::new(Position::TopCenter, [-1600, -900, 1600, 900], scale);
            desktop
                .upload(&geometry.placement.frame)
                .expect("the live proxy takes the new band's pixels");
            assert_eq!(binding::bounds(original_proxy), Some(band));
        }
        destroy(window);
    }

    #[test]
    fn a_dock_that_refuses_every_move_fails_after_all_its_attempts_and_its_proxy_never_shows() {
        let _turn = turn();
        let gone = hidden();
        destroy(gone);
        let mut ui = DockUi::new(DOCK_SURFACE, 1.0).expect("a hidden proxy");
        let layout = Position::TopCenter.layout([0, 0, 800, 600], slot(1.0), [0, 0], 0, 1.0);
        ui.line.request(Placement {
            layout,
            frame: LineFrame::in_slot(layout.dock, 1.0),
            index: 1,
        });
        assert_eq!(attempt(&mut ui, gone), Outcome::Failed(Failure::Os));
        let mut desktop = Desktop {
            proxy: &mut ui.proxy,
            window: gone,
        };
        assert!(
            matches!(ui.line.attempt(&mut desktop), Attempt::Idle),
            "every attempt ran"
        );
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
        let ui = DockUi::new(DOCK_SURFACE, 1.0).expect("a hidden proxy");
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
        let ui = DockUi::new(DOCK_SURFACE, 1.0).expect("a hidden proxy");
        let other = hidden();
        PROXY.set(Some((other, Rc::default())));
        drop(ui);
        let named = PROXY.with_borrow(|proxy| proxy.as_ref().map(|(hwnd, _)| *hwnd));
        assert_eq!(named, Some(other), "another proxy's entry stays");
        drop(DockUi::new(DOCK_SURFACE, 1.0).expect("a hidden proxy"));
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
}
