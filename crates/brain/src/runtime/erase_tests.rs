//! Delete everything's live phase: one request per connection, Failed outside the folders a start
//! erases, `TooOld` for a v5 profile, Busy while a key paste is under way, the store's refusal letting the fence go, local
//! writes going on while it holds, the marker made before Restarting and one that may be made
//! answering Restarting too, serving ending either way and for good, the remote sign-outs
//! recorded only when they're confirmed, and a finished erase's report.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use kumochi_protocol::message::{
    AccountView, ConnectionOp, ControlToBrain, ControlToShell, EraseState, KeyStageId,
    KeyStagePlan, SettingsOp,
};
use tokio::time::{Instant, timeout};

use super::{PATIENCE, duplex, patient_brain};
use crate::connections::account::Opened;
use crate::connections::http_client::HttpError;
use crate::connections::vault::fake::FakeStore;
use crate::coordinator::{Effect, EraseKey, Input, StoreOp};
use crate::erase::Models;
use crate::runtime::{Brain, Ended};
use crate::tap::Tap;
use crate::test_support::Scratch;

fn erase(request: u32, models: Models) -> ControlToBrain {
    ControlToBrain::EraseProfile {
        request,
        remove_models: models == Models::Remove,
    }
}

/// What a test does just before a request is sent.
type Before = Option<Box<dyn FnOnce()>>;

fn answered(request: u32, state: EraseState) -> ControlToShell {
    ControlToShell::ProfileErase {
        request: Some(request),
        state,
    }
}

fn turn() -> Input {
    Input::Turn {
        turn: 1,
        thread: None,
        text: "after".into(),
    }
}

fn refused() -> Vec<Effect> {
    vec![Effect::Control(ControlToShell::TurnRefused {
        turn: 1,
        thread: None,
    })]
}

/// A brain whose profile's folders are taken as the ones a start erases, with a custody-bound
/// authority.
fn erasable(scratch: &Scratch) -> Brain {
    let mut brain = patient_brain(scratch, "");
    brain.erase.roots_fit = true;
    brain.account.assume_custody();
    brain
}

/// The erase a fresh profile owes, read the way the next start reads it.
fn owed(local: &Path) -> Option<Models> {
    crate::erase::owed(local)
        .expect("a readable marker")
        .map(|owed| owed.models)
}

/// Sends each of `sends` once the previous one is answered, checking the profile's marker as
/// each answer is read; the answers, what was owed at each, and how serving ended.
async fn serve(
    brain: &mut Brain,
    local: &Path,
    sends: Vec<(ControlToBrain, Before)>,
) -> (Vec<(ControlToShell, Option<Models>)>, Ended) {
    let ((control, data), mut shell) = duplex();
    let mut tap = Tap::from_env();
    // The shell hangs up once it has its answers.
    let client = async move {
        assert_eq!(shell.scenes().await, []);
        let mut answers = Vec::new();
        for (message, before) in sends {
            if let Some(before) = before {
                before();
            }
            shell.send(&message).await;
            loop {
                match shell.control().await {
                    Some(answer @ ControlToShell::ProfileErase { .. }) => {
                        answers.push((
                            answer,
                            crate::erase::owed(local)
                                .ok()
                                .flatten()
                                .map(|owed| owed.models),
                        ));
                        break;
                    }
                    Some(_) => {}
                    None => panic!("serving ended before the answer"),
                }
            }
        }
        answers
    };
    let served = async { tokio::join!(brain.serve(control, data, &mut tap), client) };
    let (ended, answers) = timeout(PATIENCE * 2, served).await.expect("in time");
    (answers, ended)
}

