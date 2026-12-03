//! Finds or starts the brain and acquires both authenticated legs before link attendance.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
#[cfg(not(target_os = "macos"))]
use std::thread;
use std::time::{Duration, Instant};

use kumochi_protocol::BUILD_ID;
#[cfg(not(target_os = "macos"))]
use kumochi_protocol::constants::BRAIN_EXIT_STORE_FULL;
use kumochi_protocol::frame::{self, FrameError, Pipe};
use kumochi_protocol::message::{
    AudioSession, ControlToBrain, ControlToShell, DataToBrain, Hello, IssueSession, ShellTuning,
    TextMetricsV1,
};

use super::PipeClient;
#[cfg(not(target_os = "macos"))]
use super::launch_detached;
#[cfg(not(target_os = "macos"))]
use crate::credential;
use crate::credential::CredentialError;
#[cfg(target_os = "macos")]
use crate::instance::FirstTouchError;
use crate::link::{AtReady, DrawingText, LinkState, Refusal};

const LINK_LOG_TARGET: &str = concat!(env!("CARGO_CRATE_NAME"), "::link");

/// Pause between tries while the brain starts or rotates its capability.
pub(crate) const RETRY_DELAY: Duration = Duration::from_millis(50);
/// How long each handshake read or write may take.
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// `ERROR_PIPE_BUSY`: the pipe exists but another client holds it.
#[cfg(not(target_os = "macos"))]
const PIPE_BUSY: i32 = 231;

/// A failed attempt: why, and what it knows of a child it may have started.
#[derive(Debug)]
pub(crate) struct Failed {
    pub(crate) error: LinkError,
    /// None when the attempt owns no child, as for a detached brain.
    pub(crate) child: Option<super::Unconnected>,
}

impl From<LinkError> for Failed {
    fn from(error: LinkError) -> Self {
        Self { error, child: None }
    }
}

/// Why a connection attempt failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LinkError {
    #[cfg(not(target_os = "macos"))]
    #[error("no brain pipe")]
    NoBrain,
    #[error("the brain pipe is busy")]
    Busy,
    #[error("can't start the brain")]
    Launch(#[source] std::io::Error),
    #[cfg(not(target_os = "macos"))]
    #[error("the pipe isn't served by the brain beside the shell")]
    NotOurBrain,
    #[cfg(not(target_os = "macos"))]
    #[error("Credential Manager is full")]
    StoreFull,
    #[error("no capability yet")]
    Capability(#[from] CredentialError),
    #[error("the brain closed the connection during the handshake")]
    Rejected,
    #[error("missing or invalid shell tuning")]
    Tuning,
    #[error("the queued connection attempt expired")]
    ConnectExpired,
    #[error("the brain is from another build")]
    BuildMismatch,
    #[cfg(target_os = "macos")]
    #[error("can't read the instance item")]
    Item(#[source] kumochi_storage::ItemError),
    #[cfg(target_os = "macos")]
    #[error("can't turn off core dumps")]
    Harden,
    #[cfg(target_os = "macos")]
    #[error("the brain child's custody ended")]
    Custody,
    #[cfg(target_os = "macos")]
    #[error("first touch refused")]
    FirstTouch(#[source] FirstTouchError),
    #[error("quitting")]
    Quitting,
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error(transparent)]
    Io(std::io::Error),
}

impl LinkError {
    pub(crate) fn log_unreachable(&self) {
        let (kind, os_code) = self.diagnostic();
        tracing::error!(target: LINK_LOG_TARGET, kind, os_code, "can't reach the brain");
    }

    fn diagnostic(&self) -> (&'static str, Option<i32>) {
        match self {
            #[cfg(not(target_os = "macos"))]
            Self::NoBrain => ("no_brain", None),
            Self::Busy => ("busy", None),
            Self::Launch(error) => ("launch", error.raw_os_error()),
            #[cfg(not(target_os = "macos"))]
            Self::NotOurBrain => ("not_our_brain", None),
            #[cfg(not(target_os = "macos"))]
            Self::StoreFull => ("store_full", None),
            Self::Capability(_) => ("capability", None),
            Self::Rejected => ("rejected", None),
            Self::Tuning => ("tuning", None),
            Self::ConnectExpired => ("connect_expired", None),
            Self::BuildMismatch => ("build_mismatch", None),
            #[cfg(target_os = "macos")]
            Self::Item(kumochi_storage::ItemError::Failed(code)) => ("item", Some(*code)),
            #[cfg(target_os = "macos")]
            Self::Item(_) => ("item", None),
            #[cfg(target_os = "macos")]
            Self::Harden => ("harden", None),
            #[cfg(target_os = "macos")]
            Self::Custody => ("custody", None),
            #[cfg(target_os = "macos")]
            Self::FirstTouch(_) => ("first_touch", None),
            Self::Quitting => ("quitting", None),
            Self::Frame(FrameError::TooLarge { .. }) => ("frame_too_large", None),
            Self::Frame(FrameError::Truncated) => ("frame_truncated", None),
            Self::Frame(FrameError::Malformed(_)) => ("frame_malformed", None),
            Self::Frame(FrameError::Io(error)) => ("frame_io", error.raw_os_error()),
            Self::Frame(FrameError::Chunks) => ("frame_chunks", None),
            Self::Io(error) => ("io", error.raw_os_error()),
        }
    }

    /// The refusal a link that doesn't relaunch ends on, by kind.
    pub(crate) fn refusal(&self) -> Refusal {
        match self {
            #[cfg(target_os = "macos")]
            Self::FirstTouch(error) => Refusal::FirstTouch(*error),
            Self::Busy => Refusal::BrainBusy,
            Self::ConnectExpired => Refusal::Expired,
            _ => Refusal::Connect,
        }
    }

    /// What a link that waits for Retry shows for this failure.
    #[cfg_attr(
        target_os = "macos",
        expect(clippy::unused_self, reason = "macOS has no store-full failure")
    )]
    pub(crate) fn state(&self) -> LinkState {
        #[cfg(not(target_os = "macos"))]
        if matches!(self, Self::StoreFull) {
            return LinkState::StoreFull;
        }
        LinkState::Failed
    }
}

