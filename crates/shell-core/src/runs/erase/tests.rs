use std::time::Instant;

use kumochi_protocol::message::{
    Category, ControlToBrain, ControlToShell, EraseState, KeyStageId, KeyStagePlan, KeyView,
    Remaining, SceneDescriptor, SceneId, Step, ThreadId,
};
use zeroize::Zeroizing;

use super::{EraseStatus, EraseUpdate, Maintenance, NotSent, Notice, Refusal, Refused, Runs};
use crate::drawing::Chunk;
use crate::key_paste::{KeyPaste, KeyWriteJob};
use crate::runs::Target;

const MAIN: ThreadId = ThreadId(2);
const TASK: ThreadId = ThreadId(9);

/// An ordinary profile open on connection `generation`.
fn ready(generation: u64) -> Runs {
    let mut runs = Runs::default();
    runs.connected(generation);
    runs.settings(MAIN);
    runs.profile_opened(generation);
    runs
}

/// A maintenance start's connection `generation`, told `state` unasked.
fn maintenance(generation: u64, state: EraseState) -> Runs {
    let mut runs = Runs::default();
    runs.connected(generation);
    assert!(runs.profile_erased(generation, None, state, true).is_some());
    runs
}

fn status(runs: &Runs) -> EraseStatus {
    runs.erase_status(&KeyPaste::default())
}

/// What a confirmation sends now.
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "the wire's one models bit"
)]
fn sent(runs: &mut Runs, remove_models: bool) -> Vec<ControlToBrain> {
    let mut sent = Vec::new();
    let _sent = runs.confirm_erase(remove_models, &KeyPaste::default(), |message| {
        sent.push(message);
        true
    });
    sent
}

/// What a Try again on the offer the page shows sends now; with none shown, a press for an
/// offer that never stood.
fn retried(runs: &mut Runs) -> Vec<ControlToBrain> {
    let offer = match status(runs) {
        EraseStatus::Maintenance(Maintenance::Incomplete {
            retry: Some(offer), ..
        }) => offer,
        _ => 0,
    };
    retried_on(runs, offer)
}

fn retried_on(runs: &mut Runs, offer: u64) -> Vec<ControlToBrain> {
    let mut sent = Vec::new();
    let _sent = runs.try_again(offer, |message| {
        sent.push(message);
        true
    });
    sent
}

/// A Try again's message: the brain keeps the models choice it recorded.
fn retry(request: u32) -> ControlToBrain {
    ControlToBrain::EraseProfile {
        request,
        remove_models: false,
    }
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
    assert_eq!(runs.erase_status(&paste), EraseStatus::InUse);
    assert_eq!(
        runs.confirm_erase(true, &paste, |_| panic!(
            "nothing is sent while a key is written"
        )),
        Err(Refused::Busy)
    );
    assert_eq!(runs.check_draft("still open"), Ok(()));
    drop(job);
    assert_eq!(
        runs.erase_status(&paste),
        EraseStatus::NotSent(NotSent::Busy),
        "the refusal is told, and admission stays open for fresh consent"
    );
    assert_eq!(
        runs.confirm_erase(true, &paste, |message| {
            assert_eq!(message, erase(1));
            true
        }),
        Ok(())
    );
    assert_eq!(runs.erase_status(&paste), EraseStatus::Requesting);
}

