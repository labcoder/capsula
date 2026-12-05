use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use kumochi_protocol::frame::{self, Pipe};
use kumochi_protocol::message::{
    AudioSession, Category, ControlToBrain, ControlToShell, DataToBrain, EraseState, Incarnation,
    IssueSession, Remaining, ScreenChoice, ShellTuning, ThreadId,
};

use super::fixture::{PATIENCE, attended, attended_queued, connected, next, pair, patient};
use super::{LinkEvent, LinkHandle, LinkState, Refusal, Relaunch, start_scripted_with};
use crate::key_paste::KeyPaste;
use crate::platform::{Connection, HANDSHAKE_TIMEOUT, PipeClient};
use crate::runs::{EraseUpdate, Runs};

fn erase(request: u32) -> ControlToBrain {
    ControlToBrain::EraseProfile {
        request,
        remove_models: false,
    }
}

fn report(control: &crate::platform::PipeClient, request: Option<u32>, state: EraseState) {
    frame::write(
        &mut &*control,
        &ControlToShell::ProfileErase { request, state },
        Pipe::Control,
    )
    .expect("the brain reports the erase");
}

fn read(control: &crate::platform::PipeClient) -> ControlToBrain {
    frame::read(&mut &*control, Pipe::Control)
        .expect("a control frame")
        .expect("the pipe is open")
}

fn erased(event: LinkEvent) -> (u64, Option<u32>, EraseState) {
    match event {
        LinkEvent::ProfileErase {
            generation,
            request,
            state,
            ..
        } => (generation, request, state),
        other => panic!("an erase report, got {other:?}"),
    }
}

/// The link's word on whether an erase report's connection is maintenance's.
fn classified(event: &LinkEvent) -> bool {
    match event {
        LinkEvent::ProfileErase { maintenance, .. } => *maintenance,
        other => panic!("an erase report, got {other:?}"),
    }
}

#[test]
fn an_unanswered_erase_fences_every_write_and_a_restart_is_no_lost_brain() {
    let link = attended("erase-fence");
    let events = patient(link.events);
    let session = connected(next(&events));
    let generation = session.generation();
    let mut runs = Runs::default();
    runs.connected(generation);
    runs.settings(ThreadId(1));
    runs.profile_opened(generation);
    runs.confirm_erase(false, &KeyPaste::default(), |message| {
        link.handle.send_control(&session, message)
    })
    .unwrap();
    assert_eq!(read(&link.control), erase(1));
    let turn = DataToBrain::TextSubmit {
        turn: 1,
        screen: ScreenChoice::None,
        thread: Some(ThreadId(1)),
        text: "after the erase".into(),
    };
    assert!(!link.handle.send_data(&session, turn));
    assert!(!link.handle.send_control(&session, ControlToBrain::Pong));
    assert!(!link.handle.send_deletes(&session));

    report(&link.control, None, EraseState::TooOld);
    assert_eq!(
        erased(next(&events)),
        (generation, None, EraseState::TooOld)
    );
    assert!(
        !link.handle.send_control(&session, ControlToBrain::Pong),
        "an unasked refusal doesn't let the erase go"
    );

    report(&link.control, Some(1), EraseState::Busy);
    let event = next(&events);
    assert!(!event.stale(Some(generation)));
    assert!(event.stale(Some(generation + 1)));
    let (from, request, state) = erased(event);
    assert_eq!(
        (from, request, state),
        (generation, Some(1), EraseState::Busy)
    );
    assert_eq!(
        runs.profile_erased(from, request, state, false),
        Some(EraseUpdate::Busy)
    );
    assert!(link.handle.send_control(&session, ControlToBrain::Pong));
    assert_eq!(read(&link.control), ControlToBrain::Pong);

    drop(link.control);
    drop(link.data);
    link.link.join().expect("joined");
}

