//! The coordinator: the brain's core loop, sans I/O (architecture v1 §5.1).
//!
//! It takes inputs (a typed turn, engine events, `Stop`, store acknowledgements, shell loss,
//! stalls, deadlines) and returns effects (store operations, frames for the shell, engine start
//! and cancel). It owns run ids, the one current run and its budgets, and the runs still ending,
//! and nothing else; the systems around it do the I/O and report back. An engine input or a
//! timer that names a run other than the current one is [`Stale`] and changes nothing, which is
//! how a late completion after `Stop` is refused. A run that ended stays accountable to the
//! store until its outcome is written, so a failed write is still reported. The streaming half,
//! which turns an engine round's events into text frames, steps and the run's end, is in `run`.

mod admission;
mod ask;
mod availability;
mod calls;
mod cards;
mod delete;
mod drawing;
mod gate;
mod history_failure;
mod hold;
mod inline;
mod job;
mod lease;
mod model_choice;
mod provider_draw;
mod run;
mod scenes;
mod speech;
mod store_op;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::mcp::draft::draft_launch;
#[cfg(test)]
pub(crate) use tests::routes::pictured_claude_run;
#[cfg(all(test, windows))]
pub(crate) use tests::routes::{built_for, pictured_run};
mod thread_op;
mod tools;

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use kumochi_protocol::message::{
    ClearChatOutcome, ConnectionKind, Content, ControlToShell, Cursor, DataToShell, Deleted,
    Narration, OutputGeneration, PageOf, Phase, RunId, SceneId, SegmentId, SpeechDecision,
    SpeechDispatch, SpeechRetirement, Step, ThreadId, ThreadOp, UserError, WorkingTask,
};

use crate::engines::{RunRequest, TurnEvent};
use crate::recall::control::Control as ReadControl;
use crate::store::{Failure, Interruption, RunEnd, SceneState, UnsentScreen};
use crate::voice::reply::ReportMode;

pub use admission::{BuildContext, BuildKey, ContextBuilt, Unbuilt};
pub(crate) use availability::PictureRoutes;
pub(crate) use availability::{Arrived, model_unavailable};
pub use availability::{Availability, Ready, RefusedKey};
pub use cards::{CardRead, Cards};
pub use delete::{ClearMainKey, EraseKey};
pub use hold::{HoldKey, HoldRead, HoldSnapshot};
pub use inline::{CompactBuilt, CompactContext};
pub(crate) use job::JobAsk;
pub use job::{JobBuilt, JobKey, JobKind, JobOutput, ReadJob};
pub use lease::{LeaseId, MAX_HOLD, SEND_DEADLINE, ScreenGrantRefusal, SendKey};
pub(crate) use lease::{PictureGrant, PictureWrite};
pub use model_choice::ModelRead;
pub use speech::{DRAIN_STALL, QUIET_TIMEOUT, Synthesized};
pub use store_op::{ReplyText, StoreOp, SummaryText};
pub use tools::{MAX_CALLS, MAX_ROUNDS, RoundItems};
mod page;
pub use page::PageKey;

/// A run's whole wall-clock budget [S3's total cap]; `[tuning.runs]` may change it.
pub const WALL_CLOCK: Duration = Duration::from_secs(120);
/// How long a typed turn's first build waits for Claude Code's next report while it's being found
/// (OSC-753) [guess]; `[tuning.runs]` may change it.
pub(crate) const FINDING_WAIT: Duration = Duration::from_secs(30);
/// The most visible text one run may stream [S3].
pub const MAX_TEXT: usize = 1024 * 1024;
/// The largest piece of text one `AssistantText` frame carries, well under the data pipe's cap.
pub const MAX_DELTA: usize = 64 * 1024;
/// How many characters of a new thread's first turn become its title [guess].
const TITLE_CHARS: usize = 80;

