//! One Claude Code question on one launch (docs/development/claude-code.md, "A question"). The
//! core admits an [`Attempt`] and its start task waits for the process and for Kumochi's MCP
//! server to connect; the round of the [`ClaudeQuestion`] that takes it binds the run, asks to
//! send, seeds, runs the start check and reads the answer.
//! Each attempt sends the core exactly one [`Outcome`], through its one [`Report`].

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kumochi_protocol::constants::MCP_SERVER_NAME;
use kumochi_protocol::message::{Action, ClaudeVersion, ErrorKey, ThreadId, UserError};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;

use super::audit::{self, ASK_AGAIN, SERVER_WAIT, ServerWait, Waiting};
use super::lane::Failure;
use super::seed;
use super::stream::{LineFramer, Mapped, StreamMapper};
use super::supervisor::{
    Control, Launch, LaunchFailed, LaunchRefused, Pipes, SETTLE, StdinRefused, StdinWriter,
};
use crate::bridge::LaunchId;
use crate::connections::model::budget::Budget;
use crate::context::{InputItem, Origin, ToolSchema};
use crate::coordinator::{BuildKey, Input as CoordinatorInput, SendKey};
use crate::engines::{
    Answer, ClaudeStreamFailure, Engine, EngineFailure, Finish, PictureReceipt, Round, RunRequest,
    SendGate, ToolName, TurnEvent,
};

/// How long a warm launch waits for its question [guess, the design's 30 s].
pub(crate) const WARM: Duration = Duration::from_secs(30);
/// How long a question may take from its bind.
pub(crate) const QUESTION: Duration = Duration::from_secs(120);

/// The clock warm expiry is judged by; tests set it.
#[derive(Clone)]
pub(crate) struct Clock(pub(crate) Arc<dyn Fn() -> Instant + Send + Sync>);

impl Clock {
    pub(crate) fn now(&self) -> Instant {
        (self.0)()
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self(Arc::new(Instant::now))
    }
}

impl fmt::Debug for Clock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Clock")
    }
}

/// The tools a launch offers, frozen with it: the launch's allow list and its start check's
/// expected set both read this one value.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Offer {
    /// No tools: a text answer.
    Nothing,
    /// The authorized names and their canonical schemas, shared with the listener.
    Mcp(Origin, Vec<ToolName>, Arc<[ToolSchema]>),
}

impl Offer {
    /// What a build's launch may offer: the tools its built request offers that `origin` may
    /// also call over MCP, or nothing when there are none.
    pub(crate) fn authorized(origin: Origin, offered: &[ToolSchema]) -> Self {
        let (tools, schemas): (Vec<_>, Vec<_>) = crate::dispatch::mcp_schemas(origin)
            .into_iter()
            .filter(|schema| offered.iter().any(|tool| tool.name == schema.name))
            .filter_map(|schema| crate::dispatch::named(schema.name).map(|name| (name, schema)))
            .unzip();
        if tools.is_empty() {
            Self::Nothing
        } else {
            Self::Mcp(origin, tools, schemas.into())
        }
    }

    pub(crate) fn schemas(&self) -> &[ToolSchema] {
        match self {
            Self::Nothing => &[],
            Self::Mcp(_, _, schemas) => schemas,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_tests(origin: Origin, tools: Vec<ToolName>) -> Self {
        let schemas: Vec<_> = crate::dispatch::mcp_schemas(origin)
            .into_iter()
            .filter(|schema| {
                crate::dispatch::named(schema.name).is_some_and(|name| tools.contains(&name))
            })
            .collect();
        Self::Mcp(origin, tools, schemas.into())
    }
}

impl fmt::Debug for Offer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nothing => f.write_str("Nothing"),
            Self::Mcp(origin, tools, _) => f.debug_tuple("Mcp").field(origin).field(tools).finish(),
        }
    }
}

/// What a launch is fixed to at spawn; equal snapshots may share a launch. Its Debug shows the
/// model and effort by length only.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LaunchSnapshot {
    pub(crate) thread: ThreadId,
    pub(crate) model: String,
    pub(crate) effort: Option<String>,
    /// Claude Code's connection generation.
    pub(crate) account: u64,
    pub(crate) offer: Offer,
    pub(crate) version: ClaudeVersion,
}

