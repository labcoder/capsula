use std::pin::pin;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant, UNIX_EPOCH};

use kumochi_protocol::message::{
    AssistantName, DEFAULT_HOLD_TO_TALK, DEFAULT_SCREEN_HOLDS, DEFAULT_SHOW_SCREEN, DataToShell,
    ErrorKey, Incarnation, MaxFrameRate, OnboardingStep, Phase, RunId, SceneDescriptor,
    SceneDescriptorV1, SceneId, SettingsOp, SettingsView, ShortcutView, SttUnload, TaskFact,
    TaskRun, TaskRunOutcome, TaskState, ThreadId, ThreadKind, ThreadRow,
};
use kumochi_scene::deferred::Deferred;
use kumochi_scene::text::Bounded;
use kumochi_shell_core::presence::dock::Shown;
use kumochi_shell_core::presence::kumo::Mood;
use kumochi_shell_core::presence::role::Role;
use kumochi_shell_core::presenter::fixture::{commit_frame, header, rect};

use super::*;
use crate::platform::backstop::Limit;
use crate::ui::theme::Backdrop;

const A: SceneId = SceneId(1);
const B: SceneId = SceneId(2);
/// Half the brain's 512 KiB data window.
const HALF_WINDOW: u32 = 256 * 1024;
/// Far longer than any test waits.
const NEVER: Duration = Duration::from_secs(600);

fn session(generation: u64) -> Session {
    Session::detached(generation, Incarnation(1))
}

/// A link whose scene refusals the test reads.
fn recording() -> (LinkHandle, Receiver<ControlToBrain>) {
    let mut link = LinkHandle::detached();
    let controls = link.record_controls();
    (link, controls)
}

fn controls(heard: &Receiver<ControlToBrain>) -> Vec<ControlToBrain> {
    std::iter::from_fn(|| heard.try_recv().ok()).collect()
}

fn data(generation: u64, bytes: u32) -> LinkEvent {
    LinkEvent::Data {
        generation,
        message: DataToShell::RunEnd { run: RunId(5) },
        bytes,
    }
}

fn scene(generation: u64, frame: DataToShell, bytes: u32) -> LinkEvent {
    LinkEvent::SceneData {
        generation,
        frame: Deferred::new(frame, 0),
        bytes,
    }
}

fn begin(generation: u64, scene_id: SceneId, bytes: u32) -> LinkEvent {
    scene(
        generation,
        DataToShell::SceneBegin {
            scene: scene_id,
            header: header(),
        },
        bytes,
    )
}

fn commit(generation: u64, scene_id: SceneId, index: u32, bytes: u32) -> LinkEvent {
    scene(generation, commit_frame(scene_id, index, rect("r")), bytes)
}

/// What each event asks, in order: a name per act, or "" for none.
fn applied(shell: &mut Shell, events: impl IntoIterator<Item = LinkEvent>) -> Vec<&'static str> {
    events
        .into_iter()
        .map(|event| name(shell.apply(event).as_ref()))
        .collect()
}

fn name(act: Option<&Act>) -> &'static str {
    match act {
        None => "",
        Some(Act::Opened) => "opened",
        Some(Act::Reconnecting) => "reconnecting",
        Some(Act::Quit) => "quit",
        Some(Act::Restart) => "restart",
        Some(Act::End(..)) => "end",
        Some(Act::Waiting) => "waiting",
        Some(Act::Retry(_)) => "retry",
    }
}

/// Runs the pump over `events` with the sender gone after them, so it ends without waiting.
fn pumped(link: Option<LinkHandle>, events: Vec<LinkEvent>) -> Vec<&'static str> {
    let (sender, receiver) = async_channel::unbounded();
    for event in events {
        sender.try_send(event).expect("the channel is unbounded");
    }
    drop(sender);
    let mut acts = Vec::new();
    {
        let mut running = pin!(pump(link, receiver, |act| acts.push(name(Some(&act)))));
        assert_eq!(
            running
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop())),
            Poll::Ready(()),
            "every event is queued and the channel closed, so the pump ends at once"
        );
    }
    acts
}

// The plan's row "killed and not coming back".
#[test]
fn a_lost_link_that_fails_quits_once() {
    let mut shell = Shell::new(LinkHandle::detached());
    assert_eq!(
        applied(
            &mut shell,
            [
                LinkEvent::Connected(session(1)),
                LinkEvent::State(LinkState::Reconnecting),
                LinkEvent::State(LinkState::Failed),
            ]
        ),
        ["opened", "reconnecting", "quit"]
    );
}

#[test]
fn an_unavailable_output_quits_at_once() {
    let mut shell = Shell::new(LinkHandle::detached());
    assert_eq!(
        applied(
            &mut shell,
            [
                LinkEvent::Connected(session(1)),
                LinkEvent::State(LinkState::OutputUnavailable),
            ]
        ),
        ["opened", "quit"]
    );
}

// The plan's row "killed and relaunched".
#[test]
fn a_lost_link_that_reconnects_does_not_quit() {
    let (first, second) = (session(1), session(2));
    let mut shell = Shell::new(LinkHandle::detached());
    assert_eq!(
        applied(
            &mut shell,
            [
                LinkEvent::Connected(first.clone()),
                LinkEvent::State(LinkState::Reconnecting),
                data(1, 7),
                LinkEvent::Connected(second.clone()),
                data(1, 10),
                data(2, 20),
            ]
        ),
        ["opened", "reconnecting", "", "opened", "", ""]
    );
    assert_eq!(
        first.granted(),
        0,
        "nothing is credited between the loss and the next connection, nor after"
    );
    assert_eq!(
        second.granted(),
        20,
        "the new connection's frame is credited"
    );
}

#[test]
fn only_an_open_connection_disarms_the_start_limit() {
    let closed = session(1);
    closed.close();
    let mut shell = Shell::new(LinkHandle::detached());
    assert_eq!(
        applied(
            &mut shell,
            [
                LinkEvent::Connected(closed),
                LinkEvent::Connected(session(2))
            ]
        ),
        ["", "opened"]
    );
}

#[test]
fn every_data_frame_is_credited_once_through_the_refuser() {
    let (link, heard) = recording();
    let open = session(1);
    let mut shell = Shell::new(link);
    applied(
        &mut shell,
        [
            LinkEvent::Connected(open.clone()),
            data(1, 100),
            begin(1, A, 200),
            commit(1, A, 0, 300),
            scene(1, DataToShell::ScenesRemoved { scenes: vec![A] }, 400),
            data(1, 500),
        ],
    );
    assert_eq!(open.granted(), 1500, "each frame's bytes, once");
    assert_eq!(controls(&heard), [ControlToBrain::SceneFailed { scene: A }]);
}

#[test]
fn a_scene_a_call_draws_on_is_refused_once() {
    let (link, heard) = recording();
    let mut shell = Shell::new(link);
    let asked = applied(
        &mut shell,
        [
            LinkEvent::Connected(session(1)),
            begin(1, A, 10),
            commit(1, A, 0, 10),
            commit(1, A, 1, 10),
            begin(1, B, 10),
        ],
    );
    assert_eq!(asked, ["opened", "", "", "", ""]);
    assert_eq!(
        controls(&heard),
        [
            ControlToBrain::SceneFailed { scene: A },
            ControlToBrain::SceneFailed { scene: B }
        ]
    );
}

#[test]
fn a_delayed_control_list_owes_no_credit() {
    let (link, heard) = recording();
    let open = session(1);
    let mut shell = Shell::new(link);
    let asked = applied(
        &mut shell,
        [
            LinkEvent::Connected(open.clone()),
            data(1, 100),
            LinkEvent::ScenesV1 {
                generation: 1,
                scenes: Bounded::new(vec![
                    SceneDescriptorV1::new(A, 3, 3, 3).expect("a valid descriptor"),
                ])
                .expect("one scene"),
            },
            LinkEvent::Scenes(vec![SceneDescriptor {
                scene: B,
                revision: 2,
                committed: 2,
            }]),
        ],
    );
    assert_eq!(asked, ["opened", "", "", ""]);
    assert_eq!(open.granted(), 100, "only the data frame earns credit");
    assert_eq!(controls(&heard), [], "a listed scene is left alone");
}

#[test]
fn frames_past_one_window_are_all_granted_on_their_session() {
    let (link, heard) = recording();
    let open = session(1);
    let mut shell = Shell::new(link);
    applied(
        &mut shell,
        [
            LinkEvent::Connected(open.clone()),
            begin(1, A, HALF_WINDOW),
            commit(1, A, 0, HALF_WINDOW),
            commit(1, A, 1, HALF_WINDOW),
        ],
    );
    assert_eq!(
        open.granted(),
        3 * HALF_WINDOW,
        "past one window, all of it"
    );
    assert_eq!(controls(&heard), [ControlToBrain::SceneFailed { scene: A }]);
}

#[test]
fn a_refused_refusal_seals_the_session_and_returns_its_end() {
    // No control recording: the detached link's mailbox refuses every refusal.
    let open = session(1);
    let mut shell = Shell::new(LinkHandle::detached());
    assert_eq!(
        name(shell.apply(LinkEvent::Connected(open.clone())).as_ref()),
        "opened"
    );
    let Some(Act::End(_, ended)) = shell.apply(begin(1, A, 50)) else {
        panic!("the refused send returns the session's end");
    };
    assert_eq!(ended.generation(), 1, "it ends the frame's own connection");
    assert!(!open.open(), "sealed here, before the end runs elsewhere");
    assert_eq!(
        open.granted(),
        50,
        "the frame was credited before the refusal"
    );
    assert_eq!(
        applied(&mut shell, [begin(1, B, 70), data(1, 70)]),
        ["", ""],
        "nothing more is refused or ended on it"
    );
}

