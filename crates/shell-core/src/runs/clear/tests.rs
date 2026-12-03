use kumochi_protocol::message::{
    Action, AudioSession, DataToShell, ErrorKey, Incarnation, Phase, RunOrigin, UserError,
    WorkingTask,
};

use super::{ClearChatOutcome, ClearChatUpdate, ControlToBrain, Refused, RunId, Runs, ThreadId};

const MAIN: ThreadId = ThreadId(2);
const TASK: ThreadId = ThreadId(9);

fn ready() -> Runs {
    let mut runs = Runs::default();
    runs.connected(3);
    runs.settings(MAIN);
    runs
}

fn text(run: u64, delta: &str) -> DataToShell {
    DataToShell::AssistantText {
        run: RunId(run),
        delta: delta.into(),
    }
}

#[test]
fn refused_clear_preserves_retry_and_replies_must_match_truthfully() {
    for (outcome, update) in [
        (ClearChatOutcome::Busy, ClearChatUpdate::Busy),
        (ClearChatOutcome::Failed, ClearChatUpdate::Failed),
    ] {
        let mut runs = ready();
        runs.submit("keep on refusal", |_| true).unwrap();
        let error =
            UserError::new(ErrorKey::AccountOffline, Vec::new(), vec![Action::Retry]).unwrap();
        runs.apply_run_state(
            RunId(4),
            MAIN,
            Phase::Failed,
            Some(error),
            Some(RunOrigin::Typed { turn: 1 }),
        );
        assert_eq!(
            runs.confirm_clear_main_chat(|_| false),
            Err(Refused::Offline)
        );
        assert_eq!(runs.unconfirmed_main_chat_clear(), None);
        assert_eq!(
            runs.confirm_clear_main_chat(|message| {
                assert_eq!(
                    message,
                    ControlToBrain::ClearMainChat {
                        request: 1,
                        after_turns: 1,
                    }
                );
                true
            }),
            Ok(())
        );
        assert_eq!(runs.unconfirmed_main_chat_clear(), Some(MAIN));
        assert_eq!(
            runs.confirm_clear_main_chat(|_| panic!("second Clear")),
            Err(Refused::Busy)
        );
        assert_eq!(
            runs.retry(RunId(4), "", |_| panic!("main fenced while waiting")),
            Err(Refused::Busy)
        );
        for (generation, request, thread, reply) in [
            (2, 1, MAIN, outcome),
            (3, 2, MAIN, outcome),
            (3, 1, TASK, outcome),
            (3, 1, MAIN, ClearChatOutcome::Complete),
        ] {
            assert_eq!(
                runs.main_chat_cleared(generation, request, thread, reply),
                None
            );
        }
        assert_eq!(runs.main_chat_cleared(3, 1, MAIN, outcome), Some(update));
        assert_eq!(runs.main_chat_cleared(3, 1, MAIN, outcome), None);
        assert!(runs.retry_ready(RunId(4)));
        assert_eq!(
            runs.confirm_clear_main_chat(|message| {
                assert!(matches!(
                    message,
                    ControlToBrain::ClearMainChat { request: 2, .. }
                ));
                true
            }),
            Ok(())
        );
        assert_eq!(
            runs.main_chat_cleared(
                3,
                2,
                MAIN,
                ClearChatOutcome::CleanupPending {
                    last_run: Some(RunId(4)),
                }
            ),
            Some(ClearChatUpdate::CleanupPending {
                thread: MAIN,
                credit: 0
            })
        );
        assert!(!runs.retry_ready(RunId(4)));
        assert_eq!(
            runs.retry(RunId(4), "", |_| panic!("cannot restore cleared text")),
            Err(Refused::Busy)
        );
    }
}

