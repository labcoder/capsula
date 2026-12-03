use std::time::Instant;

use kumochi_protocol::message::{
    Category, ControlToBrain, ControlToShell, DataToShell, EraseState, KeyStageId, KeyStagePlan,
    KeyView, Phase, Remaining, RunId, RunOrigin, SceneDescriptor, SceneId, Step, ThreadId,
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

#[test]
fn a_maintenance_start_retries_after_incomplete_and_complete_starts_a_new_profile() {
    let paste = KeyPaste::default();
    let mut runs = ready(3);
    show(&mut runs, 3, 3);
    let _cleared = runs.clear();
    show(&mut runs, 3, 4);
    assert_eq!(runs.scenes().count(), 1);
    assert!(runs.select_thread(Some(TASK)));
    runs.submit("old task", |_| true).unwrap();
    runs.apply_state(
        RunId(7),
        TASK,
        Phase::Answering,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    let answer = DataToShell::AssistantText {
        run: RunId(7),
        delta: "old answer".into(),
    };
    assert_eq!(runs.apply_data(answer, 10), 10);
    assert_eq!(runs.shown().map(|shown| shown.run), Some(RunId(7)));
    runs.confirm_erase(false, &paste, |_| true).unwrap();
    runs.disconnected();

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
    assert_eq!(runs.target(), Target::Task(TASK));
    assert_eq!(
        runs.profile_erased(
            4,
            Some(2),
            EraseState::Complete {
                remote_confirmed: false
            }
        ),
        Some(EraseUpdate::Reset {
            remote_confirmed: false
        })
    );
    assert_eq!(runs.target(), Target::Kumo);
    assert_eq!(runs.shown(), None);
    assert_eq!(runs.scenes().count(), 0);
    runs.disconnected();

    runs.connected(5);
    runs.settings(ThreadId(1));
    let again = EraseState::Complete {
        remote_confirmed: false,
    };
    assert_eq!(
        runs.profile_erased(5, None, again),
        None,
        "one reset per erase"
    );
    show(&mut runs, 5, 3);
    assert_eq!(
        runs.scenes().count(),
        1,
        "the new profile's scene 3 isn't the old one Esc cleared"
    );
    assert_eq!(runs.check_draft("a new profile"), Ok(()));
}

#[test]
fn a_complete_resets_only_an_erase_this_shell_sent_and_writes_wait_until_it() {
    let paste = KeyPaste::default();
    let complete = EraseState::Complete {
        remote_confirmed: true,
    };
    let mut runs = ready(3);
    assert!(runs.select_thread(Some(TASK)));
    assert_eq!(runs.profile_erased(3, None, complete), None);
    assert_eq!(
        runs.target(),
        Target::Task(TASK),
        "an unasked Complete is ignored"
    );
    runs.confirm_erase(true, &paste, |_| true).unwrap();
    assert_eq!(
        runs.profile_erased(3, Some(1), EraseState::Restarting),
        Some(EraseUpdate::Restarting)
    );
    runs.disconnected();

    runs.connected(4);
    runs.settings(MAIN);
    assert_eq!(runs.check_draft("before Complete"), Err(Refused::Busy));
    assert_eq!(
        runs.confirm_erase(true, &paste, |_| panic!("the erase isn't replayed")),
        Err(Refused::Busy)
    );
    assert_eq!(
        runs.profile_erased(4, None, complete),
        Some(EraseUpdate::Reset {
            remote_confirmed: true
        })
    );
    assert_eq!(runs.target(), Target::Kumo);
    assert_eq!(runs.check_draft("a new profile"), Ok(()));
    assert_eq!(runs.profile_erased(4, None, complete), None, "one reset");
}