/// An authenticated connection. Dropping it closes both pipes.
#[derive(Debug)]
pub(crate) struct Connection {
    pub(crate) control: Arc<PipeClient>,
    pub(crate) data: Arc<PipeClient>,
    pub(crate) issue_origin: IssueSession,
    pub(crate) drawing_font_family: Option<Arc<str>>,
    pub(crate) tuning: ShellTuning,
}

/// Connects, starting the brain once if none answers. Legacy uses the deadline for retries;
/// `QueuedRequired` uses it as a hard deadline for the whole attempt.
#[cfg(not(target_os = "macos"))]
#[expect(
    clippy::too_many_arguments,
    reason = "the link supplies the pair identity, deadline and existing callbacks"
)]
pub(crate) fn connect_brain(
    brain: &Path,
    session: u32,
    audio: AudioSession,
    repair_of: Option<IssueSession>,
    deadline: Instant,
    quitting: impl Fn() -> bool,
    quit_parked: impl Fn(&PipeClient),
    mut text_metrics: impl FnMut(Instant) -> DrawingText,
) -> Result<Connection, LinkError> {
    connect_with(
        deadline,
        quitting,
        quit_parked,
        |attempt| {
            handshake(brain, session, audio, repair_of, attempt, || {
                text_metrics(deadline)
            })
        },
        || {
            launch_detached(brain).map(|mut child| {
                move || {
                    child
                        .try_wait()
                        .ok()
                        .flatten()
                        .and_then(|status| status.code())
                }
            })
        },
    )
}