#[test]
fn one_erase_per_connection_fences_writes_until_its_answer() {
    let paste = KeyPaste::default();
    let mut runs = ready(3);
    assert_eq!(
        runs.confirm_erase(false, &paste, |_| false),
        Err(Refused::Offline)
    );
    assert_eq!(status(&runs), EraseStatus::NotSent(NotSent::Unsent));
    assert_eq!(runs.check_draft("not sent yet"), Ok(()));
    assert_eq!(sent(&mut runs, true), [erase(1)]);
    assert_eq!(status(&runs), EraseStatus::Requesting);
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
        assert_eq!(runs.profile_erased(generation, request, state, false), None);
    }
    assert_eq!(
        runs.profile_erased(3, Some(1), EraseState::Busy, false),
        Some(EraseUpdate::Busy)
    );
    assert_eq!(
        runs.profile_erased(3, Some(1), EraseState::Busy, false),
        None
    );
    assert_eq!(status(&runs), EraseStatus::Refused(Refusal::Busy));
    assert_eq!(runs.check_draft("open again"), Ok(()));
    assert_eq!(
        runs.confirm_erase(true, &paste, |_| panic!("spent on this connection")),
        Err(Refused::Busy)
    );

    runs.disconnected();
    assert_eq!(status(&runs), EraseStatus::Offline);
    runs.connected(4);
    assert_eq!(
        status(&runs),
        EraseStatus::Offline,
        "Connected alone opens no profile"
    );
    assert_eq!(
        runs.confirm_erase(true, &paste, |_| panic!("not open yet")),
        Err(Refused::Busy)
    );
    runs.settings(MAIN);
    runs.profile_opened(4);
    assert_eq!(status(&runs), EraseStatus::Available);
    assert_eq!(sent(&mut runs, true), [erase(1)]);
    runs.profile_opened(4);
    assert_eq!(
        sent(&mut runs, true),
        [],
        "a later snapshot on the connection opens nothing again"
    );
    assert_eq!(
        runs.profile_erased(4, Some(1), EraseState::Restarting, false),
        Some(EraseUpdate::Restarting)
    );
    assert_eq!(status(&runs), EraseStatus::Requesting);
    assert_eq!(runs.check_draft("restarting"), Err(Refused::Busy));
}

/// OSC-1352: a too-old profile's answer ends the request like Busy, and a start never sends one.
#[test]
fn a_too_old_answer_ends_the_request_and_spends_the_connection() {
    let paste = KeyPaste::default();
    let mut runs = ready(3);
    runs.confirm_erase(true, &paste, |_| true).unwrap();
    assert_eq!(
        runs.profile_erased(3, None, EraseState::TooOld, false),
        None
    );
    assert_eq!(runs.check_draft("fenced"), Err(Refused::Busy));
    assert_eq!(
        runs.profile_erased(3, Some(1), EraseState::TooOld, false),
        Some(EraseUpdate::TooOld)
    );
    assert_eq!(status(&runs), EraseStatus::Refused(Refusal::TooOld));
    assert_eq!(runs.check_draft("open again"), Ok(()));
    assert_eq!(
        runs.confirm_erase(true, &paste, |_| panic!("spent on this connection")),
        Err(Refused::Busy)
    );
}

#[test]
fn failed_is_a_refusal_of_its_own() {
    let mut runs = ready(3);
    assert_eq!(
        sent(&mut runs, false),
        [ControlToBrain::EraseProfile {
            request: 1,
            remove_models: false
        }]
    );
    assert_eq!(
        runs.profile_erased(3, Some(1), EraseState::Failed, false),
        Some(EraseUpdate::Failed)
    );
    assert_eq!(status(&runs), EraseStatus::Refused(Refusal::Failed));
}

/// Only maintenance's own Incomplete offers Try again: an ordinary answer or a late report is
/// not one, and consent never stands in for a retry.
#[test]
fn an_ordinary_incomplete_offers_nothing() {
    let mut runs = ready(3);
    assert_eq!(sent(&mut runs, true), [erase(1)]);
    let history = left(Category::History);
    for (request, state) in [
        (Some(1), EraseState::Incomplete { remaining: history }),
        (None, EraseState::Incomplete { remaining: history }),
        (Some(1), EraseState::Erasing),
        (None, EraseState::Erasing),
        (
            Some(1),
            EraseState::Complete {
                remote_confirmed: true,
                others: 0,
            },
        ),
    ] {
        assert_eq!(runs.profile_erased(3, request, state, false), None);
    }
    assert_eq!(status(&runs), EraseStatus::Requesting, "still owed");
    assert_eq!(runs.erase_notice(), None);
    assert_eq!(sent(&mut runs, true), []);
    assert_eq!(retried(&mut runs), []);

    let mut quiet = ready(5);
    assert_eq!(
        quiet.profile_erased(
            5,
            None,
            EraseState::Incomplete { remaining: history },
            false
        ),
        None
    );
    assert_eq!(
        status(&quiet),
        EraseStatus::Available,
        "a late report makes no request"
    );
    assert_eq!(retried(&mut quiet), []);
}

