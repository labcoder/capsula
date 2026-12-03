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
        } => (generation, request, state),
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
        runs.profile_erased(from, request, state),
        Some(EraseUpdate::Busy)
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
    assert_eq!(
        erased(next(&events)),
        (generation, None, EraseState::Erasing)
    );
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
    let complete = EraseState::Complete {
        remote_confirmed: true,
    };
    report(&link.control, Some(1), complete);
    assert_eq!(erased(next(&events)), (generation, Some(1), complete));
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
    relaunch: Relaunch,
) -> (
    LinkHandle,
    mpsc::Receiver<LinkEvent>,
    mpsc::Receiver<(PipeClient, PipeClient)>,
) {
    let (events, states) = async_channel::unbounded();
    let (brains, ends) = mpsc::channel();
    let mut attempt = 0_u64;
    let link = start_scripted_with(events, AudioSession::Legacy, relaunch, move |_, _, _| {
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
    let (link, states, brains) = scripted("erase-restarting", Relaunch::Ordinary);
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
        matches!(next(&states), LinkEvent::State(LinkState::Restarting)),
        "the link ends the connection without waiting for the brain to close it"
    );
    assert!(link.restarting());
    assert!(ended(&states), "a restarting link never reconnects");
}

#[test]
fn an_erase_s_connection_ending_unanswered_restarts_the_shell_but_not_after_busy() {
    let (link, states, brains) = scripted("erase-unanswered", Relaunch::Ordinary);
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

#[test]
fn a_link_that_never_relaunches_ends_lost_instead_of_restarting() {
    let (link, states, brains) = scripted("erase-never", Relaunch::Never);
    let (control, data) = brains.recv_timeout(PATIENCE).expect("an attempt");
    let session = connected(next(&states));
    assert!(link.send_control(&session, erase(1)));
    assert_eq!(read(&control), erase(1));
    drop((control, data));
    assert!(matches!(next(&states), LinkEvent::State(LinkState::Failed)));
    assert_eq!(link.refusal(), Some(Refusal::Lost));
    assert!(!link.restarting());
}
