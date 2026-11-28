//! Win32 operations on presence windows that every shell shares: placement, hiding, the pointer,
//! the input clock and capture exclusion. Callers hand in the window and its destruction witness.

mod capture;
mod window;

use windows::Win32::System::Performance::QueryPerformanceCounter;

pub use capture::Affinity;
pub use window::{cursor_position, hide, place};

/// Why a presence window operation was refused.
#[derive(Debug, thiserror::Error)]
pub enum WindowError {
    /// The window is gone, its handle is invalid, or the witness belongs to another window.
    #[error("not a live Win32 window")]
    NotWin32,
    /// A Win32 call failed.
    #[error("a Win32 call failed")]
    Os(#[from] windows::core::Error),
}

/// The performance counter, the clock `PresentMon`'s `--qpc_time` reports in.
pub fn performance_counter() -> i64 {
    let mut counter = 0;
    // SAFETY: `counter` is writable; the call can't fail on Windows XP or later.
    if let Err(error) = unsafe { QueryPerformanceCounter(&raw mut counter) } {
        tracing::debug!(%error, "can't read the performance counter");
    }
    counter
}