/// Something that happened, for the coordinator to act on.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    /// A recognition-time snapshot; intercepted by the runtime's hold owner.
    HoldPrepared {
        /// The exact pending gesture.
        key: HoldKey,
        /// Pinned admission data, or a content-free read failure.
        result: Result<HoldSnapshot, ()>,
    },
    /// The store answered an operation owned and routed by the runtime issue system.
    IssueWritten {
        /// The issue owner's outstanding operation identity.
        serial: u64,
        /// The durable action or a content-free store failure.
        reply: Result<crate::issues::Answer, ()>,
    },
    /// One authoritative snapshot from the ordered store writer.
    TaskAttentionRead {
        /// The pair whose watch was active at the read.
        session: u64,
        /// The saved task that needs attention, if any.
        task: Option<Box<kumochi_protocol::message::ThreadRow>>,
        /// A newly committed Done run, never replayed as history.
        completed: Option<Box<kumochi_protocol::message::ThreadRow>>,
    },
    /// A live task's exact Done run was acknowledged in the store.
    TaskDoneAcknowledged {
        /// The pair that requested the acknowledgement.
        session: u64,
    },
    /// Fence a run immediately and apply scene-wide activated cuts in control-pipe order.
    StopScenes {
        /// The locally fenced run.
        run: RunId,
        /// Cuts independent of whichever run last appended to each scene.
        cuts: kumochi_protocol::message::SceneCuts,
    },
    /// Direct v1 records and observations; the fixture producer switches in B3.
    Drawing(crate::drawing::Input),
    /// The store answered the drawing reducer's one outstanding operation.
    DrawingWritten {
        /// The outstanding operation identity.
        serial: u64,
        /// A typed result, or a content-free failure.
        reply: Result<crate::drawing::Reply, ()>,
    },
    /// Read a page for one shell connection, without changing any run.
    ReadPage {
        /// The admitted read.
        key: PageKey,
        /// The page to read.
        page: PageOf,
    },
    /// Read one admitted batch without changing a run.
    ReadCards {
        /// The admitted batch and bounded source identities.
        cards: std::sync::Arc<Cards>,
    },
    /// A card read finished, before output capacity or deletion checks.
    CardsRead {
        /// The original admission.
        cards: std::sync::Arc<Cards>,
        /// At most sixteen cards, or a fixed read failure.
        reply: Result<Vec<CardRead>, ()>,
    },
    /// A page read finished.
    PageRead {
        /// The admitted read.
        key: PageKey,
        /// The page, or `PageFailed` when the read failed.
        reply: DataToShell,
    },
    /// The user typed a turn, in `thread` or in a new thread.
    Turn {
        /// The submit's connection-local number.
        turn: u32,
        /// The thread to continue, or `None` for a new one.
        thread: Option<ThreadId>,
        /// What the user typed.
        text: Content,
    },
    /// Typed input authorized to replace one exact working task.
    ReplaceTask {
        /// The submit's connection-local number.
        turn: u32,
        /// The original destination, or New when absent.
        target: Option<ThreadId>,
        /// The working task identified in the confirmation.
        working: WorkingTask,
        /// What the user typed.
        text: Content,
    },
    /// The user clicked a labelled 3D part: a turn about it, in its drawing's thread.
    Ask {
        /// The ask's connection-local number, shared with typed turns.
        turn: u32,
        /// The visible scene.
        scene: SceneId,
        /// The solid's host identity.
        element: kumochi_scene::Handle,
    },
    /// The shell stopped `run` locally; `revealed` are the steps that stayed on screen.
    Stop {
        /// The stopped run.
        run: RunId,
        /// Indices of the steps whose entrance had finished.
        revealed: Vec<u32>,
    },
    /// The engine answering an admitted build produced something.
    Engine {
        /// The exact run, round and attempt that started this engine.
        key: BuildKey,
        /// What it produced.
        event: TurnEvent,
    },
    /// A round's context was built, or failed to be.
    ContextBuilt(ContextBuilt),
    /// The transport is about to send this build's or job's body and waits for `Grant` or
    /// `Rebuild`.
    SendReady {
        /// The build or job.
        key: SendKey,
        /// How long its lease may go unsettled, for a send that can go out again until a process
        /// tree ends; capped at `MAX_HOLD`. `None` is `SEND_DEADLINE`.
        hold: Option<Duration>,
    },
    /// The ordered store writer answered a picture authorization.
    ScreenGrantStored {
        /// The exact authorization the build is waiting on.
        lease: LeaseId,
        /// The committed authorization or a content-free refusal.
        result: Result<(), ScreenGrantRefusal>,
    },
    /// A deferred picture correction committed a change to a live thread.
    ScreenRepaired {
        /// The thread whose history changed.
        thread: ThreadId,
    },
    /// An inline compaction's read finished.
    CompactBuilt(CompactBuilt),
    /// A background job's read finished.
    JobBuilt(JobBuilt),
    /// A background job's request ended: the cleaned title or summary, or `None` when it failed.
    JobDone {
        /// The job.
        key: JobKey,
        /// What it came to.
        output: Option<JobOutput>,
    },
    /// A `SetTitle` finished.
    TitleSet {
        /// The job that wrote it; `None` for the user's rename.
        job: Option<JobKey>,
        /// It changed the title.
        applied: bool,
    },
    /// A thread's model write finished.
    ModelSet {
        /// The session that asked.
        session: u64,
        /// The shell's number for the write.
        request: u32,
        /// The requested thread.
        thread: ThreadId,
        /// What the store committed.
        result: kumochi_protocol::message::ChoiceRead,
    },
    /// The shell asked for a thread's committed model choice.
    ReadModel {
        /// The shell's number for the read.
        request: u32,
        /// The thread.
        thread: ThreadId,
    },
    /// The page reader answered a `ReadModel`.
    ModelRead {
        /// The read.
        read: ModelRead,
        /// What the store holds.
        result: kumochi_protocol::message::ChoiceRead,
    },
    /// A parked model read's deadline may have passed.
    ModelReadsDue,
    /// A `StoreSummary` finished.
    SummaryStored {
        /// The job or build that wrote it.
        owner: SendKey,
        /// It was stored.
        applied: bool,
    },
    /// An account can send model requests, as account generation `generation`.
    SignedIn {
        /// The account generation.
        generation: u64,
    },
    /// The account signed in as `generation` can't send any more.
    SignedOut {
        /// The account generation.
        generation: u64,
    },
    /// A granted send stopped: it finished, failed, or was dropped.
    SendSettled {
        /// Its lease.
        lease: LeaseId,
    },
    /// A granted send stopped before any write of its request was attempted.
    SendUnsent {
        /// Its lease.
        lease: LeaseId,
    },
    /// A granted send's deadline passed.
    SendDeadline {
        /// Its lease.
        lease: LeaseId,
    },
    /// The store committed a turn.
    TurnStored {
        /// The run the turn started.
        run: RunId,
    },
    /// The store committed a step.
    StepStored {
        /// The run it belongs to.
        run: RunId,
        /// Its index.
        index: u32,
        /// The step.
        step: Step,
        /// Its scene; a run's first step learns its new scene's id here.
        scene: SceneId,
    },
    /// The store committed a round's items and results.
    RoundStored {
        /// The run.
        run: RunId,
        /// The round.
        round: u32,
    },
    /// The store committed a run's outcome.
    RunStored {
        /// The run.
        run: RunId,
    },
    /// The oldest unanswered store operation for `run` failed.
    StoreFailed {
        /// The run it belonged to.
        run: RunId,
    },
    /// The store refused `run`'s turn before keeping any of it.
    TurnRefused {
        /// The run.
        run: RunId,
        /// What the shell says about it.
        reason: UserError,
    },
    /// The shell went away.
    ShellLost,
    /// The shell took no data for too long while `run` streamed.
    Stalled {
        /// The streaming run.
        run: RunId,
    },
    /// `run`'s wall-clock budget ran out.
    Deadline {
        /// The run.
        run: RunId,
    },
    /// The shell cleared these scenes locally.
    Clear {
        /// The scenes, at most four.
        scenes: Vec<SceneId>,
    },
    /// A `ClearScenes` write finished.
    ScenesCleared {
        /// The scenes it named.
        scenes: Vec<SceneId>,
        /// Whether it committed.
        ok: bool,
    },
    /// The shell quit: every visible scene is cleared, so only a crash brings drawings back.
    ClearVisible,
    /// A `KeepScene` write finished.
    SceneKept {
        /// The scene it named.
        scene: SceneId,
        /// Whether it committed.
        ok: bool,
    },
    /// The timer for owed clears and selections fired.
    Retry,
    /// The drawing readiness wait expired while a call waited for the shell.
    ReadyWait,
    /// The user confirmed deleting `thread`.
    Delete {
        /// The thread.
        thread: ThreadId,
        /// The submits the shell sent on this connection before it.
        after_turns: u32,
        /// A resend of a delete the shell sent on an earlier connection.
        resend: bool,
    },
    /// A `Delete` op finished.
    Deleted {
        /// The thread.
        thread: ThreadId,
        /// What it came to.
        outcome: Deleted,
        /// The thread's newest stored run, read before its rows went.
        last_run: Option<RunId>,
    },
    /// The shell confirmed clearing the pinned chat.
    ClearMainChat {
        /// The connection-local request.
        request: u32,
        /// The submits sent before confirmation.
        after_turns: u32,
    },
    /// The shell confirmed Delete everything; the runtime answers it on this connection.
    EraseProfile {
        /// The connection-local request.
        request: u32,
        /// Also delete the downloaded speech models.
        remove_models: bool,
    },
    /// The store's check of an erase: whether no thread has an active run or a filing send, or
    /// `None` when it couldn't tell.
    EraseChecked {
        /// The fenced erase it answers.
        key: EraseKey,
        /// Nothing still owns the profile.
        admitted: Option<bool>,
    },
    /// The writer settled the logical clear.
    MainChatStored {
        /// The originating connection and request.
        key: ClearMainKey,
        /// Busy, failed, or committed with cleanup pending.
        outcome: ClearChatOutcome,
    },
    /// The clean copy is installed and no disk copies remain.
    MainChatPurged {
        /// The originating connection and request.
        key: ClearMainKey,
        /// The cleared chat.
        thread: ThreadId,
    },
    /// The shell renamed a task or set a thread's model.
    ThreadOp(ThreadOp),
    /// Whether runs on a connection kind can be answered changed.
    Engines(kumochi_protocol::message::ConnectionKind, Availability),
    /// A Messages post or a Check found the Anthropic key under this tag refused; its route change
    /// follows.
    KeyRefused(RefusedKey),
    /// A `CommitCall` finished.
    CallCommitted {
        /// The call.
        key: crate::dispatch::LedgerKey,
        /// How the store settled it.
        outcome: crate::dispatch::Committed,
        /// The call's follow-up, as the dispatcher built it.
        then: Option<crate::dispatch::Then>,
    },
    /// A stamped history read finished without retaining its source text.
    ReadFinished(crate::dispatch::ReadFinished),
    /// The shell's output device: its rate and generation.
    AudioOutput {
        /// The rate in Hz, already checked.
        rate: u32,
        /// The device's generation.
        generation: OutputGeneration,
    },
    /// The shell withdrew its output device of `generation`.
    AudioOutputUnavailable {
        /// The generation withdrawn.
        generation: OutputGeneration,
    },
    /// Spoken replies were loaded or unloaded; a run admitted while they're loaded, with an output
    /// device, speaks its answer.
    SpokenReplies {
        /// They're loaded.
        loaded: bool,
    },
    /// The user turned showing the screen off: every run's screen picture is withdrawn.
    ShowScreenOff,
    /// The pump forwarded what TTS made of `run`'s segment.
    Tts {
        /// The run.
        run: RunId,
        /// The segment.
        segment: SegmentId,
        /// What TTS made.
        made: Synthesized,
    },
    /// The shell played `sample` samples of `run`'s playing segment.
    SpeechProgress {
        /// The run.
        run: RunId,
        /// The segment.
        segment: SegmentId,
        /// Samples of it played.
        sample: u32,
    },
    /// The last of a segment's `samples` played.
    SegmentPlayed {
        /// The run.
        run: RunId,
        /// The segment.
        segment: SegmentId,
        /// Its total samples.
        samples: u32,
    },
    /// Queued output retired source, reporting hearing independently.
    SpeechRetired(SpeechRetirement),
    /// The queued output resolved an announced speech segment.
    SpeechDecision(SpeechDispatch, SpeechDecision),
    /// The shell's output for `run` went quiet after a Stop or a revoke.
    SpeechStopped {
        /// The run.
        run: RunId,
        /// Where playback stopped; none when none of the run's audio played.
        cursor: Option<Cursor>,
    },
    /// `run`'s drain stall timer armed with `epoch` fired.
    DrainTimeout {
        /// The run.
        run: RunId,
        /// The timer's epoch; only the latest counts.
        epoch: u32,
    },
    /// `run`'s speech was revoked [`QUIET_TIMEOUT`] ago.
    QuietTimeout {
        /// The run.
        run: RunId,
    },
}