#[test]
fn the_event_channel_ending_asks_for_quit() {
    assert_eq!(pumped(Some(LinkHandle::detached()), Vec::new()), ["quit"]);
    assert_eq!(
        pumped(
            Some(LinkHandle::detached()),
            vec![LinkEvent::Connected(session(1))]
        ),
        ["opened", "quit"]
    );
}

#[test]
fn a_link_that_never_started_asks_for_quit() {
    assert_eq!(pumped(None, Vec::new()), ["quit"]);
}

#[test]
fn quit_is_asked_once_when_two_causes_arrive() {
    assert_eq!(
        pumped(
            Some(LinkHandle::detached()),
            vec![
                LinkEvent::Connected(session(1)),
                LinkEvent::State(LinkState::OutputUnavailable),
                LinkEvent::State(LinkState::Failed),
            ]
        ),
        ["opened", "quit"],
        "two terminal states and the channel's end ask once"
    );
}

#[test]
fn a_failure_stays_failed_when_valid_events_follow() {
    let (link, heard) = recording();
    let later = session(2);
    let mut shell = Shell::new(link);
    assert_eq!(
        applied(
            &mut shell,
            [
                LinkEvent::State(LinkState::Failed),
                LinkEvent::Connected(later.clone()),
                data(2, 10),
                begin(2, A, 10),
            ]
        ),
        ["quit", "", "", ""]
    );
    assert_eq!(later.granted(), 0, "nothing after the failure is taken");
    assert_eq!(controls(&heard), []);
}

#[test]
fn a_quit_asked_twice_runs_once_and_arms_the_grace() {
    let (fired, heard) = std::sync::mpsc::channel();
    let backstop = Backstop::arm(
        Limit::Start(Instant::now()),
        Duration::from_millis(50),
        NEVER,
        move |_| fired.send(()).expect("the test is listening"),
    )
    .expect("the backstop starts");
    let link = LinkHandle::detached();
    let owner = Quit::new(backstop, Some(link.clone()));
    assert!(
        matches!(owner.begin(), Some(Begun::Finish(_))),
        "the first ask finishes the link"
    );
    assert!(link.is_quitting(), "the first ask marks Quit on the link");
    assert!(owner.begin().is_none(), "a second ask does nothing");
    assert_eq!(
        heard.recv_timeout(Duration::from_secs(30)),
        Ok(()),
        "the quit armed the grace, long before the start limit"
    );
}

#[test]
fn a_quit_with_no_link_quits_at_once() {
    let backstop = Backstop::arm(Limit::Start(Instant::now()), NEVER, NEVER, |_| {})
        .expect("the backstop starts");
    assert!(matches!(
        Quit::new(backstop, None).begin(),
        Some(Begun::Now)
    ));
}

const WIRED: Report = Report::wired(&[Role::Surfaces, Role::Keys]);

fn answered(post: &Post) -> NativeEvent {
    NativeEvent::Receipt(post.request.answer(Outcome::Done))
}

#[test]
fn the_settings_place_the_dock_once_bound_and_the_quit_retires_it_at_once() {
    let now = Instant::now();
    let mut shell = Shell::new(LinkHandle::detached());
    let bind = shell.start(WIRED, now).expect("wired");
    assert!(
        shell.settings(Position::BottomCenter, now).is_none(),
        "nothing goes before the bind is confirmed"
    );
    let place = shell
        .native(answered(&bind), now)
        .expect("the bind's answer brings the place");
    assert_eq!(
        (place.request.op, place.due),
        (Op::Place(Position::BottomCenter), Some(now + ANSWER))
    );
    assert!(
        shell.settings(Position::TopLeft, now).is_none(),
        "a second change waits for the first's answer"
    );
    let next = shell.native(answered(&place), now).expect("then goes");
    assert_eq!(next.request.op, Op::Place(Position::TopLeft));
    let (told, settled) = async_channel::bounded(1);
    let retire = shell
        .native(NativeEvent::Quitting(told), now)
        .expect("the quit retires the binding at once");
    assert_eq!((retire.request.op, retire.due), (Op::Retire, None));
    assert_eq!(shell.placing.due(), None, "the place out ended");
    assert!(
        shell.native(answered(&next), now).is_none(),
        "the place the quit ended asks nothing"
    );
    assert!(!settled.is_closed(), "the quit waits for the retire");
    assert!(shell.native(answered(&retire), now).is_none());
    assert!(settled.is_closed(), "settled: the quit goes on");
}

#[test]
fn a_quit_from_a_placed_idle_dock_asks_the_retire_and_nothing_else() {
    let now = Instant::now();
    let mut shell = Shell::new(LinkHandle::detached());
    let bind = shell.start(WIRED, now).expect("wired");
    assert!(shell.native(answered(&bind), now).is_none(), "bound");
    let place = shell.settings(Position::Center, now).expect("asked");
    assert!(shell.native(answered(&place), now).is_none(), "placed");
    assert_eq!(shell.placing.shown(), Shown::At(Position::Center));
    let (told, settled) = async_channel::bounded(1);
    let retire = shell
        .native(NativeEvent::Quitting(told), now)
        .expect("the retire");
    assert_eq!((retire.request.op, retire.due), (Op::Retire, None));
    assert!(
        shell.settings(Position::TopLeft, now).is_none(),
        "nothing after the quit"
    );
    assert!(shell.native(answered(&retire), now).is_none());
    assert!(settled.is_closed(), "settled: the quit goes on");
}

#[test]
fn a_due_place_fails_through_the_pump_and_a_hide_goes_behind_it() {
    let now = Instant::now();
    let mut shell = Shell::new(LinkHandle::detached());
    let bind = shell.start(WIRED, now).expect("wired");
    assert!(shell.native(answered(&bind), now).is_none(), "bound");
    let place = shell.settings(Position::Center, now).expect("asked");
    assert_eq!(place.due, Some(now + ANSWER));
    assert!(shell.native(NativeEvent::Due, now).is_none(), "not yet due");
    let hide = shell
        .native(NativeEvent::Due, now + ANSWER)
        .expect("the due place failed");
    assert_eq!((hide.request.op, hide.due), (Op::Hide, None));
    assert_eq!(shell.placing.shown(), Shown::Uncertain);
}

#[test]
fn the_bound_windows_end_ends_the_placement_out() {
    let now = Instant::now();
    let mut shell = Shell::new(LinkHandle::detached());
    let bind = shell.start(WIRED, now).expect("wired");
    assert!(shell.native(answered(&bind), now).is_none(), "bound");
    let place = shell
        .settings(Position::Center, now)
        .expect("bound, so asked at once");
    let surface = place.request.surface;
    assert!(shell.native(NativeEvent::Destroyed(surface), now).is_none());
    assert_eq!(shell.placing.due(), None, "nothing waits for the place");
    assert!(shell.native(answered(&place), now).is_none());
    assert_eq!(
        shell.placing.shown(),
        Shown::Hidden,
        "its late answer says nothing"
    );
    assert!(
        shell.settings(Position::TopLeft, now).is_none(),
        "nothing more is asked"
    );
}
fn failed() -> LinkEvent {
    LinkEvent::State(LinkState::Failed)
}

pub(super) fn settings_at(generation: u64, position: DockPosition) -> LinkEvent {
    LinkEvent::Settings {
        generation,
        view: SettingsView {
            assistant_name: AssistantName::new("Kumo").expect("valid"),
            user_name: None,
            onboarded: true,
            onboarding_from: OnboardingStep::Welcome,
            main_thread: ThreadId(1),
            max_frame_rate: MaxFrameRate::AUTOMATIC,
            default_model: None,
            dock_position: position,
            show_in_taskbar: false,
            talk_back: false,
            stt_unload: SttUnload::Kept,
            hold_to_talk: DEFAULT_HOLD_TO_TALK,
            screen_holds: DEFAULT_SCREEN_HOLDS,
            show_screen: DEFAULT_SHOW_SCREEN,
            shortcut: ShortcutView::Default,
        },
        answer: false,
    }
}

