//! File logging through `tracing`, to the product's `logs` folder in the local application data
//! root, one file a day for a week.
//!
//! Content (prompts, transcripts, screen text, images, tool arguments) is never logged, so nothing
//! needs redacting after the fact. Secrets are [`kumochi_protocol::Secret`]s and print as `***`.

use std::path::Path;

use tracing::{Level, Subscriber};
use tracing_appender::rolling::{InitError, RollingFileAppender, Rotation};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::SubscriberExt as _;

/// Daily files kept before the oldest is deleted.
const KEEP_DAYS: usize = 7;

pub(crate) fn filter(level: Level) -> Targets {
    Targets::new()
        .with_default(level)
        .with_target("hyper_util", LevelFilter::OFF)
        // Spoken replies' dependencies: their events, errors included, can carry paths or text.
        .with_target("ptts", LevelFilter::OFF)
        .with_target("xn", LevelFilter::OFF)
        .with_target("xn_gemm", LevelFilter::OFF)
        .with_target("tokenizers", LevelFilter::OFF)
}

/// Why logging couldn't start.
#[derive(Debug, thiserror::Error)]
pub enum LoggingError {
    /// This build doesn't admit native file logging.
    #[error("native file logging is unavailable on this platform")]
    NativeRuntime(#[source] std::io::Error),
    /// The per-user data folder isn't known.
    #[error("{}", crate::platform::DATA_ROOT_ERROR)]
    NoLocalAppData,
    /// The product folder couldn't be created owner-only, or the one there isn't trusted.
    #[error("can't prepare the product folder")]
    Folder(#[source] std::io::Error),
    /// The log folder or file couldn't be created.
    #[error("can't open the log file")]
    Appender(#[from] InitError),
    /// Something already installed a global subscriber.
    #[error("logging was already started")]
    AlreadyStarted(#[from] tracing::subscriber::SetGlobalDefaultError),
}

/// Starts logging to files named `<prefix>.<date>.log` and records panics there.
///
/// Writes are synchronous: there are a few lines per state change and none per frame, and a
/// panic message has to reach the file before a release build aborts.
///
/// # Errors
/// Fails when native logging isn't admitted, the product folder can't be prepared, the log
/// folder can't be found or created, or logging already started.
pub fn init(prefix: &str) -> Result<(), LoggingError> {
    crate::platform::require_mode(crate::platform::Mode::Detached)
        .map_err(LoggingError::NativeRuntime)?;
    let data = crate::platform::data_dir().ok_or(LoggingError::NoLocalAppData)?;
    // The first writer in every process, so the product folder is owner-only from its creation.
    crate::platform::product_folder(&data).map_err(LoggingError::Folder)?;
    let dir = data.join(kumochi_protocol::constants::LOGS_DIR);
    tracing::subscriber::set_global_default(file_subscriber(&dir, prefix)?)?;
    install_panic_hook();
    Ok(())
}

/// [`init`] for a worker in its container, whose data folder is the container's own. The OS
/// limits that folder to the user, the container and the system already, and an owner-only
/// product folder would shut the container out of it. Outside a container it refuses.
///
/// # Errors
/// As [`init`], and `Folder` outside a container.
pub fn init_contained(prefix: &str) -> Result<(), LoggingError> {
    crate::platform::require_mode(crate::platform::Mode::Detached)
        .map_err(LoggingError::NativeRuntime)?;
    if !crate::platform::Container::holds_this_process() {
        return Err(LoggingError::Folder(
            std::io::ErrorKind::PermissionDenied.into(),
        ));
    }
    let data = crate::platform::data_dir().ok_or(LoggingError::NoLocalAppData)?;
    let dir = data.join(kumochi_protocol::constants::LOGS_DIR);
    tracing::subscriber::set_global_default(file_subscriber(&dir, prefix)?)?;
    install_panic_hook();
    Ok(())
}

/// Builds the daily file subscriber at an explicit directory without installing it globally.
///
/// # Errors
/// Fails if the log folder or file can't be created.
pub fn file_subscriber(dir: &Path, prefix: &str) -> Result<impl Subscriber, InitError> {
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(prefix)
        .filename_suffix("log")
        .max_log_files(KEEP_DAYS)
        .build(dir)?;
    let level = if cfg!(debug_assertions) {
        Level::DEBUG
    } else {
        Level::INFO
    };
    Ok(tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_writer(appender))
        .with(filter(level)))
}

/// Replaces the default panic output, which prints the payload, with the location alone.
pub fn install_panic_hook() {
    // The payload can hold any value an assertion printed, so only the location is logged.
    std::panic::set_hook(Box::new(|info| {
        let at = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()));
        tracing::error!(location = at.as_deref().unwrap_or("unknown"), "panic");
    }));
}