/// Something for the systems around the coordinator to do, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Run a store operation in order, with one acknowledgement for every read or write.
    Store(StoreOp),
    /// Send on the control pipe.
    Control(ControlToShell),
    /// Send on the data pipe.
    Data(DataToShell),
    /// Reply text ordered behind an in-flight drawing operation, handled by the coordinator.
    DrawingReplyText {
        /// The originating model attempt.
        key: BuildKey,
        /// Text to release.
        text: Content,
        /// Whether the provider closed its text after it.
        end: crate::drawing::TextEnd,
    },
    /// Tell the shell a held recognition's turn is stored, only on the hold's own connection.
    HoldStored(HoldKey),
    /// Tell the shell `thread`'s stored events changed, only on the hold's own connection.
    EventsChanged {
        /// The hold whose picture's settlement changed them.
        hold: HoldKey,
        /// The held turn's thread.
        thread: ThreadId,
    },
    /// Tell the shell what a hold's screen carried into its turn, only on the hold's own
    /// connection.
    HoldScreen {
        /// The hold.
        hold: HoldKey,
        /// What its turn carried.
        outcome: kumochi_protocol::message::HeldScreen,
    },
    /// Deliver an admitted page without losing terminal ownership.
    Page {
        /// The admitted read.
        key: PageKey,
        /// Its terminal reply.
        reply: DataToShell,
    },
    /// Deliver a bounded card result under its original admission.
    Cards {
        /// The original admission.
        cards: std::sync::Arc<Cards>,
        /// A bounded result, checked again before queueing.
        reply: Result<Vec<CardRead>, ()>,
    },
    /// Start the engine's round with an admitted build.
    StartEngine {
        /// What the engine answers.
        request: RunRequest,
    },
    /// Let the transport send this lease's body; its guard reports `SendSettled` when dropped.
    Grant(LeaseId),
    /// Tell the transport to drop this build's or job's body unsent.
    Rebuild(SendKey),
    /// Start a background job's request; it reports `JobDone`.
    StartJob {
        /// The job.
        job: JobKey,
        /// What it does, which decides how its output is cleaned.
        kind: JobKind,
        /// What it sends.
        request: RunRequest,
    },
    /// Drop a background job's request and whatever it still produces.
    CancelJob(JobKey),
    /// Report `SendDeadline` for `lease` after `after`.
    ArmSendDeadline {
        /// The lease.
        lease: LeaseId,
        /// How long from now.
        after: Duration,
    },
    /// The held sender's original deadline, which a store wait never extends.
    ArmSendDeadlineAt {
        /// The authorization or transport lease.
        lease: LeaseId,
        /// Its absolute deadline.
        at: tokio::time::Instant,
    },
    /// Stop the engine for `run` and drop whatever it still produces.
    CancelEngine {
        /// The run.
        run: RunId,
    },
    /// Drop `run`'s data not yet sent to the shell, which no longer shows it.
    Revoke {
        /// The run.
        run: RunId,
    },
    /// Lay a drawing step out off this thread; the job's answer is a drawing input.
    PrepareDrawing(crate::drawing::PrepareJob),
    /// Drop the snapshots of `scenes` not yet sent to the shell, which cleared them.
    RevokeScenes {
        /// The scenes.
        scenes: Vec<SceneId>,
    },
    /// Retire reads for the cleared chat before reporting its commit.
    RevokeMainReads {
        /// The cleared chat.
        thread: ThreadId,
    },
    /// Publish the v1 drawing reducer's single ordered retirement, preserving narration debt.
    RetireScenes {
        /// The victims.
        scenes: Vec<SceneId>,
        /// Only an installed replacement retains the old paint until this successor handoff.
        successor: Option<SceneId>,
    },
    /// Report `Retry` after `after`, replacing any earlier `ArmRetry`.
    ArmRetry {
        /// How long from now.
        after: Duration,
    },
    /// Forget the armed `ArmRetry`: nothing owed is left unwritten.
    CancelRetry,
    /// Arm the drawing readiness timer, replacing any earlier one.
    ArmReadyWait,
    /// Forget the armed `ArmReadyWait`: no draw call waits for the shell.
    CancelReadyWait,
    /// Report `Deadline` for `run` after `after`.
    ArmDeadline {
        /// The run.
        run: RunId,
        /// How long from now.
        after: Duration,
    },
    /// Report `ModelReadsDue` at `at`, replacing any earlier one.
    ArmModelReads {
        /// The earliest parked read's deadline.
        at: tokio::time::Instant,
    },
    /// Resume a run with the same absolute deadline as its store-read control.
    ArmDeadlineAt {
        /// The run.
        run: RunId,
        /// The end of its resumed run budget.
        at: tokio::time::Instant,
    },
    /// The shell broke the protocol: end its connection.
    Broken(&'static str),
    /// Hand TTS `run`'s segment, to be resampled to `rate`; the pump forwards its events as
    /// [`Input::Tts`].
    Speak {
        /// The run.
        run: RunId,
        /// The segment.
        segment: SegmentId,
        /// The output rate.
        rate: u32,
        /// What to say.
        text: Content,
    },
    /// Let the pump forward `samples` more of `run`'s audio.
    Credit {
        /// The run.
        run: RunId,
        /// How many samples.
        samples: u64,
    },
    /// Stop `run`'s current Speak; its speech goes on.
    CancelSpeech {
        /// The run.
        run: RunId,
    },
    /// Stop `run`'s speech for good.
    RevokeSpeech {
        /// The run.
        run: RunId,
    },
    /// Report `DrainTimeout` for `run` and `epoch` after `after`, replacing an earlier one.
    ArmDrain {
        /// The run.
        run: RunId,
        /// The timer's epoch.
        epoch: u32,
        /// How long from now.
        after: Duration,
    },
    /// Report `QuietTimeout` for `run` after `after`.
    ArmQuiet {
        /// The run.
        run: RunId,
        /// How long from now.
        after: Duration,
    },
}

/// The input named a run that isn't current, or an acknowledgement nothing is waiting for, so
/// it changed nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stale;

/// Whether ending a run tells the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Notify {
    Shell,
    Nobody,
}

/// Why a run's picture was lost for good, after the hold sealed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lost {
    /// Its recipient stopped taking pictures.
    Fact,
    /// Claude Code's account generation moved.
    Generation,
}

/// The run in flight, or one that ended and is waiting on the store.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is its own fact about the run, not one state spread over flags"
)]
struct Run {
    control: crate::recall::control::CancelOnDrop,
    id: RunId,
    thread: ThreadId,
    turn_stored: bool,
    /// The turn's write, held until every older run's outcome is queued.
    begin: Option<StoreOp>,
    answering: bool,
    /// Streamed text not yet stored; it's stored with the next step or the outcome.
    unstored: ReplyText,
    gate: gate::ReplyGate,
    progress: TurnProgress,
    /// Steps the run produced, and how many the store acknowledged, in order.
    steps: u32,
    acked: u32,
    /// The run's scene, once its first step is committed.
    scene: Option<SceneId>,
    /// The scene the first step's write evicts, until it's acknowledged.
    evict: Option<SceneId>,
    /// Steps after the first, with the text streamed before each, until the scene has its id.
    waiting: VecDeque<(Option<ReplyText>, u32, Step)>,
    /// One entry per pending step: the frames the engine produced after it, sent once it's
    /// acknowledged, so the shell sees the engine's order.
    held: VecDeque<Vec<DataToShell>>,
    /// What the run read when its first build began, reused by every later build.
    snapshot: Option<crate::context::RunSnapshot>,
    /// Resolved once before the first send; the raw snapshot still fences held input.
    effective_effort: Option<kumochi_protocol::message::Effort>,
    hold: Option<HoldSnapshot>,
    /// The hold's screen, which every request of the run carries.
    screen: Option<crate::context::Screen>,
    /// The run took up a screen hold's picture, so while marks are on every round stores its
    /// native items without boxes, even after the picture is withdrawn or can't be drawn on.
    pictured: bool,
    /// Why the hold's picture may never go again, the first cause kept. Every later build reads it.
    screen_lost: Option<Lost>,
    /// The latest send whose picture grant closed, and why it first closed: what that send ends
    /// with if its lease stopped it.
    grant_closed: Option<(BuildKey, kumochi_protocol::message::UserError)>,
    /// The hold's gesture while its screen is still to be told to the shell, which happens once:
    /// an image once a granted send carrying it may have written it, anything else at the run's
    /// first request. A granted send holds it until it settles.
    untold: Option<kumochi_protocol::message::GestureId>,
    /// The round's current build; the engine starts once it's admitted.
    build: Option<admission::Build>,
    /// The sign-in each kind had ready when the run's turn arrived; a kind's entry goes when that
    /// kind changes before the first build.
    arrived: availability::Arrived,
    /// What the run answers on, from its first admitted build on.
    route: Option<crate::context::Route>,
    /// The sources of the builds admitted since its first round's, which a key round carries on.
    sent: Vec<ThreadId>,
    key_granted: bool,
    /// The recipient of the protected material, a picture or a protected digest, an admitted
    /// request of this run carried: everything the run authors is that recipient's.
    picture_recipient: Option<crate::context::PictureRecipient>,
    /// The protected digest a Key run's first request carried, which later true continuations
    /// resend verbatim in their held prefix.
    key_digest: Option<lease::KeyDigest>,
    /// A typed turn that arrived while Claude Code was being found, until it binds or is released.
    finding: Option<availability::Finding>,
    /// The round that compacted inline since the run's last admitted build.
    compacted: Option<u32>,
    /// The draw call the engine's steps stream in, once it starts.
    draw: Option<run::DrawArgs>,
    draw_calls: Vec<provider_draw::DrawCall>,
    /// A stored round held a draw that wasn't clean, so later rounds keep their closing round.
    draw_failed: bool,
    provider_calls: Vec<crate::dispatch::LedgerKey>,
    /// Why the run failed, for the shell.
    error: Option<UserError>,
    /// The run's tool calls, one entry per key.
    ledger: crate::dispatch::Ledger,
    /// The Claude Code launch authorized for the current build's calls: set once the brain
    /// authorizes the launch it seeds, and cleared when it's revoked.
    mcp: Option<crate::bridge::LaunchId>,
    /// What keeps `mcp` authorized, frozen at its bind.
    mcp_authority: Option<calls::McpAuthority>,
    /// Calls answered on their write's acknowledgement, for the tool loop to take.
    answered: Vec<(crate::dispatch::Caller, crate::dispatch::ToolOutput)>,
    /// The run's calls and the current round's native items.
    tools: tools::Loop,
    /// The engine's round completed while steps or its items' write were pending; the round
    /// ends with the last of them. A spoken run also stays here until its speech is final.
    finishing: bool,
    ending: Option<Ending>,
    /// The run's speech, when it was admitted with spoken replies loaded and an output device.
    reply: Option<crate::voice::reply::Reply>,
}

