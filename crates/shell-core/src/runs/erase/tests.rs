use std::time::Instant;

use kumochi_protocol::message::{
    Category, ControlToBrain, ControlToShell, EraseState, KeyStageId, KeyStagePlan, KeyView,
    Remaining, SceneDescriptor, SceneId, Step, ThreadId,
};
use zeroize::Zeroizing;

use super::{EraseUpdate, Refused, Runs};
use crate::drawing::Chunk;
use crate::key_paste::{KeyPaste, KeyWriteJob};
use crate::runs::Target;

const MAIN: ThreadId = ThreadId(2);
const TASK: ThreadId = ThreadId(9);

fn ready(generation: u64) -> Runs {
    let mut runs = Runs::default();
    runs.connected(generation);
    runs.settings(MAIN);
    runs
}

fn erase(request: u32) -> ControlToBrain {
    ControlToBrain::EraseProfile {
        request,
        remove_models: true,
    }
}

fn left(category: Category) -> Remaining {
    let mut remaining = Remaining::default();
    remaining.add(category);
    remaining
}

/// A paste whose key write was planned and hasn't returned.
fn writing(paste: &mut KeyPaste) -> KeyWriteJob {
    let now = Instant::now();
    paste.receive(KeyView::Missing, None);
    let key = format!("sk-ant-api03-{}", "x".repeat(40));
    let at = paste
        .begin(Some(Zeroizing::new(key)), 3, now, |_| true)
        .expect("the paste asks for a stage");
    let plan = ControlToShell::AnthropicKeyStage {
        request: at.request,
        result: Ok(KeyStagePlan {
            id: KeyStageId([5; 16]),
            len: 53,
        }),
    };
    paste.planned(3, &plan, now).expect("a write job")
}

/// Shows scene `id` on connection `generation`.
fn show(runs: &mut Runs, generation: u64, id: u64) {
    let scene = SceneId(id);
    runs.apply_scenes(&[SceneDescriptor {
        scene,
        revision: 1,
        committed: 1,
    }])
    .expect("valid scenes");
    let chunk = Chunk {
        scene,
        revision: 1,
        steps: vec![Step {
            label: "step".to_owned(),
        }],
        last: true,
        bytes: 10,
    };
    assert_eq!(runs.apply_snapshot(generation, chunk), Ok(10));
}

#[test]
fn a_key_write_holding_its_permit_refuses_the_erase_with_nothing_sent() {
    let mut runs = ready(3);
    let mut paste = KeyPaste::default();
    let job = writing(&mut paste);
    paste.disconnected();
    assert_eq!(
        runs.confirm_erase(true, &paste, |_| panic!(
            "nothing is sent while a key is written"
        )),
        Err(Refused::Busy)
    );
    assert_eq!(runs.check_draft("still open"), Ok(()));
    drop(job);
    assert_eq!(
        runs.confirm_erase(true, &paste, |message| {
            assert_eq!(message, erase(1));
            true
        }),
        Ok(())
    );
}

#[test]
fn one_erase_per_connection_fences_writes_until_its_answer() {
    let paste = KeyPaste::default();
    let mut runs = ready(3);
    assert_eq!(
        runs.confirm_erase(false, &paste, |_| false),
        Err(Refused::Offline)
    );
    assert_eq!(runs.check_draft("not sent yet"), Ok(()));
    let mut sent = Vec::new();
    runs.confirm_erase(true, &paste, |message| {
        sent.push(message);
        true
    })
    .unwrap();
    assert_eq!(sent, [erase(1)]);
    assert_eq!(runs.check_draft("fenced"), Err(Refused::Busy));
    assert_eq!(
        runs.confirm_erase(true, &paste, |_| panic!("one at a time")),
        Err(Refused::Busy)
    );
    for (generation, request, state) in [
        (2, Some(1), EraseState::Busy),
        (3, Some(2), EraseState::Busy),
        (3, None, EraseState::Busy),
        (3, None, EraseState::Restarting),
    ] {
        assert_eq!(runs.profile_erased(generation, request, state), None);
    }
    assert_eq!(
        runs.profile_erased(3, Some(1), EraseState::Busy),
        Some(EraseUpdate::Busy)
    );
    assert_eq!(runs.profile_erased(3, Some(1), EraseState::Busy), None);
    assert_eq!(runs.check_draft("open again"), Ok(()));
    assert_eq!(
        runs.confirm_erase(true, &paste, |_| panic!("spent on this connection")),
        Err(Refused::Busy)
    );

    runs.disconnected();
    runs.connected(4);
    runs.settings(MAIN);
    runs.confirm_erase(true, &paste, |message| {
        assert_eq!(message, erase(1));
        true
    })
    .unwrap();
    assert_eq!(
        runs.profile_erased(4, Some(1), EraseState::Restarting),
        Some(EraseUpdate::Restarting)
    );
    assert_eq!(runs.check_draft("restarting"), Err(Refused::Busy));
}