#[test]
fn a_maintenance_start_retries_after_incomplete_until_complete() {
    let mut runs = maintenance(4, EraseState::Erasing);
    assert_eq!(
        status(&runs),
        EraseStatus::Maintenance(Maintenance::Erasing)
    );
    assert_eq!(retried(&mut runs), [], "under way");
    assert_eq!(sent(&mut runs, true), [], "maintenance takes no consent");
    runs.profile_opened(4);
    assert_eq!(
        status(&runs),
        EraseStatus::Maintenance(Maintenance::Erasing),
        "a maintenance connection can't open the profile"
    );
    let history = left(Category::History);
    assert_eq!(
        runs.profile_erased(4, None, EraseState::Incomplete { remaining: history }, true),
        Some(EraseUpdate::Incomplete(history))
    );
    for request in 1..=2 {
        assert_eq!(
            status(&runs),
            EraseStatus::Maintenance(Maintenance::Incomplete {
                remaining: if request == 1 {
                    history
                } else {
                    left(Category::Logs)
                },
                retry: Some(u64::from(request))
            })
        );
        assert_eq!(retried(&mut runs), [retry(request)]);
        assert_eq!(
            status(&runs),
            EraseStatus::Maintenance(Maintenance::Retrying)
        );
        assert_eq!(retried(&mut runs), [], "one retry per Incomplete");
        assert_eq!(
            runs.profile_erased(4, Some(request), EraseState::Erasing, true),
            Some(EraseUpdate::Erasing)
        );
        assert_eq!(
            status(&runs),
            EraseStatus::Maintenance(Maintenance::Erasing)
        );
        assert_eq!(retried(&mut runs), [], "one retry per Incomplete");
        if request == 1 {
            let logs = left(Category::Logs);
            assert_eq!(
                runs.profile_erased(4, Some(1), EraseState::Incomplete { remaining: logs }, true),
                Some(EraseUpdate::Incomplete(logs))
            );
        }
    }
    let complete = EraseState::Complete {
        remote_confirmed: false,
        others: 0,
    };
    assert_eq!(
        runs.profile_erased(4, Some(2), complete, true),
        Some(EraseUpdate::Complete {
            remote_confirmed: false,
            others: 0
        })
    );
    assert_eq!(
        status(&runs),
        EraseStatus::Maintenance(Maintenance::Opening)
    );
    assert_eq!(
        runs.erase_notice(),
        None,
        "the page doesn't tell the result"
    );
    runs.disconnected();
    assert_eq!(
        status(&runs),
        EraseStatus::Maintenance(Maintenance::Opening),
        "the handover's reconnect keeps it opening"
    );
}

/// The same bits again are a new result, which offers a new retry.
#[test]
fn an_identical_incomplete_offers_a_new_retry() {
    let both = {
        let mut remaining = left(Category::Connections);
        remaining.add(Category::Models);
        remaining
    };
    let mut runs = maintenance(4, EraseState::Incomplete { remaining: both });
    assert_eq!(retried(&mut runs), [retry(1)]);
    runs.profile_erased(4, Some(1), EraseState::Incomplete { remaining: both }, true);
    assert_eq!(
        status(&runs),
        EraseStatus::Maintenance(Maintenance::Incomplete {
            remaining: both,
            retry: Some(2)
        })
    );
    assert_eq!(
        retried_on(&mut runs, 1),
        [],
        "a second press made for the first offer spends nothing"
    );
    assert_eq!(retried_on(&mut runs, 2), [retry(2)]);
}

/// While a Try again is owed, an unasked frame neither answers it nor offers another; its own
/// answer still lands.
#[test]
fn an_unasked_frame_never_answers_a_pending_retry() {
    let logs = left(Category::Logs);
    let mut runs = maintenance(4, EraseState::Incomplete { remaining: logs });
    assert_eq!(retried(&mut runs), [retry(1)]);
    for state in [
        EraseState::Incomplete { remaining: logs },
        EraseState::Erasing,
        EraseState::Complete {
            remote_confirmed: true,
            others: 0,
        },
    ] {
        assert_eq!(runs.profile_erased(4, None, state, true), None);
    }
    assert_eq!(
        status(&runs),
        EraseStatus::Maintenance(Maintenance::Retrying)
    );
    assert_eq!(retried(&mut runs), []);
    assert_eq!(
        runs.profile_erased(4, Some(1), EraseState::Incomplete { remaining: logs }, true),
        Some(EraseUpdate::Incomplete(logs))
    );
    assert_eq!(
        status(&runs),
        EraseStatus::Maintenance(Maintenance::Incomplete {
            remaining: logs,
            retry: Some(2)
        })
    );
}

