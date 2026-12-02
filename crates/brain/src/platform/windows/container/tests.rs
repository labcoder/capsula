//! Container tests. The loopback test's child is this test binary re-entered at
//! [`contained_probe`] inside a per-test profile, deleted however the test ends.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::{self, Read as _, Write as _};
use std::net::{TcpListener, TcpStream, ToSocketAddrs as _};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TokenCapabilities,
    TokenIsAppContainer,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::Container;
use crate::platform::Job;
use crate::platform::windows::{dacl_entries, hold_chain};
use crate::test_support::Scratch;

const PROBE: &str = "platform::windows::container::tests::contained_probe";
/// Marks where the probe's own arguments start among the test harness's filters.
const MARK: &str = "container-probe";
/// The five variables a contained child gets, and nothing else.
const ENVIRONMENT: [&str; 5] = ["LOCALAPPDATA", "SystemRoot", "TEMP", "TMP", "windir"];

static NEXT: AtomicU32 = AtomicU32::new(0);

/// A profile of this test's own, deleted when it drops, so a failed test leaves none behind.
struct Profile {
    name: String,
    container: Container,
}

impl Profile {
    fn new() -> Self {
        let name = format!(
            "KumochiTest.{}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let container = Container::open(&name).expect("the profile opens");
        Self { name, container }
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let deleted = Container::delete(&self.name);
        assert!(
            deleted.is_ok() || std::thread::panicking(),
            "profile {} wasn't deleted",
            self.name
        );
    }
}

fn exe() -> PathBuf {
    std::env::current_exe().expect("test executable")
}

/// Runs the probe in `container` with `mode` and returns its report lines.
fn probe(container: &Container, mode: &str) -> Vec<String> {
    let job = Job::new().expect("job");
    let arg = format!("--exact {PROBE} --ignored --nocapture -q --test-threads=1 {MARK} {mode}");
    let (process, pipes) =
        Job::spawn_contained(&exe(), &arg, &[&job], container).expect("a contained start");
    drop(pipes.stdin);
    let mut stdout = pipes.stdout;
    let (done, ended) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        if stdout.read_to_string(&mut text).is_ok() {
            done.send(text).unwrap_or_default();
        }
    });
    let text = ended
        .recv_timeout(Duration::from_secs(30))
        .expect("the probe reports and ends");
    job.terminate().expect("the job ends");
    drop(process);
    text.lines()
        .filter(|line| {
            ["ENV ", "TOKEN ", "CONNECT ", "RESOLVE "]
                .iter()
                .any(|p| line.starts_with(p))
        })
        .map(str::to_owned)
        .collect()
}

/// The probe's line starting with `prefix`.
fn line<'a>(lines: &'a [String], prefix: &str) -> &'a str {
    lines
        .iter()
        .find(|line| line.starts_with(prefix))
        .unwrap_or_else(|| panic!("no {prefix} line in {lines:?}"))
}

#[test]
#[ignore = "only runs as the container tests' child"]
fn contained_probe() {
    let args: Vec<String> = std::env::args().collect();
    let Some(at) = args.iter().position(|arg| arg == MARK) else {
        return;
    };
    let mut out = String::new();
    for (name, value) in std::env::vars_os() {
        writeln!(out, "ENV {}={}", name.display(), value.display()).expect("a String takes writes");
    }
    writeln!(
        out,
        "TOKEN appcontainer={} capabilities={}",
        token(TokenIsAppContainer),
        token(TokenCapabilities)
    )
    .expect("a String takes writes");
    let outcome = |result: io::Result<()>| match result {
        Ok(()) => "ok".to_owned(),
        Err(error) => format!("{:?} {:?}", error.kind(), error.raw_os_error()),
    };
    match (args[at + 1].as_str(), args[at + 2].as_str()) {
        ("connect", address) => {
            let address = address.parse().expect("an address");
            let connected = TcpStream::connect_timeout(&address, Duration::from_secs(2));
            writeln!(out, "CONNECT {}", outcome(connected.map(drop)))
        }
        ("resolve", host) => {
            let resolved = (host, 443).to_socket_addrs();
            writeln!(out, "RESOLVE {}", outcome(resolved.map(drop)))
        }
        _ => panic!("an unknown probe mode"),
    }
    .expect("a String takes writes");
    let mut stdout = io::stdout();
    stdout.write_all(out.as_bytes()).expect("stdout");
    stdout.flush().expect("flush");
}

