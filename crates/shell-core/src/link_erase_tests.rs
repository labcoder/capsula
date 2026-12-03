use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use kumochi_protocol::frame::{self, Pipe};
use kumochi_protocol::message::{
    AudioSession, Category, ControlToBrain, ControlToShell, DataToBrain, EraseState, Incarnation,
    IssueSession, Remaining, ScreenChoice, ShellTuning, ThreadId,
};

use super::fixture::{PATIENCE, attended, attended_queued, connected, next, pair, patient};
use super::{LinkEvent, LinkState, start_scripted};
use crate::key_paste::KeyPaste;
use crate::platform::{Connection, HANDSHAKE_TIMEOUT};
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

    assert!(link.handle.send_control(&session, erase(2)));
    assert_eq!(read(&link.control), erase(2));
    report(&link.control, Some(2), EraseState::Restarting);
    assert_eq!(
        erased(next(&events)),
        (generation, Some(2), EraseState::Restarting)
    );
    assert!(!link.handle.send_control(&session, ControlToBrain::Pong));
    drop(link.control);
    drop(link.data);
    assert!(
        !link.link.join().expect("joined"),
        "the brain said it would end this connection"
    );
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

#[test]
fn the_erase_s_connection_ends_on_purpose_and_its_reconnect_waits_longer() {
    let (events, states) = async_channel::unbounded();
    let (brains, ends) = mpsc::channel();
    let mut attempt = 0_u64;
    let link = start_scripted(events, AudioSession::Legacy, move |_, _, by| {
        attempt += 1;
        let (control, shell_control) = pair(&format!("erase-budget-{attempt}-control"));
        let (data, shell_data) = pair(&format!("erase-budget-{attempt}-data"));
        brains
            .send((by.saturating_duration_since(Instant::now()), control, data))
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
    let brain = || ends.recv_timeout(PATIENCE).expect("an attempt");
    assert!(matches!(
        next(&states),
        LinkEvent::State(LinkState::Connecting)
    ));
    let (budget, control, data) = brain();
    assert!(budget <= Duration::from_secs(10));
    let first = connected(next(&states));
    link.delete(ThreadId(4));
    assert!(link.send_control(&first, erase(1)));
    assert_eq!(read(&control), erase(1));
    drop((control, data));
    assert!(
        matches!(next(&states), LinkEvent::State(LinkState::Reconnecting)),
        "the connection the erase was sent on ends on purpose, even with Restarting lost"
    );
    let (budget, control, data) = brain();
    assert!(
        budget > Duration::from_secs(50),
        "the reconnect waits for the brain's sign-outs and erase"
    );
    let second = connected(next(&states));
    assert!(!link.send_deletes(&second));
    assert!(!link.send_control(&second, ControlToBrain::Pong));
    let complete = EraseState::Complete {
        remote_confirmed: true,
    };
    report(&control, None, complete);
    assert_eq!(erased(next(&states)), (second.generation(), None, complete));
    link.forget_profile();
    assert!(link.send_deletes(&second));
    assert!(link.send_control(&second, ControlToBrain::Pong));
    assert_eq!(
        read(&control),
        ControlToBrain::Pong,
        "no delete for the old profile reaches the new one"
    );
    drop((control, data));
    assert!(
        matches!(next(&states), LinkEvent::State(LinkState::Reconnecting)),
        "the erase's loss wasn't counted, so this is the first"
    );
    let (budget, control, data) = brain();
    assert!(budget <= Duration::from_secs(10));
    let _third = connected(next(&states));
    drop((control, data));
    assert!(matches!(next(&states), LinkEvent::State(LinkState::Failed)));
    assert!(link.begin_quit());
    link.finish_quit();
}