#[derive(Debug, Default)]
struct TurnProgress {
    text_bytes: usize,
    wrote_reply: bool,
    paragraph: Paragraph,
    /// The first grant that could have sent the user's turn, not an inline compaction.
    first_grant: Option<BuildKey>,
    /// A held picture waiting on its first transport authorization.
    screen_grant: Option<lease::PendingScreenGrant>,
    /// An omission to retain even if its earlier history update failed.
    unsent_screen: Option<UnsentScreen>,
}

/// Where the delivered answer stands, in the order the shell sees it. This one state decides
/// every paragraph break, so text after a closed item or a narrated say gets exactly one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Paragraph {
    /// Newlines ending the delivered text, at most two. A reply starts as if after a blank line.
    newlines: usize,
    /// The item delivered last closed, so the next text starts a new paragraph.
    closed: bool,
}

impl Default for Paragraph {
    fn default() -> Self {
        Self {
            newlines: 2,
            closed: false,
        }
    }
}

impl Paragraph {
    /// Takes `text` as the next delivered text and returns the break it needs before it.
    fn before(&mut self, text: &str) -> &'static str {
        if text.is_empty() {
            return "";
        }
        let owed = if std::mem::take(&mut self.closed) && !text.starts_with(char::is_whitespace) {
            &"\n\n"[self.newlines..]
        } else {
            ""
        };
        let ending = text.len() - text.trim_end_matches('\n').len();
        let carried = if ending == text.len() {
            self.newlines
        } else {
            0
        };
        self.newlines = (carried + ending).min(2);
        owed
    }

    /// The item being delivered closed.
    fn close(&mut self) {
        self.closed = true;
    }
}

/// How an ended run is being written.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the independent store and delivery fences can each settle separately"
)]
struct Ending {
    outcome: RunEnd,
    revealed: Option<Vec<u32>>,
    notify: Notify,
    /// A store operation of the run failed, so only `failed(store)` is written.
    failed: bool,
    /// The outcome was sent to the store.
    written: bool,
    /// The scene a Stop kept nothing of, cleared in the outcome's transaction.
    clear: Option<SceneId>,
    /// The Stop's selection was applied to the visible set; it stays for every outcome write.
    trimmed: bool,
    /// V1 durable scene frames must precede this interrupted run's final data frame.
    deferred_data: bool,
    /// The run's speech was revoked, so the shell hears how it ended only once the outcome is
    /// stored and the shell's output is quiet.
    quieting: bool,
    /// The store has the outcome.
    stored: bool,
    /// It called `draw` and none of its steps survived, told once `Done` is stored.
    drew_nothing: bool,
}

impl Ending {
    fn data_end_unissued(&self) -> bool {
        self.notify == Notify::Shell
            && (self.deferred_data
                || self.quieting
                || (self.outcome == RunEnd::Done && !self.failed))
    }
}

impl Run {
    fn effective_snapshot(&self) -> Option<crate::context::RunSnapshot> {
        let mut snapshot = self.snapshot.clone()?;
        if let (Some(choice), Some(effort)) = (&mut snapshot.choice, self.effective_effort) {
            choice.effort = effort;
        }
        Some(snapshot)
    }

    /// Steps sent to the store; the ones waiting for the scene's id aren't.
    fn sent(&self) -> u32 {
        self.steps - u32::try_from(self.waiting.len()).expect("at most MAX_STEPS wait")
    }

    /// The engine started: the round's build was admitted.
    fn started(&self) -> bool {
        self.build.as_ref().is_some_and(admission::Build::admitted)
    }

    fn outstanding(&self) -> bool {
        !self.turn_stored || self.acked < self.sent() || self.tools.writing()
    }
}

/// The core loop's state.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is its own fact about the session, not one state spread over flags"
)]
pub struct Coordinator {
    drawing: crate::drawing::Drawing,
    drawing_reply: Option<drawing::StepReply>,
    drawing_held: Vec<(ThreadId, DataToShell, Option<RunId>)>,
    /// Whether `draw` may mark the user's screen: [`crate::drawing::SCREEN_MARKS`].
    screen_marks: crate::drawing::ScreenMarks,
    /// Whether the saved default names the local server, which no edit changes while no build
    /// serves it; each turn carries it to the store.
    pub(crate) local_default: crate::config::DefaultIntent,
    /// `[tuning.runs]`, set once at start.
    pub(crate) tuning: crate::config::tuning::RunTuning,
    /// Never deleted or renamed.
    main_thread: ThreadId,
    last_thread: ThreadId,
    last_run: RunId,
    current: Option<Run>,
    /// Runs that ended, until the store answers for their outcome.
    ending: Vec<Run>,
    /// The visible set, oldest first, at most four.
    scenes: Vec<SceneState>,
    /// Cleared scenes whose `scene_cleared` isn't committed yet, and whether a write for each
    /// is in the store; a failed one is retried with the next store operation.
    clearing: Vec<(SceneId, bool)>,
    /// Visible scenes whose kept selection no outcome recorded, the same way.
    keeping: Vec<(SceneId, Vec<u32>, bool)>,
    /// The first run the connection being served could start; older runs were drawn by a
    /// shell that's gone, so this one's Stop can't name them.
    session_start: RunId,
    /// The wait before owed writes are tried again, doubling while they keep failing.
    retry_after: Duration,
    /// The wait of the `ArmRetry` that's out and hasn't come back as `Retry`.
    retry_armed: Option<Duration>,
    /// An `ArmReadyWait` is out and hasn't come back as `ReadyWait`.
    ready_armed: bool,
    /// Deletes sent to the store and not answered yet, from any connection.
    deleting: Vec<delete::Deleting>,
    /// The main chat keeps its identity but shares the pending deletion fence.
    clearing_main: Option<delete::ClearingMain>,
    /// A Delete everything fenced every turn and ask; once it's recorded, for good.
    erasing: Option<EraseKey>,
    /// Threads hidden or removed on this connection while a submit sent before their delete is
    /// still unread, with how many submits came before it.
    fenced: Vec<(ThreadId, u32)>,
    /// Threads whose delete, sent on an earlier connection, was answered on this one before the
    /// shell's resend of it was read; that resend needs no second op.
    crossed: Vec<ThreadId>,
    model_choices: model_choice::ModelChoices,
    /// The turns taken on this connection.
    turns_read: u32,
    /// A delete on this connection was refused, so its thread wasn't hidden.
    refused_delete: bool,
    /// Build attempts started, so each has its own serial.
    attempts: u64,
    /// Granted sends that haven't settled, and failed ones, which fence their sources for good.
    leases: Vec<lease::Lease>,
    /// Grants made, so each lease has its own serial.
    sends: u64,
    /// A lease that wasn't held failed closed: nothing is granted again until the brain restarts.
    transport_failed: bool,
    /// Whether each kind's runs can be answered, and on which sign-in.
    availability: crate::connections::facts::PerKind<Availability>,
    /// Whether the account's sign-in keeps `ChatGPT`'s history from a turn, as it last said.
    chatgpt_fenced: bool,
    /// Which routes may carry a picture.
    pictures: availability::PictureRoutes,
    /// The one background job.
    job: Option<job::Job>,
    /// The signed-in account's generation, while one can send.
    account: Option<u64>,
    /// The newest account generation that signed out.
    signed_out: Option<u64>,
    /// The shell's output device on this connection: its rate and generation.
    output: Option<(u32, OutputGeneration, ReportMode)>,
    /// The newest generation the shell withdrew on this connection; it never announces again.
    withdrawn: Option<OutputGeneration>,
    /// Spoken replies are loaded.
    spoken: bool,
    /// The registered queued pair's narration; `None` on a Legacy pair or before registration.
    narration: Option<Narration>,
}