/// The first 32 bits of this process's token information `class`: a flag, or a group count.
fn token(class: TOKEN_INFORMATION_CLASS) -> u32 {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo handle needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `process` is this process's pseudo handle and `token` is writable.
    let opened = unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) };
    assert_ne!(opened, 0, "the token opens");
    let mut buffer = [0_u64; 64];
    let mut len = 0;
    // SAFETY: `buffer` is writable for its whole size, which is passed.
    let read = unsafe {
        GetTokenInformation(
            token,
            class,
            buffer.as_mut_ptr().cast(),
            u32::try_from(size_of_val(&buffer)).expect("small"),
            &raw mut len,
        )
    };
    // SAFETY: `token` was opened above and is closed once.
    unsafe { CloseHandle(token) };
    assert_ne!(read, 0, "the token information reads");
    u32::try_from(buffer[0] & u64::from(u32::MAX)).expect("masked to 32 bits")
}

/// A contained child has no capabilities and only its five variables, and a loopback listener
/// sees nothing from it while the brain's own connection gets through.
#[test]
fn a_contained_child_has_no_capabilities_its_own_environment_and_no_loopback() {
    let profile = Profile::new();
    profile
        .container
        .grant_file(&exe())
        .expect("the test binary granted");
    let listener = TcpListener::bind("127.0.0.1:0").expect("a listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let address = listener.local_addr().expect("its address");
    let lines = probe(&profile.container, &format!("connect {address}"));
    let names: BTreeSet<_> = lines
        .iter()
        .filter_map(|line| {
            line.strip_prefix("ENV ")?
                .split_once('=')
                .map(|(name, _)| name)
        })
        .collect();
    assert_eq!(names, BTreeSet::from(ENVIRONMENT));
    let own = profile.container.folder().display().to_string();
    assert_eq!(
        ["LOCALAPPDATA", "TEMP", "TMP"].map(|name| line(&lines, &format!("ENV {name}="))),
        [
            format!("ENV LOCALAPPDATA={own}"),
            format!("ENV TEMP={own}\\Temp"),
            format!("ENV TMP={own}\\Temp"),
        ]
    );
    assert_eq!(
        line(&lines, "TOKEN "),
        "TOKEN appcontainer=1 capabilities=0"
    );
    assert_eq!(line(&lines, "CONNECT "), "CONNECT TimedOut None");
    assert_eq!(
        listener.accept().map(drop).map_err(|error| error.kind()),
        Err(io::ErrorKind::WouldBlock)
    );
    TcpStream::connect(address).expect("the brain's own connection");
}

/// A grant is read and run, inherited by what the folder holds, and the chain check still holds
/// the folder.
#[test]
fn a_grant_is_read_and_run_inherited_and_passes_the_chain_check() {
    let profile = Profile::new();
    let scratch = Scratch::trusted("container-grant");
    std::fs::create_dir_all(scratch.dir()).expect("a folder");
    let file = scratch.dir().join("weights");
    std::fs::write(&file, b"w").expect("a file");
    profile
        .container
        .grant_folder(scratch.dir())
        .expect("granted");
    let ours = |path: &std::path::Path| {
        dacl_entries(path)
            .into_iter()
            .filter(|entry| entry.sid.starts_with("S-1-15-2-"))
            .map(|entry| (entry.allow, entry.flags, entry.inherited, entry.rights))
            .collect::<Vec<_>>()
    };
    assert_eq!(ours(scratch.dir()), [(true, 0x3, false, 0x0012_00A9)]);
    assert_eq!(ours(&file), [(true, 0, true, 0x0012_00A9)]);
    hold_chain(&file).expect("the chain check holds a granted folder");
    profile
        .container
        .grant_folder(scratch.dir())
        .expect("granted again");
    profile
        .container
        .grant_file(&file)
        .expect("the file granted");
    assert_eq!(ours(scratch.dir()), [(true, 0x3, false, 0x0012_00A9)]);
    assert_eq!(
        ours(&file),
        [(true, 0, false, 0x0012_00A9), (true, 0, true, 0x0012_00A9)]
    );
}

#[expect(
    clippy::disallowed_methods,
    reason = "this test runs mklink as an owned child under the shared spawn lock"
)]
fn junction(link: &std::path::Path, target: &std::path::Path) {
    let _spawning = crate::platform::spawn_lock();
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("mklink runs");
    assert!(status.success(), "the junction is made");
}