impl fmt::Debug for LaunchSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchSnapshot")
            .field("thread", &self.thread)
            .field("model_bytes", &self.model.len())
            .field("effort_bytes", &self.effort.as_ref().map(String::len))
            .field("account", &self.account)
            .field("offer", &self.offer)
            .field("version", &self.version)
            .finish()
    }
}

/// How an attempt ended, as the core hears it once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The question ended normally, was cancelled, or was never asked.
    Clean,
    /// Claude Code didn't start correctly: its server didn't connect, the start check failed, or
    /// it answered, ended, broke the stream or ran out of time before an init passed.
    Start,
    /// A deadline passed.
    Deadline,
    /// stdout ended first.
    Eof,
    /// The launch never ran, or was revoked under the question.
    Launch,
    /// The lane refused it: stuck after a teardown it couldn't confirm, or closing.
    Refused,
    /// stdout broke its rules.
    Stream(ClaudeStreamFailure),
}

/// What attempts tell the core, on one channel it drains.
#[derive(Debug)]
pub(crate) enum Note {
    /// An attempt's one terminal report.
    Ended { id: LaunchId, outcome: Outcome },
    /// The provider's failure was parsed, even if stream delivery is backpressured.
    ProviderObserved(BuildKey),
    /// A seeded question ended with a provider failure. Only confirmed sign-out answers.
    ProviderFailed {
        id: LaunchId,
        key: SendKey,
        until: Instant,
        signed_out: oneshot::Sender<()>,
    },
    /// A round whose warm attempt expired before bind wants a fresh one.
    Refresh(Refresh),
    /// A round's launch would seed a build that may call tools; the core authorizes it first.
    Bind(Bind),
}

/// A launch to authorize for a build's calls: `reply` hears the deadline its calls' content must
/// leave by once it's the build's one, and `None` otherwise.
#[derive(Debug)]
pub(crate) struct Bind {
    pub(crate) build: BuildKey,
    pub(crate) launch: LaunchId,
    /// The attempt's frozen offer.
    pub(crate) offer: Offer,
    /// The earlier of the launch's and the question's deadlines.
    pub(crate) until: Instant,
    pub(crate) reply: oneshot::Sender<Option<Instant>>,
}

/// Sent by a round whose warm attempt expired before bind, which it has dropped already.
#[derive(Debug)]
pub(crate) struct Refresh {
    pub(crate) old: LaunchId,
    pub(crate) snapshot: LaunchSnapshot,
    pub(crate) reply: oneshot::Sender<Result<Attempt, LaunchRefused>>,
}

/// The attempt's one terminal report: [`report`](Self::report) consumes it, and its drop
/// sends [`Outcome::Clean`].
#[derive(Debug)]
pub(crate) struct Report(Option<(LaunchId, mpsc::UnboundedSender<Note>)>);

impl Report {
    pub(crate) fn new(id: LaunchId, notes: mpsc::UnboundedSender<Note>) -> Self {
        Self(Some((id, notes)))
    }

    pub(crate) fn report(mut self, outcome: Outcome) {
        self.send(outcome);
    }

    fn recheck(mut self, key: SendKey, until: Instant) -> oneshot::Receiver<()> {
        let (signed_out, reply) = oneshot::channel();
        if let Some((id, notes)) = self.0.take() {
            notes
                .send(Note::ProviderFailed {
                    id,
                    key,
                    until,
                    signed_out,
                })
                .ok();
        }
        reply
    }

    fn send(&mut self, outcome: Outcome) {
        if let Some((id, notes)) = self.0.take() {
            notes.send(Note::Ended { id, outcome }).ok();
        }
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        self.send(Outcome::Clean);
    }
}

/// Aborts its task when dropped.
struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// What the start task hands over once Kumochi's server is connected. The framer keeps every
/// byte read so far, the lines after the last control answer included.
struct Warmed {
    pipes: Pipes,
    writer: StdinWriter,
    framer: LineFramer,
    mapper: StreamMapper,
    report: Report,
}

