//! The capture exclusion's windows on the UI thread: the dock, its proxy and the typing panel, each
//! read at every ask with its destruction witness, and the affinity each receipt read, kept here
//! under the serial the engine holds. Every other slot has no window in this shell.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use kumochi_shell_core::platform::presence::Affinity;
use kumochi_shell_core::presence::exclusion::machine::Slot;
use windows::Win32::Foundation::HWND;

use super::binding::{self, Kind};
use super::dock::PROXY;
use crate::platform::capture::{Held, Op, Reply};

/// The slots with windows here, in the order `HELD` keeps their receipts.
const SLOTS: [Slot; 3] = [Slot::Dock, Slot::Proxy, Slot::Text];

thread_local! {
    /// Each window's receipt: its serial and the affinity it read.
    static HELD: RefCell<[Option<(u64, Affinity)>; 3]> = const { RefCell::new([const { None }; 3]) };
    /// The newest receipt's serial.
    static SERIAL: Cell<u64> = const { Cell::new(0) };
}

/// The window in `slot` with its destruction witness, read now.
fn window(slot: Slot) -> Option<(HWND, Rc<Cell<bool>>)> {
    match slot {
        Slot::Dock => binding::witnessed(Kind::Dock),
        Slot::Proxy => PROXY.with_borrow(Clone::clone),
        Slot::Text => binding::witnessed(Kind::Panel),
        Slot::Status | Slot::Threads | Slot::Settings | Slot::Drawing | Slot::Onboarding => None,
    }
}

/// Applies `op` to `slot` with the receipt it carries and says what happened. A snapshot keeps
/// the affinity it read under a new serial; an exclude or restore acts only for the receipt the
/// slot holds now, and lets it go once it finds the window destroyed or its restore lands.
pub(super) fn answer(slot: Slot, op: Op, held: Option<Held>) -> Reply {
    let window = window(slot);
    let index = SLOTS.iter().position(|&own| own == slot);
    if op == Op::Snapshot {
        let (Some(index), Some((hwnd, witness))) = (index, window) else {
            return Reply::Read(None);
        };
        let Ok(affinity) = Affinity::snapshot(hwnd, witness) else {
            return Reply::Failed;
        };
        let life = SERIAL.get() + 1;
        SERIAL.set(life);
        HELD.with_borrow_mut(|held| held[index] = Some((life, affinity)));
        return Reply::Read(Some(Held { life }));
    }
    let Some(index) = index else {
        return Reply::Failed;
    };
    HELD.with_borrow_mut(|receipts| {
        let receipt = &mut receipts[index];
        let Some((_, affinity)) = receipt
            .as_ref()
            .filter(|(life, _)| held == Some(Held { life: *life }))
        else {
            return Reply::Failed;
        };
        let reply = if affinity.gone() {
            Reply::Gone
        } else {
            let applied = window.and_then(|(hwnd, witness)| match op {
                Op::Exclude => affinity.exclude(hwnd, &witness).ok(),
                Op::Snapshot | Op::Restore => affinity.restore(hwnd, &witness).ok(),
            });
            if applied.is_none() {
                return Reply::Failed;
            }
            Reply::Done
        };
        if reply == Reply::Gone || op == Op::Restore {
            *receipt = None;
        }
        reply
    })
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
    };

    use super::super::binding::tests::{Window, dock_under, panel_under};
    use super::*;

    /// `window`'s display affinity as Windows reads it back.
    fn affinity(window: HWND) -> u32 {
        let mut value = 0;
        // SAFETY: a read of this test's live window into a local.
        unsafe { GetWindowDisplayAffinity(window, &raw mut value) }.expect("readable");
        value
    }

    #[test]
    fn a_receipt_acts_only_for_its_own_life_and_restores_its_exact_prior() {
        let window = Window::top_level();
        PROXY.set(Some((window.0, Rc::default())));
        let Reply::Read(Some(held)) = answer(Slot::Proxy, Op::Snapshot, None) else {
            panic!("the proxy's receipt");
        };
        assert_eq!(answer(Slot::Proxy, Op::Exclude, Some(held)), Reply::Done);
        assert_eq!(affinity(window.0), WDA_EXCLUDEFROMCAPTURE.0);
        let another = Held {
            life: held.life + 1,
        };
        assert_eq!(
            answer(Slot::Proxy, Op::Restore, Some(another)),
            Reply::Failed
        );
        assert_eq!(
            affinity(window.0),
            WDA_EXCLUDEFROMCAPTURE.0,
            "another life restores nothing"
        );
        assert_eq!(answer(Slot::Proxy, Op::Restore, Some(held)), Reply::Done);
        assert_eq!(affinity(window.0), 0, "the exact prior");
        assert_eq!(
            answer(Slot::Proxy, Op::Restore, Some(held)),
            Reply::Failed,
            "a receipt restores once"
        );
        assert_eq!(answer(Slot::Threads, Op::Snapshot, None), Reply::Read(None));
        PROXY.set(None);
    }

    #[test]
    fn a_panel_destroyed_with_its_window_is_gone_for_its_own_receipt() {
        let parent = Window::top_level();
        let _marker = panel_under(parent.0);
        let Reply::Read(Some(held)) = answer(Slot::Text, Op::Snapshot, None) else {
            panic!("the panel's receipt");
        };
        assert_eq!(answer(Slot::Text, Op::Exclude, Some(held)), Reply::Done);
        drop(parent);
        assert_eq!(answer(Slot::Text, Op::Restore, Some(held)), Reply::Gone);
        assert_eq!(
            answer(Slot::Text, Op::Restore, Some(held)),
            Reply::Failed,
            "a gone receipt is let go"
        );
    }

    #[test]
    fn a_dock_destroyed_with_its_window_is_gone_for_its_own_receipt() {
        let parent = Window::top_level();
        let _marker = dock_under(parent.0);
        let Reply::Read(Some(held)) = answer(Slot::Dock, Op::Snapshot, None) else {
            panic!("the dock's receipt");
        };
        drop(parent);
        assert_eq!(answer(Slot::Dock, Op::Restore, Some(held)), Reply::Gone);
    }
}