/// OSC-1352: a too-old profile's answer ends the request like Busy, and a start never sends one.
#[test]
fn a_too_old_answer_ends_the_request_and_spends_the_connection() {
    let paste = KeyPaste::default();
    let mut runs = ready(3);
    runs.confirm_erase(true, &paste, |_| true).unwrap();
    assert_eq!(runs.profile_erased(3, None, EraseState::TooOld), None);
    assert_eq!(runs.check_draft("fenced"), Err(Refused::Busy));
    assert_eq!(
        runs.profile_erased(3, Some(1), EraseState::TooOld),
        Some(EraseUpdate::TooOld)
    );
    assert_eq!(runs.check_draft("open again"), Ok(()));
    assert_eq!(
        runs.confirm_erase(true, &paste, |_| panic!("spent on this connection")),
        Err(Refused::Busy)
    );
}

#[test]
fn a_maintenance_start_retries_after_incomplete_until_complete() {
    let paste = KeyPaste::default();
    let mut runs = Runs::default();
    runs.connected(4);
    assert_eq!(
        runs.profile_erased(4, None, EraseState::Erasing),
        Some(EraseUpdate::Erasing)
    );
    assert_eq!(
        runs.confirm_erase(true, &paste, |_| panic!("under way")),
        Err(Refused::Busy)
    );
    let history = left(Category::History);
    assert_eq!(
        runs.profile_erased(4, None, EraseState::Incomplete { remaining: history }),
        Some(EraseUpdate::Incomplete(history))
    );
    for request in 1..=2 {
        runs.confirm_erase(true, &paste, |message| {
            assert_eq!(message, erase(request));
            true
        })
        .unwrap();
        assert_eq!(
            runs.profile_erased(4, Some(request), EraseState::Erasing),
            Some(EraseUpdate::Erasing)
        );
        assert_eq!(
            runs.confirm_erase(true, &paste, |_| panic!("one retry per Incomplete")),
            Err(Refused::Busy)
        );
        if request == 1 {
            let logs = left(Category::Logs);
            assert_eq!(
                runs.profile_erased(4, Some(1), EraseState::Incomplete { remaining: logs }),
                Some(EraseUpdate::Incomplete(logs))
            );
        }
    }
    assert_eq!(
        runs.profile_erased(
            4,
            Some(2),
            EraseState::Complete {
                remote_confirmed: false,
                others: 0
            }
        ),
        Some(EraseUpdate::Complete {
            remote_confirmed: false,
            others: 0
        })
    );
}

#[test]
fn a_complete_is_only_a_notice() {
    let paste = KeyPaste::default();
    let mut runs = ready(3);
    show(&mut runs, 3, 3);
    assert!(runs.select_thread(Some(TASK)));
    let complete = EraseState::Complete {
        remote_confirmed: true,
        others: 2,
    };
    assert_eq!(
        runs.profile_erased(3, None, complete),
        Some(EraseUpdate::Complete {
            remote_confirmed: true,
            others: 2
        })
    );
    assert_eq!(runs.target(), Target::Task(TASK));
    assert_eq!(runs.scenes().count(), 1);
    assert_eq!(runs.check_draft("still open"), Ok(()));
    runs.confirm_erase(true, &paste, |message| {
        assert_eq!(message, erase(1));
        true
    })
    .unwrap();
}