/// [`connect_brain`] with its handshake and launch supplied. `launch` returns a poll of the
/// started brain's exit code, `None` while it runs; after any failed handshake an exit with
/// [`BRAIN_EXIT_STORE_FULL`] is `StoreFull`, and any other keeps retrying until the deadline.
#[cfg(not(target_os = "macos"))]
pub(crate) fn connect_with<Exit: FnMut() -> Option<i32>>(
    deadline: Instant,
    quitting: impl Fn() -> bool,
    quit_parked: impl Fn(&PipeClient),
    mut handshake: impl FnMut(Option<Instant>) -> Result<Connection, LinkError>,
    mut launch: impl FnMut() -> std::io::Result<Exit>,
) -> Result<Connection, LinkError> {
    let attempt = Some(deadline);
    let mut launched: Option<Exit> = None;
    loop {
        check_attempt(attempt)?;
        let error = match handshake(attempt) {
            Ok(connection) if check_attempt(attempt).is_err() => {
                if quitting() {
                    quit_parked(&connection.control);
                }
                return Err(LinkError::ConnectExpired);
            }
            Ok(connection) => return Ok(connection),
            Err(LinkError::NoBrain) if quitting() && launched.is_none() => {
                return Err(LinkError::Quitting);
            }
            Err(LinkError::NoBrain) if launched.is_none() => {
                check_attempt(attempt)?;
                launched = Some(launch().map_err(LinkError::Launch)?);
                continue;
            }
            // That brain exits by itself; start ours once its pipe is gone.
            Err(LinkError::BuildMismatch) => {
                launched = None;
                LinkError::BuildMismatch
            }
            Err(error @ LinkError::NotOurBrain) => {
                return Err(error);
            }
            Err(error) => error,
        };
        // Our brain refused a full store, which no retry makes room in.
        if launched.as_mut().and_then(|exit| exit()) == Some(i32::from(BRAIN_EXIT_STORE_FULL)) {
            return Err(LinkError::StoreFull);
        }
        // A brain we started is kept so it can be told to quit; otherwise nothing waits on us.
        if quitting() && launched.is_none() {
            return Err(LinkError::Quitting);
        }
        if Instant::now() >= deadline {
            return Err(error);
        }
        let (kind, os_code) = error.diagnostic();
        tracing::debug!(target: LINK_LOG_TARGET, kind, os_code, "retrying");
        thread::sleep(attempt.map_or(RETRY_DELAY, |end| {
            RETRY_DELAY.min(end.saturating_duration_since(Instant::now()))
        }));
    }
}

#[cfg(not(target_os = "macos"))]
fn handshake(
    brain: &Path,
    session: u32,
    audio: AudioSession,
    repair_of: Option<IssueSession>,
    attempt: Option<Instant>,
    text_metrics: impl FnOnce() -> DrawingText,
) -> Result<Connection, LinkError> {
    let open_control = || {
        let control = open(&Pipe::Control.name(session), brain, attempt)?;
        // A brain that hangs mid-handshake must not hang the shell with it.
        control.set_timeout(Some(HANDSHAKE_TIMEOUT));
        Ok(control)
    };
    let control = open_control()?;
    let hello = Hello {
        build_id: BUILD_ID.to_owned(),
        capability: credential::read(session)?,
    };
    handshake_or_probe(
        control,
        hello,
        audio,
        repair_of,
        attempt,
        text_metrics(),
        || open(&Pipe::Data.name(session), brain, attempt),
        open_control,
    )
}

/// A brain built before the queued greeting can't decode it, so it closes without saying it is
/// from another build. After a queued greeting goes unanswered, the Legacy Hello every build reads
/// asks again on a fresh control leg, so such a brain answers `BuildMismatch` and exits. Any
/// other answer stays a refusal: the probe never opens a data leg or starts a Legacy session.
#[cfg(not(target_os = "macos"))]
#[expect(
    clippy::too_many_arguments,
    reason = "the handshake's own arguments plus the leg the probe reopens"
)]
fn handshake_or_probe(
    control: PipeClient,
    hello: Hello,
    audio: AudioSession,
    repair_of: Option<IssueSession>,
    attempt: Option<Instant>,
    drawing: DrawingText,
    open_data: impl FnOnce() -> Result<PipeClient, LinkError>,
    reopen_control: impl FnOnce() -> Result<PipeClient, LinkError>,
) -> Result<Connection, LinkError> {
    match handshake_pair(
        control,
        hello.clone(),
        audio,
        repair_of,
        attempt,
        drawing,
        open_data,
    ) {
        Err(LinkError::Rejected) if audio == AudioSession::QueuedRequired => {
            let control = reopen_control()?;
            let limit = Instant::now() + HANDSHAKE_TIMEOUT;
            let mut probe =
                HandshakeIo(&control, Some(attempt.map_or(limit, |end| end.min(limit))));
            write_control_hello(&mut probe, hello, AudioSession::Legacy, None)?;
            match welcome(&mut probe) {
                Err(LinkError::BuildMismatch) => Err(LinkError::BuildMismatch),
                _ => Err(LinkError::Rejected),
            }
        }
        result => result,
    }
}

