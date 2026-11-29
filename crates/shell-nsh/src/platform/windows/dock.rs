//! The dock on the UI thread: the bound main window is the dock, and the core's hit proxy takes
//! the pointer over its line. The core's `Line` brings both to a placement in its order, the
//! proxy's mask, then the window, then the proxy, with all its attempts in one turn; each answer
//! says what Windows read back. Nothing here waits, but the framework's `WM_SIZE` does: it waits up
//! to 16 ms for the engine's layout and runs every posted task that arrives meanwhile, so a request
//! can run inside a placement. Each turn takes the dock out for its duration, and a request that
//! finds it out answers or marks the turn instead of touching the dock.

use std::cell::Cell;
use std::rc::Rc;

use kumochi_shell_core::platform::presence::{self, Proxy, WindowError};
use kumochi_shell_core::presence::geometry::Position;
use kumochi_shell_core::presence::line::machine::{
    Attempt, Line, LineFrame, Placement, ROW_SPANS, Surfaces, slot,
};
use kumochi_shell_core::presence::surface::{Failure, Outcome, SurfaceId};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::WindowsAndMessaging::{WM_CLOSE, WM_NCDESTROY};

use super::binding;

/// The dock's native half for one bound surface, made at its first placement.
struct DockUi {
    surface: SurfaceId,
    proxy: Proxy,
    line: Line,
    /// Set once the proxy's window is destroyed.
    destroyed: Rc<Cell<bool>>,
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
}

impl DockUi {
    /// The proxy for `surface`, hidden, with a mask for the line's band at `scale`. It ignores a
    /// close sent from anywhere; its window's destruction from outside is told to the pump as the
    /// surface's end.
    fn new(surface: SurfaceId, scale: f32) -> Result<Self, WindowError> {
        let destroyed = Rc::new(Cell::new(false));
        let proxy = Proxy::new(
            slot(scale),
            Rc::clone(&destroyed),
            Box::new(move |_, message, _, _| {
                if message == WM_CLOSE {
                    return Some(LRESULT(0));
                }
                if message == WM_NCDESTROY {
                    binding::tell_destroyed(surface);
                }
                None
            }),
        )?;
        Ok(Self {
            surface,
            proxy,
            line: Line::default(),
            destroyed,
        })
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
        self.proxy
            .reshape(frame.hit, |y| frame.row_spans(y))
            .map(drop)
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
        }
        let Some(ui) = held.as_mut() else {
            return Outcome::Failed(Failure::Os);
        };
        if ui.destroyed.get() {
            return Outcome::Failed(Failure::Gone);
        }
        let Ok(area) = presence::primary_work_area() else {
            return Outcome::Failed(Failure::Os);
        };
        let layout = position.layout(area, slot(scale), [0, 0], 0);
        ui.line.request(Placement {
            layout,
            frame: LineFrame::in_slot(layout.dock, scale),
            index: Position::ALL
                .iter()
                .position(|&each| each == position)
                .unwrap_or_default(),
        });
        attempt(ui, window)
    })
}

/// The line's attempts at its request, then a readback of both windows: a placement Windows
/// doesn't show topmost is closed and failed.
fn attempt(ui: &mut DockUi, window: HWND) -> Outcome {
    let mut desktop = Desktop {
        proxy: &mut ui.proxy,
        window,
    };
    loop {
        // shortcut: `Line` logs its failures on the UI thread through a synchronous writer, and so
        // do `Proxy`'s and `HitMask`'s drops (fixed text and a code) as `retire` and `forget` drop
        // the dock; upgrade when OSC-1214 returns them through `Attempt` and the drops report.
        match ui.line.attempt(&mut desktop) {
            Attempt::Placed(_) => break,
            Attempt::Failed { retry: true, .. } => {}
            Attempt::Failed { .. } | Attempt::Idle => return Outcome::Failed(Failure::Os),
            Attempt::Stranded(_) => return Outcome::Failed(Failure::Refused),
        }
    }
    if presence::shown_topmost(window)
        && !ui.destroyed.get()
        && presence::shown_topmost(desktop.proxy.hwnd())
    {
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
    let outcome = run(&mut held);
    let turn = TURN.replace(Turn::Idle);
    if turn == Turn::Open
        && outcome != Outcome::Failed(Failure::Refused)
        && binding::window(surface).is_some()
    {
        DOCK.set(held);
    } else if held.take().is_some() && turn != Turn::Forgotten {
        presence::hide(window).ok();
    }
    outcome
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

    use async_channel::TryRecvError;
    use kumochi_shell_core::presence::exclusion::machine::Slot;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, IsWindow, IsWindowVisible, SendMessageW, WINDOW_EX_STYLE,
        WS_DISABLED, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::*;
    use crate::platform::shell::NativeEvent;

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
    fn a_dock_that_refuses_every_move_fails_after_all_its_attempts_and_its_proxy_never_shows() {
        let _turn = turn();
        let gone = hidden();
        destroy(gone);
        let mut ui = DockUi::new(DOCK_SURFACE, 1.0).expect("a hidden proxy");
        let layout = Position::TopCenter.layout([0, 0, 800, 600], slot(1.0), [0, 0], 0);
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
}
