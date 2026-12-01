//! Win32 implementations of the core's platform functions.

pub(super) mod clipboard;
mod credential;
mod folders;
pub mod keys;
pub(super) mod microphone;
pub(super) mod pipe;
pub mod presence;
mod process;
pub(super) mod screen_watch;

#[cfg(test)]
pub(crate) use credential::assert_offline_native_header;
pub(crate) use credential::{WindowsKeyStageWriter, read_instance};
pub use folders::data_dir;
pub(crate) use pipe::PipeClient;
pub use pipe::session_id;
pub(crate) use process::launch_detached;

/// Milliseconds since boot, on the clock used for Windows message timestamps.
pub fn keyboard_ticks() -> u64 {
    use windows::Win32::System::SystemInformation::GetTickCount64;

    // SAFETY: the system clock read takes no arguments and writes no memory.
    unsafe { GetTickCount64() }
}

/// What a log line or a `Debug` shows of a Win32 failure: its code, never the OS message.
fn os_code(error: &windows::core::Error) -> impl std::fmt::Display {
    error.code()
}

#[cfg(test)]
#[cfg(feature = "first-light")]
mod first_light_tests {
    /// Windows has a transport and a session, so only first light's own guard refuses here.
    #[test]
    fn first_lights_link_is_unsupported_before_any_worker() {
        let (events, _) = async_channel::unbounded();
        let prepared =
            crate::link::prepare_first_light(events, crate::link::AtReady::new(|| Ok(())));
        assert_eq!(
            prepared.map(drop).map_err(|error| error.kind()),
            Err(std::io::ErrorKind::Unsupported)
        );
    }
}