pub(crate) fn handshake_pair(
    control: PipeClient,
    hello: Hello,
    audio: AudioSession,
    repair_of: Option<IssueSession>,
    attempt: Option<Instant>,
    drawing: DrawingText,
    open_data: impl FnOnce() -> Result<PipeClient, LinkError>,
) -> Result<Connection, LinkError> {
    let limit = Instant::now() + HANDSHAKE_TIMEOUT;
    let deadline = Some(attempt.map_or(limit, |end| end.min(limit)));
    let mut handshake = HandshakeIo(&control, deadline);
    write_control_hello(&mut handshake, hello.clone(), audio, repair_of)?;
    let issue_origin = welcome(&mut handshake)?;
    check_attempt(deadline)?;
    let data = open_data()?;
    let mut data_handshake = HandshakeIo(&data, deadline);
    write_data_hello(&mut data_handshake, hello, audio, issue_origin)?;
    let profile = drawing.profile.filter(TextMetricsV1::valid);
    frame::write(
        &mut data_handshake,
        &DataToBrain::TextMetrics(profile),
        Pipe::Data,
    )?;
    let tuning = read_shell_tuning(&mut handshake, issue_origin)?;
    check_attempt(deadline)?;
    data.set_timeout(None);
    control.set_timeout(None);
    Ok(Connection {
        control: Arc::new(control),
        data: Arc::new(data),
        issue_origin,
        drawing_font_family: drawing.font_family,
        tuning,
    })
}

pub(crate) fn read_shell_tuning(
    control: &mut impl Read,
    origin: IssueSession,
) -> Result<ShellTuning, LinkError> {
    match frame::read(control, Pipe::Control)? {
        Some(ControlToShell::ShellTuning { session, tuning })
            if session == origin && tuning.valid() =>
        {
            Ok(tuning)
        }
        _ => Err(LinkError::Tuning),
    }
}

/// One attempt to reach the brain, by `deadline`: a detached brain over its pipes, or on macOS
/// a parent-bound child over its pair. Returns the connection and, only for a child, its owner,
/// which the link settles once the connection ends.
///
/// # Errors
/// Why the attempt failed and, for a child, how far it got; a child that started is settled
/// before the error returns.
#[expect(
    clippy::too_many_arguments,
    reason = "the link supplies the brain, its identity, deadline and existing callbacks"
)]
pub(crate) fn connect(
    brain: &Path,
    #[cfg_attr(
        target_os = "macos",
        expect(unused_variables, reason = "the pair has no names")
    )]
    session: u32,
    #[cfg_attr(
        not(target_os = "macos"),
        expect(unused_variables, reason = "only the pair starts a child")
    )]
    word: &Arc<super::SpawnWord>,
    audio: AudioSession,
    repair_of: Option<IssueSession>,
    deadline: Instant,
    #[cfg_attr(
        target_os = "macos",
        expect(unused_variables, reason = "the child's owner retires it after Quit")
    )]
    quitting: impl Fn() -> bool,
    #[cfg_attr(
        target_os = "macos",
        expect(unused_variables, reason = "the child's owner retires it after Quit")
    )]
    quit_parked: impl Fn(&PipeClient),
    text_metrics: impl FnMut(Instant) -> DrawingText,
    #[cfg_attr(
        not(target_os = "macos"),
        expect(unused_variables, reason = "only the pair has a READY")
    )]
    at_ready: Option<&AtReady>,
) -> Result<(Connection, Option<super::ChildOwner>), Failed> {
    #[cfg(not(target_os = "macos"))]
    {
        connect_brain(
            brain,
            session,
            audio,
            repair_of,
            deadline,
            quitting,
            quit_parked,
            text_metrics,
        )
        .map(|connection| (connection, None))
        .map_err(Failed::from)
    }
    #[cfg(target_os = "macos")]
    {
        let channel =
            super::macos::channel().map_err(|error| not_spawned(LinkError::Launch(error)))?;
        connect_pair(
            brain,
            Arc::clone(word),
            channel,
            audio,
            repair_of,
            deadline,
            text_metrics,
            at_ready,
        )
        .map(|(connection, owner)| (connection, Some(owner)))
    }
}