#[cfg(windows)]
#[tokio::test]
async fn a_recorded_erase_answers_restarting_after_its_marker_and_stops_serving() {
    let scratch = Scratch::trusted("erase-recorded");
    let local = scratch.dir().to_owned();
    let mut brain = erasable(&scratch);
    let (answers, ended) = serve(&mut brain, &local, vec![(erase(7, Models::Remove), None)]).await;
    assert_eq!(
        answers,
        [(answered(7, EraseState::Restarting), Some(Models::Remove))]
    );
    let Ended::Quit { deadline } = ended else {
        panic!("serving ended as {ended:?}, not through Quit");
    };
    assert_eq!(
        brain.handle(turn()),
        Some(refused()),
        "nothing reopens it for work"
    );
    brain.quit(deadline).await;
    assert_eq!(owed(&local), Some(Models::Remove));
    assert!(
        !crate::erase::remote_confirmed(&local),
        "with no Claude Code lane to sign out with, a sign-in may be left"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn a_marker_that_may_be_made_answers_restarting_keeps_the_fence_and_stops_serving() {
    let scratch = Scratch::trusted("erase-marker-fails");
    let local = scratch.dir().to_owned();
    let mut brain = erasable(&scratch);
    // Something that isn't a marker at its name: the write is refused.
    std::fs::create_dir(local.join("erase-keep-models.pending")).expect("a folder at its name");
    let ((control, data), mut shell) = duplex();
    let mut tap = Tap::from_env();
    let client = async {
        assert_eq!(shell.scenes().await, []);
        shell.send(&erase(3, Models::Keep)).await;
        let mut answers = Vec::new();
        while let Some(frame) = shell.control().await {
            if let ControlToShell::ProfileErase { .. } = frame {
                answers.push(frame);
            }
        }
        answers
    };
    let served = async { tokio::join!(brain.serve(control, data, &mut tap), client) };
    let (ended, answers) = timeout(PATIENCE * 2, served).await.expect("in time");
    assert_eq!(answers, [answered(3, EraseState::Restarting)]);
    let Ended::Quit { deadline } = ended else {
        panic!("serving ended as {ended:?}, not through Quit");
    };
    assert_eq!(brain.handle(turn()), Some(refused()), "the fence stays");
    brain.quit(deadline).await;
    assert!(
        !crate::erase::remote_confirmed(&local),
        "nothing signed out"
    );
}

/// Fences an erase on `brain` and returns the key the store would admit.
fn fenced(brain: &mut Brain, request: u32) -> EraseKey {
    match brain.erase_profile(request, Models::Keep).as_slice() {
        [Effect::Store(StoreOp::EraseAdmits { key })] => *key,
        other => panic!("the erase is fenced and sent to the store, not {other:?}"),
    }
}

/// A marker that failed answers Failed and lets the fence go only when none is read back; one
/// written despite the failure keeps the fence and ends serving with Restarting.
#[cfg(windows)]
#[tokio::test]
async fn a_failed_marker_is_failed_only_when_none_was_written() {
    use crate::platform::Untrusted;

    let scratch = Scratch::trusted("erase-marker-unwritten");
    let mut brain = erasable(&scratch);
    let key = fenced(&mut brain, 4);
    assert_eq!(
        brain.record_erase_by(key, |_, _| Err(Untrusted::Io)),
        [Effect::Control(answered(4, EraseState::Failed))]
    );
    assert!(!brain.erase_fenced(), "the fence goes");
    assert!(brain.erase_ended().is_none(), "serving goes on");
    assert_eq!(owed(scratch.dir()), None);

    let scratch = Scratch::trusted("erase-marker-written");
    let mut brain = erasable(&scratch);
    let key = fenced(&mut brain, 5);
    assert_eq!(
        brain.record_erase_by(key, |local, models| {
            crate::erase::mark(local, models).expect("the marker is made");
            Err(Untrusted::Io)
        }),
        [Effect::Control(answered(5, EraseState::Restarting))]
    );
    assert!(brain.erase_fenced(), "the fence stays");
    let deadline = brain.erase_ended().expect("serving ends");
    assert_eq!(owed(scratch.dir()), Some(Models::Keep));
    brain.quit(deadline).await;
}

#[cfg(windows)]
#[tokio::test]
async fn a_store_refusal_lets_the_fence_go_and_uses_up_the_connections_request() {
    let scratch = Scratch::trusted("erase-store-refuses");
    let local = scratch.dir().to_owned();
    let mut brain = erasable(&scratch);
    let db = scratch.db();
    let raw = rusqlite::Connection::open(&db).expect("raw open");
    raw.busy_timeout(PATIENCE).expect("busy timeout");
    // An active run the coordinator never saw, as only the store can tell.
    raw.execute(
        "INSERT INTO runs (id, thread, state, started_ms) VALUES (99, 1, 'active', 1)",
        [],
    )
    .expect("an active run");
    let settle = move || {
        raw.execute(
            "UPDATE runs SET state = 'done', ended_ms = 2 WHERE id = 99",
            [],
        )
        .expect("the run ends");
    };
    let (answers, ended) = serve(
        &mut brain,
        &local,
        vec![
            (erase(1, Models::Keep), None),
            (erase(2, Models::Keep), Some(Box::new(settle))),
        ],
    )
    .await;
    assert_eq!(
        answers,
        [
            (answered(1, EraseState::Busy), None),
            (answered(2, EraseState::Busy), None),
        ],
        "the second request on one connection is refused, though nothing owns the profile now"
    );
    assert_eq!(ended, Ended::Lost);
    let (answers, ended) = serve(&mut brain, &local, vec![(erase(1, Models::Keep), None)]).await;
    assert_eq!(
        answers,
        [(answered(1, EraseState::Restarting), Some(Models::Keep))],
        "the next connection's request is its own"
    );
    let Ended::Quit { deadline } = ended else {
        panic!("serving ended as {ended:?}, not through Quit");
    };
    brain.quit(deadline).await;
}

#[cfg(windows)]
#[tokio::test]
async fn an_unadopted_key_paste_keeps_an_erase_busy() {
    let scratch = Scratch::new("erase-paste-busy");
    let mut brain = erasable(&scratch);
    super::admit_staging_fixture(&mut brain);
    let (sender, _queued) = std::sync::mpsc::channel();
    // Kept, so the credential thread and its vault's custody outlive the stand-in queue.
    let original = brain.account.jobs.replace(sender);
    brain.account.connections.stage_session(Some(brain.epoch));
    let busy = vec![Effect::Control(answered(4, EraseState::Busy))];
    brain.account.stage_op(
        brain.epoch,
        ConnectionOp::BeginAnthropicKeyStage {
            request: 7,
            len: 16,
        },
    );
    assert_eq!(
        brain.erase_profile(4, Models::Keep),
        busy,
        "a plan being made"
    );
    brain.erase.asked = None;
    let plan = KeyStagePlan {
        id: KeyStageId([1; 16]),
        len: 16,
    };
    brain
        .account
        .connection_event(super::super::connections::ConnectionEvent::StagePlan {
            epoch: brain.epoch,
            request: 7,
            result: Ok((0, plan)),
        });
    assert_eq!(
        brain.erase_profile(4, Models::Keep),
        busy,
        "a plan waiting for the shell's write"
    );
    assert_eq!(brain.coordinator.erasing(), None);
    brain.erase.asked = None;
    brain.account.connections.stage_session(Some(brain.epoch));
    let key = EraseKey {
        epoch: brain.epoch,
        request: 4,
        models: Models::Keep,
    };
    assert_eq!(
        brain.erase_profile(4, Models::Keep),
        [Effect::Store(StoreOp::EraseAdmits { key })]
    );
    brain.account.jobs = original;
    brain.close().await;
}

/// Credential-issuing work out keeps an erase Busy and fences nothing; once it's fenced, the
/// gate lets none start.
#[cfg(windows)]
#[tokio::test]
async fn credential_issuing_work_out_keeps_an_erase_busy() {
    let scratch = Scratch::new("erase-issuing-busy");
    let mut brain = erasable(&scratch);
    let permit = brain.account.gate().permit().expect("unfenced");
    assert_eq!(
        brain.erase_profile(4, Models::Keep),
        [Effect::Control(answered(4, EraseState::Busy))]
    );
    assert_eq!(brain.coordinator.erasing(), None);
    brain.erase.asked = None;
    drop(permit);
    let key = EraseKey {
        epoch: brain.epoch,
        request: 4,
        models: Models::Keep,
    };
    assert_eq!(
        brain.erase_profile(4, Models::Keep),
        [Effect::Store(StoreOp::EraseAdmits { key })]
    );
    assert!(brain.account.gate().permit().is_none());
    brain.close().await;
}

/// Accepts an erase with no shell, as a shell's request and the store's answer would.
async fn accept(brain: &mut Brain) {
    let effects = brain.erase_profile(2, Models::Keep);
    brain.apply(effects, None).expect("no shell to fill");
    timeout(PATIENCE, async {
        loop {
            let input = brain.inputs.recv().await.expect("the store answers");
            let checked = matches!(input, Input::EraseChecked { .. });
            brain.offline(input);
            if checked {
                return;
            }
        }
    })
    .await
    .expect("checked in time");
}

#[cfg(windows)]
#[tokio::test]
async fn an_offline_chatgpt_revoke_still_exits_and_leaves_the_sign_out_unconfirmed() {
    let scratch = Scratch::trusted("erase-offline-revoke");
    let local = scratch.dir().to_owned();
    let store = FakeStore::default();
    let offline: super::super::account::HttpFactory = Arc::new(|| Err(HttpError::Configuration));
    let accounts = super::accounts::seeded_on(&scratch, &store, offline, 4_000_000_000);
    let mut brain = crate::test_support::brain_with(&scratch, "", accounts);
    brain.erase.roots_fit = true;
    brain.account.assume_custody();
    assert!(matches!(brain.account.view(), AccountView::SignedIn { .. }));
    accept(&mut brain).await;
    assert_eq!(owed(&local), Some(Models::Keep));
    let quitting = Instant::now();
    brain.quit(quitting + PATIENCE).await;
    assert!(
        quitting.elapsed() < Duration::from_secs(15),
        "the sign-out settled before its cap"
    );
    assert!(!crate::erase::remote_confirmed(&local));
}

#[cfg(windows)]
#[tokio::test]
async fn a_signed_in_v5_profile_is_too_old_before_anything_is_signed_out_or_deleted() {
    let scratch = Scratch::trusted("erase-v5");
    let local = scratch.dir().to_owned();
    let store = FakeStore::default();
    let offline: super::super::account::HttpFactory = Arc::new(|| Err(HttpError::Configuration));
    let accounts = super::accounts::seeded_on(&scratch, &store, offline, 4_000_000_000);
    let mut brain = crate::test_support::brain_with(&scratch, "", accounts);
    brain.erase.roots_fit = true;
    assert_eq!(
        brain.account.opened(),
        Opened::V5,
        "a copy of this folder would hold the same rows"
    );
    assert!(matches!(brain.account.view(), AccountView::SignedIn { .. }));
    let names = store.names();

    assert_eq!(
        brain.erase_profile(1, Models::Keep),
        [Effect::Control(answered(1, EraseState::TooOld))]
    );
    assert_eq!(brain.coordinator.erasing(), None);
    assert_eq!(owed(&local), None);
    assert!(matches!(brain.account.view(), AccountView::SignedIn { .. }));
    assert_eq!(store.names(), names, "the shared sign-in is untouched");
    brain.close().await;
}

#[cfg(windows)]
#[tokio::test]
async fn a_request_outside_the_folders_a_start_erases_fails_and_fences_nothing() {
    let scratch = Scratch::trusted("erase-roots");
    let local = scratch.dir().to_owned();
    let mut brain = patient_brain(&scratch, "");
    brain.account.assume_custody();
    assert!(
        !brain.erase.roots_fit,
        "Claude Code's base is never a scratch folder"
    );
    assert_eq!(
        brain.erase_profile(1, Models::Keep),
        [Effect::Control(answered(1, EraseState::Failed))]
    );
    assert_eq!(brain.coordinator.erasing(), None);
    assert_eq!(owed(&local), None);
    brain.close().await;
}

#[cfg(windows)]
#[tokio::test]
async fn a_fenced_erase_lets_local_writes_go_on() {
    let scratch = Scratch::trusted("erase-writers");
    let mut brain = erasable(&scratch);
    brain
        .queue_settings(SettingsOp::SetShowScreen(false), None)
        .expect("no shell");
    assert!(
        matches!(
            brain.erase_profile(1, Models::Keep).as_slice(),
            [Effect::Store(StoreOp::EraseAdmits { .. })]
        ),
        "a settings write the next start empties doesn't hold the erase"
    );
    brain.drain_settings().await;
    brain.control_offline(
        ControlToBrain::Settings(SettingsOp::SetShowScreen(true)),
        0,
        &mut Tap::default(),
    );
    assert!(
        !brain.settings_ops.is_empty() || brain.config_write.is_some(),
        "applied while fenced"
    );
    brain.close().await;
}

#[cfg(windows)]
#[tokio::test]
async fn a_recorded_erase_ends_a_pair_lost_any_other_way_as_its_quit() {
    let scratch = Scratch::trusted("erase-terminal");
    let mut brain = erasable(&scratch);
    accept(&mut brain).await;
    let deadline = brain.erase_ended().expect("recorded");
    let ((control, data), shell) = duplex();
    // The shell is gone where the answer would have gone.
    drop(shell);
    let ended = timeout(PATIENCE, brain.serve(control, data, &mut Tap::default()))
        .await
        .expect("in time");
    assert_eq!(ended, Ended::Quit { deadline });
    brain.quit(deadline).await;
}

/// The first control frame of a connection, once its Scenes came.
async fn first_frame(brain: &mut Brain) -> ControlToShell {
    let ((control, data), mut shell) = duplex();
    let mut tap = Tap::default();
    let client = async move {
        let first = shell.next_wire_control().await.expect("readable");
        assert_eq!(shell.scenes().await, []);
        first.expect("a frame")
    };
    let served = async { tokio::join!(brain.serve(control, data, &mut tap), client) };
    timeout(PATIENCE * 2, served).await.expect("in time").1
}

#[cfg(windows)]
#[tokio::test]
async fn a_finished_erase_is_the_next_connections_first_frame_once() {
    let scratch = Scratch::trusted("erase-receipt");
    let complete = EraseState::Complete {
        remote_confirmed: true,
        others: 0,
    };
    let mut brain = patient_brain(&scratch, "");
    brain.owe_erase_receipt(complete);
    assert_eq!(
        first_frame(&mut brain).await,
        ControlToShell::ProfileErase {
            request: None,
            state: complete
        }
    );
    assert!(!matches!(
        first_frame(&mut brain).await,
        ControlToShell::ProfileErase { .. }
    ));
    brain.close().await;
}
