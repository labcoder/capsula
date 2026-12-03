use std::{fs, io};

use super::{BUILD_ID, ControlToShell, LinkError, Pipe, frame, welcome};

#[test]
fn build_mismatch_log_does_not_include_the_peer_build() {
    const SENTINEL: &str = "d0-peer-build-sentinel";
    let dir = crate::scratch::dir("build-mismatch-log");
    let frame = frame::encode(
        &ControlToShell::BuildMismatch {
            brain_build: SENTINEL.to_owned(),
        },
        Pipe::Control,
    )
    .unwrap();
    let subscriber =
        crate::logging::file_subscriber(&dir, kumochi_protocol::constants::SHELL_LOG).unwrap();
    let result = tracing::subscriber::with_default(subscriber, || welcome(&mut frame.as_slice()));
    assert!(matches!(result, Err(LinkError::BuildMismatch)));

    let log: String = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert!(!log.contains(SENTINEL), "the peer's build reached the log");
    assert!(!log.contains(&format!("{:?}", SENTINEL.as_bytes())));
    assert!(log.lines().any(|line| {
        line.contains("WARN")
            && line.contains(concat!(env!("CARGO_CRATE_NAME"), "::link:"))
            && line.ends_with(&format!(
                "brain from another build shell_build={BUILD_ID:?}"
            ))
    }));
}

#[cfg(all(not(target_os = "macos"), debug_assertions))]
#[test]
fn retry_log_keeps_frame_io_kind_without_error_text() {
    use std::time::{Duration, Instant};

    use super::{FrameError, connect_with};

    check_connect_log("retrying", "frame_io", "DEBUG", |foreign, native| {
        let mut outcomes = [
            LinkError::Frame(FrameError::Io(foreign)),
            LinkError::Frame(FrameError::Io(native)),
            LinkError::NotOurBrain,
        ]
        .into_iter();
        let result = connect_with(
            Instant::now() + Duration::from_secs(5),
            || false,
            |_| panic!("not quitting"),
            |_| Err(outcomes.next().expect("retry should stop at refusal")),
            || -> io::Result<fn() -> Option<i32>> { panic!("no launch needed") },
        );
        assert!(matches!(result, Err(LinkError::NotOurBrain)));
    });
}

#[test]
fn final_connect_log_keeps_io_kind_without_error_text() {
    check_connect_log("can't reach the brain", "io", "ERROR", |foreign, native| {
        LinkError::Io(foreign).log_unreachable();
        LinkError::Io(native).log_unreachable();
    });
}

fn check_connect_log(
    message: &str,
    kind: &str,
    level: &str,
    emit: impl FnOnce(io::Error, io::Error),
) {
    const SENTINEL: &str = "private-connection-error";
    let bytes = format!("{:?}", SENTINEL.as_bytes());
    let dir = crate::scratch::dir("connect-error-log");
    let subscriber =
        crate::logging::file_subscriber(&dir, kumochi_protocol::constants::SHELL_LOG).unwrap();
    tracing::subscriber::with_default(subscriber, || {
        emit(
            io::Error::other(format!("{SENTINEL} {bytes}")),
            io::Error::from_raw_os_error(5),
        );
    });

    let log: String = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert!(
        !log.contains(SENTINEL),
        "{message} logged private error text"
    );
    assert!(
        !log.contains(&bytes),
        "{message} logged private error bytes"
    );
    let diagnostic = format!("{message} kind={kind:?}");
    for suffix in [&diagnostic, &format!("{diagnostic} os_code=5")] {
        assert!(
            log.lines().any(|line| {
                line.contains(level)
                    && line.contains(concat!(env!("CARGO_CRATE_NAME"), "::link:"))
                    && line.ends_with(suffix)
            }),
            "missing {level} diagnostic: {suffix}"
        );
    }
}