/// Starts a parent-bound brain as the shell's child and connects over its pair, all by
/// `deadline`: READY, then `at_ready` when there is one, then the instance item from the
/// Keychain, then the initiator. Returns the connection and the child's owner, which retires the
/// child when dropped.
///
/// # Errors
/// `Quitting` when Quit came first, `Launch` when no child started, `Busy` when the child
/// exited as another session's brain holds this user's instance, or why the pair failed.
#[cfg(target_os = "macos")]
#[expect(
    clippy::too_many_arguments,
    reason = "the pair attempt's brain, identity, deadline, metrics and first touch"
)]
pub(crate) fn connect_pair(
    brain: &Path,
    word: Arc<super::SpawnWord>,
    channel: kumochi_session::Channel,
    audio: AudioSession,
    repair_of: Option<IssueSession>,
    deadline: Instant,
    text_metrics: impl FnOnce(Instant) -> DrawingText,
    at_ready: Option<&AtReady>,
) -> Result<(Connection, super::child::ChildOwner), Failed> {
    check_attempt(Some(deadline)).map_err(not_spawned)?;
    connect_pair_with(
        |by| super::macos::start_brain(brain, word, by),
        super::macos::limit_core_dumps,
        || at_ready.map_or(Ok(()), AtReady::run),
        super::macos::read_instance,
        channel,
        audio,
        repair_of,
        deadline,
        text_metrics,
    )
}

/// [`connect_pair`] with its spawn, its core-dump limit, its first touch and its item read
/// supplied. A failure after the spawn settles the child before it returns, so no later attempt
/// starts beside it; an exit with [`BRAIN_EXIT_BUSY`](kumochi_protocol::constants::BRAIN_EXIT_BUSY)
/// is `Busy`, unless first touch refused first, and a transport timeout once the deadline has
/// passed is `ConnectExpired`. From the spawn on, custody ending shuts the ends
/// down, so every wait of the attempt returns at once, and once connected it aborts both legs: a
/// peer that keeps its ends open can't hold either. No connection is handed over once custody has
/// ended, and a failed attempt shuts its ends down before it settles.
#[cfg(target_os = "macos")]
#[expect(
    clippy::too_many_arguments,
    reason = "the pair attempt's identity, deadline and its four injected platform calls"
)]
pub(super) fn connect_pair_with(
    start: impl FnOnce(
        Instant,
    ) -> Result<
        (super::child::ChildOwner, super::macos::ShellEnds),
        super::macos::NotStarted,
    >,
    harden: impl FnOnce() -> std::io::Result<()>,
    at_ready: impl FnOnce() -> Result<(), FirstTouchError>,
    read_item: impl FnOnce(
        &mut [u8; kumochi_session::SECRET_LEN],
    ) -> Result<(), kumochi_storage::ItemError>,
    channel: kumochi_session::Channel,
    audio: AudioSession,
    repair_of: Option<IssueSession>,
    deadline: Instant,
    text_metrics: impl FnOnce(Instant) -> DrawingText,
) -> Result<(Connection, super::child::ChildOwner), Failed> {
    use super::child::{Exit, Settled, Unconnected};
    use kumochi_protocol::constants::BRAIN_EXIT_BUSY;
    let (owner, ends) = start(deadline).map_err(|error| {
        let child = if matches!(error, super::macos::NotStarted::Pending) {
            Unconnected::Pending
        } else {
            Unconnected::NotSpawned
        };
        Failed {
            error: not_started(error, deadline),
            child: Some(child),
        }
    })?;
    let mut held = None;
    let connected = ends
        .control
        .try_clone()
        .and_then(|control| Ok([control, ends.data.try_clone()?]))
        .map_err(LinkError::Io)
        .and_then(|duplicates| {
            // Weak, so a failed attempt's ends close with it, not when custody ends.
            let shut = Arc::downgrade(held.insert(Arc::new(duplicates)));
            owner.on_settled(move || {
                if let Some(ends) = shut.upgrade() {
                    shut_down(&ends);
                }
            });
            check_attempt(Some(deadline))?;
            after_ready(
                ends,
                channel,
                audio,
                repair_of,
                deadline,
                text_metrics,
                harden,
                at_ready,
                read_item,
                || owner.has_ended(),
            )
        })
        .and_then(|connection| {
            let legs = [&connection.control, &connection.data].map(Arc::downgrade);
            // In place of the shutdown, which has run already if custody has ended.
            owner.on_settled(move || {
                for leg in legs.iter().filter_map(std::sync::Weak::upgrade) {
                    leg.abort();
                }
            });
            if owner.has_ended() {
                return Err(LinkError::Custody);
            }
            Ok(connection)
        });
    match connected {
        Ok(connection) => Ok((connection, owner)),
        Err(error) => {
            let error = match error {
                LinkError::Io(error) | LinkError::Frame(FrameError::Io(error))
                    if error.kind() == std::io::ErrorKind::TimedOut
                        && Instant::now() >= deadline =>
                {
                    LinkError::ConnectExpired
                }
                error => error,
            };
            // The brain sees EOF now, so a child that exits on it is reaped, not killed.
            if let Some(ends) = &held {
                shut_down(ends);
            }
            let settled = owner.settle();
            let error = match settled {
                Settled::Reaped(Exit::Code(code))
                    if code == i32::from(BRAIN_EXIT_BUSY)
                        && !matches!(error, LinkError::FirstTouch(_)) =>
                {
                    LinkError::Busy
                }
                _ => error,
            };
            Err(Failed {
                error,
                child: Some(Unconnected::Settled(settled)),
            })
        }
    }
}