#[test]
fn only_the_answer_to_the_owed_request_lets_the_erase_go() {
    let link = attended("erase-request-id");
    let events = patient(link.events);
    let session = connected(next(&events));
    let generation = session.generation();
    assert!(link.handle.send_control(&session, erase(1)));
    assert_eq!(read(&link.control), erase(1));
    assert!(
        !link.handle.send_control(&session, erase(2)),
        "a second erase on the connection would be answered Busy whatever became of the first"
    );

    report(&link.control, Some(2), EraseState::Busy);
    assert_eq!(
        erased(next(&events)),
        (generation, Some(2), EraseState::Busy)
    );
    assert!(
        !link.handle.send_control(&session, ControlToBrain::Pong),
        "another request's answer leaves the erase owed"
    );

    report(&link.control, Some(1), EraseState::Failed);
    assert_eq!(
        erased(next(&events)),
        (generation, Some(1), EraseState::Failed)
    );
    assert!(link.handle.send_control(&session, ControlToBrain::Pong));
    assert_eq!(read(&link.control), ControlToBrain::Pong);

    drop(link.control);
    drop(link.data);
    link.link.join().expect("joined");
}

#[test]
fn a_maintenance_start_stays_connected_without_settings_and_takes_try_again() {
    let link = attended_queued("erase-maintenance");
    let events = patient(link.events);
    let session = connected(next(&events));
    let generation = session.generation();
    report(&link.control, None, EraseState::Erasing);
    let first = next(&events);
    assert!(
        classified(&first),
        "the first frame itself is maintenance's"
    );
    assert_eq!(erased(first), (generation, None, EraseState::Erasing));
    thread::sleep(HANDSHAKE_TIMEOUT + Duration::from_secs(1));
    assert!(
        session.open(),
        "no audio registration is owed past the startup deadline"
    );
    assert!(!link.handle.send_control(&session, ControlToBrain::Pong));

    let mut remaining = Remaining::default();
    remaining.add(Category::Logs);
    report(&link.control, None, EraseState::Incomplete { remaining });
    assert_eq!(
        erased(next(&events)),
        (generation, None, EraseState::Incomplete { remaining })
    );
    assert!(link.handle.send_control(&session, erase(1)));
    assert_eq!(read(&link.control), erase(1));
    report(&link.control, Some(1), EraseState::Incomplete { remaining });
    let retried = next(&events);
    assert!(classified(&retried), "a retry's answer stays maintenance's");
    assert_eq!(
        erased(retried),
        (generation, Some(1), EraseState::Incomplete { remaining })
    );
    assert!(
        link.handle.send_control(&session, erase(2)),
        "its own Incomplete takes the next Try again"
    );
    assert_eq!(read(&link.control), erase(2));
    let complete = EraseState::Complete {
        remote_confirmed: true,
        others: 0,
    };
    report(&link.control, Some(2), complete);
    assert_eq!(erased(next(&events)), (generation, Some(2), complete));
    drop(link.control);
    drop(link.data);
    assert!(
        !link.link.join().expect("joined"),
        "Complete ends the maintenance connection on purpose"
    );
}

/// A link whose every attempt hands the test a new brain's control and data pipes.
fn scripted(
    label: &'static str,
    audio: AudioSession,
    relaunch: Relaunch,
) -> (
    LinkHandle,
    mpsc::Receiver<LinkEvent>,
    mpsc::Receiver<(PipeClient, PipeClient)>,
) {
    let (events, states) = async_channel::unbounded();
    let (brains, ends) = mpsc::channel();
    let mut attempt = 0_u64;
    let link = start_scripted_with(events, audio, relaunch, move |_, _, _| {
        attempt += 1;
        let (control, shell_control) = pair(&format!("{label}-{attempt}-control"));
        let (data, shell_data) = pair(&format!("{label}-{attempt}-data"));
        brains
            .send((control, data))
            .expect("the test takes each brain");
        Ok((
            Connection {
                control: Arc::new(shell_control),
                data: Arc::new(shell_data),
                issue_origin: IssueSession {
                    incarnation: Incarnation(attempt),
                    epoch: 1,
                },
                drawing_font_family: None,
                tuning: ShellTuning::default(),
            },
            None,
        ))
    });
    let states = patient(states);
    assert!(
        matches!(next(&states), LinkEvent::State(LinkState::Connecting)),
        "the link connects first"
    );
    (link, states, ends)
}

fn ended(states: &mpsc::Receiver<LinkEvent>) -> bool {
    matches!(
        states.recv_timeout(PATIENCE),
        Err(mpsc::RecvTimeoutError::Disconnected)
    )
}