#[test]
fn task_attention_follows_the_pair_and_main_thread_without_any_submitted_turn() {
    use kumochi_protocol::message::{
        Phase, TaskFact, TaskRun, TaskRunOutcome, TaskState, ThreadKind, ThreadRow, WorkingTask,
    };
    use kumochi_shell_core::presence::kumo::{Facts, Run};
    use std::time::{SystemTime, UNIX_EPOCH};

    let mut shell = Shell::new(LinkHandle::detached());
    let at = SystemTime::now();
    let now = Instant::now();
    let activity = i64::try_from(at.duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap();
    let task = ThreadId(8);
    let run = RunId(20);
    let phase = |generation, thread, run, phase| LinkEvent::RunState {
        generation,
        run,
        thread,
        phase,
        origin: None,
        error: None,
    };
    let notice = |generation| LinkEvent::TaskAttention {
        generation,
        completed: None,
        task: Some(Box::new(ThreadRow {
            id: task,
            title: "Task eight".into(),
            updated_ms: activity,
            kind: ThreadKind::Thread,
            choice: None,
            task: Some(TaskFact {
                latest_run: Some(TaskRun {
                    id: run,
                    outcome: TaskRunOutcome::Done,
                }),
                last_activity_ms: activity,
                state: TaskState::Done,
            }),
        })),
    };

    assert_eq!(
        name(shell.apply(LinkEvent::Connected(session(1))).as_ref()),
        "opened"
    );
    assert!(shell.apply(settings_at(1, DockPosition::Center)).is_none());
    assert!(
        shell
            .apply(phase(1, ThreadId(1), RunId(19), Phase::Thinking))
            .is_none()
    );
    assert_eq!(shell.attention.working(), None);
    assert!(shell.apply(phase(1, task, run, Phase::Thinking)).is_none());
    assert_eq!(
        shell.attention.working(),
        Some(WorkingTask { thread: task, run })
    );
    assert_eq!(
        shell.attention.project(Facts::READY, now, at).facts.run,
        Run::Working
    );
    assert!(shell.apply(phase(1, task, run, Phase::Done)).is_none());
    assert_eq!(shell.attention.project(Facts::READY, now, at).notice, None);
    assert!(shell.apply(notice(1)).is_none());
    assert_eq!(
        shell
            .attention
            .project(Facts::READY, now, at)
            .notice
            .map(|row| row.title.as_str()),
        Some("Task eight")
    );
    assert_eq!(
        name(
            shell
                .apply(LinkEvent::State(LinkState::Reconnecting))
                .as_ref()
        ),
        "reconnecting"
    );
    assert_eq!(
        name(shell.apply(LinkEvent::Connected(session(2))).as_ref()),
        "opened"
    );
    assert!(shell.apply(notice(1)).is_none());
    assert_eq!(shell.attention.project(Facts::READY, now, at).notice, None);
}

/// A shell with its dock bound and placed at the center, so a failed link asks the tray to offer
/// Retry, and the dock's surface.
fn placed(link: LinkHandle, now: Instant) -> (Shell, SurfaceId) {
    let mut shell = Shell::new(link);
    let bind = shell.start(WIRED, now).expect("wired");
    assert!(shell.native(answered(&bind), now).is_none(), "bound");
    let place = shell.settings(Position::Center, now).expect("asked");
    assert!(shell.native(answered(&place), now).is_none(), "placed");
    (shell, bind.request.surface)
}

/// What the events so far owed the root beyond their answers, in order. Kumo's facts go beside
/// these and have their own tests, which read them with [`told`].
fn owed(shell: &mut Shell) -> Vec<String> {
    shell
        .owed
        .drain(..)
        .filter(|owed| {
            !matches!(
                owed,
                Owed::Next(Next::Kumo(_) | Next::PeekCopy(_) | Next::Announce(_))
            )
        })
        .map(|owed| match owed {
            Owed::Act(act) => name(Some(&act)).to_owned(),
            Owed::Next(Next::Offer(Some(id))) => format!("offer {id}"),
            Owed::Next(Next::Offer(None)) => "withdraw".to_owned(),
            Owed::Next(Next::Note(_)) => "note".to_owned(),
            Owed::Next(Next::Post(post)) => format!("{:?}", post.request.op),
            Owed::Next(Next::Bound(_) | Next::Destroyed) => "log".to_owned(),
            Owed::Next(Next::Typing(ask)) => format!("{ask:?}"),
            Owed::Next(Next::Exclusion(ask, _)) => format!("{:?} {:?}", ask.op, ask.slot),
            Owed::Next(Next::Wake(_)) => "wake".to_owned(),
            Owed::Next(Next::Screen(_)) => "screen".to_owned(),
            Owed::Next(Next::DockPlaced(_)) => "placed".to_owned(),
            Owed::Next(Next::Present(want)) => match want.panel {
                Some(id) => format!("panel {id} mask {:?}", want.peek),
                None => format!("peek {:?}", want.peek),
            },
            Owed::Next(Next::SettleBar(stamp)) => format!("settled bar {stamp}"),
            Owed::Next(Next::Watch(_)) => "watch".to_owned(),
            Owed::Next(Next::Kumo(_)) => "kumo".to_owned(),
            Owed::Next(Next::PeekCopy(_)) => "peek copy".to_owned(),
            Owed::Next(Next::Announce(_)) => "announce".to_owned(),
            Owed::Next(Next::Drawable(drawable)) => format!("{drawable:?}"),
        })
        .collect()
}

/// What the events so far had a screen reader say, and the first line they last gave the peek;
/// [`owed`] leaves both out.
fn said(shell: &mut Shell) -> (Vec<String>, Option<String>) {
    let mut lines = None;
    let mut spoken = Vec::new();
    for owed in shell.owed.drain(..) {
        match owed {
            Owed::Next(Next::Announce(said)) => spoken.push(said.text().to_owned()),
            Owed::Next(Next::PeekCopy(copy)) => lines = Some(copy.first),
            _ => {}
        }
    }
    (spoken, lines)
}

#[test]
fn every_opening_of_the_peek_announces_the_status_it_shows_once() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    shell.apply(LinkEvent::Connected(session(1)));
    shell.apply(settings_at(1, DockPosition::TopCenter));
    let (_, ready) = said(&mut shell);
    assert_eq!(
        ready.as_deref(),
        Some("Ready"),
        "the peek's copy once connected"
    );
    let (rest, open) = peek_at(1.0);
    let show = |shell: &mut Shell, geometry: Option<DockGeometry>| {
        shell.native(NativeEvent::DockPlaced(geometry), now);
        said(shell).0
    };
    assert!(
        show(&mut shell, Some(rest)).is_empty(),
        "the bar at rest says nothing"
    );
    assert!(
        show(
            &mut shell,
            Some(DockGeometry {
                panel: Some(1),
                ..open
            })
        )
        .is_empty(),
        "Chat opened from the bar isn't the peek"
    );
    assert_eq!(show(&mut shell, Some(open)), ["Ready"], "the first opening");
    assert!(
        show(&mut shell, Some(open)).is_empty(),
        "a refreshed placement of the open peek isn't an opening"
    );
    assert!(
        show(&mut shell, Some(peek_at(1.5).1)).is_empty(),
        "nor is the open peek placed again at another scale"
    );
    assert!(
        show(
            &mut shell,
            Some(DockGeometry {
                preview: Some(Position::Center),
                ..open
            })
        )
        .is_empty(),
        "nor is a drag preview"
    );
    assert_eq!(
        show(&mut shell, Some(open)),
        ["Ready"],
        "the peek shows again"
    );
    assert_eq!(show(&mut shell, Some(rest)).len(), 0);
    assert_eq!(show(&mut shell, Some(open)), ["Ready"], "a later opening");
    assert!(show(&mut shell, None).is_empty(), "the dock went");
    shell.apply(LinkEvent::RunState {
        generation: 1,
        thread: ThreadId(1),
        run: RunId(2),
        phase: Phase::Failed,
        error: None,
        origin: None,
    });
    let (_, failure) = said(&mut shell);
    assert_eq!(failure.as_deref(), Some("The reply failed."));
    assert_eq!(
        show(&mut shell, Some(open)),
        ["The reply failed."],
        "an opening says the status the peek shows now"
    );
}

/// The dock at rest and with its peek open, at `scale`.
fn peek_at(scale: f32) -> (DockGeometry, DockGeometry) {
    let rest = DockGeometry::new(
        Position::TopCenter,
        [0, 0, 800, 600],
        scale,
        Some(Visibility::Rest),
    )
    .expect("the monitor fits the dock");
    let open = DockGeometry {
        visibility: Some(Visibility::Open),
        peek_opening: std::num::NonZeroU64::new(1),
        ..rest
    };
    (rest, open)
}

#[test]
fn an_opening_says_the_status_alone_as_it_stands_at_that_moment() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    shell.apply(LinkEvent::Connected(session(1)));
    shell.apply(settings_at(1, DockPosition::TopCenter));
    let run = |phase| LinkEvent::RunState {
        generation: 1,
        thread: ThreadId(2),
        run: RunId(7),
        phase,
        error: None,
        origin: None,
    };
    shell.apply(run(Phase::Thinking));
    shell.apply(run(Phase::Done));
    let ms = i64::try_from(UNIX_EPOCH.elapsed().unwrap().as_millis()).unwrap();
    let row = |id, title: &str, state| {
        Box::new(ThreadRow {
            id: ThreadId(id),
            title: title.into(),
            updated_ms: ms,
            kind: ThreadKind::Thread,
            choice: None,
            task: Some(TaskFact {
                latest_run: Some(TaskRun {
                    id: RunId(7),
                    outcome: TaskRunOutcome::Done,
                }),
                last_activity_ms: ms,
                state,
            }),
        })
    };
    shell.apply(LinkEvent::TaskAttention {
        generation: 1,
        completed: Some(row(2, "private-sentinel", TaskState::Done)),
        task: Some(row(3, "Other task", TaskState::NeedsYou)),
    });
    let (rest, open) = peek_at(1.0);
    shell.native(NativeEvent::DockPlaced(Some(open)), now);
    assert_eq!(
        said(&mut shell),
        (
            vec!["Done".to_owned()],
            Some("Done · private-sentinel".to_owned())
        ),
        "the peek shows the task's title; a screen reader hears its status alone"
    );
    shell.native(NativeEvent::DockPlaced(Some(rest)), now);
    let end = shell.kumo.then.expect("the completion's hop ends").0;
    shell.native(NativeEvent::DockPlaced(Some(open)), end);
    assert_eq!(
        said(&mut shell),
        (
            vec!["Needs you".to_owned()],
            Some("Needs you · Other task".to_owned())
        ),
        "an opening as the hop ends says what the peek shows from then"
    );
}