/// Shuts down both of the shell's ends, so every wait on them returns and the brain sees EOF.
#[cfg(target_os = "macos")]
fn shut_down(ends: &[std::os::unix::net::UnixStream; 2]) {
    for end in ends {
        // An end that's already shut down has nothing left to wake.
        let _shut = end.shutdown(std::net::Shutdown::Both);
    }
}

/// An attempt refused before any spawn.
#[cfg(target_os = "macos")]
fn not_spawned(error: LinkError) -> Failed {
    Failed {
        error,
        child: Some(super::Unconnected::NotSpawned),
    }
}

/// Waits for the brain's READY byte, then turns off core dumps with `harden`, then runs first
/// touch with `at_ready`, then reads the instance capability with `read_item`, then runs
/// [`over_pair`]. Nothing is written and the item isn't read until READY arrives, and a wrong byte
/// or the stream ending is `Rejected`. A failed `harden` is `Harden` and a refused `at_ready` is
/// `FirstTouch`; neither reads the item. The deadline and custody are checked on each side of
/// first touch and of the item read, so an answer from either past them doesn't count.
#[cfg(target_os = "macos")]
#[expect(
    clippy::too_many_arguments,
    reason = "the pair attempt's ends, identity, deadline, custody and its three platform calls"
)]
pub(super) fn after_ready(
    ends: super::macos::ShellEnds,
    channel: kumochi_session::Channel,
    audio: AudioSession,
    repair_of: Option<IssueSession>,
    deadline: Instant,
    text_metrics: impl FnOnce(Instant) -> DrawingText,
    harden: impl FnOnce() -> std::io::Result<()>,
    at_ready: impl FnOnce() -> Result<(), FirstTouchError>,
    read_item: impl FnOnce(
        &mut [u8; kumochi_session::SECRET_LEN],
    ) -> Result<(), kumochi_storage::ItemError>,
    ended: impl Fn() -> bool,
) -> Result<Connection, LinkError> {
    use kumochi_protocol::constants::SESSION_READY;
    let in_custody = || {
        if ended() {
            return Err(LinkError::Custody);
        }
        Ok(())
    };
    match super::macos::read_ready(&ends, deadline) {
        Ok(Some(SESSION_READY)) => {}
        Ok(_) => return Err(LinkError::Rejected),
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
            return Err(LinkError::ConnectExpired);
        }
        Err(error) => return Err(LinkError::Io(error)),
    }
    // Before the secret exists, so no core dump of this process can hold it.
    harden().map_err(|_| LinkError::Harden)?;
    check_attempt(Some(deadline))?;
    in_custody()?;
    // The shell's own lock and log come before the item, so a refused first touch reads nothing.
    let touched = at_ready();
    // Before the fences, so an allocation that stalls past either can't start the read.
    let mut secret = super::macos::Secret::zeroed();
    // First touch can outlast the attempt too, so its answer counts only within the fences.
    check_attempt(Some(deadline))?;
    in_custody()?;
    touched.map_err(LinkError::FirstTouch)?;
    let read = read_item(secret.bytes_mut());
    // The Keychain call can outlast the attempt, so its answer counts only within the deadline.
    check_attempt(Some(deadline))?;
    in_custody()?;
    read.map_err(LinkError::Item)?;
    over_pair(
        ends,
        secret,
        channel,
        audio,
        repair_of,
        deadline,
        text_metrics(deadline),
    )
}

