use std::{fs, io};

use kumochi_brain::ipc::IpcError;

use super::{
    BrainError, DevCheck, Route, constants, detached_exit, log_brain_stopped,
    log_runtime_start_failed, log_scene_start_failed, logging, route,
};

#[path = "../../../tests/support/scratch.rs"]
mod scratch;

#[path = "platform/test_args.rs"]
mod test_args;

#[test]
fn only_the_first_flag_selects_a_route() {
    const LAUNCH: &str = "0123456789abcdef0123456789abcdef";
    let diagnostics = [
        ("--image-check", DevCheck::Image),
        ("--image-diagnostic", DevCheck::ImageDiagnostic),
        ("--draw-check", DevCheck::Draw),
        ("--catalog-provenance", DevCheck::CatalogProvenance),
        ("--voice-fetch-check", DevCheck::VoiceFetch),
    ];
    for (args, expected) in [
        (&[][..], Route::Detached),
        (&["--unknown", "--parent-bound"], Route::Detached),
        (&["--screen"], Route::Screen),
        (&["--screen", "--parent-bound"], Route::Screen),
        (&["--speech"], Route::Speech),
        (&["--speech", "--parent-bound"], Route::Speech),
        (&["--voice"], Route::Voice),
        (&["--mcp-bridge"], Route::Bridge(String::new())),
        (
            &["--mcp-bridge", "--parent-bound"],
            Route::Bridge("--parent-bound".to_owned()),
        ),
        (&["--mcp-bridge", LAUNCH], Route::Bridge(LAUNCH.to_owned())),
        (
            &["--mcp-bridge", LAUNCH, "--parent-bound"],
            Route::Bridge(LAUNCH.to_owned()),
        ),
        (&["--parent-bound"], Route::ParentBound),
        (&["--parent-bound", ""], Route::BadArguments),
        (&["--parent-bound", "--screen"], Route::BadArguments),
    ] {
        assert!(route(args.iter().map(Into::into)) == expected, "{args:?}");
    }
    for (flag, diagnostic) in diagnostics {
        let expected = Route::Diagnostic(diagnostic);
        for args in [&[flag][..], &[flag, "--parent-bound"]] {
            let selected = route(args.iter().map(Into::into));
            assert!(selected == expected, "{args:?}");
            #[cfg(not(debug_assertions))]
            if let Route::Diagnostic(kind) = selected {
                assert_eq!(
                    super::run_diagnostic(kind),
                    std::process::ExitCode::from(10)
                );
            }
        }
    }
}

#[test]
fn marks_and_screen_focus_have_distinct_diagnostic_arguments() {
    for (args, want) in [
        (&["--marks-check"][..], Route::Diagnostic(DevCheck::Marks)),
        (
            &["--marks-check", "screen-focus", "0"],
            Route::Diagnostic(DevCheck::ScreenFocus(0)),
        ),
        (
            &["--marks-check", "screen-focus", "30"],
            Route::Diagnostic(DevCheck::ScreenFocus(30)),
        ),
        (&["--marks-check", "screen-focus"], Route::BadArguments),
        (
            &["--marks-check", "screen-focus", "bad"],
            Route::BadArguments,
        ),
        (
            &["--marks-check", "screen-focus", "0", "tail"],
            Route::BadArguments,
        ),
        (&["--marks-check", "--parent-bound"], Route::BadArguments),
    ] {
        assert!(route(args.iter().map(Into::into)) == want, "{args:?}");
    }
}

#[test]
fn non_unicode_arguments_follow_the_same_position_rules_without_panicking() {
    use test_args::non_unicode as invalid;

    assert!(invalid().to_str().is_none());
    let launch = "0123456789abcdef0123456789abcdef";
    for (index, (args, expected)) in [
        (vec![invalid(), "--parent-bound".into()], Route::Detached),
        (
            vec!["--parent-bound".into(), invalid()],
            Route::BadArguments,
        ),
        (
            vec!["--mcp-bridge".into(), invalid(), launch.into()],
            Route::Bridge(String::new()),
        ),
        (
            vec!["--mcp-bridge".into(), launch.into(), invalid()],
            Route::Bridge(launch.to_owned()),
        ),
        (vec!["--screen".into(), invalid()], Route::Screen),
        (vec!["--speech".into(), invalid()], Route::Speech),
        (
            vec!["--image-check".into(), invalid()],
            Route::Diagnostic(DevCheck::Image),
        ),
        (vec!["--unknown".into(), invalid()], Route::Detached),
    ]
    .into_iter()
    .enumerate()
    {
        assert!(route(args.into_iter()) == expected, "routing case {index}");
    }
}

