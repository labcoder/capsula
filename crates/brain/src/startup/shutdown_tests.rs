use std::{fs, io};

use crate::{logging, scratch};
use kumochi_protocol::constants::BRAIN_LOG;

use super::{Stage, helper_shutdown};

#[test]
fn helper_shutdown_io_log_excludes_error_text() {
    check_shutdown_log(
        |payload| {
            for error in [
                io::Error::other(payload),
                io::Error::from_raw_os_error(5),
                io::Error::new(io::ErrorKind::TimedOut, "test timeout"),
            ] {
                assert_eq!(helper_shutdown(Ok(Err(error))), Stage::Failed);
            }
        },
        &[
            "couldn't end the helpers; closing the job ends them kind=\"io\"",
            "couldn't end the helpers; closing the job ends them kind=\"io\" os_code=5",
            "couldn't end the helpers; closing the job ends them kind=\"timeout\"",
        ],
    );
}

#[test]
fn helper_shutdown_join_log_excludes_panic_text() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    check_shutdown_log(
        |payload| {
            runtime.block_on(async {
                let panic = tokio::task::spawn_blocking(move || panic!("{payload}"));
                assert_eq!(helper_shutdown(panic.await), Stage::Failed);
                let task = tokio::spawn(std::future::pending::<io::Result<()>>());
                task.abort();
                assert_eq!(helper_shutdown(task.await), Stage::Failed);
            });
        },
        &[
            "ending the helpers panicked kind=\"panic\"",
            "ending the helpers was cancelled kind=\"cancelled\"",
        ],
    );
}

fn check_shutdown_log(emit: impl FnOnce(String), expected: &[&str]) {
    const SENTINEL: &str = "private-helper-shutdown-error";
    let bytes = format!("{:?}", SENTINEL.as_bytes());
    let dir = scratch::dir("brain-helper-shutdown-log");
    let subscriber = logging::file_subscriber(&dir, BRAIN_LOG).unwrap();
    tracing::subscriber::with_default(subscriber, || emit(format!("{SENTINEL} {bytes}")));

    let log: String = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert!(
        !log.contains(SENTINEL),
        "helper shutdown logged private error text"
    );
    assert!(
        !log.contains(&bytes),
        "helper shutdown logged private error bytes"
    );
    for suffix in expected {
        assert!(
            log.lines()
                .any(|line| line.contains("WARN") && line.ends_with(suffix)),
            "missing WARN diagnostic: {suffix}"
        );
    }
}