/// One launch from admission until a round or a teardown ends it. Dropping it revokes the
/// launch and aborts its start task.
pub(crate) struct Attempt {
    snapshot: LaunchSnapshot,
    expires: Option<Instant>,
    _start: AbortOnDrop,
    ready: oneshot::Receiver<Result<Warmed, Outcome>>,
    launch: Launch,
}

impl fmt::Debug for Attempt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Attempt")
            .field("id", &self.launch.id())
            .field("expires", &self.expires)
            .finish_non_exhaustive()
    }
}

impl Attempt {
    /// Starts the start task of `launch`, admitted for `snapshot`; `expires` is a warm's.
    pub(crate) fn new(
        snapshot: LaunchSnapshot,
        mut launch: Launch,
        report: Report,
        expires: Option<Instant>,
    ) -> Self {
        let (done, ready) = oneshot::channel();
        let task = tokio::spawn(spawned(
            launch.started(),
            launch.deadline(),
            launch.control(),
            report,
            done,
        ));
        Self {
            snapshot,
            expires,
            _start: AbortOnDrop(task.abort_handle()),
            ready,
            launch,
        }
    }

    pub(crate) fn id(&self) -> LaunchId {
        self.launch.id()
    }

    pub(crate) fn snapshot(&self) -> &LaunchSnapshot {
        &self.snapshot
    }

    pub(crate) fn expires(&self) -> Option<Instant> {
        self.expires
    }

    async fn ready(&mut self) -> Result<Warmed, Outcome> {
        (&mut self.ready).await.unwrap_or(Err(Outcome::Launch))
    }

    /// The start task's hand-over, kept opaque.
    #[cfg(test)]
    #[cfg(windows)]
    pub(crate) async fn warmed(&mut self) -> Result<impl Sized, Outcome> {
        self.ready().await
    }
}

/// The launch's frozen `mcp__kumochi__*` names.
fn tool_names(offer: &Offer) -> BTreeSet<String> {
    offer
        .schemas()
        .iter()
        .map(|tool| format!("mcp__{MCP_SERVER_NAME}__{}", tool.name))
        .collect()
}

/// The start task: it reports its own failures, and once Kumochi's server is connected hands its
/// report on.
async fn spawned(
    started: impl Future<Output = Option<Result<Pipes, LaunchFailed>>>,
    deadline: Instant,
    control: Arc<Control>,
    report: Report,
    done: oneshot::Sender<Result<Warmed, Outcome>>,
) {
    match connected(started, deadline).await {
        Ok((pipes, writer, framer, mapper)) => {
            // Nobody to take it: its report drops as Clean.
            done.send(Ok(Warmed {
                pipes,
                writer,
                framer,
                mapper,
                report,
            }))
            .ok();
        }
        Err(outcome) => {
            let outcome = match outcome {
                Outcome::Start if control.is_withdrawn() => Outcome::Launch,
                Outcome::Start => {
                    tracing::warn!("claude code didn't start correctly before its seed");
                    Outcome::Start
                }
                outcome => outcome,
            };
            report.report(outcome);
            done.send(Err(outcome)).ok();
        }
    }
}