#[test]
fn brain_failure_log_keeps_only_the_kind_and_optional_os_code() {
    const SENTINEL: &str = "d0-foreign-error-sentinel";
    let dir = scratch::dir("brain-failure-log");
    let byte_list = format!("{:?}", SENTINEL.as_bytes());
    let foreign = io::Error::other(format!("{SENTINEL} {byte_list}"));
    let native = io::Error::from_raw_os_error(5);
    let subscriber = logging::file_subscriber(&dir, constants::BRAIN_LOG).unwrap();
    tracing::subscriber::with_default(subscriber, || {
        for error in [foreign, native] {
            log_brain_stopped(&BrainError::Ipc(IpcError::Accept(error)));
        }
    });

    let log: String = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert!(
        !log.contains(SENTINEL),
        "foreign error text reached the log"
    );
    assert!(
        !log.contains(&byte_list),
        "foreign error bytes reached the log"
    );
    assert!(
        log.lines()
            .any(|line| line.contains("ERROR")
                && line.ends_with("brain stopped kind=\"ipc_accept\""))
    );
    assert!(log.lines().any(|line| {
        line.contains("ERROR") && line.ends_with("brain stopped kind=\"ipc_accept\" os_code=5")
    }));
}

#[test]
fn scene_start_log_excludes_error_text() {
    check_startup_log(
        "can't start scene destruction",
        "scene_thread",
        log_scene_start_failed,
    );
}

#[test]
fn runtime_start_log_excludes_error_text() {
    check_startup_log(
        "can't start the async runtime",
        "async_runtime",
        log_runtime_start_failed,
    );
}

fn check_startup_log(message: &str, kind: &str, emit: fn(&io::Error)) {
    const SENTINEL: &str = "private-startup-error";
    let bytes = format!("{:?}", SENTINEL.as_bytes());
    let dir = scratch::dir("brain-startup-log");
    let subscriber = logging::file_subscriber(&dir, constants::BRAIN_LOG).unwrap();
    tracing::subscriber::with_default(subscriber, || {
        emit(&io::Error::other(format!("{SENTINEL} {bytes}")));
        emit(&io::Error::from_raw_os_error(5));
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
            log.lines()
                .any(|line| line.contains("ERROR") && line.ends_with(suffix)),
            "missing ERROR diagnostic: {suffix}"
        );
    }
}

#[test]
fn only_a_full_credential_store_exits_with_its_own_code() {
    assert_eq!(detached_exit(Ok(())), 0);
    assert_eq!(
        detached_exit(Err(BrainError::ProfileBusy)),
        constants::BRAIN_EXIT_BUSY
    );
    assert_eq!(
        detached_exit(Err(BrainError::CredentialStoreFull)),
        constants::BRAIN_EXIT_STORE_FULL
    );
    assert_eq!(detached_exit(Err(BrainError::Authority)), 1);
}

#[cfg(windows)]
#[test]
fn a_publish_refused_with_os_8_exits_store_full_and_logs_only_its_kind() {
    use kumochi_brain::credential::CredentialError;

    let refused = |code| {
        CredentialError::from(keyring::Error::PlatformFailure(Box::new(
            keyring::windows::Error(code),
        )))
    };
    let dir = scratch::dir("brain-store-full-log");
    let subscriber = logging::file_subscriber(&dir, constants::BRAIN_LOG).unwrap();
    let codes = tracing::subscriber::with_default(subscriber, || {
        [8, 5].map(|code| detached_exit(Err(BrainError::publish_refused(refused(code)))))
    });

    assert_eq!(codes, [constants::BRAIN_EXIT_STORE_FULL, 1]);
    assert!(matches!(
        BrainError::publish_refused(refused(8)),
        BrainError::CredentialStoreFull
    ));
    let log: String = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert!(log.lines().any(|line| line.contains("ERROR")
        && line.ends_with("brain stopped kind=\"credential_store_full\"")));
    assert!(log.lines().any(|line| line.contains("ERROR")
        && line.ends_with("brain stopped kind=\"credential\" os_code=5")));
}