/// A refused or unsent Try again spends the press: the erase stays owed and nothing retries
/// until another Incomplete.
#[test]
fn a_refused_retry_keeps_maintenance_without_an_offer() {
    let logs = left(Category::Logs);
    let mut runs = maintenance(4, EraseState::Incomplete { remaining: logs });
    assert_eq!(runs.try_again(1, |_| false), Err(Refused::Offline));
    assert_eq!(
        status(&runs),
        EraseStatus::Maintenance(Maintenance::Incomplete {
            remaining: logs,
            retry: None
        })
    );
    assert_eq!(retried_on(&mut runs, 1), []);

    let mut busy = maintenance(4, EraseState::Incomplete { remaining: logs });
    assert_eq!(retried(&mut busy), [retry(1)]);
    assert_eq!(
        busy.profile_erased(4, Some(1), EraseState::Busy, true),
        Some(EraseUpdate::Busy)
    );
    assert_eq!(status(&busy), EraseStatus::Maintenance(Maintenance::Busy));
    assert_eq!(retried(&mut busy), []);
}

/// A lost maintenance connection keeps the page but drops its offer and its stale list; only an
/// ordinary snapshot on a later connection opens the profile.
#[test]
fn maintenance_outlives_its_connection_until_an_ordinary_profile_opens() {
    let logs = left(Category::Logs);
    let mut runs = maintenance(4, EraseState::Incomplete { remaining: logs });
    runs.disconnected();
    assert_eq!(
        status(&runs),
        EraseStatus::Maintenance(Maintenance::Starting)
    );
    assert_eq!(retried(&mut runs), []);
    runs.connected(5);
    assert_eq!(
        status(&runs),
        EraseStatus::Maintenance(Maintenance::Starting)
    );
    assert_eq!(sent(&mut runs, true), [], "nothing opened the profile");
    runs.profile_opened(4);
    assert_eq!(
        status(&runs),
        EraseStatus::Maintenance(Maintenance::Starting),
        "a stale connection's snapshot opens nothing"
    );
    runs.profile_opened(5);
    assert_eq!(status(&runs), EraseStatus::Available);
}

/// A Try again pressed for maintenance A and handled once ordinary B is open must not become
/// B's consent.
#[test]
fn a_late_try_again_never_erases_an_ordinary_profile() {
    let logs = left(Category::Logs);
    let mut runs = maintenance(4, EraseState::Incomplete { remaining: logs });
    runs.disconnected();
    runs.connected(5);
    runs.profile_opened(5);
    assert_eq!(retried(&mut runs), []);
    assert_eq!(status(&runs), EraseStatus::Available);
}

#[test]
fn an_ordinary_complete_is_a_notice_until_welcome_is_left() {
    let paste = KeyPaste::default();
    let mut runs = ready(3);
    show(&mut runs, 3, 3);
    assert!(runs.select_thread(Some(TASK)));
    for (remote_confirmed, others) in [(true, 2), (false, 0)] {
        let complete = EraseState::Complete {
            remote_confirmed,
            others,
        };
        assert_eq!(
            runs.profile_erased(3, None, complete, false),
            Some(EraseUpdate::Complete {
                remote_confirmed,
                others
            })
        );
        assert_eq!(
            runs.erase_notice(),
            Some(Notice {
                remote_confirmed,
                others
            })
        );
    }
    assert_eq!(runs.target(), Target::Task(TASK));
    assert_eq!(runs.scenes().count(), 1);
    assert_eq!(runs.check_draft("still open"), Ok(()));
    runs.disconnected();
    runs.connected(4);
    runs.profile_opened(4);
    assert!(runs.erase_notice().is_some(), "kept until Welcome is left");
    runs.left_welcome();
    assert_eq!(runs.erase_notice(), None);
    runs.confirm_erase(true, &paste, |message| {
        assert_eq!(message, erase(1));
        true
    })
    .unwrap();
}