#[test]
fn an_open_peek_announces_completion_and_distinct_failures_without_the_task() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    shell.apply(LinkEvent::Connected(session(1)));
    shell.apply(settings_at(1, DockPosition::TopCenter));
    shell.native(NativeEvent::DockPlaced(Some(peek_at(1.0).1)), now);
    assert_eq!(said(&mut shell).0, ["Ready"]);

    let run = |thread, id, phase, error: Option<ErrorKey>| LinkEvent::RunState {
        generation: 1,
        thread: ThreadId(thread),
        run: RunId(id),
        phase,
        error: error.map(Into::into),
        origin: None,
    };
    let wall = i64::try_from(UNIX_EPOCH.elapsed().unwrap().as_millis()).unwrap();
    let finished = |id, title: &str| LinkEvent::TaskAttention {
        generation: 1,
        completed: Some(Box::new(ThreadRow {
            id: ThreadId(2),
            title: title.into(),
            updated_ms: wall,
            kind: ThreadKind::Thread,
            choice: None,
            task: Some(TaskFact {
                latest_run: Some(TaskRun {
                    id: RunId(id),
                    outcome: TaskRunOutcome::Done,
                }),
                last_activity_ms: wall,
                state: TaskState::Done,
            }),
        })),
        task: None,
    };
    for id in [7, 8] {
        shell.apply(run(2, id, Phase::Thinking, None));
        assert_eq!(said(&mut shell), (vec![], Some("Working".to_owned())));
        shell.apply(run(2, id, Phase::Done, None));
        shell.apply(finished(id, "private-task-title"));
        let order: Vec<_> = shell
            .owed
            .iter()
            .filter_map(|effect| match effect {
                Owed::Next(Next::PeekCopy(copy)) if copy.first == "Done · private-task-title" => {
                    Some("copy")
                }
                Owed::Next(Next::Announce(_)) => Some("announce"),
                _ => None,
            })
            .collect();
        assert_eq!(order, ["copy", "announce"]);
        assert_eq!(
            said(&mut shell),
            (
                vec!["Done".to_owned()],
                Some("Done · private-task-title".to_owned())
            )
        );
    }
    for (id, cause, spoken) in [
        (
            9,
            ErrorKey::UsageLimit,
            "Your ChatGPT plan is used up for now.",
        ),
        (
            10,
            ErrorKey::AnthropicCredit,
            "Your Anthropic account is out of credit.",
        ),
    ] {
        shell.apply(run(1, id, Phase::Thinking, None));
        assert_eq!(said(&mut shell).0, Vec::<String>::new());
        shell.apply(run(1, id, Phase::Failed, Some(cause)));
        assert_eq!(
            said(&mut shell),
            (vec![spoken.to_owned()], Some(spoken.to_owned()))
        );
    }
    shell.apply(run(1, 11, Phase::Failed, Some(ErrorKey::AnthropicCredit)));
    assert_eq!(
        said(&mut shell).0,
        ["Your Anthropic account is out of credit."],
        "a distinct failed run need not show Working first"
    );
}

#[test]
fn queued_peek_speech_needs_both_the_native_opening_and_a_live_shell_claim() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    shell.apply(LinkEvent::Connected(session(1)));
    shell.apply(settings_at(1, DockPosition::TopCenter));
    let (rest, first) = peek_at(1.0);
    let second = DockGeometry {
        peek_opening: std::num::NonZeroU64::new(2),
        ..first
    };
    let queued = |shell: &mut Shell, g| {
        shell.native(NativeEvent::DockPlaced(Some(g)), now);
        shell
            .owed
            .drain(..)
            .find_map(|event| match event {
                Owed::Next(Next::Announce(said)) => Some(said),
                _ => None,
            })
            .expect("one opening alert")
    };
    let old = queued(&mut shell, first);
    assert_eq!(old.text(), "Ready");
    assert_eq!(format!("{old:?}"), "Announcement { len: 5, .. }");
    assert!(old.is_current(first.peek_opening));
    assert!(!old.is_current(None), "UI already hid or replaced the peek");
    assert!(
        !old.is_current(second.peek_opening),
        "the UI already reopened it"
    );

    shell.native(NativeEvent::DockPlaced(Some(rest)), now);
    assert!(
        !old.is_current(first.peek_opening),
        "the reducer retired the old opening"
    );
    let next = queued(&mut shell, second);
    assert!(next.is_current(second.peek_opening));
    assert!(matches!(shell.closed(), Some(Act::Quit)));
    assert!(
        !next.is_current(second.peek_opening),
        "quit was accepted before teardown"
    );
}

#[test]
fn an_erase_restart_revokes_queued_peek_speech_without_asking_the_link_to_quit() {
    let now = Instant::now();
    let link = LinkHandle::detached();
    let (mut shell, _) = placed(link.clone(), now);
    shell.apply(LinkEvent::Connected(session(1)));
    let (_, open) = peek_at(1.0);
    shell.native(NativeEvent::DockPlaced(Some(open)), now);
    let queued = shell
        .owed
        .drain(..)
        .find_map(|effect| match effect {
            Owed::Next(Next::Announce(said)) => Some(said),
            _ => None,
        })
        .expect("opening alert");
    assert!(queued.is_current(open.peek_opening));
    assert!(
        shell
            .apply(LinkEvent::State(LinkState::Restarting))
            .is_none()
    );
    assert!(!queued.is_current(open.peek_opening));
    assert!(
        shell
            .owed
            .iter()
            .any(|effect| matches!(effect, Owed::Act(Act::Restart)))
    );
    assert!(shell.closed().is_none());
    assert!(!link.is_quitting());
}

#[test]
fn nothing_is_announced_once_the_quit_begins() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    shell.apply(LinkEvent::Connected(session(1)));
    let open = Some(peek_at(1.0).1);
    shell.native(NativeEvent::DockPlaced(open), now);
    let queued = shell
        .owed
        .drain(..)
        .find_map(|effect| match effect {
            Owed::Next(Next::Announce(said)) => Some(said),
            _ => None,
        })
        .expect("opening alert");
    let (proved, _proof) = async_channel::bounded(1);
    shell.native(NativeEvent::QuitBegun(proved), now);
    assert!(!queued.is_current(open.and_then(|g| g.peek_opening)));
    shell.native(NativeEvent::DockPlaced(None), now);
    shell.native(NativeEvent::DockPlaced(open), now);
    assert_eq!(
        said(&mut shell).0,
        Vec::<String>::new(),
        "before native teardown"
    );

    let (told, settled) = async_channel::bounded(1);
    let retire = shell
        .native(NativeEvent::Quitting(told), now)
        .expect("the quit retires the binding at once");
    shell.native(NativeEvent::DockPlaced(open), now);
    assert_eq!(
        said(&mut shell).0,
        Vec::<String>::new(),
        "an opening placed while the binding retires"
    );
    assert!(shell.native(answered(&retire), now).is_none());
    assert!(settled.is_closed(), "retired");
    shell.native(NativeEvent::DockPlaced(open), now);
    assert_eq!(said(&mut shell).0, Vec::<String>::new(), "nor once retired");
}

#[test]
fn only_a_changed_drawable_backdrop_reaches_the_root_until_the_quit_begins() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    owed(&mut shell);
    for drawable in [
        Backdrop::Solid,
        Backdrop::Blurred,
        Backdrop::Blurred,
        Backdrop::Solid,
    ] {
        assert!(shell.native(NativeEvent::Drawable(drawable), now).is_none());
    }
    assert_eq!(owed(&mut shell), ["Blurred", "Solid"]);
    let (told, settled) = async_channel::bounded(1);
    let retire = shell
        .native(NativeEvent::Quitting(told), now)
        .expect("the quit retires the binding at once");
    owed(&mut shell);
    shell.native(NativeEvent::Drawable(Backdrop::Blurred), now);
    assert_eq!(
        owed(&mut shell),
        Vec::<String>::new(),
        "while the binding retires"
    );
    assert!(shell.native(answered(&retire), now).is_none());
    assert!(settled.is_closed(), "retired");
    shell.native(NativeEvent::Drawable(Backdrop::Blurred), now);
    assert_eq!(owed(&mut shell), Vec::<String>::new(), "nor once retired");
}

#[test]
fn no_drawable_backdrop_reaches_the_root_once_a_quit_is_accepted_before_it_retires() {
    let now = Instant::now();
    let (mut tray, _) = placed(LinkHandle::detached(), now);
    owed(&mut tray);
    assert!(pick(&mut tray, Pick::Quit, now).is_none());
    assert_eq!(owed(&mut tray), ["quit"]);
    tray.native(NativeEvent::Drawable(Backdrop::Blurred), now);
    assert_eq!(
        owed(&mut tray),
        Vec::<String>::new(),
        "after the tray's Quit"
    );

    let link = LinkHandle::detached();
    let (mut closed, _) = placed(link.clone(), now);
    owed(&mut closed);
    assert!(link.begin_quit(), "a close press marks Quit on the link");
    closed.native(NativeEvent::Drawable(Backdrop::Blurred), now);
    assert_eq!(
        owed(&mut closed),
        Vec::<String>::new(),
        "after a close press"
    );
}

fn pick(shell: &mut Shell, pick: Pick, now: Instant) -> Option<Post> {
    shell.native(NativeEvent::Picked(pick), now)
}

fn shown(shell: &mut Shell, id: u64, now: Instant) {
    let answer = NativeEvent::Offered { id, shown: true };
    assert!(shell.native(answer, now).is_none());
}

/// A placed shell whose failed link's Retry the tray shows.
fn waiting(now: Instant) -> (Shell, SurfaceId) {
    let (mut shell, surface) = placed(LinkHandle::detached(), now);
    assert!(shell.apply(failed()).is_none());
    shown(&mut shell, 1, now);
    assert_eq!(owed(&mut shell), ["offer 1", "waiting"]);
    (shell, surface)
}