/// A junction the container left in its folder is deleted as itself: what it points at survives
/// the profile's delete. `DeleteAppContainerProfile` alone didn't follow it either, so this can't
/// tell the emptying from that delete: the emptying is a second guard.
#[test]
fn a_profiles_delete_never_follows_a_junction_in_its_folder() {
    let profile = Profile::new();
    let scratch = Scratch::trusted("container-junction");
    let canary = scratch.dir().join("canary");
    std::fs::create_dir_all(&canary).expect("a canary folder");
    std::fs::write(canary.join("keep"), b"keep").expect("a canary file");
    let link = profile.container.folder().join("link");
    junction(&link, &canary);
    assert!(
        link.join("keep").is_file(),
        "the junction reaches the canary"
    );
    Container::delete(&profile.name).expect("deleted");
    assert!(!profile.container.folder().exists());
    assert_eq!(
        std::fs::read(canary.join("keep")).expect("the canary"),
        b"keep"
    );
}

/// Opening an existing profile gives its SID and folder again; deleting it removes the folder,
/// and a second delete finds nothing to do.
#[test]
fn a_profile_reopens_and_its_delete_removes_its_folder() {
    let profile = Profile::new();
    let again = Container::open(&profile.name).expect("reopened");
    assert_eq!(again.sid, profile.container.sid);
    assert_eq!(again.folder, profile.container.folder);
    assert!(profile.container.folder().is_dir());
    Container::delete(&profile.name).expect("deleted");
    assert!(!profile.container.folder().exists());
    Container::delete(&profile.name).expect("deleted twice");
}

/// Run by hand under the measuring lock: it touches the network.
#[test]
#[ignore = "touches the network; run by hand under the measuring lock"]
fn a_contained_child_cant_connect_out() {
    let profile = Profile::new();
    profile
        .container
        .grant_file(&exe())
        .expect("the test binary granted");
    let outside = "1.1.1.1:443".parse().expect("an address");
    TcpStream::connect_timeout(&outside, Duration::from_secs(3))
        .expect("the brain's own connection");
    let lines = probe(&profile.container, "connect 1.1.1.1:443");
    assert_eq!(
        line(&lines, "CONNECT "),
        "CONNECT PermissionDenied Some(10013)"
    );
}

/// Run by hand under the measuring lock: it touches the network.
#[test]
#[ignore = "touches the network; run by hand under the measuring lock"]
fn a_contained_child_cant_resolve_names() {
    let profile = Profile::new();
    profile
        .container
        .grant_file(&exe())
        .expect("the test binary granted");
    ("example.com", 443)
        .to_socket_addrs()
        .expect("the brain's own lookup");
    let lines = probe(&profile.container, "resolve example.com");
    assert_eq!(
        line(&lines, "RESOLVE "),
        "RESOLVE Uncategorized Some(11001)"
    );
}
