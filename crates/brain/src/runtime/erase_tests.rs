//! Delete everything's live phase: Busy while a key paste is staged, the store's refusal letting
//! the fence go, the marker made before Restarting and a failed one answering Failed, serving
//! ending either way, and the remote sign-outs the exit records only when they're confirmed.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use kumochi_protocol::message::{
    AccountView, ConnectionOp, ControlToBrain, ControlToShell, EraseState, KeyStageId, KeyStagePlan,
};
use tokio::time::{Instant, timeout};

use super::{PATIENCE, duplex, patient_brain};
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
    let client = async {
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
    let mut brain = patient_brain(&scratch, "");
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
        crate::erase::remote_confirmed(&local),
        "with nothing signed in, nothing is left unconfirmed"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn a_marker_that_fails_answers_failed_keeps_the_fence_and_stops_serving() {
    let scratch = Scratch::trusted("erase-marker-fails");
    let local = scratch.dir().to_owned();
    let mut brain = patient_brain(&scratch, "");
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
    assert_eq!(answers, [answered(3, EraseState::Failed)]);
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

#[cfg(windows)]
#[tokio::test]
async fn a_store_refusal_lets_the_fence_go_and_answers_busy() {
    let scratch = Scratch::trusted("erase-store-refuses");
    let local = scratch.dir().to_owned();
    let mut brain = patient_brain(&scratch, "");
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
            (answered(2, EraseState::Restarting), Some(Models::Keep)),
        ]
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
    let mut brain = patient_brain(&scratch, "");
    super::admit_staging_fixture(&mut brain);
    let (sender, _queued) = std::sync::mpsc::channel();
    brain.account.jobs = Some(sender);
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