#[test]
fn a_terminal_failure_without_a_usable_tray_still_quits() {
    let now = Instant::now();
    let mut unplaced = Shell::new(LinkHandle::detached());
    let bind = unplaced.start(WIRED, now).expect("wired");
    assert!(
        unplaced.native(answered(&bind), now).is_none(),
        "bound, never placed"
    );
    assert_eq!(
        name(unplaced.apply(failed()).as_ref()),
        "quit",
        "no tray to offer it"
    );
    assert_eq!(owed(&mut unplaced).len(), 0);

    let (mut shell, _) = placed(LinkHandle::detached(), now);
    assert!(shell.apply(failed()).is_none(), "no quit yet");
    assert_eq!(owed(&mut shell), ["offer 1"]);
    let refused = NativeEvent::Offered {
        id: 1,
        shown: false,
    };
    assert!(shell.native(refused, now).is_none());
    assert_eq!(owed(&mut shell), ["quit"], "the tray couldn't show it");

    let (mut shell, surface) = placed(LinkHandle::detached(), now);
    assert!(shell.apply(failed()).is_none());
    assert!(shell.native(NativeEvent::Destroyed(surface), now).is_none());
    assert_eq!(
        owed(&mut shell),
        ["offer 1", "quit"],
        "the dock went while asking"
    );

    let (mut shell, _) = placed(LinkHandle::detached(), now);
    assert!(shell.apply(failed()).is_none());
    assert!(shell.native(NativeEvent::TrayLost("lost"), now).is_none());
    assert_eq!(
        owed(&mut shell),
        ["offer 1", "note", "quit"],
        "the tray went while asking"
    );

    let (mut shell, surface) = placed(LinkHandle::detached(), now);
    assert!(shell.native(NativeEvent::Destroyed(surface), now).is_none());
    assert_eq!(
        name(shell.apply(failed()).as_ref()),
        "quit",
        "the dock went before the failure"
    );
    assert!(owed(&mut shell).is_empty(), "nothing is offered");
}

#[test]
fn a_confirmed_retry_waits_and_suspends_only_the_attempt_watch() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    assert!(shell.apply(failed()).is_none());
    assert_eq!(
        owed(&mut shell),
        ["offer 1"],
        "no wait before the tray answers"
    );
    shown(&mut shell, 2, now);
    assert!(
        owed(&mut shell).is_empty(),
        "another offer's answer does nothing"
    );
    shown(&mut shell, 1, now);
    assert_eq!(owed(&mut shell), ["waiting"]);
    shown(&mut shell, 1, now);
    assert!(owed(&mut shell).is_empty(), "once");
}

#[test]
fn a_duplicate_retry_pick_starts_one_attempt() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    assert!(pick(&mut shell, Pick::Retry(1), now).is_none());
    assert!(owed(&mut shell).is_empty(), "nothing is offered");
    assert!(shell.apply(failed()).is_none());
    assert!(pick(&mut shell, Pick::Retry(1), now).is_none());
    assert_eq!(owed(&mut shell), ["offer 1"], "asked, not shown");
    shown(&mut shell, 1, now);
    assert_eq!(owed(&mut shell), ["waiting"]);
    assert!(pick(&mut shell, Pick::Retry(1), now).is_none());
    assert_eq!(owed(&mut shell), ["retry", "reconnecting", "withdraw"]);
    assert!(pick(&mut shell, Pick::Retry(1), now).is_none());
    assert!(owed(&mut shell).is_empty(), "one attempt");
}

#[test]
fn retry_failure_eof_and_quit_settle() {
    let now = Instant::now();
    let (mut shell, _) = waiting(now);
    assert!(pick(&mut shell, Pick::Retry(1), now).is_none());
    assert_eq!(owed(&mut shell), ["retry", "reconnecting", "withdraw"]);
    assert!(shell.apply(failed()).is_none());
    assert_eq!(
        owed(&mut shell),
        ["offer 2"],
        "the next failure asks again, anew"
    );
    shown(&mut shell, 1, now);
    assert!(
        owed(&mut shell).is_empty(),
        "the old offer's late answer does nothing"
    );
    shown(&mut shell, 2, now);
    assert_eq!(owed(&mut shell), ["waiting"]);
    assert!(pick(&mut shell, Pick::Retry(1), now).is_none());
    assert!(
        owed(&mut shell).is_empty(),
        "a stale menu cannot consume the new offer"
    );
    assert!(pick(&mut shell, Pick::Quit, now).is_none());
    assert_eq!(owed(&mut shell), ["quit"]);
    assert!(pick(&mut shell, Pick::Retry(1), now).is_none());
    assert!(pick(&mut shell, Pick::Quit, now).is_none());
    assert!(pick(&mut shell, Pick::Position(DockPosition::TopLeft), now).is_none());
    shown(&mut shell, 2, now);
    assert!(owed(&mut shell).is_empty(), "nothing after the quit");
    assert!(shell.closed().is_none(), "one quit");

    let (mut shell, _) = waiting(now);
    let retire = shell.retire().expect("the link's end retires the binding");
    assert_eq!(retire.request.op, Op::Retire);
    assert_eq!(name(shell.closed().as_ref()), "quit");
}

#[test]
fn losing_the_tray_while_waiting_quits() {
    let now = Instant::now();
    let (mut shell, _) = waiting(now);
    assert!(shell.native(NativeEvent::TrayLost("lost"), now).is_none());
    assert_eq!(owed(&mut shell), ["note", "quit"]);

    let (mut shell, surface) = waiting(now);
    assert!(shell.native(NativeEvent::Destroyed(surface), now).is_none());
    assert_eq!(owed(&mut shell), ["quit"]);

    let (mut shell, _) = waiting(now);
    let place = pick(&mut shell, Pick::Position(DockPosition::TopLeft), now).expect("moved");
    let refused = place.request.answer(Outcome::Failed(Failure::Refused));
    assert!(shell.native(NativeEvent::Receipt(refused), now).is_none());
    assert_eq!(
        owed(&mut shell),
        ["quit"],
        "a refused dock can't hold the tray's proxy"
    );
}

#[test]
fn a_position_pick_saves_and_moves_and_a_refusal_puts_it_back() {
    let now = Instant::now();
    let (link, heard) = recording();
    let (mut shell, _) = placed(link, now);
    assert_eq!(
        name(shell.apply(LinkEvent::Connected(session(1))).as_ref()),
        "opened"
    );
    assert!(shell.apply(settings_at(1, DockPosition::Center)).is_none());
    assert!(owed(&mut shell).is_empty(), "already there");
    let place = pick(&mut shell, Pick::Position(DockPosition::TopLeft), now).expect("moved");
    assert_eq!(place.request.op, Op::Place(Position::TopLeft));
    assert_eq!(
        controls(&heard),
        [ControlToBrain::Settings(SettingsOp::SetDockPosition(
            DockPosition::TopLeft
        ))]
    );
    assert!(shell.native(answered(&place), now).is_none());
    assert!(shell.apply(settings_at(1, DockPosition::Center)).is_none());
    assert!(
        owed(&mut shell).is_empty(),
        "a snapshot before the save keeps the dock"
    );
    let refused = LinkEvent::Error {
        generation: 1,
        error: ErrorKey::SettingsRefused.into(),
    };
    assert!(shell.apply(refused).is_none());
    assert_eq!(
        owed(&mut shell),
        ["Place(Center)"],
        "the refused save goes back"
    );

    let (link, heard) = recording();
    let (mut shell, _) = placed(link, now);
    let place = pick(&mut shell, Pick::Position(DockPosition::BottomRight), now).expect("moved");
    assert_eq!(place.request.op, Op::Place(Position::BottomRight));
    assert!(controls(&heard).is_empty(), "offline, nothing is sent");
    assert_eq!(
        name(shell.apply(LinkEvent::Connected(session(2))).as_ref()),
        "opened"
    );
    assert!(shell.apply(settings_at(2, DockPosition::Center)).is_none());
    assert_eq!(
        controls(&heard),
        [ControlToBrain::Settings(SettingsOp::SetDockPosition(
            DockPosition::BottomRight
        ))],
        "replayed once connected"
    );
    assert!(shell.apply(settings_at(2, DockPosition::Center)).is_none());
    assert!(controls(&heard).is_empty(), "once");
}

#[test]
fn a_preview_cannot_confirm_a_saved_place_and_a_stale_release_cannot_write() {
    let now = Instant::now();
    let (link, heard) = recording();
    let (mut shell, _) = placed(link, now);
    shell.apply(LinkEvent::Connected(session(1)));
    shell.apply(settings_at(1, DockPosition::Center));
    let origin = DockGeometry::new(
        Position::Center,
        [0, 0, 1440, 900],
        1.0,
        Some(Visibility::Rest),
    )
    .expect("desktop fits");
    shell.native(NativeEvent::DockPlaced(Some(origin)), now);
    shell.native(NativeEvent::Pointer(PeekEvent::HoverEntered), now);
    assert_eq!(owed(&mut shell), ["placed", "peek Some(Open)"]);
    let visual = DockGeometry::new(
        Position::BottomCenter,
        origin.area,
        origin.scale,
        Some(Visibility::Rest),
    )
    .expect("bottom fits");
    let preview = DockGeometry {
        position: origin.position,
        preview: Some(visual.position),
        ..visual
    };
    shell.placing.refreshed(Shown::Uncertain);
    keyed(&mut shell, 1, KeyEffect::Recognized(GestureId(9)));
    shell.native(NativeEvent::DockPlaced(Some(preview)), now);
    assert_eq!(shell.placing.shown(), Shown::Uncertain);
    assert_eq!(owed(&mut shell), ["placed", "peek Some(Rest)"]);
    shell.native(NativeEvent::Pointer(PeekEvent::HoverEntered), now);
    shell.native(NativeEvent::PeekClicked, now);
    shell.native(NativeEvent::Tick, now);
    assert!(
        owed(&mut shell).is_empty(),
        "a held shortcut or stale pointer cannot reopen a drag"
    );
    let drop_at = |position| NativeEvent::BarReleased {
        stamp: 1,
        from: Position::Center,
        position,
    };
    assert!(
        shell
            .native(drop_at(DockPosition::BottomCenter), now)
            .is_none()
    );
    assert_eq!(owed(&mut shell), ["settled bar 1"]);
    assert!(
        controls(&heard).is_empty(),
        "neither a move nor a stale release saves"
    );
    shell.native(NativeEvent::DockPlaced(Some(origin)), now);
    assert_eq!(
        owed(&mut shell),
        ["placed", "peek Some(Open)"],
        "the hold survived the drag"
    );
    keyed(&mut shell, 1, KeyEffect::Ended(GestureId(9)));
    assert_eq!(
        owed(&mut shell),
        ["peek Some(Rest)"],
        "the pre-drag hover did not survive"
    );
    assert!(
        shell.native(drop_at(DockPosition::Center), now).is_none(),
        "same anchor needs no replay move"
    );
    assert_eq!(owed(&mut shell), ["settled bar 1"]);
    let place = shell
        .native(drop_at(DockPosition::BottomCenter), now)
        .expect("changed drop moves");
    assert_eq!(place.request.op, Op::Place(Position::BottomCenter));
    assert!(
        shell.native(drop_at(DockPosition::TopRight), now).is_none(),
        "an older surface's release cannot replace the pending move"
    );
    assert_eq!(
        controls(&heard),
        [DockPosition::Center, DockPosition::BottomCenter]
            .map(|position| ControlToBrain::Settings(SettingsOp::SetDockPosition(position)))
    );
}

