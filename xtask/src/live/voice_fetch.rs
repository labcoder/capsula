//! `cargo xtask live voice-fetch`: runs the copied dev brain once in its voice fetch mode,
//! bounded and in a kill-on-close job: one real fetch of the GPU voice's natives archive through
//! the production downloader, with its redirect, TLS and deflate, then the natives it holds.

use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use kumochi_protocol::constants::{BRAIN_EXE, VOICE_FETCH_CHECK_ARG};
use kumochi_protocol::voice::{GPU_NATIVE_ARCHIVE, GPU_NATIVE_FILES};

use super::{bounded, brain_command, refuse_running};
use crate::platform;

/// How long the fetch may run [guess: the downloader's 30 s idle bound is the real limit].
const LIMIT: Duration = Duration::from_mins(10);

/// Runs the brain in `folder`'s `bin` and reports it. Any exit but 0 fails the command.
pub(super) fn run(folder: &Path) -> Result<()> {
    platform::Job::kill_on_close()
        .and_then(platform::Job::hold_self)
        .context("putting the run in a job")?;
    refuse_running(&platform::processes()?, std::process::id())?;
    let child = brain_command(&folder.join("bin").join(BRAIN_EXE))
        .arg(VOICE_FETCH_CHECK_ARG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("starting the fetch")?;
    let status = bounded(child, LIMIT, "the fetch");
    println!(
        "{}",
        report(status.as_ref().ok().and_then(ExitStatus::code))
    );
    ensure!(status?.success(), "the fetch failed");
    Ok(())
}

/// The run's line, from its exit code and the pins only.
fn report(code: Option<i32>) -> String {
    match code {
        Some(0) => format!(
            "voice fetch: {}, {} bytes, sha256 {}, matched its pin, and so did its {} natives",
            GPU_NATIVE_ARCHIVE.name,
            GPU_NATIVE_ARCHIVE.bytes,
            GPU_NATIVE_ARCHIVE.sha256,
            GPU_NATIVE_FILES.len()
        ),
        Some(code) => format!("voice fetch: failed, exit {code}"),
        None => "voice fetch: no exit code".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::report;

    #[test]
    fn the_line_names_the_pin_only_after_a_clean_exit() {
        assert_eq!(
            report(Some(0)),
            "voice fetch: llama-b12774-bin-win-vulkan-x64.zip, 39160850 bytes, sha256 \
             d29a16265d26ef7598209caaf1a544cbfa6abe2858c24b0ce4ae6bff87a76f22, matched its pin, \
             and so did its 20 natives"
        );
        assert_eq!(report(Some(34)), "voice fetch: failed, exit 34");
        assert_eq!(report(None), "voice fetch: no exit code");
    }
}