#[test]
fn restarting_ends_the_link_for_a_fresh_shell_but_try_again_in_maintenance_does_not() {
    let (link, states, brains) =
        scripted("erase-restarting", AudioSession::Legacy, Relaunch::Ordinary);
    let (control, data) = brains.recv_timeout(PATIENCE).expect("an attempt");
    let maintenance = connected(next(&states));
    report(&control, None, EraseState::Erasing);
    assert_eq!(
        erased(next(&states)),
        (maintenance.generation(), None, EraseState::Erasing)
    );
    assert!(link.send_control(&maintenance, erase(1)));
    assert_eq!(read(&control), erase(1));
    drop((control, data));
    assert!(matches!(
        next(&states),
        LinkEvent::State(LinkState::Reconnecting)
    ));

    let (control, _data) = brains.recv_timeout(PATIENCE).expect("an attempt");
    let ordinary = connected(next(&states));
    assert!(link.send_control(&ordinary, erase(1)));
    assert_eq!(read(&control), erase(1));
    report(&control, Some(1), EraseState::Restarting);
    assert_eq!(
        erased(next(&states)),
        (ordinary.generation(), Some(1), EraseState::Restarting)
    );
    assert!(
        link.restarting(),
        "decided before the answer is heard, so a quit in between ends as the restart"
    );
    assert!(
        matches!(next(&states), LinkEvent::State(LinkState::Restarting)),
        "the link ends the connection without waiting for the brain to close it"
    );
    assert!(link.restarting());
    assert!(ended(&states), "a restarting link never reconnects");
}

#[test]
fn an_erase_s_connection_ending_unanswered_restarts_the_shell_but_not_after_busy() {
    let (link, states, brains) =
        scripted("erase-unanswered", AudioSession::Legacy, Relaunch::Ordinary);
    for state in [Some(EraseState::Busy), None] {
        let (control, data) = brains.recv_timeout(PATIENCE).expect("an attempt");
        let session = connected(next(&states));
        assert!(link.send_control(&session, erase(1)));
        assert_eq!(read(&control), erase(1));
        if let Some(state) = state {
            report(&control, Some(1), state);
            assert_eq!(
                erased(next(&states)),
                (session.generation(), Some(1), state)
            );
        }
        drop((control, data));
        let after = if state.is_some() {
            LinkState::Reconnecting
        } else {
            LinkState::Restarting
        };
        assert!(
            matches!(next(&states), LinkEvent::State(loss) if loss == after),
            "Busy makes the loss an ordinary one; unanswered, it restarts"
        );
    }
    assert!(link.restarting());
    assert!(ended(&states));
}

/// Only a status its brain sends unasked as the first frame makes a maintenance connection, so a
/// later one, or a request-bearing Erasing or Incomplete, the owed request's included, lets an
/// ordinary erase go nowhere.
#[test]
fn an_answer_with_a_retry_state_doesnt_make_an_ordinary_connection_maintenance() {
    let (link, states, brains) = scripted(
        "erase-not-maintenance",
        AudioSession::Legacy,
        Relaunch::Ordinary,
    );
    let (control, data) = brains.recv_timeout(PATIENCE).expect("an attempt");
    let session = connected(next(&states));
    frame::write(&mut &control, &ControlToShell::Ping, Pipe::Control).expect("an ordinary frame");
    assert_eq!(read(&control), ControlToBrain::Pong);
    assert!(link.send_control(&session, erase(1)));
    assert_eq!(read(&control), erase(1));
    let mut remaining = Remaining::default();
    remaining.add(Category::Logs);
    for (request, state) in [
        (None, EraseState::Erasing),
        (None, EraseState::Incomplete { remaining }),
        (Some(2), EraseState::Incomplete { remaining }),
        (Some(1), EraseState::Erasing),
        (Some(1), EraseState::Incomplete { remaining }),
    ] {
        report(&control, request, state);
        let event = next(&states);
        assert!(
            !classified(&event),
            "{state:?} for {request:?} is no maintenance"
        );
        assert_eq!(erased(event), (session.generation(), request, state));
        assert!(
            !link.send_control(&session, ControlToBrain::Pong),
            "{state:?} for {request:?} leaves the erase owed"
        );
    }
    drop((control, data));
    assert!(
        matches!(next(&states), LinkEvent::State(LinkState::Restarting)),
        "the old shell never reconnects with its state"
    );
    assert!(link.restarting());
    assert!(ended(&states));
}