/// The typing panel's `events` in order, then what they owed the root.
fn typed(shell: &mut Shell, events: impl IntoIterator<Item = TypingEvent>) -> Vec<String> {
    for event in events {
        let next = shell.native(NativeEvent::Typing(event), Instant::now());
        assert!(next.is_none(), "the panel asks no request of the binding");
    }
    owed(shell)
}

/// The explicit request to type, then what it owed the root.
fn open(shell: &mut Shell) -> Vec<String> {
    assert!(
        shell
            .native(NativeEvent::OpenTyping, Instant::now())
            .is_none()
    );
    owed(shell)
}

/// Opening `opening` shown and activated, owing nothing.
fn active(shell: &mut Shell, opening: u64) {
    let events = [TypingEvent::Shown(opening), TypingEvent::Activated(opening)];
    assert_eq!(typed(shell, events).len(), 0);
}

#[test]
fn only_the_explicit_request_opens_the_panel() {
    let now = Instant::now();
    let mut unplaced = Shell::new(LinkHandle::detached());
    assert!(open(&mut unplaced).is_empty(), "no dock to open against");
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    let place = pick(&mut shell, Pick::Position(DockPosition::TopLeft), now).expect("moved");
    assert!(shell.native(answered(&place), now).is_none());
    assert!(shell.apply(LinkEvent::Connected(session(1))).is_some());
    assert!(shell.apply(settings_at(1, DockPosition::TopLeft)).is_none());
    assert!(
        shell
            .apply(LinkEvent::State(LinkState::Reconnecting))
            .is_some()
    );
    assert!(pick(&mut shell, Pick::Retry(1), now).is_none());
    assert!(owed(&mut shell).is_empty(), "nothing passive opens it");
    assert_eq!(open(&mut shell), ["Open { opening: 1, position: TopLeft }"]);
    assert!(open(&mut shell).is_empty(), "once until it closes");
}

#[test]
fn a_tray_open_requires_a_placed_dock_and_escape_never_restores_the_taskbar() {
    let now = Instant::now();
    let mut absent = Shell::new(LinkHandle::detached());
    absent.native(NativeEvent::TrayClicked, now);
    assert_eq!(owed(&mut absent).len(), 0);

    let (mut shell, _) = placed(LinkHandle::detached(), now);
    shell.native(NativeEvent::TrayOpen, now);
    assert_eq!(owed(&mut shell), ["Open { opening: 1, position: Center }"]);
    active(&mut shell, 1);
    shell.native(NativeEvent::TrayOpen, now);
    assert!(
        owed(&mut shell).is_empty(),
        "menu Open is not the icon toggle"
    );
    assert_eq!(
        typed(&mut shell, [TypingEvent::Dismissed(1)]),
        ["Hide { opening: 1, restore: false }"]
    );
}

#[test]
fn a_refused_opening_closes_and_the_next_gets_a_new_opening() {
    let (mut shell, _) = placed(LinkHandle::detached(), Instant::now());
    assert_eq!(open(&mut shell), ["Open { opening: 1, position: Center }"]);
    let refused = [TypingEvent::Shown(1), TypingEvent::Refused(1)];
    assert_eq!(
        typed(&mut shell, refused),
        ["Hide { opening: 1, restore: false }"]
    );
    assert_eq!(open(&mut shell), ["Open { opening: 2, position: Center }"]);
}

#[test]
fn only_a_dismissal_gives_the_foreground_back() {
    let (mut shell, _) = placed(LinkHandle::detached(), Instant::now());
    assert_eq!(open(&mut shell).len(), 1);
    active(&mut shell, 1);
    assert_eq!(
        typed(&mut shell, [TypingEvent::Deactivated(1, Front::Other)]),
        ["Hide { opening: 1, restore: false }"]
    );
    assert_eq!(open(&mut shell).len(), 1);
    active(&mut shell, 2);
    assert_eq!(
        typed(&mut shell, [TypingEvent::Dismissed(2)]),
        ["Hide { opening: 2, restore: true }"]
    );
}

#[test]
fn a_deactivation_before_the_activation_keeps_the_panel() {
    let (mut shell, _) = placed(LinkHandle::detached(), Instant::now());
    assert_eq!(open(&mut shell).len(), 1);
    let early = [
        TypingEvent::Shown(1),
        TypingEvent::Deactivated(1, Front::Other),
    ];
    assert_eq!(typed(&mut shell, early).len(), 0);
    assert_eq!(typed(&mut shell, [TypingEvent::Activated(1)]).len(), 0);
    assert_eq!(
        typed(&mut shell, [TypingEvent::Deactivated(1, Front::Ours)]).len(),
        0
    );
    assert_eq!(
        typed(&mut shell, [TypingEvent::Deactivated(1, Front::Other)]),
        ["Hide { opening: 1, restore: false }"]
    );
}

#[test]
fn leaving_active_chat_retargets_the_picture_directly_to_the_bar() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    let dock = DockGeometry::new(
        Position::Center,
        [0, 0, 1440, 900],
        1.0,
        Some(Visibility::Rest),
    )
    .expect("valid monitor");
    shell.native(NativeEvent::DockPlaced(Some(dock)), now);
    shell.native(NativeEvent::OpenTyping, now);
    shell.native(NativeEvent::Typing(TypingEvent::Shown(1)), now);
    shell.native(NativeEvent::Typing(TypingEvent::Activated(1)), now);
    let covered = DockGeometry {
        panel: Some(1),
        visibility: None,
        ..dock
    };
    shell.native(NativeEvent::DockPlaced(Some(covered)), now);
    shell.owed.clear();
    shell.native(
        NativeEvent::Typing(TypingEvent::Deactivated(1, Front::Other)),
        now,
    );
    let published: Vec<_> = shell
        .owed
        .iter()
        .filter_map(|owed| match owed {
            Owed::Next(Next::Present(want)) => Some((want.panel, want.peek)),
            _ => None,
        })
        .collect();
    assert_eq!(published, [(None, Some(Visibility::Rest))]);
}

#[test]
fn nothing_hides_the_panel_before_it_shows() {
    let (mut shell, _) = placed(LinkHandle::detached(), Instant::now());
    assert_eq!(open(&mut shell).len(), 1);
    let early = [
        TypingEvent::Dismissed(1),
        TypingEvent::Activated(1),
        TypingEvent::Deactivated(1, Front::Other),
    ];
    assert!(typed(&mut shell, early).is_empty(), "still asked");
    assert_eq!(
        typed(&mut shell, [TypingEvent::Refused(1)]),
        ["Hide { opening: 1, restore: false }"]
    );
    assert_eq!(open(&mut shell), ["Open { opening: 2, position: Center }"]);
}

#[test]
fn an_older_openings_report_changes_nothing() {
    let (mut shell, _) = placed(LinkHandle::detached(), Instant::now());
    assert_eq!(open(&mut shell).len(), 1);
    assert_eq!(
        typed(&mut shell, [TypingEvent::Refused(1)]),
        ["Hide { opening: 1, restore: false }"]
    );
    assert_eq!(open(&mut shell).len(), 1);
    let stale = [
        TypingEvent::Shown(1),
        TypingEvent::Activated(1),
        TypingEvent::Dismissed(1),
        TypingEvent::Refused(1),
    ];
    assert_eq!(typed(&mut shell, stale).len(), 0);
    active(&mut shell, 2);
    assert_eq!(
        typed(&mut shell, [TypingEvent::Deactivated(2, Front::Other)]),
        ["Hide { opening: 2, restore: false }"],
        "opening 2 stands"
    );
}

#[test]
fn an_older_openings_report_cannot_move_its_successor() {
    let (mut shell, _) = placed(LinkHandle::detached(), Instant::now());
    assert_eq!(open(&mut shell).len(), 1);
    assert_eq!(
        typed(&mut shell, [TypingEvent::Refused(1)]),
        ["Hide { opening: 1, restore: false }"]
    );
    assert_eq!(open(&mut shell).len(), 1);
    let asked = [TypingEvent::Shown(1), TypingEvent::Dismissed(2)];
    assert!(typed(&mut shell, asked).is_empty(), "still asked");
    let shown = [
        TypingEvent::Shown(2),
        TypingEvent::Activated(1),
        TypingEvent::Deactivated(2, Front::Other),
    ];
    assert!(typed(&mut shell, shown).is_empty(), "not activated");
    let active = [
        TypingEvent::Activated(2),
        TypingEvent::Deactivated(1, Front::Other),
        TypingEvent::Dismissed(1),
    ];
    assert!(typed(&mut shell, active).is_empty(), "still active");
    assert_eq!(
        typed(&mut shell, [TypingEvent::Dismissed(2)]),
        ["Hide { opening: 2, restore: true }"],
        "opening 2 stands"
    );
}

