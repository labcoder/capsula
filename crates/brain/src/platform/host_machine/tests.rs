use super::*;

#[test]
fn binding_changes_for_each_input_but_custody_is_independent_of_anchor() {
    let first = Machine::test(1, 2);
    let rotated = Machine::test(3, 2);
    let copied = Machine::test(1, 4);
    assert_ne!(first.binding("host"), rotated.binding("host"), "new anchor");
    assert_ne!(first.binding("host"), copied.binding("host"), "new custody");
    assert_ne!(first.binding("host"), first.binding("other"), "new host");
    assert_eq!(
        first.custody(),
        rotated.custody(),
        "anchor loss is independent"
    );
    assert_eq!(first.cleanup_custody(), Some([2; 32]), "fixture custody");
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod publication {
    use super::*;
    use std::fs;
    use std::sync::Barrier;
    use std::thread;

    #[test]
    fn concurrent_first_creators_read_the_same_winner() {
        let scratch = scratch();
        let root = scratch.path();
        let publish = publisher(root);
        let barrier = Barrier::new(2);
        let create = || {
            load_anchor(
                Access::Ordinary,
                || File::open(root.join(ANCHOR)),
                |bytes| {
                    barrier.wait();
                    publish(bytes)
                },
            )
            .expect("both callers read the canonical winner")
        };
        let (first, second) = thread::scope(|scope| {
            let first = scope.spawn(create);
            let second = create();
            (first.join().expect("first creator completes"), second)
        });
        let committed = fs::read(root.join(ANCHOR)).expect("read canonical anchor");
        assert_eq!(first, second, "no creator may replace the winner");
        assert_eq!(
            committed, first,
            "both callers get exactly the published bytes"
        );
        assert_eq!(
            fs::read_dir(root).expect("scratch entries").count(),
            1,
            "only the canonical winner remains"
        );
    }

    #[test]
    fn interrupted_partial_is_never_an_anchor() {
        let scratch = scratch();
        let root = scratch.path();
        let publish = publisher(root);
        let partial = root.join("interrupted.part");
        fs::write(&partial, b"interrupted before rename").expect("simulate interrupted staging");
        assert_eq!(
            load_anchor(
                Access::Maintenance,
                || File::open(root.join(ANCHOR)),
                |_| panic!("maintenance may not publish")
            )
            .expect_err("staging is not a canonical anchor")
            .kind(),
            io::ErrorKind::NotFound,
        );
        let bytes = load_anchor(Access::Ordinary, || File::open(root.join(ANCHOR)), publish)
            .expect("a fresh complete publication can proceed");
        assert_eq!(fs::read(root.join(ANCHOR)).expect("canonical bytes"), bytes);
        assert_eq!(
            fs::read(partial).expect("interrupted partial untouched"),
            b"interrupted before rename"
        );
    }

    #[test]
    fn malformed_canonical_file_is_never_replaced() {
        let scratch = scratch();
        let root = scratch.path();
        let canonical = root.join(ANCHOR);
        for (bytes, kind) in [
            (vec![1; 31], io::ErrorKind::UnexpectedEof),
            (vec![0; 32], io::ErrorKind::InvalidData),
            (vec![1; 33], io::ErrorKind::InvalidData),
        ] {
            fs::write(&canonical, &bytes).expect("malformed canonical fixture");
            assert_eq!(
                load_anchor(
                    Access::Ordinary,
                    || File::open(&canonical),
                    |_| panic!("existing name cannot be replaced")
                )
                .expect_err("malformed anchor")
                .kind(),
                kind,
            );
            assert_eq!(
                fs::read(&canonical).expect("canonical bytes unchanged"),
                bytes
            );
        }
    }

    #[test]
    fn readback_must_match_a_successful_publication() {
        let scratch = scratch();
        let canonical = scratch.join(ANCHOR);
        let publish = publisher(scratch.path());
        let result = load_anchor(
            Access::Ordinary,
            || File::open(&canonical),
            |bytes| {
                let mut substituted = *bytes;
                substituted[0] ^= 1;
                publish(&substituted)
            },
        );
        assert_eq!(
            result.expect_err("readback was substituted").kind(),
            io::ErrorKind::InvalidData,
        );
    }

    #[cfg(windows)]
    fn scratch() -> crate::scratch::Scratch {
        let local = crate::platform::local_app_data().expect("non-roaming scratch parent");
        crate::scratch::Scratch::under(&local, "host-anchor")
    }

    #[cfg(unix)]
    fn scratch() -> crate::scratch::Scratch {
        crate::scratch::dir("host-anchor")
    }

    #[cfg(windows)]
    fn publisher(root: &Path) -> impl Fn(&[u8; 32]) -> io::Result<()> + Sync + '_ {
        move |bytes| native::publish(root, bytes)
    }

    #[cfg(unix)]
    fn publisher(root: &Path) -> impl Fn(&[u8; 32]) -> io::Result<()> + Sync + use<> {
        let directory = File::open(root).expect("hold scratch directory");
        move |bytes| unix::publish(&directory, bytes)
    }

    #[test]
    fn publication_never_replaces_the_winner() {
        let scratch = scratch();
        let publish = publisher(scratch.path());
        publish(&[1; 32]).expect("publish a winner");
        assert_eq!(
            publish(&[2; 32]).expect_err("no replacement").kind(),
            io::ErrorKind::AlreadyExists,
        );
        assert_eq!(
            fs::read(scratch.join(ANCHOR)).expect("read unchanged winner"),
            [1; 32],
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn profile_lock(root: &Path, name: &str) -> crate::platform::SessionLock {
        let profile = root.join(name);
        #[cfg(windows)]
        kumochi_storage::owner_only_dir(&profile).expect("private scratch profile");
        #[cfg(target_os = "macos")]
        kumochi_storage::create_private_dir(root, &profile).expect("private scratch profile");
        crate::platform::SessionLock::try_acquire(
            &profile.join(kumochi_protocol::constants::SESSION_LOCK),
        )
        .expect("hold the scratch profile")
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn open_inline_profile(session: &crate::platform::SessionLock, root: &Path) -> String {
        use crate::connections::authority::Authority;
        let path = session.authority_path();
        drop(
            Authority::open_with_native_fixture(session, || {
                native::in_root(path, root, Access::Ordinary)
            })
            .expect("open actual SQLite authority under native custody"),
        );
        let db = rusqlite::Connection::open(path).expect("read the initialized authority");
        assert_eq!(
            db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            6
        );
        db.query_row("SELECT host_id FROM profile_host", [], |row| row.get(0))
            .expect("persisted inline host id")
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn only_losing_the_anchor_file_preserves_original_custody() {
        let scratch = scratch();
        #[cfg(windows)]
        let root = scratch.path();
        #[cfg(target_os = "macos")]
        let root = &scratch.path().canonicalize().expect("plain scratch path");
        let session = profile_lock(root, "profile");
        let copy_session = profile_lock(root, "copied");
        let authority = session.authority_path();
        let copy = copy_session.authority_path();
        let original_id = open_inline_profile(&session, root);
        assert_eq!(open_inline_profile(&session, root), original_id);
        fs::copy(authority, copy).expect("copy the contents to a new file");
        assert_ne!(open_inline_profile(&copy_session, root), original_id);
        assert_eq!(open_inline_profile(&session, root), original_id);
        let first =
            native::in_root(authority, root, Access::Ordinary).expect("admit scratch authority");
        let anchor = root
            .join(kumochi_protocol::constants::HOST_ANCHOR_DIR)
            .join(ANCHOR);
        fs::remove_file(&anchor).expect("lose the anchor file only");
        let read_only =
            native::in_root(authority, root, Access::Maintenance).expect("custody without anchor");
        assert_eq!(read_only.binding("host"), None, "no absent-anchor sentinel");
        assert_eq!(
            read_only.cleanup_custody(),
            Some(first.custody()),
            "the held DB and directory still prove custody"
        );
        assert_eq!(
            fs::symlink_metadata(&anchor)
                .expect_err("maintenance creates nothing")
                .kind(),
            io::ErrorKind::NotFound
        );
        fs::write(&anchor, b"truncated").expect("simulate a damaged canonical file");
        let damaged = native::in_root(authority, root, Access::Maintenance)
            .expect("custody with invalid anchor");
        assert_eq!(
            damaged.binding("host"),
            None,
            "invalid anchor supplies no binding"
        );
        assert_eq!(
            damaged.cleanup_custody(),
            Some(first.custody()),
            "custody ignores anchor damage"
        );
        assert!(
            native::in_root(authority, root, Access::Ordinary).is_none(),
            "ordinary open refuses malformed anchor"
        );
        assert_eq!(
            fs::read(&anchor).expect("damaged file remains"),
            b"truncated"
        );
        fs::remove_file(&anchor).expect("remove damaged anchor");
        assert_eq!(
            first.cleanup_custody(),
            Some(first.custody()),
            "custody never uses anchor bytes"
        );
        let restarted =
            native::in_root(authority, root, Access::Ordinary).expect("ordinary reopen");
        let copied =
            native::in_root(copy, root, Access::Maintenance).expect("admit the copied authority");
        assert_ne!(open_inline_profile(&session, root), original_id);
        assert_ne!(
            first.binding("host"),
            restarted.binding("host"),
            "a new binding is required"
        );
        assert_eq!(
            first.custody(),
            restarted.custody(),
            "the original can clean exact names"
        );
        assert_ne!(
            first.custody(),
            copied.custody(),
            "a new authority object has no old cleanup proof"
        );

        #[cfg(windows)]
        assert_eq!(
            fs::rename(authority, authority.with_file_name("moved"))
                .expect_err("a held authority cannot move")
                .raw_os_error(),
            Some(i32::try_from(windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION).unwrap()),
        );
        #[cfg(target_os = "macos")]
        {
            fs::rename(authority, authority.with_file_name("moved"))
                .expect("move the original object");
            fs::rename(copy, authority).expect("give the old name to a different object");
            assert_eq!(
                first.cleanup_custody(),
                None,
                "substitution invalidates cleanup"
            );
        }
    }
}
