use std::cell::Cell;
use std::rc::Rc;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowDisplayAffinity, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
    WINDOW_DISPLAY_AFFINITY,
};

use super::WindowError;

/// A window's display affinity before capture exclusion, with the destruction witness of the
/// window it was read from. A snapshot and an exclusion refuse a destroyed window; restoring a
/// destroyed snapshot does nothing and reports success. An exclusion, and a restore of a live
/// snapshot, refuse any witness but the snapshot's. None of them can tell whether a handle and a
/// witness belong to the same window: the caller reads both from that window's owner for every
/// call.
#[derive(Debug)]
pub struct Affinity {
    value: u32,
    destroyed: Rc<Cell<bool>>,
}

impl Affinity {
    /// Reads `hwnd`'s display affinity. `destroyed` must be that same window's destruction
    /// witness: its owner sets it when the window is destroyed.
    ///
    /// # Errors
    /// Refuses an invalid handle or a destroyed window, and fails when Windows can't read it.
    pub fn snapshot(hwnd: HWND, destroyed: Rc<Cell<bool>>) -> Result<Self, WindowError> {
        if hwnd.is_invalid() || destroyed.get() {
            return Err(WindowError::NotWin32);
        }
        let mut value = 0;
        // SAFETY: the current owner supplies its live window and writable DWORD.
        unsafe { GetWindowDisplayAffinity(hwnd, &raw mut value) }?;
        Ok(Self { value, destroyed })
    }

    /// Whether the window this was read from has been destroyed.
    pub fn gone(&self) -> bool {
        self.destroyed.get()
    }

    /// Keeps `hwnd` out of capture. `life` must be that same window's current destruction
    /// witness, read on its UI thread for this call.
    ///
    /// # Errors
    /// Refuses a destroyed window, another window's witness or an invalid handle, and fails when
    /// Windows refuses the affinity.
    pub fn exclude(&self, hwnd: HWND, life: &Rc<Cell<bool>>) -> Result<(), WindowError> {
        self.apply(hwnd, life, WDA_EXCLUDEFROMCAPTURE)
    }

    /// Puts back the affinity read by [`Affinity::snapshot`]; a destroyed window has none.
    ///
    /// # Errors
    /// As [`Affinity::exclude`], except that a destroyed window is not an error.
    pub fn restore(&self, hwnd: HWND, life: &Rc<Cell<bool>>) -> Result<(), WindowError> {
        if self.gone() {
            return Ok(());
        }
        self.apply(hwnd, life, WINDOW_DISPLAY_AFFINITY(self.value))
    }

    fn apply(
        &self,
        hwnd: HWND,
        life: &Rc<Cell<bool>>,
        value: WINDOW_DISPLAY_AFFINITY,
    ) -> Result<(), WindowError> {
        if self.gone() || !Rc::ptr_eq(&self.destroyed, life) || hwnd.is_invalid() {
            return Err(WindowError::NotWin32);
        }
        // SAFETY: the live owner's destruction witness matches this receipt on the UI thread.
        unsafe { SetWindowDisplayAffinity(hwnd, value) }?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetWindowDisplayAffinity, SetWindowDisplayAffinity,
        WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR, WINDOW_EX_STYLE, WS_DISABLED, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::{Affinity, WindowError};

    /// A hidden, disabled top-level window that only this test touches.
    struct TestWindow(HWND);

    impl TestWindow {
        fn new() -> Self {
            // SAFETY: creates a hidden, disabled window of the system STATIC class on this thread.
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    PCWSTR::null(),
                    WS_POPUP | WS_DISABLED,
                    0,
                    0,
                    1,
                    1,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .expect("Windows creates a hidden test window");
            Self(hwnd)
        }

        fn affinity(&self) -> u32 {
            let mut value = u32::MAX;
            // SAFETY: this thread created the live window; `value` is writable.
            unsafe { GetWindowDisplayAffinity(self.0, &raw mut value) }
                .expect("Windows reads the test window's affinity");
            value
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            // SAFETY: this thread created the window and destroys it once.
            let destroyed = unsafe { DestroyWindow(self.0) };
            assert!(
                std::thread::panicking() || destroyed.is_ok(),
                "Windows destroys the test window"
            );
        }
    }

    #[test]
    fn exclusion_then_restore_puts_back_the_exact_prior_affinity() {
        let window = TestWindow::new();
        assert_eq!(window.affinity(), 0, "a new window has no affinity");
        // SAFETY: this thread created the live window.
        unsafe { SetWindowDisplayAffinity(window.0, WDA_MONITOR) }
            .expect("Windows sets the prior affinity");
        let life = Rc::new(Cell::new(false));
        let prior = Affinity::snapshot(window.0, Rc::clone(&life)).expect("the affinity reads");
        assert_eq!(prior.value, WDA_MONITOR.0, "the snapshot holds the prior");
        prior
            .exclude(window.0, &life)
            .expect("the window is excluded");
        assert_eq!(window.affinity(), WDA_EXCLUDEFROMCAPTURE.0, "excluded");
        prior
            .restore(window.0, &life)
            .expect("the prior is restored");
        assert_eq!(window.affinity(), WDA_MONITOR.0, "restored to the prior");
    }

    #[test]
    fn another_windows_witness_is_refused_and_changes_nothing() {
        let window = TestWindow::new();
        let life = Rc::new(Cell::new(false));
        let other = Rc::new(Cell::new(false));
        let prior = Affinity::snapshot(window.0, Rc::clone(&life)).expect("the affinity reads");
        assert!(
            matches!(prior.exclude(window.0, &other), Err(WindowError::NotWin32)),
            "exclude refuses another witness"
        );
        assert_eq!(window.affinity(), 0, "the refused exclude changed nothing");
        prior
            .exclude(window.0, &life)
            .expect("the window is excluded");
        assert!(
            matches!(prior.restore(window.0, &other), Err(WindowError::NotWin32)),
            "restore refuses another witness"
        );
        assert_eq!(
            window.affinity(),
            WDA_EXCLUDEFROMCAPTURE.0,
            "the refused restore changed nothing"
        );
    }

    #[test]
    fn a_destroyed_witness_refuses_and_restore_is_a_quiet_no_op() {
        let window = TestWindow::new();
        let life = Rc::new(Cell::new(false));
        let prior = Affinity::snapshot(window.0, Rc::clone(&life)).expect("the affinity reads");
        prior
            .exclude(window.0, &life)
            .expect("the window is excluded");
        life.set(true);
        assert!(prior.gone(), "the snapshot sees the destruction");
        assert!(
            matches!(
                Affinity::snapshot(window.0, Rc::clone(&life)),
                Err(WindowError::NotWin32)
            ),
            "snapshot refuses a destroyed window"
        );
        assert!(
            matches!(prior.exclude(window.0, &life), Err(WindowError::NotWin32)),
            "exclude refuses a destroyed window"
        );
        assert!(
            matches!(prior.restore(window.0, &life), Ok(())),
            "restore of a destroyed window is not an error"
        );
        assert_eq!(
            window.affinity(),
            WDA_EXCLUDEFROMCAPTURE.0,
            "nothing was applied after the destruction"
        );
    }
}