#[test]
fn the_quit_closes_the_panel_once_without_giving_the_foreground_back() {
    let now = Instant::now();
    let (mut asked, _) = placed(LinkHandle::detached(), now);
    assert_eq!(open(&mut asked).len(), 1);
    let (told, _settled) = async_channel::bounded(1);
    let retire = asked
        .native(NativeEvent::Quitting(told), now)
        .expect("the retire");
    assert_eq!(retire.request.op, Op::Retire);
    assert_eq!(owed(&mut asked), ["Hide { opening: 1, restore: false }"]);
    assert!(asked.close_panel().is_none(), "once");
    assert!(open(&mut asked).is_empty(), "nothing opens after the quit");

    let (mut shown, _) = placed(LinkHandle::detached(), now);
    assert_eq!(open(&mut shown).len(), 1);
    active(&mut shown, 1);
    let (told, _settled) = async_channel::bounded(1);
    assert!(shown.native(NativeEvent::Quitting(told), now).is_some());
    assert_eq!(owed(&mut shown), ["Hide { opening: 1, restore: false }"]);
    assert!(
        typed(&mut shown, [TypingEvent::Dismissed(1)]).is_empty(),
        "final"
    );
}

/// The dock's keys' `effect` from the dispatcher armed `stamp`th, which asks nothing of the binding.
fn keyed(shell: &mut Shell, stamp: u64, effect: KeyEffect) {
    let keys = NativeEvent::Keys { stamp, effect };
    assert!(shell.native(keys, Instant::now()).is_none());
}

#[test]
fn fullscreen_at_placement_keeps_the_bar_hidden_and_a_live_peek_closes() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    let hidden = DockGeometry::new(Position::Center, [0, 0, 800, 600], 1.0, None).expect("fits");
    let fullscreen = NativeEvent::Fullscreen(Primary::Fullscreen);
    shell.native(fullscreen, now);
    shell.native(NativeEvent::DockPlaced(Some(hidden)), now);
    assert_eq!(owed(&mut shell), ["placed"], "no initial bar reveal");

    keyed(&mut shell, 1, KeyEffect::OpenInput);
    keyed(&mut shell, 1, KeyEffect::Recognized(GestureId(7)));
    assert_eq!(shell.keys.current, Some(GestureId(7)));
    assert!(
        owed(&mut shell).is_empty(),
        "hold takes no surface, double tap is refused"
    );
    keyed(&mut shell, 1, KeyEffect::Ended(GestureId(7)));
    owed(&mut shell);

    shell.native(NativeEvent::Fullscreen(Primary::Clear), now);
    assert_eq!(owed(&mut shell), ["peek Some(Rest)"]);
    shell.native(
        NativeEvent::DockPlaced(Some(DockGeometry {
            visibility: Some(Visibility::Rest),
            ..hidden
        })),
        now,
    );
    shell.native(NativeEvent::Pointer(PeekEvent::HoverEntered), now);
    assert_eq!(owed(&mut shell), ["placed", "peek Some(Open)"]);

    shell.native(NativeEvent::Fullscreen(Primary::Fullscreen), now);
    assert_eq!(owed(&mut shell), ["peek None"]);

    shell.native(NativeEvent::Fullscreen(Primary::Unknown), now);
    assert_eq!(owed(&mut shell), ["peek Some(Rest)"], "unknown is clear");
    keyed(&mut shell, 1, KeyEffect::OpenInput);
    assert_eq!(
        owed(&mut shell),
        [
            "panel 1 mask Some(Rest)",
            "Open { opening: 1, position: Center }"
        ]
    );
    shell.native(NativeEvent::Fullscreen(Primary::Fullscreen), now);
    assert_eq!(
        owed(&mut shell),
        ["peek None", "Hide { opening: 1, restore: false }"]
    );
    shell.native(
        NativeEvent::DockPlaced(Some(DockGeometry {
            panel: Some(1),
            ..hidden
        })),
        now,
    );
    assert!(
        owed(&mut shell).is_empty(),
        "a late panel placement cannot paint over fullscreen"
    );
}

#[test]
fn passive_input_keeps_the_peek_but_only_an_explicit_request_opens_typing() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    let placed = DockGeometry::new(
        Position::TopCenter,
        [0, 0, 800, 600],
        1.0,
        Some(Visibility::Rest),
    );
    shell.native(NativeEvent::DockPlaced(placed), now);
    assert_eq!(owed(&mut shell), ["placed"]);
    shell.native(NativeEvent::PeekClicked, now);
    assert!(owed(&mut shell).is_empty(), "no card at rest");
    shell.native(NativeEvent::Pointer(PeekEvent::HoverEntered), now);
    assert_eq!(owed(&mut shell), ["peek Some(Open)"]);
    keyed(&mut shell, 1, KeyEffect::Recognized(GestureId(7)));
    shell.native(NativeEvent::Pointer(PeekEvent::HoverLeft), now);
    shell.native(NativeEvent::Tick, now + Duration::from_secs(1));
    assert!(
        owed(&mut shell).is_empty(),
        "a hold keeps the peek after hover expires"
    );
    shell.native(
        NativeEvent::Keys {
            stamp: 1,
            effect: KeyEffect::Ended(GestureId(7)),
        },
        now + Duration::from_secs(1),
    );
    assert_eq!(owed(&mut shell), ["peek Some(Rest)"]);
    let later = now + Duration::from_secs(2);
    shell.native(NativeEvent::Pointer(PeekEvent::HoverEntered), later);
    shell.native(NativeEvent::Pointer(PeekEvent::HoverLeft), later);
    assert_eq!(owed(&mut shell), ["peek Some(Open)", "wake"]);
    shell.native(NativeEvent::Tick, later + Duration::from_millis(259));
    assert_eq!(owed(&mut shell).len(), 0);
    shell.native(NativeEvent::Tick, later + Duration::from_millis(260));
    assert_eq!(owed(&mut shell), ["peek Some(Rest)"]);
    shell.native(
        NativeEvent::Pointer(PeekEvent::BarTapped),
        later + Duration::from_secs(1),
    );
    assert_eq!(owed(&mut shell), ["peek Some(Open)", "wake"]);
    shell.native(NativeEvent::PeekClicked, later + Duration::from_secs(1));
    assert!(owed(&mut shell).is_empty(), "a request is not an open mask");
    shell.native(
        NativeEvent::DockPlaced(placed.map(|g| DockGeometry {
            visibility: Some(Visibility::Open),
            ..g
        })),
        later + Duration::from_secs(1),
    );
    assert_eq!(owed(&mut shell), ["placed"]);
    shell.native(NativeEvent::PeekClicked, later + Duration::from_secs(1));
    assert_eq!(
        owed(&mut shell),
        [
            "panel 1 mask Some(Open)",
            "Open { opening: 1, position: TopCenter }"
        ]
    );
    assert_eq!(
        typed(&mut shell, [TypingEvent::Shown(1)]),
        ["panel 1 mask None"]
    );
    assert_eq!(
        typed(&mut shell, [TypingEvent::Dismissed(1)]),
        ["peek Some(Rest)", "Hide { opening: 1, restore: true }"]
    );
}

#[test]
fn an_accepted_failure_outlasts_the_leave_wake_without_restarting_on_replay() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    shell.apply(LinkEvent::Connected(session(1)));
    shell.apply(settings_at(1, DockPosition::Center));
    let origin = DockGeometry::new(
        Position::Center,
        [0, 0, 800, 600],
        1.,
        Some(Visibility::Rest),
    )
    .expect("fits");
    shell.native(NativeEvent::DockPlaced(Some(origin)), now);
    owed(&mut shell);
    shell.native(NativeEvent::Pointer(PeekEvent::HoverEntered), now);
    shell.native(NativeEvent::Pointer(PeekEvent::HoverLeft), now);
    assert_eq!(owed(&mut shell), ["peek Some(Open)", "wake"]);
    let failure = |generation| LinkEvent::RunState {
        generation,
        thread: ThreadId(1),
        run: RunId(3),
        phase: Phase::Failed,
        error: None,
        origin: None,
    };
    shell.apply(failure(2));
    assert_eq!(owed(&mut shell).len(), 0);
    shell.apply(failure(1));
    let Run::Failed(at) = shell.kumo.facts.run else {
        panic!("accepted failure")
    };
    let end = at + Duration::from_secs(6);
    assert_eq!(told(&mut shell).1, [end]);
    let preview = DockGeometry {
        preview: Some(Position::BottomCenter),
        ..origin
    };
    shell.native(
        NativeEvent::DockPlaced(Some(preview)),
        at + Duration::from_millis(100),
    );
    assert_eq!(owed(&mut shell), ["placed", "peek Some(Rest)"]);
    shell.native(
        NativeEvent::DockPlaced(Some(origin)),
        at + Duration::from_millis(200),
    );
    assert_eq!(
        owed(&mut shell),
        ["placed", "peek Some(Open)"],
        "the original deadline is still armed"
    );
    shell.native(NativeEvent::Tick, now + Duration::from_millis(260));
    shell.apply(failure(1));
    assert!(
        owed(&mut shell).is_empty(),
        "a stale wake or repeated failure cannot replace the deadline"
    );
    shell.native(NativeEvent::Tick, end);
    assert_eq!(owed(&mut shell), ["peek Some(Rest)"]);
}

#[test]
fn an_older_dispatchers_or_another_holds_end_leaves_the_current_hold() {
    let (mut shell, _) = placed(LinkHandle::detached(), Instant::now());
    let (first, second) = (GestureId(1), GestureId(2));
    keyed(&mut shell, 1, KeyEffect::Recognized(first));
    keyed(&mut shell, 2, KeyEffect::Recognized(second));
    keyed(&mut shell, 1, KeyEffect::Ended(second));
    keyed(&mut shell, 2, KeyEffect::Ended(first));
    assert_eq!(shell.keys.current, Some(second));
    keyed(&mut shell, 2, KeyEffect::Ended(second));
    assert_eq!(shell.keys.current, None);
    assert!(owed(&mut shell).is_empty(), "a hold asks nothing");
}