/// Why the attempt ends when no child started: a spawn report still pending at the attempt's
/// deadline is that deadline, not a launch failure.
#[cfg(target_os = "macos")]
pub(super) fn not_started(error: super::macos::NotStarted, deadline: Instant) -> LinkError {
    use super::child::Refusal;
    use super::macos::NotStarted;
    match error {
        NotStarted::Refused(Refusal::Quitting) => LinkError::Quitting,
        NotStarted::Refused(Refusal::Spawn(error)) => LinkError::Launch(error),
        NotStarted::Refused(Refusal::Claimed | Refusal::AutoReap) => {
            LinkError::Launch(std::io::ErrorKind::ResourceBusy.into())
        }
        NotStarted::Pending if Instant::now() >= deadline => LinkError::ConnectExpired,
        NotStarted::Pending => LinkError::Launch(std::io::ErrorKind::TimedOut.into()),
    }
}

/// The session path's attempt: the initiator, both greetings with the zero placeholder and the
/// brain's `ShellTuning`, and then the next control frame, which must be Settings, or a
/// maintenance start's `ProfileErase`. The runtime sends Settings first once it has committed, so
/// it's the attempt's completion point. It stays in the control leg, so the link reads it first
/// and in order.
#[cfg(target_os = "macos")]
pub(super) fn over_pair(
    ends: super::macos::ShellEnds,
    secret: super::macos::Secret,
    channel: kumochi_session::Channel,
    audio: AudioSession,
    repair_of: Option<IssueSession>,
    deadline: Instant,
    drawing: DrawingText,
) -> Result<Connection, LinkError> {
    let (control, data) =
        super::macos::initiate(ends, secret, channel, deadline).map_err(LinkError::Io)?;
    let hello = Hello::session(BUILD_ID.to_owned());
    let connection = handshake_pair(
        control,
        hello,
        audio,
        repair_of,
        Some(deadline),
        drawing,
        || Ok(data),
    )?;
    let phase = deadline.min(Instant::now() + HANDSHAKE_TIMEOUT);
    let settings = connection.control.peek_control(phase);
    connection.control.set_timeout(None);
    check_attempt(Some(deadline))?;
    if Instant::now() >= phase {
        return Err(LinkError::Io(std::io::ErrorKind::TimedOut.into()));
    }
    match settings? {
        Some(
            ControlToShell::Settings { .. } | ControlToShell::ProfileErase { request: None, .. },
        ) => Ok(connection),
        _ => Err(LinkError::Rejected),
    }
}

fn write_control_hello(
    writer: &mut impl Write,
    hello: Hello,
    audio: AudioSession,
    repair_of: Option<IssueSession>,
) -> Result<(), FrameError> {
    let greeting = match (audio, repair_of) {
        (AudioSession::Legacy, _) => ControlToBrain::Hello(hello),
        (AudioSession::QueuedRequired, None) => ControlToBrain::QueuedHello(hello),
        (AudioSession::QueuedRequired, Some(previous)) => {
            ControlToBrain::QueuedAudioReconnect(Box::new(hello), previous)
        }
    };
    frame::write(writer, &greeting, Pipe::Control)
}

fn write_data_hello(
    writer: &mut impl Write,
    hello: Hello,
    audio: AudioSession,
    issue_origin: IssueSession,
) -> Result<(), FrameError> {
    let greeting = match audio {
        AudioSession::Legacy => DataToBrain::Hello(hello),
        AudioSession::QueuedRequired => DataToBrain::QueuedHello(hello, issue_origin),
    };
    frame::write(writer, &greeting, Pipe::Data)
}

fn check_attempt(attempt: Option<Instant>) -> Result<(), LinkError> {
    if attempt.is_some_and(|end| Instant::now() >= end) {
        return Err(LinkError::ConnectExpired);
    }
    Ok(())
}

struct HandshakeIo<'a>(&'a PipeClient, Option<Instant>);

impl<'a> HandshakeIo<'a> {
    fn bounded(&self) -> std::io::Result<&'a PipeClient> {
        if let Some(end) = self.1 {
            let remaining = end.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            self.0.set_timeout(Some(remaining.min(HANDSHAKE_TIMEOUT)));
        }
        Ok(self.0)
    }
}