/// Writes the two control lines and reads stdout until both are answered and Kumochi's server is
/// `connected`, asking `mcp_status` again while it's `pending`, within [`SERVER_WAIT`] and the
/// launch's deadline. Once the launch runs, every way the wait ends but a revoked writer is
/// `Start`: a bad answer, a stream line, a broken or ended stdout, or the time running out.
async fn connected(
    started: impl Future<Output = Option<Result<Pipes, LaunchFailed>>>,
    deadline: Instant,
) -> Result<(Pipes, StdinWriter, LineFramer, StreamMapper), Outcome> {
    let mut pipes = match started.await {
        Some(Ok(pipes)) => pipes,
        Some(Err(LaunchFailed::Lane(Failure::Refused))) => return Err(Outcome::Refused),
        _ => return Err(Outcome::Launch),
    };
    let mut writer = pipes.writer().ok_or(Outcome::Launch)?;
    for line in audit::control_requests() {
        writer
            .control(line, deadline)
            .await
            .map_err(|_| Outcome::Launch)?;
    }
    let until = deadline.min(Instant::now() + SERVER_WAIT);
    let mut framer = LineFramer::default();
    let mut mapper = StreamMapper::default();
    let mut wait = ServerWait::default();
    let read = async {
        loop {
            while let Some(line) = framer.next_line().map_err(Outcome::Stream)? {
                match mapper.line(line).map_err(Outcome::Stream)? {
                    Mapped::Ignored => {}
                    Mapped::Control(response) => match wait.answer(&response) {
                        Some(Waiting::Answer) => {}
                        Some(Waiting::AskAgain(line)) => {
                            tokio::time::sleep(ASK_AGAIN).await;
                            writer
                                .control(&line, deadline)
                                .await
                                .map_err(|_| Outcome::Launch)?;
                        }
                        Some(Waiting::Ready) => return Ok(()),
                        None => return Err(Outcome::Start),
                    },
                    Mapped::Event(_)
                    | Mapped::Closed(_)
                    | Mapped::Last { .. }
                    | Mapped::End { .. }
                    | Mapped::Init(_) => {
                        return Err(Outcome::Start);
                    }
                }
            }
            let chunk = pipes.stdout.recv().await.ok_or(Outcome::Eof)?;
            framer.push(&chunk).map_err(Outcome::Stream)?;
        }
    };
    match tokio::time::timeout_at(until.into(), read).await {
        Ok(Ok(())) => Ok((pipes, writer, framer, mapper)),
        Ok(Err(Outcome::Launch)) => Err(Outcome::Launch),
        Ok(Err(_)) | Err(_) => Err(Outcome::Start),
    }
}

/// One question's engine: it owns one taken attempt, and borrows nothing of the core.
pub(crate) struct ClaudeQuestion {
    attempt: Mutex<Option<Attempt>>,
    budget: Arc<Budget>,
    notes: mpsc::UnboundedSender<Note>,
    clock: Clock,
}

impl ClaudeQuestion {
    pub(crate) fn new(
        attempt: Attempt,
        budget: Arc<Budget>,
        notes: mpsc::UnboundedSender<Note>,
        clock: Clock,
    ) -> Self {
        Self {
            attempt: Mutex::new(Some(attempt)),
            budget,
            notes,
            clock,
        }
    }
}

impl fmt::Debug for ClaudeQuestion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeQuestion").finish_non_exhaustive()
    }
}

impl Engine for ClaudeQuestion {
    /// Takes the attempt out once; a second start fails at once.
    fn start(&self, request: RunRequest, events: mpsc::Sender<TurnEvent>, gate: SendGate) -> Round {
        let attempt = self
            .attempt
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let budget = Arc::clone(&self.budget);
        let notes = self.notes.clone();
        let clock = self.clock.clone();
        Box::pin(async move {
            let mut receipt = None;
            let finish = match attempt {
                Some(attempt) => {
                    let mut round = Question {
                        events: &events,
                        gate: &gate,
                        budget: &budget,
                        notes: &notes,
                        clock: &clock,
                        receipt: &mut receipt,
                    };
                    round.play(attempt, &request).await
                }
                None => Some(failed(Outcome::Launch)),
            };
            drop(request);
            if let Some(mut finish) = finish {
                if let (Some(receipt), SendKey::Build(key)) = (receipt, gate.key) {
                    finish = match receipt.await {
                        Ok(PictureReceipt::Attempted) => finish,
                        Ok(PictureReceipt::Unsent(inputs)) => {
                            inputs
                                .send(CoordinatorInput::Engine {
                                    key,
                                    event: TurnEvent::Finished(finish),
                                })
                                .ok();
                            Finish::ReceiptOrdered
                        }
                        Err(_) => Finish::ReceiptOrdered,
                    };
                }
                events.send(TurnEvent::Finished(finish)).await.ok();
            }
        })
    }
}