#[test]
fn commit_cuts_only_main_output_and_completion_leaves_new_chat_alone() {
    let mut runs = ready();
    runs.apply_state(RunId(4), MAIN, Phase::Answering, None);
    assert_eq!(runs.apply_data(text(4, "old main"), 12), 12);
    runs.confirm_clear_main_chat(|_| true).unwrap();
    assert_eq!(
        runs.check_draft("blocked while waiting"),
        Err(Refused::Busy)
    );
    assert!(runs.select_thread(Some(TASK)));
    runs.submit("task while waiting", |_| true).unwrap();
    runs.apply_state(
        RunId(5),
        TASK,
        Phase::Answering,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    let committed = ClearChatOutcome::CleanupPending {
        last_run: Some(RunId(4)),
    };
    assert_eq!(
        runs.main_chat_cleared(3, 1, MAIN, committed),
        Some(ClearChatUpdate::CleanupPending {
            thread: MAIN,
            credit: 0,
        })
    );
    assert_eq!(runs.shown(), None);
    assert_eq!(runs.stoppable(), Some(RunId(5)));
    assert_eq!(runs.thread(), Some(TASK));
    assert_eq!(runs.apply_data(text(4, "late main"), 11), 11);
    assert_eq!(runs.shown(), None);
    assert!(!runs.apply_state(RunId(4), MAIN, Phase::Done, None).visible);
    assert_eq!(runs.apply_data(text(5, "task preview"), 13), 13);
    assert_eq!(
        runs.shown()
            .map(|shown| (shown.thread, shown.text.as_str())),
        Some((Some(TASK), "task preview"))
    );
    runs.back_to_kumo();
    let draft = "fresh main";
    assert_eq!(
        runs.submit(draft, |_| panic!("no consent")),
        Err(Refused::Busy)
    );
    let offer = runs.offer_task_replacement(draft).unwrap().unwrap();
    assert_eq!(
        offer.working(),
        WorkingTask {
            thread: TASK,
            run: RunId(5)
        }
    );
    runs.confirm_task_replacement(offer, draft, AudioSession::Legacy, |_| true)
        .unwrap();
    runs.apply_state(
        RunId(6),
        MAIN,
        Phase::Answering,
        Some(RunOrigin::Typed { turn: 2 }),
    );
    assert_eq!(runs.apply_data(text(6, "fresh answer"), 15), 15);
    assert_eq!(runs.main_chat_cleared(3, 1, MAIN, committed), None);
    assert_eq!(
        runs.main_chat_cleared(3, 1, MAIN, ClearChatOutcome::Complete),
        Some(ClearChatUpdate::Complete)
    );
    assert_eq!(
        runs.main_chat_cleared(3, 1, MAIN, ClearChatOutcome::Complete),
        None
    );
    assert_eq!(
        runs.shown()
            .map(|shown| (shown.thread, shown.text.as_str())),
        Some((Some(MAIN), "fresh answer"))
    );
}

#[test]
fn commit_drops_held_main_frames_but_preserves_an_older_task_preview() {
    let mut runs = ready();
    runs.apply_state(RunId(3), TASK, Phase::Answering, None);
    assert_eq!(runs.apply_data(text(3, "task"), 6), 6);
    assert_eq!(runs.apply_data(text(4, "late main"), 7), 0);
    runs.confirm_clear_main_chat(|_| true).unwrap();
    assert_eq!(
        runs.main_chat_cleared(
            3,
            1,
            MAIN,
            ClearChatOutcome::CleanupPending {
                last_run: Some(RunId(4))
            },
        ),
        Some(ClearChatUpdate::CleanupPending {
            thread: MAIN,
            credit: 7
        })
    );
    assert_eq!(runs.apply_data(text(3, " stays"), 8), 8);
    assert_eq!(
        runs.shown()
            .map(|shown| (shown.thread, shown.text.as_str())),
        Some((Some(TASK), "task stays"))
    );
}

#[test]
fn another_clear_can_commit_while_cleanup_is_owed_and_owns_the_next_completion() {
    let mut runs = ready();
    let committed = ClearChatOutcome::CleanupPending { last_run: None };
    for request in 1..=2 {
        runs.confirm_clear_main_chat(|message| {
            assert_eq!(
                message,
                ControlToBrain::ClearMainChat {
                    request,
                    after_turns: 0
                }
            );
            true
        })
        .unwrap();
        assert_eq!(
            runs.main_chat_cleared(3, request, MAIN, committed),
            Some(ClearChatUpdate::CleanupPending {
                thread: MAIN,
                credit: 0
            })
        );
    }
    assert_eq!(
        runs.main_chat_cleared(3, 1, MAIN, ClearChatOutcome::Complete),
        None
    );
    assert_eq!(
        runs.main_chat_cleared(3, 2, MAIN, ClearChatOutcome::Complete),
        Some(ClearChatUpdate::Complete)
    );
}

#[test]
fn reconnect_does_not_replay_or_take_an_old_reply_for_a_fresh_request() {
    let mut runs = ready();
    runs.apply_state(RunId(4), MAIN, Phase::Answering, None);
    assert_eq!(runs.apply_data(text(4, "unconfirmed preview"), 12), 12);
    runs.confirm_clear_main_chat(|_| true).unwrap();
    let old = ClearChatOutcome::CleanupPending {
        last_run: Some(RunId(4)),
    };
    assert_eq!(runs.unconfirmed_main_chat_clear(), Some(MAIN));
    runs.disconnected();
    assert_eq!(runs.shown(), None);
    runs.connected(5);
    runs.settings(MAIN);
    assert_eq!(runs.unconfirmed_main_chat_clear(), None);
    assert_eq!(runs.main_chat_cleared(3, 1, MAIN, old), None);
    runs.confirm_clear_main_chat(|_| true).unwrap();
    assert_eq!(runs.main_chat_cleared(3, 1, MAIN, old), None);
    assert_eq!(
        runs.main_chat_cleared(5, 1, MAIN, ClearChatOutcome::Failed),
        Some(ClearChatUpdate::Failed)
    );
}

#[test]
fn cleanup_readout_waits_for_the_current_pair_after_loss_or_restart() {
    let mut runs = Runs::default();
    runs.met(Incarnation(1));
    runs.connected(3);
    assert_eq!(runs.history_cleanup_pending(), None);
    assert!(!runs.receive_history_cleanup_pending(2, false));
    assert_eq!(runs.history_cleanup_pending(), None);
    assert!(runs.receive_history_cleanup_pending(3, true));
    assert!(!runs.receive_history_cleanup_pending(3, true));
    assert_eq!(runs.history_cleanup_pending(), Some(true));

    runs.disconnected();
    assert!(!runs.receive_history_cleanup_pending(3, false));
    assert_eq!(runs.history_cleanup_pending(), None);
    runs.met(Incarnation(1));
    runs.connected(4);
    assert_eq!(runs.history_cleanup_pending(), None);
    assert!(runs.receive_history_cleanup_pending(4, true));
    assert!(!runs.receive_history_cleanup_pending(3, false));
    assert_eq!(runs.history_cleanup_pending(), Some(true));

    runs.met(Incarnation(2));
    assert!(!runs.receive_history_cleanup_pending(4, false));
    assert_eq!(runs.history_cleanup_pending(), None);
    runs.connected(5);
    assert_eq!(runs.history_cleanup_pending(), None);
    assert!(runs.receive_history_cleanup_pending(5, false));
    assert_eq!(runs.history_cleanup_pending(), Some(false));
}

#[test]
fn global_cleanup_readout_neither_confirms_a_clear_nor_discards_fresh_chat() {
    let mut runs = ready();
    runs.confirm_clear_main_chat(|_| true).unwrap();
    assert!(runs.receive_history_cleanup_pending(3, false));
    assert_eq!(runs.unconfirmed_main_chat_clear(), Some(MAIN));
    assert_eq!(
        runs.main_chat_cleared(
            3,
            1,
            MAIN,
            ClearChatOutcome::CleanupPending { last_run: None },
        ),
        Some(ClearChatUpdate::CleanupPending {
            thread: MAIN,
            credit: 0,
        })
    );

    runs.apply_state(RunId(4), MAIN, Phase::Answering, None);
    assert_eq!(runs.apply_data(text(4, "fresh preview"), 17), 17);
    assert!(runs.receive_history_cleanup_pending(3, true));
    assert!(runs.receive_history_cleanup_pending(3, false));
    assert_eq!(
        runs.shown().map(|shown| shown.text.as_str()),
        Some("fresh preview")
    );
    assert_eq!(
        runs.main_chat_cleared(3, 1, MAIN, ClearChatOutcome::Complete),
        Some(ClearChatUpdate::Complete)
    );
}