#[test]
fn keys_that_failed_or_arent_wired_open_nothing_for_good() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    assert!(shell.native(NativeEvent::KeysLost, now).is_none());
    keyed(&mut shell, 2, KeyEffect::OpenInput);
    assert!(owed(&mut shell).is_empty(), "not even a newer dispatcher's");
    let mut unwired = Shell::new(LinkHandle::detached());
    let bind = unwired.start(Report::wired(&[Role::Surfaces]), now);
    assert!(
        unwired
            .native(answered(&bind.expect("bound")), now)
            .is_none()
    );
    let place = unwired.settings(Position::Center, now).expect("asked");
    assert!(unwired.native(answered(&place), now).is_none());
    keyed(&mut unwired, 1, KeyEffect::OpenInput);
    assert!(owed(&mut unwired).is_empty(), "no backend");
}

// 6.7's reopen, owed to the first repeatable opener.
#[test]
fn a_double_tap_opens_the_panel_again_once_it_was_dismissed() {
    let (mut shell, _) = placed(LinkHandle::detached(), Instant::now());
    keyed(&mut shell, 1, KeyEffect::OpenInput);
    assert_eq!(owed(&mut shell), ["Open { opening: 1, position: Center }"]);
    active(&mut shell, 1);
    keyed(&mut shell, 1, KeyEffect::OpenInput);
    assert!(owed(&mut shell).is_empty(), "once until it closes");
    assert_eq!(
        typed(&mut shell, [TypingEvent::Dismissed(1)]),
        ["Hide { opening: 1, restore: true }"]
    );
    keyed(&mut shell, 1, KeyEffect::OpenInput);
    assert_eq!(owed(&mut shell), ["Open { opening: 2, position: Center }"]);
}

#[test]
fn a_full_store_offers_retry_like_a_failure() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    let full = || LinkEvent::State(LinkState::StoreFull);
    assert!(shell.apply(full()).is_none(), "no quit yet");
    assert_eq!(owed(&mut shell), ["offer 1"]);

    let mut unplaced = Shell::new(LinkHandle::detached());
    assert_eq!(name(unplaced.apply(full()).as_ref()), "quit");
}

/// Kumo's facts and the wakes the events so far owed the root, in order.
fn told(shell: &mut Shell) -> (Vec<Told>, Vec<Instant>) {
    let (mut facts, mut wakes) = (Vec::new(), Vec::new());
    for owed in shell.owed.drain(..) {
        match owed {
            Owed::Next(Next::Kumo(told)) => facts.push(told),
            Owed::Next(Next::Wake(at)) => wakes.push(at),
            _ => {}
        }
    }
    (facts, wakes)
}

/// A task's run on the current pair, beside Kumo's chat on thread 1.
fn task_phase(phase: Phase) -> LinkEvent {
    LinkEvent::RunState {
        generation: 1,
        run: RunId(7),
        thread: ThreadId(2),
        phase,
        error: None,
        origin: None,
    }
}

#[test]
fn kumo_hears_each_change_of_the_link_and_of_a_task_once() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    assert_eq!(told(&mut shell).0, [], "unlinked, as the root starts");
    shell.apply(LinkEvent::Connected(session(1)));
    assert_eq!(told(&mut shell).0, [Told::only(Facts::READY)]);
    shell.apply(settings_at(1, DockPosition::Center));
    assert_eq!(told(&mut shell).0, [], "nothing Kumo shows changed");
    let working = Told::only(Facts {
        run: Run::Working,
        ..Facts::READY
    });
    shell.apply(task_phase(Phase::Thinking));
    shell.apply(task_phase(Phase::Answering));
    assert_eq!(told(&mut shell).0, [working], "one task, told once");
    shell.apply(task_phase(Phase::Interrupted));
    assert_eq!(told(&mut shell).0, [Told::only(Facts::READY)]);
    let down = Told::only(Facts {
        link: LinkState::Reconnecting,
        ..Facts::READY
    });
    shell.apply(LinkEvent::State(LinkState::Reconnecting));
    shell.apply(LinkEvent::State(LinkState::Reconnecting));
    assert_eq!(told(&mut shell).0, [down], "one reconnect, told once");
    shell.apply(LinkEvent::Connected(session(2)));
    assert_eq!(told(&mut shell).0, [Told::only(Facts::READY)]);
}

#[test]
fn a_standing_notice_is_told_once_with_nothing_after_it_and_no_wake() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    shell.apply(LinkEvent::Connected(session(1)));
    shell.apply(settings_at(1, DockPosition::Center));
    told(&mut shell);
    let wall = UNIX_EPOCH.elapsed().expect("after 1970").as_millis();
    let ms = i64::try_from(wall).expect("this century");
    let notice = || LinkEvent::TaskAttention {
        generation: 1,
        task: Some(Box::new(ThreadRow {
            id: ThreadId(2),
            title: "A task".into(),
            updated_ms: ms,
            kind: ThreadKind::Thread,
            choice: None,
            task: Some(TaskFact {
                latest_run: Some(TaskRun {
                    id: RunId(7),
                    outcome: TaskRunOutcome::Failed,
                }),
                last_activity_ms: ms,
                state: TaskState::NeedsYou,
            }),
        })),
        completed: None,
    };
    shell.apply(notice());
    let (facts, wakes) = told(&mut shell);
    assert!(
        matches!(
            facts[..],
            [Told {
                facts: Facts {
                    run: Run::NeedsYou(_),
                    link: LinkState::Connected,
                    ..
                },
                then: None,
            }]
        ),
        "the notice is told once, with nothing after it: {facts:?}"
    );
    assert!(wakes.is_empty(), "{wakes:?}");
    // Read again, it is the notice the root already shows.
    shell.apply(notice());
    assert_eq!(told(&mut shell), (vec![], vec![]));
}

#[test]
fn a_stopped_link_shows_one_failure_until_retry_begins() {
    let start = Instant::now();
    for stopped in [LinkState::Failed, LinkState::StoreFull] {
        let (mut shell, _) = placed(LinkHandle::detached(), start);
        shell.apply(LinkEvent::State(stopped));
        let (reports, _) = told(&mut shell);
        let [report] = reports.as_slice() else {
            panic!("a stopped link publishes one presentation");
        };
        assert_eq!(report.at(start).mood(start), Mood::Failed);
        assert!(report.then.is_none());
        shell.apply(LinkEvent::State(stopped));
        assert!(
            told(&mut shell).0.is_empty(),
            "a repeated failure does not restart the rain"
        );
        shell.apply(LinkEvent::State(LinkState::Reconnecting));
        assert_eq!(
            told(&mut shell).0,
            [Told::only(Facts {
                link: LinkState::Reconnecting,
                ..Facts::READY
            })]
        );
    }
}

#[test]
fn a_chat_failure_changes_kumos_state_without_opening_a_surface() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    shell.apply(LinkEvent::Connected(session(1)));
    shell.apply(settings_at(1, DockPosition::TopCenter));
    told(&mut shell);
    let failed = |generation| LinkEvent::RunState {
        generation,
        thread: ThreadId(1),
        run: RunId(2),
        phase: Phase::Failed,
        error: None,
        origin: None,
    };
    shell.apply(failed(2));
    assert!(shell.owed.is_empty());
    shell.apply(failed(1));
    assert!(matches!(
        shell.owed.as_slice(),
        [Owed::Next(Next::Kumo(Told {
            facts: Facts {
                run: Run::Failed(_),
                ..
            },
            then: None
        })), Owed::Next(Next::PeekCopy(lines))] if lines.destructive && lines.retry.is_none()
    ));
    shell.owed.clear();
    shell.apply(failed(1));
    assert!(shell.owed.is_empty());
}

#[test]
fn a_completion_s_hop_is_told_once_with_what_follows_it_and_the_pump_arms_no_wake() {
    let now = Instant::now();
    let (mut shell, _) = placed(LinkHandle::detached(), now);
    shell.apply(LinkEvent::Connected(session(1)));
    shell.apply(settings_at(1, DockPosition::Center));
    shell.apply(task_phase(Phase::Thinking));
    shell.apply(task_phase(Phase::Done));
    told(&mut shell);
    let wall = UNIX_EPOCH.elapsed().expect("after 1970").as_millis();
    let ms = i64::try_from(wall).expect("this century");
    let row = Box::new(ThreadRow {
        id: ThreadId(2),
        title: "A task".into(),
        updated_ms: ms,
        kind: ThreadKind::Thread,
        choice: None,
        task: Some(TaskFact {
            latest_run: Some(TaskRun {
                id: RunId(7),
                outcome: TaskRunOutcome::Done,
            }),
            last_activity_ms: ms,
            state: TaskState::Done,
        }),
    });
    shell.apply(LinkEvent::TaskAttention {
        generation: 1,
        task: Some(row.clone()),
        completed: Some(row),
    });
    let (facts, wakes) = told(&mut shell);
    let [
        Told {
            facts: Facts {
                run: Run::Done(started),
                ..
            },
            then,
        },
    ] = facts[..]
    else {
        panic!("the hop is told once: {facts:?}");
    };
    // The hop goes with what follows it and when, so the view keeps its end and the pump no wake.
    let end = started + Duration::from_millis(1500);
    assert_eq!((then, wakes), (Some((end, Facts::READY)), vec![]));
    // An event before the end changes nothing the root holds.
    shell.apply(settings_at(1, DockPosition::Center));
    assert_eq!(told(&mut shell), (vec![], vec![]));
    // Nor does one at the end: the root already shows what followed.
    assert!(shell.native(NativeEvent::Tick, end).is_none());
    assert_eq!(told(&mut shell), (vec![], vec![]));
    // A later change is told as ever.
    shell.apply(LinkEvent::State(LinkState::Reconnecting));
    let down = Told::only(Facts {
        link: LinkState::Reconnecting,
        ..Facts::READY
    });
    assert_eq!(told(&mut shell), (vec![down], vec![]));
}