impl Read for HandshakeIo<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        self.bounded()?.read(bytes)
    }
}

impl Write for HandshakeIo<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.bounded()?.write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The brain's answer to Hello: its issue session, or why this brain can't be used.
pub(crate) fn welcome(control: &mut impl Read) -> Result<IssueSession, LinkError> {
    match frame::read::<ControlToShell>(control, Pipe::Control)? {
        None
        | Some(
            ControlToShell::RunState { .. }
            | ControlToShell::Ping
            | ControlToShell::Scenes { .. }
            | ControlToShell::ThreadDeleted { .. }
            | ControlToShell::MainChatCleared { .. }
            | ControlToShell::HistoryCleanupPending(_)
            | ControlToShell::ProfileErase { .. }
            | ControlToShell::TurnRefused { .. }
            | ControlToShell::Settings { .. }
            | ControlToShell::SpokenRepliesDefaulted(_)
            | ControlToShell::Error(_)
            | ControlToShell::ScenesV1 { .. }
            | ControlToShell::NoVisual { .. }
            | ControlToShell::Account(_)
            | ControlToShell::ThreadsChanged
            | ControlToShell::Focus { .. }
            | ControlToShell::CaptureDone { .. }
            | ControlToShell::CaptureFailed { .. }
            | ControlToShell::ThreadModelSet { .. }
            | ControlToShell::ThreadModelRead { .. }
            | ControlToShell::TaskAttention { .. }
            | ControlToShell::GitHub(_)
            | ControlToShell::GitHubError(_)
            | ControlToShell::DrawingReplacementFailed { .. }
            | ControlToShell::DrawingNotReturned { .. }
            | ControlToShell::ActionState { .. }
            | ControlToShell::IssueRefused { .. }
            | ControlToShell::IssueUnavailable { .. }
            | ControlToShell::Connections(_)
            | ControlToShell::AnthropicKeyStage { .. }
            | ControlToShell::AnthropicKeyStageDone { .. }
            | ControlToShell::AnthropicKeyRemoved { .. }
            | ControlToShell::AnthropicKeyReconciled { .. }
            | ControlToShell::SpeechRevoked { .. }
            | ControlToShell::SpeechDecisionTaken(..)
            | ControlToShell::QueuedAudioRegistered(..)
            | ControlToShell::VoiceHoldStatus { .. }
            | ControlToShell::VoiceHoldStopAccepted { .. }
            | ControlToShell::ScreenHolds(_)
            | ControlToShell::FixtureEngineActive
            | ControlToShell::ShellTuning { .. }
            | ControlToShell::HoldScreen { .. }
            | ControlToShell::Voice(_),
        ) => Err(LinkError::Rejected),
        Some(ControlToShell::BuildMismatch { .. }) => {
            tracing::warn!(target: LINK_LOG_TARGET, shell_build = BUILD_ID, "brain from another build");
            Err(LinkError::BuildMismatch)
        }
        Some(ControlToShell::Welcome {
            incarnation,
            issue_epoch,
        }) => Ok(IssueSession {
            incarnation,
            epoch: issue_epoch,
        }),
    }
}

/// Opens a pipe and checks that the brain beside the shell serves it.
#[cfg(not(target_os = "macos"))]
pub(crate) fn open(
    name: &str,
    brain: &Path,
    attempt: Option<Instant>,
) -> Result<PipeClient, LinkError> {
    check_attempt(attempt)?;
    let pipe = PipeClient::open(name).map_err(|error| match error.raw_os_error() {
        _ if error.kind() == std::io::ErrorKind::NotFound => LinkError::NoBrain,
        Some(PIPE_BUSY) => LinkError::Busy,
        _ => LinkError::Io(error),
    })?;
    check_attempt(attempt)?;
    let server = pipe.server_image().map_err(LinkError::Io)?;
    if !server.as_os_str().eq_ignore_ascii_case(brain.as_os_str()) {
        return Err(LinkError::NotOurBrain);
    }
    check_attempt(attempt)?;
    Ok(pipe)
}

#[cfg(test)]
#[path = "connect_diagnostics_tests.rs"]
mod diagnostics_tests;

#[cfg(test)]
#[path = "connect_greeting_tests.rs"]
mod greeting_tests;

#[cfg(all(test, windows))]
#[path = "connect_tests.rs"]
mod tests;
