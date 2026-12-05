//! Win32 operations on presence windows that every shell shares: placement, hiding, the pointer,
//! the input clock, capture exclusion, the dock's hit proxy, the tray icon and a typing surface's
//! foreground. Callers hand in the window and its destruction witness.

mod capture;
pub mod focus;
mod hit_mask;
#[cfg_attr(
    not(any(test, feature = "test-support")),
    expect(
        unreachable_pub,
        reason = "`proxy_proc` is exported only for the shells' tests"
    )
)]
mod proxy;
mod tray;
mod window;

use std::fmt;

use windows::Win32::System::Performance::QueryPerformanceCounter;
use windows::core::HRESULT;

use super::os_code;
pub use capture::Affinity;
pub use hit_mask::HitMask;
#[cfg(any(test, feature = "test-support"))]
pub use proxy::proxy_proc;
pub use proxy::{HoverBoundary, Messages, Proxy, is_promoted_mouse};
pub use tray::{TrayIcon, TrayMenu, TrayMessage, TrayPick, signed_words};
pub use window::{cursor_position, hide, place, primary_work_area, scale, shown, shown_topmost};

/// A refusal while releasing a dock proxy or its hit mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupFailure {
    DestroyProxy(HRESULT),
    UnregisterProxyClass(HRESULT),
    DeleteMaskBitmap,
    DeleteMaskDc,
}

impl CleanupFailure {
    /// Records only the operation and, where Win32 supplies one, its code.
    pub fn log(self) {
        match self {
            Self::DestroyProxy(code) => tracing::warn!(%code, "can't destroy the dock proxy"),
            Self::UnregisterProxyClass(code) => {
                tracing::debug!(%code, "can't unregister the proxy class");
            }
            Self::DeleteMaskBitmap => tracing::debug!("can't delete the hit mask's bitmap"),
            Self::DeleteMaskDc => tracing::debug!("can't delete the hit mask's DC"),
        }
    }
}

/// Why a presence window operation was refused.
#[derive(thiserror::Error)]
pub enum WindowError {
    /// The window is gone, its handle is invalid, or the witness belongs to another window.
    #[error("not a live Win32 window")]
    NotWin32,
    /// The hit mask was empty, couldn't be allocated, or was smaller than the proxy.
    #[error("the hit mask doesn't fit the proxy")]
    MaskSize,
    /// The shell refused the tray icon; it gives no code.
    #[error("the tray refused the icon")]
    Tray,
    /// Windows kept the current foreground; it gives no code.
    #[error("Windows kept the foreground")]
    Activate,
    /// A Win32 call failed.
    #[error("a Win32 call failed")]
    Os(#[from] windows::core::Error),
}

/// The kind and the Win32 code only: the OS message is foreign text.
impl fmt::Debug for WindowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotWin32 => f.write_str("NotWin32"),
            Self::MaskSize => f.write_str("MaskSize"),
            Self::Tray => f.write_str("Tray"),
            Self::Activate => f.write_str("Activate"),
            Self::Os(error) => write!(f, "Os({})", os_code(error)),
        }
    }
}

/// The performance counter, the clock `PresentMon`'s `--qpc_time` reports in.
pub fn performance_counter() -> i64 {
    let mut counter = 0;
    // SAFETY: `counter` is writable; the call can't fail on Windows XP or later.
    if let Err(error) = unsafe { QueryPerformanceCounter(&raw mut counter) } {
        tracing::debug!(code = %os_code(&error), "can't read the performance counter");
    }
    counter
}

/// A Win32 struct's size, for the size field Windows reads first.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "Win32 structs are a few hundred bytes"
)]
pub const fn struct_size<T>() -> u32 {
    size_of::<T>() as u32
}

#[cfg(test)]
mod tests {
    use std::fs;

    use kumochi_protocol::constants::OBJECT_PREFIX;
    use windows::Win32::Foundation::{E_FAIL, ERROR_NOT_FOUND};
    use windows::core::Error;

    use super::{WindowError, os_code};

    #[test]
    fn win32_failures_show_their_code_and_never_the_os_text() {
        const SENTINEL: &str = "kumochi-os-text-sentinel";
        let planted = Error::new(E_FAIL, SENTINEL);
        assert!(
            planted.message().contains(SENTINEL),
            "the marker is the OS text"
        );
        assert_eq!(
            os_code(&planted).to_string(),
            "0x80004005",
            "the code alone"
        );
        let error = WindowError::Os(planted);
        let shown = format!("{error} {error:?}");
        assert_eq!(
            shown, "a Win32 call failed Os(0x80004005)",
            "fixed text and the code"
        );
        assert!(!shown.contains(SENTINEL), "the OS text reached the error");
        assert!(
            !shown.contains(&format!("{:?}", SENTINEL.as_bytes())),
            "nor its bytes"
        );
        let refused = WindowError::NotWin32;
        assert_eq!(
            format!("{refused} {refused:?}"),
            "not a live Win32 window NotWin32",
            "the kind"
        );

        // A pipe aborted with nothing under way logs Windows' ERROR_NOT_FOUND.
        let dir = crate::scratch::dir("os-error-text");
        let subscriber =
            crate::logging::file_subscriber(&dir, "os-error-text").expect("a test log");
        let name = format!(
            r"\\.\pipe\{OBJECT_PREFIX}-test-{}-os-error-text",
            std::process::id()
        );
        let (_server, client) = crate::platform::test_pair(&name).expect("a test pipe");
        tracing::subscriber::with_default(subscriber, || client.abort());
        let log: String = fs::read_dir(&dir)
            .expect("the test log's folder")
            .map(|entry| fs::read_to_string(entry.expect("a log file").path()).expect("a log"))
            .collect();
        let text = Error::from_hresult(ERROR_NOT_FOUND.to_hresult()).message();
        assert!(!text.is_empty(), "Windows has a message to leak");
        assert!(!log.contains(&text), "the OS text reached the log");
        assert!(
            log.lines()
                .any(|line| line.ends_with("no transfer was under way to cancel code=0x80070490")),
            "the abort logs its code"
        );
    }
}