#[test]
fn a_link_that_never_relaunches_ends_lost_instead_of_restarting() {
    let (link, states, brains) = scripted("erase-never", AudioSession::Legacy, Relaunch::Never);
    let (control, data) = brains.recv_timeout(PATIENCE).expect("an attempt");
    let session = connected(next(&states));
    assert!(link.send_control(&session, erase(1)));
    assert_eq!(read(&control), erase(1));
    drop((control, data));
    assert!(matches!(next(&states), LinkEvent::State(LinkState::Failed)));
    assert_eq!(link.refusal(), Some(Refusal::Lost));
    assert!(!link.restarting());

    let (link, states, brains) = scripted(
        "erase-never-answered",
        AudioSession::Legacy,
        Relaunch::Never,
    );
    let (control, _data) = brains.recv_timeout(PATIENCE).expect("an attempt");
    let session = connected(next(&states));
    assert!(link.send_control(&session, erase(1)));
    assert_eq!(read(&control), erase(1));
    report(&control, Some(1), EraseState::Restarting);
    assert_eq!(
        erased(next(&states)),
        (session.generation(), Some(1), EraseState::Restarting)
    );
    assert!(
        !link.restarting(),
        "an answered Restarting doesn't restart a link that never relaunches"
    );
    assert!(matches!(next(&states), LinkEvent::State(LinkState::Failed)));
    assert_eq!(link.refusal(), Some(Refusal::Lost));
    assert!(!link.restarting());
}

#[cfg(debug_assertions)]
#[test]
fn a_talk_back_answer_after_an_erase_restarts_instead_of_reconnecting() {
    use kumochi_protocol::message::{Narration, SettingsOp, SettingsView};

    use super::fixture::{acknowledge_queued, queued_registration_as, settings_view, text_ready};

    let (link, states, brains) = scripted(
        "erase-talk-back",
        AudioSession::QueuedRequired,
        Relaunch::Ordinary,
    );
    let (control, _data) = brains.recv_timeout(PATIENCE).expect("an attempt");
    let session = connected(next(&states));
    let output = queued_registration_as(&control, Narration::Plain);
    acknowledge_queued(&control, output);
    assert!(
        matches!(next(&states), LinkEvent::Settings { .. }),
        "the registering settings reach the UI"
    );
    text_ready(&states);
    assert_eq!(link.send_talk_back(&session, false), Ok(()));
    assert_eq!(
        read(&control),
        ControlToBrain::Settings(SettingsOp::SetTalkBack(false))
    );
    assert!(link.send_control(&session, erase(1)));
    assert_eq!(read(&control), erase(1));
    frame::write(
        &mut &control,
        &ControlToShell::Settings {
            view: SettingsView {
                talk_back: false,
                ..settings_view()
            },
            answer: true,
        },
        Pipe::Control,
    )
    .expect("the brain answers the Talk Back change");
    assert!(
        matches!(next(&states), LinkEvent::State(LinkState::Restarting)),
        "the unanswered erase outranks the Talk Back reconnect"
    );
    assert!(link.restarting());
    assert!(
        ended(&states),
        "the old shell never reconnects with its state"
    );
}

#[cfg(debug_assertions)]
#[test]
fn an_owed_erase_holds_a_queued_talk_back_change() {
    use kumochi_protocol::message::{Narration, SettingsOp};

    use super::fixture::{acknowledge_queued, queued_registration_as, text_ready};
    use super::output::Denied;

    let (link, states, brains) = scripted(
        "erase-holds-talk-back",
        AudioSession::QueuedRequired,
        Relaunch::Ordinary,
    );
    let (control, _data) = brains.recv_timeout(PATIENCE).expect("an attempt");
    let session = connected(next(&states));
    let output = queued_registration_as(&control, Narration::Plain);
    acknowledge_queued(&control, output);
    assert!(
        matches!(next(&states), LinkEvent::Settings { .. }),
        "the registering settings reach the UI"
    );
    text_ready(&states);
    assert!(link.send_control(&session, erase(1)));
    assert_eq!(read(&control), erase(1));
    assert_eq!(link.send_talk_back(&session, false), Err(Denied::Stale));

    report(&control, Some(1), EraseState::Busy);
    assert_eq!(
        erased(next(&states)),
        (session.generation(), Some(1), EraseState::Busy)
    );
    assert_eq!(link.send_talk_back(&session, false), Ok(()));
    assert_eq!(
        read(&control),
        ControlToBrain::Settings(SettingsOp::SetTalkBack(false)),
        "nothing was queued while the erase was owed"
    );
}
