//! `kumochid`, Kumochi's headless brain. It has no console window.
#![windows_subsystem = "windows"]

use std::{ffi::OsString, io, process::ExitCode};

use kumochi_brain::platform::{Mode, admits_parent_bound, supports};
use kumochi_brain::{
    BrainError, MCP_BRIDGE, PARENT_BOUND, ParentBoundError, SCREEN_WORKER, SPEECH_WORKER,
    VOICE_WORKER, logging,
};
use kumochi_protocol::constants::{self, BRAIN_EXIT_BUSY, BRAIN_EXIT_STORE_FULL, ProductIdentity};

#[path = "main/platform.rs"]
mod platform;

const UNAVAILABLE: u8 = 69;
const BAD_ARGUMENTS: u8 = 64;
/// A parent-bound brain whose settlement didn't confirm every stage.
const INCOMPLETE: u8 = 70;
/// A parent-bound start that was refused: the parent, the inherited pair, the greeting or the
/// commit claim.
const REFUSED: u8 = 76;

#[derive(PartialEq, Eq)]
enum Route {
    Detached,
    ParentBound,
    BadArguments,
    Bridge(String),
    Screen,
    Speech,
    Voice,
    Diagnostic(DevCheck),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DevCheck {
    Image,
    ImageDiagnostic,
    Marks,
    ScreenFocus(u32),
    Draw,
    CatalogProvenance,
    VoiceFetch,
}

fn route(mut args: impl Iterator<Item = OsString>) -> Route {
    match args.next().as_deref() {
        Some(arg) if arg == PARENT_BOUND => {
            if args.next().is_none() {
                Route::ParentBound
            } else {
                Route::BadArguments
            }
        }
        Some(arg) if arg == MCP_BRIDGE => Route::Bridge(
            args.next()
                .and_then(|arg| arg.into_string().ok())
                .unwrap_or_default(),
        ),
        Some(arg) if arg == SCREEN_WORKER => Route::Screen,
        Some(arg) if arg == SPEECH_WORKER => Route::Speech,
        Some(arg) if arg == VOICE_WORKER => Route::Voice,
        Some(arg) if arg == constants::IMAGE_CHECK_ARG => Route::Diagnostic(DevCheck::Image),
        Some(arg) if arg == constants::IMAGE_DIAGNOSTIC_ARG => {
            Route::Diagnostic(DevCheck::ImageDiagnostic)
        }
        Some(arg) if arg == constants::MARKS_CHECK_ARG => match args.next().as_deref() {
            None => Route::Diagnostic(DevCheck::Marks),
            Some(mode) if mode == "screen-focus" => {
                let budget = args.next().and_then(|arg| arg.to_str()?.parse().ok());
                match budget {
                    Some(budget) if args.next().is_none() => {
                        Route::Diagnostic(DevCheck::ScreenFocus(budget))
                    }
                    _ => Route::BadArguments,
                }
            }
            _ => Route::BadArguments,
        },
        Some(arg) if arg == constants::DRAW_CHECK_ARG => Route::Diagnostic(DevCheck::Draw),
        Some(arg) if arg == constants::CATALOG_PROVENANCE_ARG => {
            Route::Diagnostic(DevCheck::CatalogProvenance)
        }
        Some(arg) if arg == constants::VOICE_FETCH_CHECK_ARG => {
            Route::Diagnostic(DevCheck::VoiceFetch)
        }
        _ => Route::Detached,
    }
}

fn main() -> ExitCode {
    let route = route(std::env::args_os().skip(1));
    let mode = if route == Route::ParentBound {
        Mode::ParentBound
    } else {
        Mode::Detached
    };
    match route {
        Route::BadArguments => ExitCode::from(BAD_ARGUMENTS),
        _ if !supports(mode) => ExitCode::from(UNAVAILABLE),
        Route::ParentBound => ExitCode::from(parent_bound()),
        Route::Detached => run_detached(),
        Route::Bridge(launch) => match kumochi_brain::bridge::serve(&launch) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                tracing::error!(%error, "mcp bridge stopped");
                ExitCode::FAILURE
            }
        },
        Route::Screen => {
            if logging::init(constants::SCREEN_LOG).is_err() {
                return ExitCode::FAILURE;
            }
            if kumochi_brain::screen::serve().is_err() {
                tracing::error!(code = 1, "screen transport failed");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Route::Speech => {
            if logging::init(constants::SPEECH_LOG).is_err() {
                return ExitCode::FAILURE;
            }
            if kumochi_brain::speech::serve().is_err() {
                tracing::error!(code = 1, "speech transport failed");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Route::Voice => {
            if kumochi_brain::voice_gpu::serve().is_err() {
                tracing::error!(code = 1, "voice transport failed");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Route::Diagnostic(diagnostic) => run_diagnostic(diagnostic),
    }
}

/// Takes descriptors 3 and 4 only after the mode and identity checks, and before anything else in
/// the process can open a descriptor. Only a supporting build's Dev edition gets that far.
fn parent_bound() -> u8 {
    if !admits_parent_bound(ProductIdentity::ACTIVE) {
        return UNAVAILABLE;
    }
    let Ok(fds) = platform::claim_inherited() else {
        return REFUSED;
    };
    match kumochi_brain::run_parent_bound(fds) {
        Ok(()) => 0,
        Err(ParentBoundError::Unsupported) => UNAVAILABLE,
        Err(ParentBoundError::Busy) => BRAIN_EXIT_BUSY,
        Err(ParentBoundError::Refused) => REFUSED,
        Err(ParentBoundError::Incomplete) => INCOMPLETE,
    }
}

#[cfg(debug_assertions)]
fn run_diagnostic(diagnostic: DevCheck) -> ExitCode {
    use kumochi_brain::connections::{draw_check, image_check, marks_check, provenance};

    ExitCode::from(match diagnostic {
        DevCheck::Image => image_check::run(image_check::Set::Check),
        DevCheck::ImageDiagnostic => image_check::run(image_check::Set::Diagnostic),
        DevCheck::Marks => marks_check::run(),
        DevCheck::ScreenFocus(budget) => marks_check::run_screen_focus(budget),
        DevCheck::Draw => draw_check::run(),
        DevCheck::CatalogProvenance => provenance::run().code(),
        DevCheck::VoiceFetch => kumochi_brain::voice_gpu::fetch_check(),
    })
}

#[cfg(not(debug_assertions))]
fn run_diagnostic(_: DevCheck) -> ExitCode {
    ExitCode::from(10)
}

fn run_detached() -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            if logging::init(constants::BRAIN_LOG).is_ok() {
                log_runtime_start_failed(&error);
            }
            return ExitCode::FAILURE;
        }
    };
    // Logging starts only once the profile owes no erase, so an erase never writes a new log.
    let ran = runtime.block_on(kumochi_brain::run(start_logging));
    kumochi_brain::shut_down(runtime);
    ExitCode::from(detached_exit(ran))
}

/// Starts the brain's log and the scene thread. False when either can't start.
fn start_logging() -> bool {
    if logging::init(constants::BRAIN_LOG).is_err() {
        return false;
    }
    if let Err(error) = kumochi_scene::deferred::start() {
        log_scene_start_failed(&error);
        return false;
    }
    tracing::info!(
        build = kumochi_protocol::BUILD_ID,
        identity = constants::DATA_DIR,
        edition = constants::EDITION,
        "brain started"
    );
    true
}

/// The detached brain's exit code for how `run` ended: a busy profile and a full credential store
/// are refusals with codes of their own, which the shell that started it reads.
fn detached_exit(ran: Result<(), BrainError>) -> u8 {
    match ran {
        Ok(()) => 0,
        Err(BrainError::ProfileBusy) => {
            tracing::warn!("another session is using this profile");
            BRAIN_EXIT_BUSY
        }
        Err(error) => {
            log_brain_stopped(&error);
            if matches!(error, BrainError::CredentialStoreFull) {
                BRAIN_EXIT_STORE_FULL
            } else {
                1
            }
        }
    }
}

fn log_brain_stopped(error: &BrainError) {
    let (kind, os_code) = error.diagnostic();
    tracing::error!(kind, os_code, "brain stopped");
}

fn log_scene_start_failed(error: &io::Error) {
    tracing::error!(
        kind = "scene_thread",
        os_code = error.raw_os_error(),
        "can't start scene destruction"
    );
}

fn log_runtime_start_failed(error: &io::Error) {
    tracing::error!(
        kind = "async_runtime",
        os_code = error.raw_os_error(),
        "can't start the async runtime"
    );
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