impl std::fmt::Debug for Coordinator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Coordinator")
            .field("current_run", &self.current_run())
            .field("ending", &self.ending.len())
            .field("scenes", &self.scenes.len())
            .field("drawing", &self.drawing)
            .field("drawing_held", &self.drawing_held.len())
            .field("clearing", &self.clearing.len())
            .field("keeping", &self.keeping.len())
            .field("deleting", &self.deleting.len())
            .finish_non_exhaustive()
    }
}

impl Coordinator {
    /// Starts from the store's main thread and high-water marks, so ids keep growing across
    /// restarts, and from the visible set the store recovered.
    pub fn new(
        main_thread: ThreadId,
        last_thread: ThreadId,
        last_run: RunId,
        scenes: Vec<SceneState>,
    ) -> Self {
        let drawing = crate::drawing::Drawing::default();
        Self {
            retry_after: drawing.tuning.first_retry,
            drawing,
            drawing_held: Vec::new(),
            drawing_reply: None,
            screen_marks: crate::drawing::SCREEN_MARKS,
            local_default: crate::config::DefaultIntent::Other,
            tuning: crate::config::tuning::RunTuning::default(),
            main_thread,
            last_thread,
            last_run,
            current: None,
            ending: Vec::new(),
            scenes,
            clearing: Vec::new(),
            keeping: Vec::new(),
            session_start: RunId(last_run.0 + 1),
            retry_armed: None,
            ready_armed: false,
            deleting: Vec::new(),
            clearing_main: None,
            erasing: None,
            fenced: Vec::new(),
            crossed: Vec::new(),
            model_choices: model_choice::ModelChoices::default(),
            turns_read: 0,
            refused_delete: false,
            attempts: 0,
            leases: Vec::new(),
            sends: 0,
            transport_failed: false,
            availability: crate::connections::facts::PerKind::new(|kind| match kind {
                ConnectionKind::ChatGpt => {
                    Availability::Unavailable(availability::sign_in_needed())
                }
                ConnectionKind::AnthropicKey
                | ConnectionKind::ClaudeCode
                | ConnectionKind::LocalChat => {
                    Availability::Unavailable(availability::model_unavailable())
                }
            }),
            chatgpt_fenced: false,
            pictures: availability::PictureRoutes::SHIPPED,
            job: None,
            account: None,
            signed_out: None,
            output: None,
            withdrawn: None,
            spoken: false,
            narration: None,
        }
    }

    /// A coordinator the dev fixture answers for, as most tests need.
    #[cfg(any(test, all(debug_assertions, feature = "test-support")))]
    pub fn ready_for_tests(
        main_thread: ThreadId,
        last_thread: ThreadId,
        last_run: RunId,
        scenes: Vec<SceneState>,
    ) -> Self {
        let mut core = Self::new(main_thread, last_thread, last_run, scenes);
        core.availability[ConnectionKind::ChatGpt] = Availability::Ready(Ready::fixture());
        core
    }

    /// The run in flight, if any.
    pub fn current_run(&self) -> Option<RunId> {
        self.current.as_ref().map(|run| run.id)
    }

    /// The admitted task; Kumo isn't a task and an ending run no longer owns the slot.
    pub(crate) fn working_task(&self) -> Option<WorkingTask> {
        let run = self
            .current
            .as_ref()
            .filter(|run| run.thread != self.main_thread)?;
        Some(WorkingTask {
            thread: run.thread,
            run: run.id,
        })
    }

    pub(crate) fn replacement_for(&self, target: Option<ThreadId>) -> Option<WorkingTask> {
        self.working_task()
            .filter(|working| Some(working.thread) != target)
    }

    /// The kind `run` answers on, once its first build was admitted.
    pub(crate) fn route_kind(&self, run: RunId) -> Option<ConnectionKind> {
        self.ending
            .iter()
            .chain(&self.current)
            .find(|held| held.id == run)?
            .route
            .map(|route| route.kind)
    }

    /// How many ended runs still wait on the store.
    pub fn ending_runs(&self) -> usize {
        self.ending.len()
    }