/// What a round borrows while it plays.
struct Question<'a> {
    events: &'a mpsc::Sender<TurnEvent>,
    gate: &'a SendGate,
    budget: &'a Budget,
    notes: &'a mpsc::UnboundedSender<Note>,
    clock: &'a Clock,
    receipt: &'a mut Option<oneshot::Receiver<PictureReceipt>>,
}

impl Question<'_> {
    /// The round's `Finished`; `None` for a `Rebuild`, which sends nothing.
    async fn play(&mut self, mut attempt: Attempt, request: &RunRequest) -> Option<Finish> {
        let mut warmed = match attempt.ready().await {
            Ok(warmed) => warmed,
            Err(outcome) => return Some(failed(outcome)),
        };
        if attempt
            .expires
            .is_some_and(|expires| self.clock.now() >= expires)
        {
            drop(warmed);
            let Some(fresh) = self.refresh_attempt(attempt).await else {
                return Some(failed(Outcome::Launch));
            };
            attempt = fresh;
            warmed = match attempt.ready().await {
                Ok(warmed) => warmed,
                Err(outcome) => return Some(failed(outcome)),
            };
        }
        let Warmed {
            mut pipes,
            mut writer,
            mut framer,
            mut mapper,
            report,
        } = warmed;
        let launch = &attempt.launch;
        let until = launch.deadline().min(self.clock.now() + QUESTION);
        match self.bind(&attempt, request, until).await {
            Some(true) => {}
            Some(false) => return None,
            None => {
                report.report(Outcome::Launch);
                return Some(failed(Outcome::Launch));
            }
        }
        let hold = (launch.deadline() + SETTLE).saturating_duration_since(Instant::now());
        // A timeout polls the ask first, so a Grant ready after the deadline still needs refusing.
        let mut lease = match tokio::time::timeout_at(until.into(), self.gate.ask_held(hold)).await
        {
            Ok(Answer::Grant(lease)) => lease,
            Ok(Answer::Rebuild) => return None,
            Err(_) => return Some(expired(launch, report)),
        };
        let grant = lease.carries_picture().then_some(request.key);
        *self.receipt = grant.map(|_| lease.track_picture_receipt());
        if Instant::now() >= until {
            return Some(expired(launch, report));
        }
        if !self.budget.reserve() {
            return Some(claude(ErrorKey::ClaudeCodeBudget));
        }
        if let Err(lease) = launch.hold_send(lease) {
            drop(lease);
            return Some(refused(launch, report));
        }
        match queue_seed(&mut writer, &mut mapper, request, grant, until).await {
            Ok(()) => {}
            Err(StdinRefused::Deadline) => return Some(expired(launch, report)),
            Err(StdinRefused::Revoked) => return Some(refused(launch, report)),
            Err(_) => {
                report.report(Outcome::Launch);
                return Some(failed(Outcome::Launch));
            }
        }
        if attempt.snapshot.offer != Offer::Nothing {
            mapper.refuse_written_records();
        }
        let answer = Reading {
            pipes: &mut pipes,
            framer: &mut framer,
            mapper: &mut mapper,
            tools: &tool_names(&attempt.snapshot.offer),
            launch,
        };
        match self.answer(answer, until).await {
            Ok((usage, finish)) => {
                writer.end();
                self.finish_answer(usage, finish, attempt, report, (request.key, until))
                    .await
            }
            Err(outcome) => {
                if outcome == Outcome::Start {
                    tracing::warn!("claude code didn't start correctly");
                }
                launch.lease().revoke();
                report.report(outcome);
                Some(failed(outcome))
            }
        }
    }

    async fn refresh_attempt(&self, attempt: Attempt) -> Option<Attempt> {
        let deadline = attempt.launch.deadline();
        let (reply, fresh) = oneshot::channel();
        let refresh = Refresh {
            old: attempt.id(),
            snapshot: attempt.snapshot.clone(),
            reply,
        };
        drop(attempt);
        self.notes.send(Note::Refresh(refresh)).ok()?;
        tokio::time::timeout_at(deadline.into(), fresh)
            .await
            .ok()?
            .ok()?
            .ok()
    }

    async fn finish_answer(
        &self,
        usage: Option<crate::engines::Usage>,
        finish: Finish,
        attempt: Attempt,
        report: Report,
        (key, until): (SendKey, Instant),
    ) -> Option<Finish> {
        let provider_failed = matches!(finish, Finish::Failed(EngineFailure::Provider));
        if provider_failed && let SendKey::Build(build) = key {
            self.notes.send(Note::ProviderObserved(build)).ok();
        }
        if let Some(usage) = usage {
            self.events.send(TurnEvent::Usage(usage)).await.ok()?;
        }
        if provider_failed {
            drop(attempt);
            if matches!(
                tokio::time::timeout_at(until.into(), report.recheck(key, until)).await,
                Ok(Ok(()))
            ) {
                return Some(claude_signed_out());
            }
        }
        Some(finish)
    }

    /// Binds the attempt's launch to `request`'s build when it offers tools, else to none, and has
    /// the core authorize a tool-capable launch before its seed, at the deadline the core sets:
    /// true once bound, false for a build that's no longer current, and `None` when the bind
    /// failed or the core didn't answer in time.
    async fn bind(&self, attempt: &Attempt, request: &RunRequest, until: Instant) -> Option<bool> {
        let launch = &attempt.launch;
        let build = match request.key {
            SendKey::Build(build) if attempt.snapshot.offer != Offer::Nothing => Some(build),
            SendKey::Build(_) | SendKey::Job(_) => None,
        };
        let Some(build) = build else {
            launch.binding().bind(None).ok()?;
            return Some(true);
        };
        let (reply, installed) = oneshot::channel();
        let bind = Bind {
            build,
            launch: launch.id(),
            offer: attempt.snapshot.offer.clone(),
            until,
            reply,
        };
        self.notes.send(Note::Bind(bind)).ok()?;
        let until = tokio::time::timeout_at(launch.deadline().into(), installed)
            .await
            .ok()?
            .ok()?;
        let bound = until.map(|until| (build, until.into()));
        launch.binding().bind(bound).ok()?;
        Some(bound.is_some())
    }

    /// Reads the answer until `until`: every init through the start check, which opens the gate,
    /// then the text and the end. Before an init passed, a broken or ended stdout and the deadline
    /// are `Start` too: Claude Code didn't start correctly, however it ended.
    async fn answer(
        &self,
        Reading {
            pipes,
            framer,
            mapper,
            tools,
            launch,
        }: Reading<'_>,
        until: Instant,
    ) -> Result<(Option<crate::engines::Usage>, Finish), Outcome> {
        let mut started = false;
        let read = async {
            loop {
                while let Some(line) = framer.next_line().map_err(Outcome::Stream)? {
                    match mapper.line(line).map_err(Outcome::Stream)? {
                        Mapped::Init(facts) if audit::started(&facts, tools) => {
                            started = true;
                            launch.gate().pass();
                        }
                        Mapped::Ignored => {}
                        Mapped::Init(_) | Mapped::Control(_) => return Err(Outcome::Start),
                        _ if !started => return Err(Outcome::Start),
                        Mapped::Event(event) => {
                            if self.events.send(event).await.is_err() {
                                return Err(Outcome::Clean);
                            }
                        }
                        Mapped::Closed(tail) => {
                            let tail = (!tail.is_empty()).then_some(TurnEvent::TextDelta(tail));
                            for event in tail.into_iter().chain([TurnEvent::TextClosed]) {
                                if self.events.send(event).await.is_err() {
                                    return Err(Outcome::Clean);
                                }
                            }
                        }
                        Mapped::Last { event, finish } => {
                            if self.events.send(event).await.is_err() {
                                return Err(Outcome::Clean);
                            }
                            return Ok((None, finish));
                        }
                        Mapped::End { usage, finish } => return Ok((usage, finish)),
                    }
                }
                let Some(chunk) = pipes.stdout.recv().await else {
                    return Err(Outcome::Eof);
                };
                framer.push(&chunk).map_err(Outcome::Stream)?;
            }
        };
        match tokio::time::timeout_at(until.into(), read)
            .await
            .unwrap_or(Err(Outcome::Deadline))
        {
            Err(Outcome::Eof | Outcome::Deadline | Outcome::Stream(_)) if !started => {
                Err(unstarted(launch))
            }
            read => read,
        }
    }
}

/// How a launch that ended before an init passed ended: `Launch` when Kumochi withdrew it itself,
/// otherwise `Start`, since Claude Code didn't start correctly however it ended.
fn unstarted(launch: &Launch) -> Outcome {
    if launch.control().is_withdrawn() {
        Outcome::Launch
    } else {
        Outcome::Start
    }
}

/// The parts of a launch the answer reads.
struct Reading<'a> {
    pipes: &'a mut Pipes,
    framer: &'a mut LineFramer,
    mapper: &'a mut StreamMapper,
    /// The launch's frozen `mcp__kumochi__*` names.
    tools: &'a BTreeSet<String>,
    launch: &'a Launch,
}

async fn queue_seed(
    writer: &mut StdinWriter,
    mapper: &mut StreamMapper,
    request: &RunRequest,
    grant: Option<SendKey>,
    until: Instant,
) -> Result<(), StdinRefused> {
    let image = request
        .request
        .input
        .iter()
        .any(|item| matches!(item, InputItem::Image(_)));
    match grant {
        Some(SendKey::Build(_)) if image => {
            let seed =
                seed::pictured::attached(&request.request).map_err(|_| StdinRefused::Revoked)?;
            mapper.refuse_picture_echo();
            writer.granted(seed.bytes(), until).await
        }
        // A protected drawing digest without a picture: written only while its grant is open.
        // shortcut: a grant that closes for drift between chunks of a seed over 64 KiB ends the run
        // as a provider failure; rebuild instead if long digests start hitting it.
        Some(SendKey::Build(_)) => writer.granted(&seed::encode(&request.request), until).await,
        None if !image => writer.seed(&seed::encode(&request.request), until).await,
        _ => Err(StdinRefused::Revoked),
    }
}