    /// Acts on one input, once a bound Claude Code launch that lost its authority is revoked, so
    /// the input can't start more of its work.
    ///
    /// # Errors
    /// [`Stale`] when the input names a run that isn't current or answers nothing that is
    /// pending; nothing changed.
    ///
    /// # Panics
    /// Only if a run in the ending list has no ending record, which `end` never allows.
    pub fn handle(&mut self, input: Input) -> Result<Vec<Effect>, Stale> {
        self.fence_hold_input(&input);
        let mut fenced = Vec::new();
        self.fence_mcp(&mut fenced);
        let routed = self.route(input);
        if fenced.is_empty() {
            return routed;
        }
        fenced.extend(routed.unwrap_or_default());
        Ok(fenced)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one exhaustive input router; handlers live in dedicated modules"
    )]
    fn route(&mut self, input: Input) -> Result<Vec<Effect>, Stale> {
        let mut effects = Vec::new();
        match input {
            Input::HoldPrepared { .. }
            | Input::IssueWritten { .. }
            | Input::ClearMainChat { .. }
            | Input::EraseProfile { .. }
            | Input::EraseChecked { .. }
            | Input::MainChatPurged { .. } => return Err(Stale),
            Input::TaskAttentionRead {
                session,
                task,
                completed,
            } => {
                if session != self.model_session() {
                    return Err(Stale);
                }
                effects.push(Effect::Control(ControlToShell::TaskAttention {
                    task,
                    completed,
                }));
            }
            Input::TaskDoneAcknowledged { session } => {
                if session != self.model_session() {
                    return Err(Stale);
                }
                effects.push(Effect::Control(ControlToShell::ThreadsChanged));
            }
            Input::StopScenes { run, .. } if run < self.session_start || run > self.last_run => {
                return Err(Stale);
            }
            Input::StopScenes { run, cuts } => self.stop_drawings(run, cuts, &mut effects)?,
            Input::Drawing(input) => self.drawing_input(input, &mut effects)?,
            Input::DrawingWritten { serial, reply } => {
                self.drawing_written(serial, reply, &mut effects)?;
            }
            Input::ReadPage { key, page } => {
                let op = StoreOp::ReadPage { key, page };
                return Ok(vec![Effect::Store(op)]);
            }
            Input::PageRead { key, reply } => return Ok(vec![Effect::Page { key, reply }]),
            Input::ReadCards { cards } => {
                return Ok(vec![Effect::Store(StoreOp::ReadCards { cards })]);
            }
            Input::CardsRead { cards, reply } => return Ok(vec![Effect::Cards { cards, reply }]),
            Input::Turn { turn, thread, text } => {
                self.typed(turn, thread, None, text, &mut effects);
            }
            Input::ReplaceTask {
                turn,
                target,
                working,
                text,
            } => self.typed(turn, target, Some(working), text, &mut effects),
            Input::Ask {
                turn,
                scene,
                element,
            } => self.asked(turn, scene, element, &mut effects),
            Input::Stop { run, .. } if run < self.session_start => return Err(Stale),
            Input::Stop { run, revealed } if self.current_run() != Some(run) => {
                self.late_stop(run, revealed, &mut effects)?;
            }
            Input::Stop { run, mut revealed } => {
                let mut current = self.take(run)?;
                speech::revoke(
                    &mut current,
                    crate::voice::reply::Revoker::Shell,
                    &mut effects,
                );
                revealed.retain(|&index| index < current.acked);
                revealed.sort_unstable();
                revealed.dedup();
                let stopped = RunEnd::Interrupted(Interruption::Stop);
                self.end(
                    current,
                    stopped,
                    Some(revealed),
                    Notify::Shell,
                    &mut effects,
                );
            }
            Input::Engine { key, event } => self.engine(key, event, &mut effects)?,
            Input::ContextBuilt(built) => self.context_built(built, &mut effects)?,
            Input::SendReady { key, hold } => {
                let until = hold.map(|hold| tokio::time::Instant::now() + hold.min(MAX_HOLD));
                match key {
                    SendKey::Build(key) => self.send_ready(key, until, None, &mut effects),
                    SendKey::Job(key) => self.job_ready(key, until, &mut effects),
                }
            }
            Input::ScreenGrantStored { lease, result } => {
                self.screen_grant_stored(lease, result, &mut effects)?;
            }
            Input::ScreenRepaired { thread } => {
                if !self.deleting_thread(thread) {
                    effects.push(Effect::Data(DataToShell::EventsChanged { thread }));
                }
            }
            Input::CompactBuilt(built) => self.compact_built(built, &mut effects)?,
            Input::JobBuilt(built) => self.job_built(built, &mut effects)?,
            Input::JobDone { key, output } => self.job_done(key, output, &mut effects)?,
            Input::TitleSet { job, applied } => {
                // A committed title is news to the shell, whoever wrote it.
                if applied {
                    effects.push(Effect::Control(ControlToShell::ThreadsChanged));
                }
                self.job_written(job, &mut effects);
            }
            Input::ModelSet {
                session,
                request,
                thread,
                result,
            } => self.model_set(session, request, thread, result, &mut effects),
            Input::ReadModel { request, thread } => self.read_model(request, thread, &mut effects),
            Input::ModelRead { read, result } => self.model_read(&read, result, &mut effects),
            Input::ModelReadsDue => self.model_reads_due(),
            Input::SummaryStored {
                owner: SendKey::Job(key),
                ..
            } => self.job_written(Some(key), &mut effects),
            Input::SummaryStored {
                owner: SendKey::Build(key),
                ..
            } => self.inline_written(key, &mut effects)?,
            Input::SignedIn { generation } => self.signed_in(generation, &mut effects)?,
            Input::SignedOut { generation } => self.signed_out(generation, &mut effects)?,
            Input::SendSettled { lease } => self.send_settled(lease, false, &mut effects)?,
            Input::SendUnsent { lease } => self.send_settled(lease, true, &mut effects)?,
            Input::SendDeadline { lease } => self.send_deadline(lease, &mut effects)?,
            Input::TurnStored { run } => self.turn_stored(run, &mut effects)?,
            Input::StepStored {
                run,
                index,
                step,
                scene,
            } => {
                self.step_stored(run, index, step, scene, &mut effects)?;
            }
            Input::RoundStored { run, round } => self.round_stored(run, round, &mut effects)?,
            Input::RunStored { run } => self.run_stored(run, &mut effects)?,
            Input::StoreFailed { run } => self.store_failed(run, None, &mut effects)?,
            Input::TurnRefused { run, reason } => {
                if let Ok(current) = self.current(run) {
                    current.error = Some(reason.clone());
                }
                self.store_failed(run, Some(reason), &mut effects)?;
            }
            Input::ShellLost => {
                self.begin_model_session();
                for (_, _, end) in &mut self.drawing_held {
                    *end = None;
                }
                for run in &mut self.ending {
                    if let Some(ending) = &mut run.ending {
                        ending.notify = Notify::Nobody;
                    }
                }
                if let Some(current) = self.detach() {
                    let lost = RunEnd::Interrupted(Interruption::ShellLost);
                    self.end(current, lost, None, Notify::Nobody, &mut effects);
                }
                self.output = None;
                self.withdrawn = None;
                self.narration = None;
                let runs: Vec<_> = self.ending.iter().map(|run| run.id).collect();
                for run in runs {
                    self.release(run, &mut effects);
                }
            }
            Input::Stalled { run } => {
                let current = self.take(run)?;
                let stalled = RunEnd::Interrupted(Interruption::ViewStalled);
                self.end(current, stalled, None, Notify::Shell, &mut effects);
            }
            Input::Deadline { run } => {
                // The engine finished within its budget; only its last writes are being stored.
                let current = self.current(run)?;
                if current.finishing && !current.tools.calling() {
                    return Err(Stale);
                }
                if matches!(current.finding, Some(availability::Finding::Waiting { .. })) {
                    let reason = model_unavailable();
                    self.fail_with(run, Failure::Engine, reason, &mut effects)?;
                } else if current
                    .build
                    .as_ref()
                    .is_some_and(|build| build.admitted() && build.provider_failed)
                {
                    self.fail(run, Failure::Engine, &mut effects)?;
                } else {
                    let current = self.take(run)?;
                    let over = RunEnd::Failed(Failure::Budget);
                    self.end(current, over, None, Notify::Shell, &mut effects);
                }
            }
            Input::Clear { scenes } => {
                if let Some(carried) = self
                    .current
                    .as_mut()
                    .and_then(|run| run.key_digest.as_mut())
                    && carried
                        .scenes
                        .iter()
                        .any(|held| scenes.contains(&held.scene))
                {
                    carried.revoked = true;
                }
                self.drawing_clear(scenes.clone(), &mut effects);
                self.clear(&scenes, &mut effects);
            }
            Input::ScenesCleared { scenes, ok: true } => self.cleared(&scenes),
            Input::ScenesCleared { scenes, ok: false } => self.clear_failed(&scenes),
            Input::ClearVisible => {
                if let Some(carried) = self
                    .current
                    .as_mut()
                    .and_then(|run| run.key_digest.as_mut())
                {
                    carried.revoked = true;
                }
                self.drawing_input(crate::drawing::Input::ClearVisible, &mut effects)?;
                self.clear_visible(&mut effects);
            }
            Input::SceneKept { scene, ok: true } => self.kept(scene),
            Input::SceneKept { scene, ok: false } => self.keep_failed(scene),
            Input::Retry => self.retry_now(&mut effects),
            Input::ReadyWait => {
                self.ready_armed = false;
                self.drawing_input(crate::drawing::Input::ReadyWait, &mut effects)?;
            }
            input @ (Input::Delete { .. } | Input::Deleted { .. }) => {
                self.deletion(&input, &mut effects)?;
                self.provider_sources_changed(&mut effects);
            }
            Input::MainChatStored { key, outcome } => {
                self.main_chat_stored(key, outcome, &mut effects)?;
                self.provider_sources_changed(&mut effects);
            }
            Input::ThreadOp(op) => self.thread_op(op, &mut effects),
            Input::Engines(kind, now) => self.available(kind, now, &mut effects),
            Input::KeyRefused(refused) => self.key_refused(refused, &mut effects),
            Input::ReadFinished(done) => self.read_finished(done, &mut effects)?,
            Input::CallCommitted { key, outcome, then } => match outcome {
                crate::dispatch::Committed::Done => {
                    // The task exists whether or not its run is still current.
                    let refresh = matches!(
                        then,
                        Some(
                            crate::dispatch::Then::Created { .. }
                                | crate::dispatch::Then::IssueDrafted
                        )
                    );
                    if refresh {
                        effects.push(Effect::Control(ControlToShell::ThreadsChanged));
                    }
                    match self.call_committed(&key, then, &mut effects) {
                        Err(Stale) if refresh => {}
                        settled => settled?,
                    }
                }
                crate::dispatch::Committed::Refused(error) => {
                    self.call_refused(&key, error, &mut effects)?;
                }
                crate::dispatch::Committed::Failed => self.call_failed(&key, &mut effects)?,
            },
            Input::ShowScreenOff => {
                if let Some(carried) = self
                    .current
                    .as_mut()
                    .and_then(|run| run.key_digest.as_mut())
                {
                    carried.revoked = true;
                }
                for (id, recipient) in self
                    .ending
                    .iter()
                    .chain(&self.current)
                    .filter_map(|run| Some((run.id, run.picture_recipient.clone()?)))
                    .collect::<Vec<_>>()
                {
                    self.drawing.author(id, Some(&recipient));
                }
                self.drawing.revoke_private();
                self.pictures_off(&mut effects);
                if self.screen_marks == crate::drawing::ScreenMarks::On {
                    self.drawing_input(crate::drawing::Input::ScreenOff, &mut effects)?;
                }
            }
            input @ (Input::AudioOutput { .. }
            | Input::AudioOutputUnavailable { .. }
            | Input::SpokenReplies { .. }
            | Input::Tts { .. }
            | Input::SpeechProgress { .. }
            | Input::SegmentPlayed { .. }
            | Input::SpeechRetired(_)
            | Input::SpeechDecision(..)
            | Input::SpeechStopped { .. }
            | Input::DrainTimeout { .. }
            | Input::QuietTimeout { .. }) => self.speech_input(input, &mut effects)?,
        }
        self.drawing_settle(&mut effects);
        self.begin_turns(&mut effects);
        self.release_model_reads(&mut effects);
        self.retry_with(&mut effects);
        self.arm_retry(&mut effects);
        Ok(effects)
    }

    /// A run's turn is stored: its first round's context is built, unless it already ended.
    fn turn_stored(&mut self, run: RunId, effects: &mut Vec<Effect>) -> Result<(), Stale> {
        let found = self.find(run)?;
        if found.begin.is_some() || found.turn_stored {
            return Err(Stale);
        }
        found.turn_stored = true;
        if let Some(hold) = &found.hold {
            effects.push(Effect::HoldStored(hold.key));
        }
        if found.ending.is_some() {
            self.settle(run, effects);
            return Ok(());
        }
        self.build(run, 1, effects);
        Ok(())
    }

    /// A run's outcome is stored: it leaves the ending list, and the shell hears Done, unless its
    /// revoked speech isn't quiet yet.
    fn run_stored(&mut self, run: RunId, effects: &mut Vec<Effect>) -> Result<(), Stale> {
        let at = self.ending_at(run)?;
        let ending = self.ending[at]
            .ending
            .as_mut()
            .expect("an ending run has an Ending");
        if !ending.written || ending.stored {
            return Err(Stale);
        }
        ending.stored = true;
        self.release(run, effects);
        Ok(())
    }

    /// Lets a stored run go once the shell is quiet or gone, and tells the shell how it ended.
    fn release(&mut self, run: RunId, effects: &mut Vec<Effect>) {
        let Ok(at) = self.ending_at(run) else {
            return;
        };
        let ended = &self.ending[at];
        let ending = ended.ending.as_ref().expect("an ending run has an Ending");
        let quiet = ending.notify == Notify::Nobody
            || ended
                .reply
                .as_ref()
                .is_none_or(crate::voice::reply::Reply::is_final);
        if !ending.stored || !quiet {
            return;
        }
        let done = self.ending.swap_remove(at);
        let ending = done.ending.as_ref().expect("an ending run has an Ending");
        // shortcut: a run whose store write failed keeps no heard point, since its stored text
        // may lack what was heard; track the committed text prefix if that point is ever wanted.
        if !ending.failed
            && let Some(heard) = done
                .reply
                .as_ref()
                .and_then(crate::voice::reply::Reply::heard)
        {
            effects.push(Effect::Store(StoreOp::Heard {
                run: done.id,
                heard,
            }));
        }
        if ending.quieting && ending.notify == Notify::Shell {
            let phase = if ending.failed {
                Phase::Failed
            } else {
                terminal(ending.outcome)
            };
            self.told(&done, phase, effects);
        }
        if let Some(Ending {
            outcome: RunEnd::Done,
            failed: false,
            ..
        }) = done.ending
        {
            self.after_run(done.thread, done.id, done.route, effects);
        }
        if let Some(Ending {
            outcome: RunEnd::Done,
            notify: Notify::Shell,
            failed: false,
            drew_nothing,
            ..
        }) = done.ending
        {
            if drew_nothing {
                effects.push(Effect::Control(ControlToShell::DrawingNotReturned {
                    thread: done.thread,
                    run: done.id,
                }));
            }
            self.told(&done, Phase::Done, effects);
        }
    }

    fn turn(
        &mut self,
        turn: u32,
        thread: Option<ThreadId>,
        text: Content,
        effects: &mut Vec<Effect>,
    ) -> RunId {
        self.start_turn(
            kumochi_protocol::message::RunOrigin::Typed { turn },
            thread,
            text,
            None,
            None,
            effects,
        )
    }

    #[expect(clippy::too_many_lines, reason = "one run's whole starting state")]
    fn start_turn(
        &mut self,
        origin: kumochi_protocol::message::RunOrigin,
        thread: Option<ThreadId>,
        text: Content,
        mut hold: Option<HoldSnapshot>,
        screen: Option<crate::context::Screen>,
        effects: &mut Vec<Effect>,
    ) -> RunId {
        self.cancel_job(effects);
        if let Some(current) = self.detach() {
            let replaced = RunEnd::Interrupted(Interruption::Replaced);
            self.end(current, replaced, None, Notify::Shell, effects);
        }
        self.last_run = RunId(self.last_run.0 + 1);
        let run = self.last_run;
        let (thread, title) = if let Some(thread) = thread {
            (thread, None)
        } else {
            self.last_thread = ThreadId(self.last_thread.0 + 1);
            (self.last_thread, Some(title(&text).into()))
        };
        if let Some(hold) = &mut hold {
            hold.defaults.origin = admission::origin(thread, self.main_thread);
        }
        let mut control = ReadControl::new(Instant::now() + self.tuning.wall_clock);
        if let Some(hold) = &hold {
            control = control.observe(std::sync::Arc::clone(&hold.cancel));
        }
        let untold = screen
            .as_ref()
            .and(hold.as_ref())
            .map(|hold| hold.key.gesture);
        let arrived = hold
            .as_ref()
            .map_or_else(|| self.arrived_now(), |hold| hold.arrived);
        let begin = StoreOp::BeginTurn {
            thread,
            title,
            run,
            text,
            screen: screen.as_ref().map(crate::context::Screen::held),
            local_default: self.local_default,
            local: arrived.get(ConnectionKind::LocalChat).map(|tag| tag.0),
        };
        let finding = (hold.is_none() && *self.claude_code() == Availability::Finding)
            .then_some(availability::Finding::Due);
        self.current = Some(Run {
            control: crate::recall::control::CancelOnDrop(control),
            id: run,
            thread,
            turn_stored: false,
            begin: Some(begin),
            answering: false,
            unstored: ReplyText::default(),
            gate: gate::ReplyGate::default(),
            progress: TurnProgress::default(),
            steps: 0,
            acked: 0,
            scene: None,
            evict: None,
            waiting: VecDeque::new(),
            held: VecDeque::new(),
            snapshot: hold.as_ref().map(|hold| hold.defaults.clone()),
            effective_effort: None,
            untold,
            hold,
            pictured: matches!(screen, Some(crate::context::Screen::Picture(..))),
            screen_lost: None,
            grant_closed: None,
            screen,
            build: None,
            arrived,
            route: None,
            sent: Vec::new(),
            key_granted: false,
            picture_recipient: None,
            key_digest: None,
            finding,
            compacted: None,
            draw: None,
            draw_calls: Vec::new(),
            draw_failed: false,
            provider_calls: Vec::new(),
            error: None,
            ledger: crate::dispatch::Ledger::default(),
            mcp: None,
            mcp_authority: None,
            answered: Vec::new(),
            tools: tools::Loop::default(),
            finishing: false,
            ending: None,
            reply: self
                .output
                .filter(|_| self.spoken)
                .map(|(rate, generation, mode)| {
                    crate::voice::reply::Reply::new(run, rate, generation, mode)
                }),
        });
        self.begin_turns(effects);
        effects.push(Effect::Control(ControlToShell::RunState {
            run,
            thread,
            phase: Phase::Thinking,
            error: None,
            origin: Some(origin),
        }));
        effects.push(Effect::ArmDeadline {
            run,
            after: self.tuning.wall_clock,
        });
        run
    }

    /// Queues held turns whose older runs all have their outcomes queued, so the store keeps a
    /// thread's events in run order and a replacement's engine starts only after its predecessor
    /// is stored.
    fn begin_turns(&mut self, effects: &mut Vec<Effect>) {
        let oldest_unwritten = self
            .ending
            .iter()
            .filter(|ended| ended.ending.as_ref().is_some_and(|ending| !ending.written))
            .map(|ended| ended.id)
            .min();
        for run in self.ending.iter_mut().chain(self.current.as_mut()) {
            if oldest_unwritten.is_none_or(|oldest| run.id <= oldest)
                && let Some(begin) = run.begin.take()
            {
                effects.push(Effect::Store(begin));
            }
        }
    }

    /// The oldest unanswered operation of `run` failed: the turn, a step, or the outcome.
    /// A run whose turn or write wasn't stored fails; `reason`, when the store refused the turn,
    /// goes with the failure an already ending run is told, so a stopped run's shell learns it too.
    fn store_failed(
        &mut self,
        run: RunId,
        reason: Option<UserError>,
        effects: &mut Vec<Effect>,
    ) -> Result<(), Stale> {
        if self.find(run)?.begin.is_some() {
            return Err(Stale);
        }
        if let Ok(current) = self.current(run) {
            if !current.outstanding() {
                return Err(Stale);
            }
            let current = self.take(run)?;
            let failed = RunEnd::Failed(Failure::Store);
            self.end(current, failed, None, Notify::Shell, effects);
        }
        let at = self.ending_at(run)?;
        let ended = &mut self.ending[at];
        if ended.ending.as_ref().is_some_and(|ending| ending.stored) {
            return Err(Stale);
        }
        // Every telling of this ending, a quieting one's included, carries the refusal.
        if reason.is_some() {
            ended.error.clone_from(&reason);
        }
        let (id, thread) = (ended.id, ended.thread);
        let ending = ended.ending.as_mut().expect("an ending run has an Ending");
        // A failed outcome was already told; any other ending now turns out failed. A quieting
        // one tells it once it's released.
        let tell_end = ending.notify == Notify::Shell
            && !ending.quieting
            && !ending.failed
            && !matches!(ending.outcome, RunEnd::Failed(_));
        if tell_end {
            effects.push(Effect::Control(ControlToShell::RunState {
                run: id,
                thread,
                phase: Phase::Failed,
                error: reason,
                origin: None,
            }));
        }
        if tell_end && ending.outcome == RunEnd::Done {
            self.data_end(id, thread, effects);
        }
        let ended = &mut self.ending[at];
        let ending = ended.ending.as_mut().expect("an ending run has an Ending");
        if !ended.turn_stored || ending.written && ending.failed {
            // The turn never stored, so there's no row, or the failed(store) write failed too;
            // a run left active is marked failed(crash) at the next start. Its scene's clear or
            // kept selection is still owed, so it's retried on its own.
            let kept = ended
                .scene
                .zip(ending.revealed.take().filter(|_| ending.trimmed));
            let clear = ending.clear;
            // shortcut: the store gave up, so a quieting run is told without waiting for quiet.
            let tell = ending.quieting && ending.notify == Notify::Shell;
            let gone = self.ending.swap_remove(at);
            if tell {
                self.told(&gone, Phase::Failed, effects);
            }
            self.owe(clear, kept);
            return Ok(());
        }
        // The oldest pending write failed: the round's, the outcome, or the next step.
        if !ended.tools.write_failed() {
            if ending.written {
                ending.written = false;
            } else {
                ended.acked += 1;
            }
        }
        ending.failed = true;
        self.settle(run, effects);
        Ok(())
    }

    /// Ends a run: the engine is cancelled first, so it produces nothing more, and data it
    /// still held is dropped. Every ending but `Done` tells the shell at once; `Done` waits
    /// until the store has it. The outcome is written once the run's earlier writes are answered.
    fn end(
        &mut self,
        mut run: Run,
        outcome: RunEnd,
        revealed: Option<Vec<u32>>,
        notify: Notify,
        effects: &mut Vec<Effect>,
    ) {
        run.retain_drawing_reply(&self.drawing);
        if let RunEnd::Failed(failure) = outcome
            && failure != Failure::Store
        {
            run.retain_failed_reply(effects);
        } else {
            run.gate = gate::ReplyGate::default();
        }
        run.control.0.cancel();
        self.close_context_grants(run.id);
        if let Some(lease) = run.progress.screen_grant.take() {
            effects.push(Effect::Rebuild(lease.id.key));
        }
        // No send carrying the hold's picture was granted, or none wrote any of it, so its turn
        // mustn't say it was sent.
        if run.carried().is_some() {
            match &mut run.begin {
                Some(StoreOp::BeginTurn { screen, .. }) => *screen = None,
                _ => run.progress.unsent_screen = Some(UnsentScreen::Clear),
            }
        }
        if outcome != RunEnd::Done {
            speech::revoke(&mut run, crate::voice::reply::Revoker::Brain, effects);
        }
        let drew_nothing = outcome == RunEnd::Done && self.drawing.drew_nothing(run.id);
        let loss = match outcome {
            RunEnd::Interrupted(
                Interruption::Stop | Interruption::Replaced | Interruption::Deleted,
            ) => crate::drawing::Loss::Drop,
            RunEnd::Done
            | RunEnd::Interrupted(Interruption::ShellLost | Interruption::ViewStalled)
            | RunEnd::Failed(_) => crate::drawing::Loss::Tell,
        };
        self.drawing_closed(run.id, loss, effects);
        run.tools.drop_round();
        if run.turn_stored
            && (outcome != RunEnd::Done
                || run.route.is_some_and(|route| {
                    route.kind == kumochi_protocol::message::ConnectionKind::AnthropicKey
                }))
        {
            effects.push(Effect::CancelEngine { run: run.id });
        }
        // Steps waiting for the scene's id were never sent, so no ack is owed for them.
        run.steps = run.sent();
        run.waiting.clear();
        if loss == crate::drawing::Loss::Drop {
            effects.push(Effect::Revoke { run: run.id });
        }
        run.held.clear();
        let quieting = notify == Notify::Shell
            && outcome != RunEnd::Done
            && run.reply.as_ref().is_some_and(|reply| !reply.is_final());
        let deferred_data = notify == Notify::Shell
            && outcome != RunEnd::Done
            && !quieting
            && self.drawing.pending_for(run.id);
        if notify == Notify::Shell && outcome != RunEnd::Done && !quieting {
            let phase = terminal(outcome);
            if deferred_data {
                effects.push(run_state(&run, phase));
            } else {
                self.told(&run, phase, effects);
            }
        }
        run.ending = Some(Ending {
            outcome,
            revealed,
            notify,
            failed: outcome == RunEnd::Failed(Failure::Store),
            written: false,
            clear: None,
            trimmed: false,
            deferred_data,
            quieting,
            stored: false,
            drew_nothing,
        });
        let id = run.id;
        self.ending.push(run);
        self.revoke_pictures();
        self.settle(id, effects);
    }

    /// Writes an ended run's outcome once nothing earlier of it is pending. A Stop's revealed
    /// set becomes its scene's kept set here, once every step write has settled; a scene left
    /// with nothing kept is cleared in the same transaction.
    fn settle(&mut self, run: RunId, effects: &mut Vec<Effect>) {
        if self.drawing.pending_for(run) {
            return;
        }
        let Some(ended) = self.ending.iter_mut().find(|ended| ended.id == run) else {
            return;
        };
        if ended.outstanding() {
            return;
        }
        let (thread, text, scene) = (ended.thread, ended.unstored.take(), ended.scene);
        let Some(ending) = ended.ending.as_mut().filter(|ending| !ending.written) else {
            return;
        };
        ending.written = true;
        let tell_end = std::mem::take(&mut ending.deferred_data) && ending.notify == Notify::Shell;
        if let (Some(revealed), Some(scene)) = (&ending.revealed, scene)
            && !ending.trimmed
        {
            ending.trimmed = true;
            ending.clear = scenes::keep(&mut self.scenes, scene, revealed);
        }
        let op = StoreOp::EndRun {
            thread,
            run,
            text: text.filter(|_| !ending.failed),
            revealed: ending.revealed.clone(),
            clear: ending.clear,
            end: if ending.failed {
                RunEnd::Failed(Failure::Store)
            } else {
                ending.outcome
            },
            screen: ended.progress.unsent_screen,
        };
        if tell_end {
            self.data_end(run, thread, effects);
        }
        effects.push(Effect::Store(op));
    }

    /// Tells the shell a run ended: its terminal phase on the control pipe, and the end of its
    /// produced data on the data pipe, after its run-bearing drawing frames.
    fn told(&mut self, run: &Run, phase: Phase, effects: &mut Vec<Effect>) {
        effects.push(run_state(run, phase));
        self.data_end(run.id, run.thread, effects);
    }

    fn current(&mut self, run: RunId) -> Result<&mut Run, Stale> {
        self.current
            .as_mut()
            .filter(|current| current.id == run)
            .ok_or(Stale)
    }

    fn take(&mut self, run: RunId) -> Result<Run, Stale> {
        self.current(run)?;
        self.detach().ok_or(Stale)
    }

    /// Takes the current run, its launch's binding revoked before it leaves, whatever ends it.
    fn detach(&mut self) -> Option<Run> {
        if let Some(current) = &mut self.current {
            current.mcp_authority = None;
        }
        self.current.take()
    }

    fn ending_at(&self, run: RunId) -> Result<usize, Stale> {
        self.ending
            .iter()
            .position(|ended| ended.id == run)
            .ok_or(Stale)
    }

    /// The current run or one still ending.
    fn find(&mut self, run: RunId) -> Result<&mut Run, Stale> {
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.id == run)
        {
            return self.current(run);
        }
        let at = self.ending_at(run)?;
        Ok(&mut self.ending[at])
    }
}

/// The phase that tells the shell a run ended other than `Done`.
fn terminal(outcome: RunEnd) -> Phase {
    match outcome {
        RunEnd::Interrupted(_) => Phase::Interrupted,
        RunEnd::Done | RunEnd::Failed(_) => Phase::Failed,
    }
}

fn run_state(run: &Run, phase: Phase) -> Effect {
    Effect::Control(ControlToShell::RunState {
        run: run.id,
        thread: run.thread,
        phase,
        error: run.error.clone().filter(|_| phase == Phase::Failed),
        origin: None,
    })
}

/// A new thread's title: the first line of its first turn, cut to [`TITLE_CHARS`].
fn title(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .chars()
        .take(TITLE_CHARS)
        .collect()
}