fn claude(key: ErrorKey) -> Finish {
    Finish::Failed(EngineFailure::Claude(key.into()))
}

fn claude_signed_out() -> Finish {
    Finish::Failed(EngineFailure::ClaudeSignedOut {
        notice: ErrorKey::ClaudeCodeSignedOut.into(),
    })
}

/// The question's deadline passed before the seed was queued: the launch goes and the attempt
/// reports `Deadline`.
fn expired(launch: &Launch, report: Report) -> Finish {
    launch.lease().revoke();
    report.report(Outcome::Deadline);
    failed(Outcome::Deadline)
}

/// The send or the seed was refused before the seed went out: `Start` when Claude Code's stdout
/// had already ended and Kumochi didn't withdraw the launch, since it didn't start correctly;
/// otherwise `Launch`, as for a picture grant Kumochi closed while the process ran.
fn refused(launch: &Launch, report: Report) -> Finish {
    let control = launch.control();
    let outcome = if control.stdout_ended() && !control.is_withdrawn() {
        tracing::warn!("claude code didn't start correctly before its seed");
        Outcome::Start
    } else {
        Outcome::Launch
    };
    report.report(outcome);
    failed(outcome)
}

/// How a round ends on `outcome`.
fn failed(outcome: Outcome) -> Finish {
    if !matches!(outcome, Outcome::Clean | Outcome::Start) {
        tracing::warn!(?outcome, "a claude code question ended early");
    }
    match outcome {
        Outcome::Start => claude(ErrorKey::ClaudeCodeFailed),
        // A stuck or closing lane: the reason the stuck view gives (Unavailable).
        Outcome::Refused => Finish::Failed(EngineFailure::Claude(
            UserError::new(
                ErrorKey::ClaudeCodeUnavailable,
                Vec::new(),
                vec![Action::OpenSettings],
            )
            .expect("one action is within the limit"),
        )),
        Outcome::Stream(failure) => Finish::Failed(EngineFailure::ClaudeStream(failure)),
        Outcome::Eof => Finish::Truncated,
        Outcome::Clean | Outcome::Deadline | Outcome::Launch => {
            Finish::Failed(EngineFailure::Provider)
        }
    }
}
