use kumochi_protocol::frame::Pipe;
use kumochi_protocol::message::{
    ControlToBrain, DataToBrain, DataToShell, ErrorKey, Incarnation, MAX_PENDING_TURNS, Phase,
    RunId, RunOrigin, SceneDescriptor, SceneId, ScreenChoice, Step, ThreadId, UserError,
};

#[cfg(all(windows, debug_assertions))]
use kumochi_brain::coordinator::{
    ContextBuilt, Coordinator, Effect as BrainEffect, Input, StoreOp,
};
#[cfg(all(windows, debug_assertions))]
use kumochi_brain::engines::TurnEvent;
#[cfg(all(windows, debug_assertions))]
use kumochi_brain::store::Store;
#[cfg(all(windows, debug_assertions))]
use kumochi_protocol::message::ControlToShell;

use super::{Applied, Refused, Runs, TEXT_KEPT, Target};
use crate::drawing::{Chunk, Effect};
use crate::escape::{Activity, Escape, Panel, decide};

/// Every data frame in these tests is this size on the pipe.
const BYTES: u32 = 10;

#[test]
fn task_replacement_consent_is_exact_and_one_use() {
    use kumochi_protocol::message::{AudioSession, WorkingTask};

    let mut runs = answering(1);
    let working = WorkingTask {
        thread: ThreadId(8),
        run: RunId(2),
    };
    runs.apply_state(working.run, working.thread, Phase::Thinking, None);
    let text = "replacement draft";
    let other = ThreadId(9);
    assert!(runs.select_thread(Some(other)));
    assert_eq!(
        runs.submit(text, |_| panic!("needs consent")),
        Err(Refused::Busy),
    );
    let away = runs.offer_task_replacement(text).unwrap().unwrap();
    assert_eq!(away.working(), working);
    let diagnostic = format!("{away:?}");
    assert!(!diagnostic.contains(text));
    assert!(!diagnostic.contains(&format!("{:?}", text.as_bytes())));
    runs.back_to_kumo();
    assert!(runs.select_thread(Some(other)));
    assert_eq!(
        runs.confirm_task_replacement(away, text, AudioSession::Legacy, |_| panic!("stale target")),
        Err(Refused::Busy),
    );
    let stale = runs.offer_task_replacement(text).unwrap().unwrap();
    runs.apply_state(RunId(3), working.thread, Phase::Thinking, None);
    assert_eq!(
        runs.confirm_task_replacement(stale, text, AudioSession::Legacy, |_| panic!("stale run")),
        Err(Refused::Busy),
    );
    let edited = runs.offer_task_replacement(text).unwrap().unwrap();
    assert_eq!(
        runs.confirm_task_replacement(edited, "edited draft", AudioSession::Legacy, |_| {
            panic!("different draft")
        }),
        Err(Refused::Busy),
    );
    let offer = runs.offer_task_replacement(text).unwrap().unwrap();
    let duplicate = runs.offer_task_replacement(text).unwrap().unwrap();
    runs.confirm_task_replacement(offer, text, AudioSession::Legacy, |message| {
        assert_eq!(
            message,
            DataToBrain::ReplaceTask {
                turn: 1,
                target: Some(other),
                working: WorkingTask {
                    run: RunId(3),
                    ..working
                },
                text: text.into(),
            }
        );
        true
    })
    .unwrap();
    assert_eq!(runs.stoppable(), Some(RunId(3)), "only the brain stops it");
    assert_eq!(
        runs.confirm_task_replacement(duplicate, text, AudioSession::Legacy, |_| panic!("spent")),
        Err(Refused::Busy),
    );
}

#[test]
fn carry_on_uses_the_displayed_interruption_and_needs_current_replacement_consent() {
    use kumochi_protocol::message::{
        AudioSession, TaskFact, TaskRun, TaskRunOutcome, TaskState, ThreadKind, ThreadRow,
        WorkingTask,
    };

    let mut runs = answering(1);
    let task = ThreadRow {
        id: ThreadId(8),
        title: "a stopped task".into(),
        updated_ms: 0,
        kind: ThreadKind::Thread,
        choice: None,
        task: Some(TaskFact {
            latest_run: Some(TaskRun {
                id: RunId(2),
                outcome: TaskRunOutcome::Interrupted,
            }),
            last_activity_ms: 0,
            state: TaskState::NeedsYou,
        }),
    };
    let working = WorkingTask {
        thread: ThreadId(9),
        run: RunId(3),
    };
    let text = "Carry on";
    let audio = AudioSession::Legacy;
    assert!(runs.select_thread(Some(task.id)));
    let stale = runs.offer_carry_on(&task, RunId(2)).unwrap();
    let action = runs.offer_carry_on(&task, RunId(2)).unwrap();
    let duplicate = runs.offer_carry_on(&task, RunId(2)).unwrap();
    runs.apply_state(working.run, working.thread, Phase::Thinking, None);
    let unconfirmed = runs.offer_carry_on(&task, RunId(2)).unwrap();
    assert_eq!(
        runs.carry_on(&task, unconfirmed, text, None, audio, |_| {
            panic!("no consent")
        }),
        Err(Refused::Busy),
    );
    let offer = runs.offer_task_replacement(text).unwrap().unwrap();
    runs.carry_on(&task, action, text, Some(offer), audio, |frame| {
        assert_eq!(
            frame,
            DataToBrain::ReplaceTask {
                turn: 1,
                target: Some(task.id),
                working,
                text: text.into(),
            }
        );
        true
    })
    .unwrap();

    let fresh_consent = runs.offer_task_replacement(text).unwrap().unwrap();
    assert_eq!(
        runs.carry_on(&task, duplicate, text, Some(fresh_consent), audio, |_| {
            panic!("the stopped task already has an unanswered turn")
        }),
        Err(Refused::Busy),
    );
    runs.apply_state(
        RunId(4),
        task.id,
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    runs.apply_state(RunId(4), task.id, Phase::Done, None);
    runs.apply_data(DataToShell::RunEnd { run: RunId(4) }, BYTES);
    assert_eq!(
        runs.carry_on(&task, stale, text, None, audio, |_| panic!("stale display")),
        Err(Refused::Busy),
    );
}

#[test]
fn unowned_runs_show_and_stop_without_taking_pending_text_or_focus() {
    use kumochi_protocol::message::GestureId;

    for unowned in [
        None,
        Some(RunOrigin::Hold {
            gesture: GestureId(7),
        }),
        Some(RunOrigin::Typed { turn: 99 }),
    ] {
        for stop_first in [false, true] {
            let mut runs = answering(1);
            assert!(runs.select_thread(None));
            submit(&mut runs, "keep this typed draft");
            assert_eq!(data(&mut runs, text(40, "unowned answer")), 0);
            let applied = runs.apply_state(RunId(40), ThreadId(9), Phase::Listening, unowned);
            assert_eq!(
                applied,
                Applied {
                    credit: BYTES,
                    visible: true,
                    ..Applied::default()
                }
            );
            assert_eq!(shown_text(&runs), Some((RunId(40), "unowned answer")));
            assert_eq!(runs.target(), Target::New);
            assert!(!runs.focus(RunId(40), ThreadId(9)));
            if stop_first {
                assert_eq!(runs.stop(), Some(stop(40)));
                assert_eq!(runs.stop(), None);
                let late = runs.apply_state(
                    RunId(41),
                    ThreadId(22),
                    Phase::Thinking,
                    Some(RunOrigin::Typed { turn: 1 }),
                );
                assert_eq!(late.stop, Some(stop(41)));
                assert!(!late.visible);
            } else {
                let (applied, _) = runs.apply_run_state(
                    RunId(41),
                    ThreadId(22),
                    Phase::Failed,
                    Some(ErrorKey::SessionEnded.into()),
                    Some(RunOrigin::Typed { turn: 1 }),
                );
                assert_eq!(applied.restore.as_deref(), Some("keep this typed draft"));
            }
        }
    }
}

#[test]
fn interleaved_origins_bind_only_their_turn_and_restore_that_text_once() {
    use kumochi_protocol::message::GestureId;

    let mut runs = answering(1);
    submit(&mut runs, "older");
    assert!(runs.select_thread(None));
    submit(&mut runs, "new task text");
    runs.apply_state(
        RunId(10),
        ThreadId(9),
        Phase::Listening,
        Some(RunOrigin::Hold {
            gesture: GestureId(1),
        }),
    );
    assert_eq!(runs.submitted.len(), 2);
    assert_eq!(runs.kept(), [13]);
    assert_eq!(runs.target(), Target::New);
    assert!(!runs.focus(RunId(10), ThreadId(9)));

    runs.apply_state(
        RunId(11),
        ThreadId(22),
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 2 }),
    );
    assert_eq!(runs.target(), Target::Task(ThreadId(22)));
    assert_eq!(runs.submitted.len(), 1);
    assert_eq!(runs.submitted[0].turn, 1);
    assert_eq!(runs.submitted[0].thread, Some(ThreadId(1)));
    assert_eq!(
        runs.named.as_ref().map(|(_, submitted)| submitted.turn),
        Some(2)
    );
    assert_eq!(runs.kept(), [13]);
    runs.apply_state(
        RunId(11),
        ThreadId(22),
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    runs.refused(1, None);
    runs.refused(99, Some(ThreadId(1)));
    assert_eq!(runs.submitted.len(), 1);
    runs.refused(1, Some(ThreadId(1)));
    runs.refused(1, Some(ThreadId(1)));
    assert!(runs.submitted.is_empty());
    assert_eq!(runs.kept(), [13]);

    let (applied, _) = runs.apply_run_state(
        RunId(11),
        ThreadId(22),
        Phase::Failed,
        Some(ErrorKey::SessionEnded.into()),
        None,
    );
    assert_eq!(applied.restore.as_deref(), Some("new task text"));
    let (duplicate, _) = runs.apply_run_state(
        RunId(11),
        ThreadId(22),
        Phase::Failed,
        Some(ErrorKey::SessionEnded.into()),
        None,
    );
    assert_eq!(duplicate.restore, None);
    assert!(runs.working(), "the data ending is still owed");
    assert_eq!(data(&mut runs, end(11)), BYTES);
    assert!(!runs.working());
}

/// A turn the brain refused before keeping it has its text back once, and a New target that
/// named no kept thread is New again. A model that can't answer kept the turn, so neither.
#[test]
fn a_turn_refused_before_it_was_kept_returns_its_text_and_new_target() {
    for (key, task, restored, target) in [
        (ErrorKey::ConfigUnreadable, None, true, Target::New),
        (ErrorKey::LocalOff, None, true, Target::New),
        (
            ErrorKey::LocalOff,
            Some(ThreadId(5)),
            true,
            Target::Task(ThreadId(5)),
        ),
        (
            ErrorKey::ModelUnavailable,
            None,
            false,
            Target::Task(ThreadId(22)),
        ),
    ] {
        let mut runs = answering(1);
        assert!(runs.select_thread(task));
        submit(&mut runs, "typed before the refusal");
        let failed = |runs: &mut Runs| {
            runs.apply_run_state(
                RunId(11),
                task.unwrap_or(ThreadId(22)),
                Phase::Failed,
                Some(key.into()),
                Some(RunOrigin::Typed { turn: 1 }),
            )
            .0
            .restore
        };
        let expected = restored.then_some("typed before the refusal");
        assert_eq!(failed(&mut runs).as_deref(), expected, "{key:?}");
        assert_eq!(runs.target(), target, "{key:?}");
        assert_eq!(failed(&mut runs), None, "{key:?}");
    }
}

/// A second turn sent to the thread New named, before the first's refusal, keeps that target
/// until its own refusal, which returns its text and New.
#[test]
fn a_later_turn_on_an_unkept_new_thread_returns_new_at_its_own_refusal() {
    let mut runs = answering(1);
    assert!(runs.select_thread(None));
    submit(&mut runs, "first");
    runs.apply_state(
        RunId(11),
        ThreadId(22),
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    assert_eq!(runs.target(), Target::Task(ThreadId(22)));
    submit(&mut runs, "second");
    let refused = |runs: &mut Runs, run, turn| {
        runs.apply_run_state(
            RunId(run),
            ThreadId(22),
            Phase::Failed,
            Some(ErrorKey::ConfigUnreadable.into()),
            Some(RunOrigin::Typed { turn }),
        )
        .0
        .restore
    };
    assert_eq!(refused(&mut runs, 11, 1), None);
    assert_eq!(runs.target(), Target::Task(ThreadId(22)));
    assert_eq!(refused(&mut runs, 12, 2).as_deref(), Some("second"));
    assert_eq!(runs.target(), Target::New);
}

/// Esc before the refusal: the stopped turn's text stays gone and no notice shows, but New's
/// target still returns, since its thread was never made.
#[test]
fn a_stopped_turns_refusal_returns_new_without_its_text() {
    let mut runs = answering(1);
    assert!(runs.select_thread(None));
    submit(&mut runs, "stopped");
    runs.apply_state(
        RunId(11),
        ThreadId(22),
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    assert!(runs.stop().is_some());
    let (applied, notice) = runs.apply_run_state(
        RunId(11),
        ThreadId(22),
        Phase::Failed,
        Some(ErrorKey::ConfigUnreadable.into()),
        None,
    );
    assert_eq!((applied.restore, notice), (None, None));
    assert_eq!(runs.target(), Target::New);
}

#[test]
fn newer_keyed_answers_never_borrow_older_cancelled_or_deleted_prefixes() {
    use kumochi_protocol::message::Deleted;

    for refusal in [false, true] {
        let mut runs = answering(1);
        submit(&mut runs, "cancelled older turn");
        assert_eq!(runs.stop(), Some(stop(1)));
        assert!(runs.confirm_delete(ThreadId(9)));
        assert_eq!(runs.deleted(ThreadId(9), Deleted::Removed, None), 0);
        submit(&mut runs, "newer turn");
        if refusal {
            runs.refused(2, Some(ThreadId(1)));
        } else {
            let applied = runs.apply_state(
                RunId(20),
                ThreadId(1),
                Phase::Thinking,
                Some(RunOrigin::Typed { turn: 2 }),
            );
            assert_eq!(applied.stop, None);
            assert!(applied.visible);
        }
        assert_eq!(runs.submitted.len(), 1);
        assert_eq!(runs.submitted[0].turn, 1);
        assert_eq!(runs.submitted[0].thread, Some(ThreadId(1)));
        assert_eq!(runs.cancelled, 1);
        assert_eq!(runs.gone, [(ThreadId(9), 1)]);
        runs.refused(2, Some(ThreadId(1)));
        runs.refused(1, Some(ThreadId(9)));
        assert_eq!(runs.cancelled, 1);
        assert!(runs.holds(ThreadId(9)));

        assert_eq!(data(&mut runs, text(21, "cancelled late output")), 0);
        assert_eq!(
            runs.apply_state(
                RunId(21),
                ThreadId(1),
                Phase::Thinking,
                Some(RunOrigin::Typed { turn: 1 })
            ),
            Applied {
                input_ended: false,
                refused_hold: None,
                stop: Some(stop(21)),
                credit: BYTES,
                visible: false,
                restore: None
            },
        );
        assert!(runs.submitted.is_empty());
        assert_eq!(runs.cancelled, 0);
        assert!(!runs.holds(ThreadId(9)));
        assert_eq!(
            runs.apply_state(
                RunId(21),
                ThreadId(1),
                Phase::Thinking,
                Some(RunOrigin::Typed { turn: 1 })
            )
            .stop,
            None
        );
        assert_eq!(
            runs.apply_state(RunId(21), ThreadId(1), Phase::Interrupted, None)
                .stop,
            None
        );
        assert_eq!(data(&mut runs, end(21)), BYTES);
        assert!(!runs.working());
        assert_eq!(runs.stop(), None);
    }
}

#[test]
fn switching_a_cached_main_row_before_settings_keeps_kumo_symbolic() {
    use kumochi_protocol::message::{ThreadKind, ThreadRow};
    let row = ThreadRow {
        id: ThreadId(1),
        title: String::new(),
        kind: ThreadKind::Main,
        updated_ms: 0,
        choice: None,
        task: None,
    };
    let mut runs = Runs::default();
    runs.select_thread(Some(ThreadId(9)));
    assert!(runs.select_row(&row));
    assert_eq!(runs.target(), Target::Kumo);
    assert_eq!(runs.revision(), 2);
    runs.connected(2);
    assert_eq!(
        runs.submit("home", |_| panic!("not ready")),
        Err(Refused::Offline)
    );
    runs.settings(ThreadId(99));
    assert_eq!(
        typed(&mut runs, "home"),
        DataToBrain::TextSubmit {
            screen: ScreenChoice::None,
            turn: 1,
            thread: Some(ThreadId(99)),
            text: "home".into()
        }
    );

    runs.settings(ThreadId(99));
    let revision = runs.revision();
    assert!(runs.select_thread(Some(ThreadId(99))));
    assert_eq!(runs.target(), Target::Kumo);
    assert_ne!(
        runs.revision(),
        revision,
        "a user selection invalidates the previous selection"
    );
    runs.settings(ThreadId(1));
    assert_eq!(
        typed(&mut runs, "next"),
        DataToBrain::TextSubmit {
            screen: ScreenChoice::None,
            turn: 2,
            thread: Some(ThreadId(1)),
            text: "next".into(),
        }
    );
}

#[test]
fn kumo_is_the_default_and_each_connection_needs_its_own_settings() {
    let mut runs = Runs::default();
    assert_eq!(runs.target(), Target::Kumo);
    runs.connected(1);
    assert_eq!(
        runs.submit("first", |_| panic!("not ready")),
        Err(Refused::Offline)
    );
    runs.settings(ThreadId(7));
    assert_eq!(
        typed(&mut runs, "first"),
        DataToBrain::TextSubmit {
            screen: ScreenChoice::None,
            turn: 1,
            thread: Some(ThreadId(7)),
            text: "first".into()
        }
    );
    runs.disconnected();
    runs.connected(2);
    assert_eq!(
        runs.submit("next", |_| panic!("not ready")),
        Err(Refused::Offline)
    );
    runs.settings(ThreadId(99));
    assert_eq!(
        typed(&mut runs, "next"),
        DataToBrain::TextSubmit {
            screen: ScreenChoice::None,
            turn: 1,
            thread: Some(ThreadId(99)),
            text: "next".into()
        }
    );
}

#[test]
fn a_non_durable_task_and_a_deleted_focus_fall_back_to_kumo() {
    let mut runs = Runs::default();
    runs.met(Incarnation(1));
    runs.connected(1);
    runs.settings(ThreadId(1));
    runs.select_thread(None);
    submit(&mut runs, "task");
    runs.apply_state(
        RunId(1),
        ThreadId(9),
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    assert_eq!(runs.target(), Target::Task(ThreadId(9)));
    let revision = runs.revision();
    runs.disconnected();
    runs.met(Incarnation(2));
    assert_eq!(runs.target(), Target::Kumo);
    assert_eq!(runs.revision(), revision + 1);
    runs.connected(2);
    runs.settings(ThreadId(2));
    runs.select_thread(Some(ThreadId(9)));
    let revision = runs.revision();
    assert!(runs.confirm_delete(ThreadId(9)));
    assert_eq!(runs.target(), Target::Kumo);
    assert_eq!(runs.revision(), revision + 1);
    assert_eq!(
        typed(&mut runs, "home"),
        DataToBrain::TextSubmit {
            screen: ScreenChoice::None,
            turn: 1,
            thread: Some(ThreadId(2)),
            text: "home".into()
        }
    );
}

#[test]
fn only_the_first_terminal_state_can_mark_a_live_answer_committed() {
    for phase in [Phase::Done, Phase::Failed, Phase::Interrupted] {
        for data_first in [false, true] {
            let mut runs = Runs::default();
            runs.settings(ThreadId(1));
            runs.apply_state(RunId(1), ThreadId(1), Phase::Answering, None);
            data(&mut runs, text(1, "kept"));
            if data_first {
                data(&mut runs, DataToShell::RunEnd { run: RunId(1) });
            }
            runs.apply_state(RunId(1), ThreadId(1), phase, None);
            assert_eq!(
                runs.shown().map(|shown| (shown.done, shown.text.as_str())),
                Some((phase == Phase::Done, "kept"))
            );
            runs.apply_state(RunId(1), ThreadId(1), Phase::Answering, None);
            runs.apply_state(RunId(1), ThreadId(1), Phase::Done, None);
            assert_eq!(
                runs.shown().map(|shown| (shown.done, shown.text.as_str())),
                Some((phase == Phase::Done, "kept"))
            );
            if !data_first {
                data(&mut runs, DataToShell::RunEnd { run: RunId(1) });
            }
        }
    }
}

#[test]
fn streamed_cut_is_explicit_and_connection_changes_remove_live_thread_ownership() {
    let mut runs = Runs::default();
    runs.met(Incarnation(1));
    runs.connected(1);
    runs.settings(ThreadId(1));
    runs.apply_state(RunId(1), ThreadId(1), Phase::Answering, None);
    data(&mut runs, text(1, &"é".repeat(TEXT_KEPT / 2)));
    assert_eq!(
        runs.shown().map(|shown| (shown.cut, shown.text.len())),
        Some((false, TEXT_KEPT))
    );
    data(&mut runs, text(1, "!"));
    let expected = format!("{}!", "é".repeat(2_047));
    assert_eq!(
        runs.shown().map(|shown| (shown.cut, shown.text.as_str())),
        Some((true, expected.as_str()))
    );
    data(&mut runs, text(1, ""));
    assert_eq!(runs.shown().map(|shown| shown.cut), Some(true));
    runs.met(Incarnation(2));
    assert_eq!(runs.shown().and_then(|shown| shown.thread), None);
    runs.apply_state(RunId(2), ThreadId(1), Phase::Answering, None);
    data(&mut runs, text(2, "fresh"));
    assert_eq!(
        runs.shown().map(|shown| (shown.cut, shown.thread)),
        Some((false, Some(ThreadId(1))))
    );
    runs.disconnected();
    assert_eq!(runs.shown().and_then(|shown| shown.thread), None);
}

#[test]
fn a_late_answer_belongs_to_its_turn_not_the_manually_switched_focus() {
    let mut runs = Runs::default();
    runs.connected(1);
    runs.settings(ThreadId(1));
    submit(&mut runs, "for kumo");
    runs.select_thread(Some(ThreadId(9)));
    let revision = runs.revision();
    runs.apply_state(
        RunId(1),
        ThreadId(1),
        Phase::Answering,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    data(&mut runs, text(1, "Kumo's answer"));
    assert_eq!(
        runs.shown(),
        Some(&super::Shown {
            run: RunId(1),
            thread: Some(ThreadId(1)),
            text: "Kumo's answer".to_owned(),
            cut: false,
            done: false,
        })
    );
    assert_eq!(runs.target(), Target::Task(ThreadId(9)));
    assert_eq!(runs.revision(), revision);
}

#[test]
fn three_queued_turns_a_switch_and_esc_never_move_focus_on_late_states() {
    let mut runs = Runs::default();
    runs.connected(1);
    runs.settings(ThreadId(1));
    submit(&mut runs, "one");
    runs.select_thread(Some(ThreadId(9)));
    submit(&mut runs, "two");
    submit(&mut runs, "three");
    assert_eq!(
        runs.submitted
            .iter()
            .map(|submitted| submitted.revision)
            .collect::<Vec<_>>(),
        [0, 1, 1]
    );
    assert!(runs.select_thread(None));
    assert_eq!(runs.target(), Target::New);
    assert_eq!(runs.revision(), 2);
    assert_eq!(runs.stop(), None);
    for (run, thread, turn) in [(1, 1, 1), (2, 9, 2), (3, 9, 3)] {
        assert_eq!(
            runs.apply_state(
                RunId(run),
                ThreadId(thread),
                Phase::Thinking,
                Some(RunOrigin::Typed { turn })
            ),
            Applied {
                input_ended: false,
                refused_hold: None,
                stop: Some(stop(run)),
                credit: 0,
                visible: false,
                restore: None,
            }
        );
        assert_eq!(runs.target(), Target::New);
        assert_eq!(runs.revision(), 2);
    }
    assert!(runs.submitted.is_empty());
    assert!(!runs.working());
}

#[test]
fn selecting_and_starting_a_new_thread_only_change_the_next_turn() {
    let mut runs = answering(5);
    runs.select_thread(Some(ThreadId(9)));
    runs.apply_state(RunId(5), ThreadId(1), Phase::Answering, None);
    let mut sent = Vec::new();
    runs.submit("continue", |turn| {
        sent.push(turn);
        true
    })
    .expect("sent");
    runs.select_thread(None);
    runs.submit("new", |turn| {
        sent.push(turn);
        true
    })
    .expect("sent");
    assert_eq!(
        sent,
        [
            DataToBrain::TextSubmit {
                turn: 1,
                screen: kumochi_protocol::message::ScreenChoice::None,
                thread: Some(ThreadId(9)),
                text: "continue".into()
            },
            DataToBrain::TextSubmit {
                turn: 2,
                screen: kumochi_protocol::message::ScreenChoice::None,
                thread: None,
                text: "new".into()
            },
        ]
    );
    assert!(runs.working(), "selection didn't stop work");
}

#[test]
fn pages_are_never_held_for_a_run_state() {
    let mut runs = Runs::default();
    let page = DataToShell::Page {
        request: 1,
        thread: ThreadId(999),
        events: Vec::new(),
        next: None,
    };
    assert_eq!(runs.apply_data(page, BYTES), BYTES);
    assert_eq!(runs.held.len(), 0);
    assert!(runs.shown().is_none());
}

#[test]
fn a_new_brain_reusing_a_run_id_is_shown_afresh_and_the_same_brain_keeps_its_fence() {
    let mut runs = Runs::default();
    runs.met(Incarnation(1));
    runs.connected(1);
    runs.settings(ThreadId(1));
    submit(&mut runs, "first");
    state(
        &mut runs,
        5,
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    data(&mut runs, step(5, 0));
    data(&mut runs, text(5, "old"));
    state(&mut runs, 5, Phase::Done, None);
    data(&mut runs, end(5));
    runs.disconnected();
    runs.met(Incarnation(2));
    runs.connected(2);
    runs.settings(ThreadId(1));
    submit(&mut runs, "after a crash before the turn was stored");
    state(
        &mut runs,
        5,
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    data(&mut runs, text(5, "new"));
    assert_eq!(runs.shown().map(|shown| shown.text.as_str()), Some("new"));
    assert!(
        runs.drawing.revealed(RunId(5)).is_empty(),
        "the last brain's scene isn't this run's to stop"
    );
    runs.disconnected();
    runs.met(Incarnation(2));
    runs.connected(3);
    runs.settings(ThreadId(1));
    submit(&mut runs, "same brain");
    state(
        &mut runs,
        5,
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    data(&mut runs, text(5, " stale"));
    assert_eq!(
        runs.shown().map(|shown| shown.text.as_str()),
        Some("new"),
        "the same brain's old run stays fenced"
    );
}

/// Routes a brain's effects the way the runtime would, storing a `BeginTurn` only when
/// there's a `store`.
#[cfg(all(windows, debug_assertions))]
fn deliver(runs: &mut Runs, mut store: Option<&mut Store>, effects: Vec<BrainEffect>) {
    for effect in effects {
        match effect {
            BrainEffect::Store(StoreOp::BeginTurn {
                thread,
                title,
                run,
                text,
                screen,
                ..
            }) => {
                if let Some(store) = store.as_deref_mut() {
                    store
                        .begin_held_turn(thread, title.as_deref(), run, &text, screen)
                        .expect("the turn is stored");
                }
            }
            BrainEffect::Control(ControlToShell::RunState {
                run,
                thread,
                phase,
                origin,
                ..
            }) => {
                runs.apply_state(run, thread, phase, origin);
            }
            BrainEffect::Data(message) => {
                runs.apply_data(message, BYTES);
            }
            _ => {}
        }
    }
}

fn typed(runs: &mut Runs, typed: &str) -> DataToBrain {
    let mut sent = None;
    runs.submit(typed, |turn| {
        sent = Some(turn);
        true
    })
    .expect("sent");
    sent.expect("a turn was sent")
}

#[cfg(all(windows, debug_assertions))]
fn turn_input(runs: &mut Runs, text: &str) -> Input {
    let DataToBrain::TextSubmit {
        turn,
        screen: ScreenChoice::None,
        thread,
        text,
    } = typed(runs, text)
    else {
        panic!("a turn was sent");
    };
    Input::Turn { turn, thread, text }
}

/// A brain started on `store`, as after a restart.
#[cfg(all(windows, debug_assertions))]
fn restarted(store: &Store) -> Coordinator {
    let (thread, run) = store.high_water().expect("ids");
    let main = store.main_thread().expect("recovered");
    Coordinator::ready_for_tests(main, thread, run, store.scenes().expect("scenes"))
}

#[test]
#[cfg(all(windows, debug_assertions))]
fn a_new_thread_lost_in_a_brain_crash_is_not_continued_and_an_answered_one_is() {
    use kumochi_brain::store::{EventKind, NewEvent, RunEnd};

    let dir = crate::scratch::dir("shell-runs");

    let path = dir.join("store.db");
    let mut store = Store::open(&path).expect("store");
    store.recover().expect("recovered");
    let mut runs = Runs::default();
    runs.met(Incarnation(1));
    runs.connected(1);
    runs.settings(ThreadId(1));
    runs.apply_scenes(&[]).expect("valid");
    let mut brain = restarted(&store);
    runs.select_thread(None);
    let turn = turn_input(&mut runs, "a new thread");
    let effects = brain.handle(turn).expect("turn");
    deliver(&mut runs, None, effects);

    runs.disconnected();
    runs.met(Incarnation(2));
    runs.connected(2);
    runs.settings(ThreadId(1));
    runs.apply_scenes(&[]).expect("valid");
    let mut brain = restarted(&store);
    let turn = turn_input(&mut runs, "again");
    assert_eq!(
        turn,
        Input::Turn {
            turn: 1,
            thread: Some(ThreadId(1)),
            text: "again".into()
        }
    );
    assert!(runs.select_thread(None));
    let effects = brain
        .handle(turn_input(&mut runs, "a durable task"))
        .expect("turn");
    let (task, run) = effects
        .iter()
        .find_map(|effect| match effect {
            BrainEffect::Store(StoreOp::BeginTurn { thread, run, .. }) => Some((*thread, *run)),
            _ => None,
        })
        .expect("the task starts a durable turn");
    assert_ne!(task, ThreadId(1));
    deliver(&mut runs, Some(&mut store), effects);
    let effects = brain.handle(Input::TurnStored { run }).expect("stored");
    let build = effects
        .iter()
        .find_map(|effect| match effect {
            BrainEffect::Store(StoreOp::BuildContext(build)) => Some(build),
            _ => None,
        })
        .expect("the run's context is built");
    let admitted = Input::ContextBuilt(ContextBuilt::own_thread(build));
    let key = build.key;
    deliver(&mut runs, Some(&mut store), effects);
    let effects = brain.handle(admitted).expect("admitted");
    deliver(&mut runs, Some(&mut store), effects);
    let answer = Input::Engine {
        key,
        event: TurnEvent::TextDelta("answered".to_owned()),
    };
    let effects = brain.handle(answer).expect("text");
    deliver(&mut runs, Some(&mut store), effects);
    assert_eq!(
        runs.shown().map(|shown| shown.text.as_str()),
        Some("answered")
    );

    store
        .end_run(
            task,
            run,
            &[NewEvent {
                kind: EventKind::AssistantText,
                text: Some("answered"),
                body: None,
            }],
            RunEnd::Done,
        )
        .expect("save answer");
    drop(store);
    let mut store = Store::open(&path).expect("reopened store");
    assert_eq!(store.recover().expect("recovered").crashed_runs, 0);
    runs.disconnected();
    runs.met(Incarnation(3));
    runs.connected(3);
    runs.settings(ThreadId(1));
    let mut brain = restarted(&store);
    let turn = turn_input(&mut runs, "continue");
    assert_eq!(
        turn,
        Input::Turn {
            turn: 1,
            thread: Some(task),
            text: "continue".into(),
        }
    );
    let effects = brain.handle(turn).expect("turn");
    deliver(&mut runs, Some(&mut store), effects);
}

#[test]
fn an_unanswered_old_turn_cannot_override_a_new_thread_choice() {
    let mut runs = Runs::default();
    runs.connected(1);
    runs.settings(ThreadId(1));
    submit(&mut runs, "old pending turn");
    runs.select_thread(None);
    runs.apply_state(
        RunId(1),
        ThreadId(1),
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    let mut sent = Vec::new();
    runs.submit("new thread turn", |turn| {
        sent.push(turn);
        true
    })
    .expect("sent");
    runs.apply_state(
        RunId(2),
        ThreadId(22),
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 2 }),
    );
    runs.submit("continue new thread", |turn| {
        sent.push(turn);
        true
    })
    .expect("sent");
    assert_eq!(
        sent,
        [
            DataToBrain::TextSubmit {
                turn: 2,
                screen: kumochi_protocol::message::ScreenChoice::None,
                thread: None,
                text: "new thread turn".into()
            },
            DataToBrain::TextSubmit {
                turn: 3,
                screen: kumochi_protocol::message::ScreenChoice::None,
                thread: Some(ThreadId(22)),
                text: "continue new thread".into()
            },
        ]
    );
}

fn text(run: u64, delta: &str) -> DataToShell {
    DataToShell::AssistantText {
        run: RunId(run),
        delta: delta.into(),
    }
}

fn step(run: u64, index: u32) -> DataToShell {
    DataToShell::StepCommit {
        run: RunId(run),
        scene: SceneId(run),
        index,
        step: Step {
            label: format!("step {index}"),
        },
    }
}

fn end(run: u64) -> DataToShell {
    DataToShell::RunEnd { run: RunId(run) }
}

fn stop(run: u64) -> ControlToBrain {
    ControlToBrain::Stop {
        run: RunId(run),
        revealed: Vec::new(),
    }
}

fn state(runs: &mut Runs, run: u64, phase: Phase, origin: Option<RunOrigin>) -> Applied {
    runs.apply_state(RunId(run), ThreadId(1), phase, origin)
}

fn data(runs: &mut Runs, message: DataToShell) -> u32 {
    runs.apply_data(message, BYTES)
}

/// M143-2: a failure queued before Esc but applied after it shows no notice, whether Esc
/// stopped a named run or cancelled a turn not yet named; an unfenced failure still shows.
#[test]
fn a_failure_applied_after_esc_is_not_shown() {
    let signed_out = || Some(UserError::from(ErrorKey::SignInNeeded));
    let failed = |runs: &mut Runs, origin| {
        runs.apply_run_state(RunId(1), ThreadId(1), Phase::Failed, signed_out(), origin)
    };
    let mut runs = answering(1);
    assert_eq!(runs.stop(), Some(stop(1)));
    assert_eq!(failed(&mut runs, None).1, None, "Esc stopped the named run");

    let mut runs = Runs::default();
    runs.connected(1);
    runs.settings(ThreadId(1));
    runs.apply_scenes(&[]).expect("valid");
    submit(&mut runs, "unnamed");
    assert_eq!(runs.stop(), None);
    assert_eq!(
        failed(&mut runs, Some(RunOrigin::Typed { turn: 1 })),
        (
            Applied {
                input_ended: false,
                refused_hold: None,
                stop: Some(stop(1)),
                credit: 0,
                visible: false,
                restore: None,
            },
            None
        ),
        "Esc cancelled the turn before its run was named"
    );

    let mut runs = answering(1);
    assert_eq!(
        failed(&mut runs, None).1,
        signed_out(),
        "nothing fenced it off"
    );
}

fn submit(runs: &mut Runs, typed: &str) {
    runs.submit(typed, |_| true).expect("sent");
}

/// Connected, with no scene to recover and `run` answering in thread 1.
fn answering(run: u64) -> Runs {
    let mut runs = Runs::default();
    runs.connected(1);
    runs.settings(ThreadId(1));
    runs.apply_scenes(&[]).expect("valid");
    state(&mut runs, run, Phase::Answering, None);
    runs
}

fn indices(runs: &Runs) -> Vec<u32> {
    runs.scenes()
        .flat_map(|scene| scene.steps.iter().map(|(index, _)| *index))
        .collect()
}

fn shown_text(runs: &Runs) -> Option<(RunId, &str)> {
    runs.shown().map(|shown| (shown.run, shown.text.as_str()))
}

#[test]
fn stop_fences_the_run_and_reveals_what_is_on_screen() {
    let mut runs = answering(5);
    data(&mut runs, step(5, 0));
    data(&mut runs, step(5, 1));
    assert!(runs.working());
    assert_eq!(
        runs.stop(),
        Some(ControlToBrain::Stop {
            run: RunId(5),
            revealed: vec![0, 1],
        })
    );
    assert!(!runs.working());
    assert_eq!(runs.stop(), None, "nothing else moves");
    assert!(runs.drawing(), "the steps stay");
}

#[test]
fn a_fenced_run_s_messages_are_dropped_when_applied() {
    let mut runs = answering(5);
    data(&mut runs, text(5, "kept "));
    runs.stop();
    // Already queued in the shell when Esc came.
    assert_eq!(
        data(&mut runs, text(5, "late")),
        BYTES,
        "dropped, still credited"
    );
    data(&mut runs, step(5, 0));
    state(&mut runs, 5, Phase::Answering, None);
    assert!(!runs.working());
    assert_eq!(runs.shown().expect("shown").text, "kept ");
    assert_eq!(indices(&runs).len(), 0);
}

#[test]
fn clear_drops_the_drawing_and_keeps_late_steps_out() {
    let mut runs = answering(5);
    data(&mut runs, text(5, "words"));
    data(&mut runs, step(5, 0));
    state(&mut runs, 5, Phase::Done, None);
    data(&mut runs, end(5));
    assert!(!runs.working());
    assert_eq!(
        runs.clear(),
        Effect {
            clear: Some(ControlToBrain::ClearDrawing {
                scene_ids: vec![SceneId(5)]
            }),
            credit: 0
        }
    );
    assert!(!runs.drawing());
    assert_eq!(runs.clear(), Effect::default(), "nothing left to clear");
    data(&mut runs, step(5, 1));
    assert_eq!(indices(&runs), Vec::<u32>::new());
    assert_eq!(
        shown_text(&runs),
        Some((RunId(5), "words")),
        "the text stays"
    );
    state(&mut runs, 6, Phase::Thinking, None);
    data(&mut runs, step(6, 0));
    assert_eq!(indices(&runs), vec![0], "a newer run draws again");
}

#[test]
fn a_newer_run_takes_over_the_view_and_older_data_is_dropped() {
    let mut runs = answering(5);
    data(&mut runs, text(5, "old"));
    state(&mut runs, 6, Phase::Thinking, None);
    data(&mut runs, text(6, "new"));
    data(&mut runs, text(5, " late"));
    assert_eq!(shown_text(&runs), Some((RunId(6), "new")));
}

#[test]
fn data_before_its_run_state_is_held_until_the_state_names_it() {
    let mut runs = Runs::default();
    runs.connected(1);
    runs.settings(ThreadId(1));
    submit(&mut runs, "hi");
    assert_eq!(
        data(&mut runs, text(3, "early")),
        0,
        "held, credit withheld"
    );
    assert!(runs.shown().is_none());
    let applied = state(
        &mut runs,
        3,
        Phase::Answering,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    assert_eq!(
        applied,
        Applied {
            input_ended: false,
            refused_hold: None,
            stop: None,
            credit: BYTES,
            visible: true,
            restore: None,
        }
    );
    assert_eq!(shown_text(&runs), Some((RunId(3), "early")));
    assert!(runs.working());
}

#[test]
fn esc_cancels_a_turn_whose_run_isnt_named_yet() {
    let mut runs = Runs::default();
    runs.connected(1);
    runs.settings(ThreadId(1));
    submit(&mut runs, "a");
    assert!(runs.working(), "a sent turn is work");
    assert_eq!(runs.stop(), None, "nothing to name yet");
    assert!(!runs.working());
    submit(&mut runs, "b");
    assert!(runs.working(), "a turn after Esc isn't cancelled");
    assert_eq!(data(&mut runs, text(1, "a's early text")), 0);
    let applied = state(
        &mut runs,
        1,
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    assert_eq!(
        applied,
        Applied {
            input_ended: false,
            refused_hold: None,
            stop: Some(stop(1)),
            credit: BYTES,
            visible: false,
            restore: None,
        }
    );
    assert!(runs.shown().is_none(), "nothing of a shows");
    assert_eq!(runs.submitted.len(), 1, "a used exactly one slot");
    data(&mut runs, text(1, "more"));
    data(&mut runs, step(1, 0));
    assert_eq!(
        state(&mut runs, 1, Phase::Interrupted, None),
        Applied::default()
    );
    assert!(runs.shown().is_none());
    assert_eq!(
        state(
            &mut runs,
            2,
            Phase::Thinking,
            Some(RunOrigin::Typed { turn: 2 })
        ),
        Applied {
            input_ended: false,
            refused_hold: None,
            stop: None,
            credit: 0,
            visible: true,
            restore: None,
        }
    );
    data(&mut runs, text(2, "b runs"));
    assert_eq!(shown_text(&runs), Some((RunId(2), "b runs")));
    assert!(runs.working());
    assert_eq!(runs.submitted.len(), 0);
}

#[test]
fn esc_stops_the_known_run_and_cancels_the_turn_queued_behind_it() {
    let mut runs = Runs::default();
    runs.connected(1);
    runs.settings(ThreadId(1));
    submit(&mut runs, "first");
    state(
        &mut runs,
        4,
        Phase::Answering,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    data(&mut runs, text(4, "shown"));
    submit(&mut runs, "a");
    assert_eq!(runs.stop(), Some(stop(4)));
    submit(&mut runs, "b");
    assert_eq!(data(&mut runs, text(5, "a's text")), 0);
    assert_eq!(
        state(
            &mut runs,
            5,
            Phase::Thinking,
            Some(RunOrigin::Typed { turn: 2 })
        ),
        Applied {
            input_ended: false,
            refused_hold: None,
            stop: Some(stop(5)),
            credit: BYTES,
            visible: false,
            restore: None,
        },
        "exactly one Stop names a's run"
    );
    assert_eq!(
        state(&mut runs, 5, Phase::Answering, None),
        Applied::default()
    );
    assert_eq!(shown_text(&runs), Some((RunId(4), "shown")));
    assert_eq!(runs.submitted.len(), 1);
    state(
        &mut runs,
        6,
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 3 }),
    );
    data(&mut runs, text(6, "b"));
    assert_eq!(shown_text(&runs), Some((RunId(6), "b")));
    assert!(runs.working());
}

#[test]
fn a_run_stays_stoppable_until_its_data_has_drained() {
    let mut runs = answering(5);
    data(&mut runs, text(5, "seen"));
    state(&mut runs, 5, Phase::Done, None);
    assert!(runs.working(), "its data hasn't ended");
    assert_eq!(
        runs.stop(),
        Some(ControlToBrain::Stop {
            run: RunId(5),
            revealed: Vec::new(),
        })
    );
    data(&mut runs, text(5, " late"));
    data(&mut runs, step(5, 0));
    data(&mut runs, end(5));
    assert_eq!(shown_text(&runs), Some((RunId(5), "seen")));
    assert!(!runs.drawing());
    assert!(!runs.working());
}

#[test]
fn a_run_s_end_is_told_once_whichever_ending_comes_last() {
    for state_first in [true, false] {
        let mut runs = answering(5);
        assert_eq!(runs.newest_run(), RunId(5));
        if state_first {
            state(&mut runs, 5, Phase::Done, None);
        } else {
            data(&mut runs, end(5));
        }
        assert_eq!(runs.take_ended(), None, "one ending is in");
        assert!(runs.working());
        if state_first {
            data(&mut runs, end(5));
        } else {
            state(&mut runs, 5, Phase::Done, None);
        }
        assert_eq!(runs.take_ended(), Some(RunId(5)));
        assert!(!runs.working());
        assert_eq!(runs.stop(), None);
        assert_eq!(runs.take_ended(), None, "told once");
        // A duplicate of either ending tells nothing more.
        state(&mut runs, 5, Phase::Done, None);
        data(&mut runs, end(5));
        assert_eq!(runs.take_ended(), None);

        // A `RunEnd` that came before its run was named lands with the run's first state.
        assert_eq!(data(&mut runs, end(6)), 0, "held for its run's state");
        assert_eq!(runs.take_ended(), None);
        state(&mut runs, 6, Phase::Interrupted, None);
        assert_eq!(runs.take_ended(), Some(RunId(6)));
        assert_eq!(runs.newest_run(), RunId(6));
    }
}

/// A hold's first state. These runs never began a hold, so the origin binds nothing else.
const HELD: Option<RunOrigin> = Some(RunOrigin::Hold {
    gesture: kumochi_protocol::message::GestureId(1),
});

/// A hold's run is answering.
fn held(run: u64) -> Runs {
    let mut runs = Runs::default();
    runs.connected(1);
    runs.settings(ThreadId(1));
    runs.apply_scenes(&[]).expect("valid");
    state(&mut runs, run, Phase::Answering, HELD);
    runs
}

#[test]
fn a_hold_s_run_a_newer_one_replaced_still_tells_its_end_once() {
    let done: fn(&mut Runs) = |runs| {
        state(runs, 5, Phase::Done, None);
    };
    let ended: fn(&mut Runs) = |runs| {
        data(runs, end(5));
    };
    // The newer run is named before either ending of the hold's run, or between the two.
    for before in [0, 1] {
        for order in [[done, ended], [ended, done]] {
            let mut runs = held(5);
            for ending in &order[..before] {
                ending(&mut runs);
            }
            state(&mut runs, 6, Phase::Thinking, None);
            for ending in &order[before..] {
                assert_eq!(runs.take_ended(), None, "an ending is missing");
                ending(&mut runs);
            }
            assert_eq!(runs.take_ended(), Some(RunId(5)));
            // A duplicate of either ending tells nothing more.
            done(&mut runs);
            ended(&mut runs);
            assert_eq!(runs.take_ended(), None);
            // The newer run is still the one Esc stops, and its own end is told.
            assert_eq!(runs.stoppable(), Some(RunId(6)));
            state(&mut runs, 6, Phase::Done, None);
            data(&mut runs, end(6));
            assert_eq!(runs.take_ended(), Some(RunId(6)));
        }
    }
}

#[test]
fn only_the_newest_hold_s_run_is_kept_once_replaced() {
    // A third run doesn't take the hold's run's place, and a typed run isn't kept at all.
    let mut runs = held(5);
    state(&mut runs, 6, Phase::Thinking, None);
    state(&mut runs, 7, Phase::Thinking, None);
    state(&mut runs, 6, Phase::Done, None);
    data(&mut runs, end(6));
    assert_eq!(runs.take_ended(), None, "a typed run's end is not kept");
    state(&mut runs, 5, Phase::Done, None);
    data(&mut runs, end(5));
    assert_eq!(runs.take_ended(), Some(RunId(5)));
    assert_eq!(runs.stoppable(), Some(RunId(7)));

    // A newer hold's run does take it.
    let mut runs = held(5);
    state(&mut runs, 6, Phase::Thinking, HELD);
    state(&mut runs, 7, Phase::Thinking, None);
    state(&mut runs, 5, Phase::Done, None);
    data(&mut runs, end(5));
    assert_eq!(
        runs.take_ended(),
        None,
        "the newer hold's run took its place"
    );
    state(&mut runs, 6, Phase::Done, None);
    data(&mut runs, end(6));
    assert_eq!(runs.take_ended(), Some(RunId(6)));

    // A lost connection forgets it.
    let mut runs = held(5);
    state(&mut runs, 6, Phase::Thinking, None);
    state(&mut runs, 5, Phase::Done, None);
    runs.disconnected();
    data(&mut runs, end(5));
    assert_eq!(
        runs.take_ended(),
        None,
        "nothing of that connection is told"
    );

    let mut runs = answering(5);
    state(&mut runs, 6, Phase::Thinking, None);
    state(&mut runs, 5, Phase::Interrupted, None);
    data(&mut runs, end(5));
    assert!(runs.working());
    assert_eq!(runs.stop(), Some(stop(6)));
}

#[test]
fn a_run_fenced_before_it_was_named_and_a_lost_connection_tell_no_end() {
    let mut runs = Runs::default();
    runs.connected(1);
    runs.settings(ThreadId(1));
    submit(&mut runs, "a");
    assert_eq!(runs.stop(), None, "a isn't named yet");
    let named = state(
        &mut runs,
        1,
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    assert!(!named.visible);
    state(&mut runs, 1, Phase::Interrupted, None);
    data(&mut runs, end(1));
    assert_eq!(runs.take_ended(), None, "Esc fenced it before its name");
    assert_eq!(runs.newest_run(), RunId(1));

    let mut runs = answering(5);
    state(&mut runs, 5, Phase::Done, None);
    data(&mut runs, end(5));
    runs.disconnected();
    assert_eq!(
        runs.take_ended(),
        None,
        "nothing of that connection is told"
    );
}

#[test]
fn a_reconnect_forgets_turns_esc_cancelled_and_their_held_data() {
    let mut runs = Runs::default();
    runs.connected(1);
    runs.settings(ThreadId(1));
    submit(&mut runs, "a");
    assert_eq!(runs.stop(), None, "a isn't named yet");
    assert_eq!(data(&mut runs, text(1, "a's text")), 0, "held");
    runs.disconnected();
    runs.connected(1);
    runs.settings(ThreadId(1));
    submit(&mut runs, "b");
    assert_eq!(
        state(
            &mut runs,
            2,
            Phase::Answering,
            Some(RunOrigin::Typed { turn: 1 })
        ),
        Applied {
            input_ended: false,
            refused_hold: None,
            stop: None,
            credit: 0,
            visible: true,
            restore: None,
        },
        "b isn't cancelled, and a's held frame is gone"
    );
    assert_eq!(data(&mut runs, text(2, "b's answer")), BYTES);
    assert_eq!(shown_text(&runs), Some((RunId(2), "b's answer")));
    assert!(runs.working());
}

/// One Esc press, decided the way the presence decides it with the typing panel open.
fn press(runs: &mut Runs) -> (Escape, Option<ControlToBrain>) {
    let activity = Activity {
        working: runs.working(),
        speaking: false,
        drawing: runs.drawing(),
        pulling: false,
        voice: false,
    };
    let action = decide(activity, Panel::Open);
    let message = match action {
        Escape::Stop => runs.stop(),
        Escape::Clear => runs.clear().clear,
        Escape::CancelPull | Escape::Dismiss | Escape::CancelEdit | Escape::Ignore => None,
    };
    (action, message)
}

#[test]
fn esc_stops_then_clears_then_dismisses_with_a_cancelled_turn_pending() {
    let mut runs = answering(4);
    data(&mut runs, step(4, 0));
    state(&mut runs, 4, Phase::Done, None);
    data(&mut runs, end(4));
    submit(&mut runs, "a");
    assert_eq!(press(&mut runs), (Escape::Stop, None), "a is cancelled");
    assert_eq!(
        press(&mut runs),
        (
            Escape::Clear,
            Some(ControlToBrain::ClearDrawing {
                scene_ids: vec![SceneId(4)]
            })
        ),
        "a cancelled turn isn't work, so the drawing clears"
    );
    assert_eq!(press(&mut runs), (Escape::Dismiss, None));
    assert_eq!(
        state(
            &mut runs,
            5,
            Phase::Thinking,
            Some(RunOrigin::Typed { turn: 1 })
        ),
        Applied {
            input_ended: false,
            refused_hold: None,
            stop: Some(stop(5)),
            credit: 0,
            visible: false,
            restore: None,
        },
        "a's run is stopped once it's named"
    );
    assert_eq!(press(&mut runs), (Escape::Dismiss, None));
}

#[test]
fn a_second_new_task_turn_waits_then_joins_the_first_task_without_reselection() {
    let mut runs = Runs::default();
    runs.connected(1);
    runs.settings(ThreadId(1));
    runs.select_thread(None);
    let revision = runs.revision();
    let mut sent = Vec::new();
    runs.submit("one", |turn| {
        sent.push(turn);
        true
    })
    .expect("first new turn sent");
    assert_eq!(
        runs.submit("two", |turn| {
            sent.push(turn);
            true
        }),
        Err(Refused::Busy)
    );
    assert_eq!(
        sent,
        [DataToBrain::TextSubmit {
            turn: 1,
            screen: kumochi_protocol::message::ScreenChoice::None,
            thread: None,
            text: "one".into(),
        }]
    );
    assert_eq!(runs.submitted.len(), 1);
    assert_eq!(runs.target(), Target::New);
    assert_eq!(runs.revision(), revision);

    runs.apply_state(
        RunId(1),
        ThreadId(11),
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    assert_eq!(runs.target(), Target::Task(ThreadId(11)));
    assert!(runs.submitted.is_empty());
    assert_eq!(runs.revision(), revision);
    runs.submit("two", |turn| {
        sent.push(turn);
        true
    })
    .expect("retry continues the adopted task");
    assert_eq!(
        sent,
        [
            DataToBrain::TextSubmit {
                turn: 1,
                screen: kumochi_protocol::message::ScreenChoice::None,
                thread: None,
                text: "one".into(),
            },
            DataToBrain::TextSubmit {
                turn: 2,
                screen: kumochi_protocol::message::ScreenChoice::None,
                thread: Some(ThreadId(11)),
                text: "two".into(),
            },
        ]
    );
}

#[test]
fn only_a_newer_run_sets_the_next_turn_s_thread() {
    for fenced in [false, true] {
        let mut runs = Runs::default();
        runs.connected(1);
        runs.settings(ThreadId(1));
        let mut sent = Vec::new();
        for typed in ["one", "two"] {
            runs.select_thread(None);
            runs.submit(typed, |turn| {
                sent.push(turn);
                true
            })
            .expect("sent");
        }
        runs.apply_state(
            RunId(1),
            ThreadId(11),
            Phase::Thinking,
            Some(RunOrigin::Typed { turn: 1 }),
        );
        if fenced {
            assert_eq!(runs.stop(), Some(stop(1)));
        }
        runs.apply_state(
            RunId(2),
            ThreadId(22),
            Phase::Thinking,
            Some(RunOrigin::Typed { turn: 2 }),
        );
        let late = if fenced { Phase::Failed } else { Phase::Done };
        runs.apply_state(RunId(1), ThreadId(11), late, None);
        runs.submit("third", |turn| {
            sent.push(turn);
            true
        })
        .expect("sent");
        assert_eq!(
            sent,
            [
                DataToBrain::TextSubmit {
                    turn: 1,
                    screen: kumochi_protocol::message::ScreenChoice::None,
                    thread: None,
                    text: "one".into(),
                },
                DataToBrain::TextSubmit {
                    turn: 2,
                    screen: kumochi_protocol::message::ScreenChoice::None,
                    thread: None,
                    text: "two".into(),
                },
                DataToBrain::TextSubmit {
                    turn: 3,
                    screen: kumochi_protocol::message::ScreenChoice::None,
                    thread: Some(ThreadId(22)),
                    text: "third".into(),
                },
            ]
        );
    }
}

#[test]
fn submits_stay_under_the_brain_s_turn_cap() {
    let mut runs = Runs::default();
    runs.connected(1);
    runs.settings(ThreadId(1));
    let sends = std::cell::Cell::new(0);
    let send = |_| {
        sends.set(sends.get() + 1);
        true
    };
    for _ in 0..MAX_PENDING_TURNS - 1 {
        runs.submit("again", send).expect("under the cap");
    }
    assert_eq!(runs.submit("again", send), Err(Refused::Busy));
    assert_eq!(sends.get(), 63, "a refused turn never reaches the sender");
    runs.apply_state(
        RunId(1),
        ThreadId(1),
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    assert_eq!(runs.submit("again", send), Ok(()));
    assert_eq!(sends.get(), 64);
}

#[test]
fn submit_numbers_advance_only_on_enqueue_and_reset_per_connection_without_wrapping() {
    let mut runs = Runs::default();
    runs.connected(1);
    runs.settings(ThreadId(1));
    assert_eq!(runs.submit("unsent", |_| false), Err(Refused::Offline));
    let mut sent = Vec::new();
    for text in ["first", "second"] {
        assert_eq!(
            runs.submit(text, |message| {
                sent.push(message);
                true
            }),
            Ok(())
        );
    }
    assert_eq!(
        sent,
        [
            DataToBrain::TextSubmit {
                turn: 1,
                screen: kumochi_protocol::message::ScreenChoice::None,
                thread: Some(ThreadId(1)),
                text: "first".into()
            },
            DataToBrain::TextSubmit {
                turn: 2,
                screen: kumochi_protocol::message::ScreenChoice::None,
                thread: Some(ThreadId(1)),
                text: "second".into()
            },
        ]
    );
    runs.turns_sent = u32::MAX - 1;
    assert_eq!(
        runs.submit("last", |message| {
            assert_eq!(
                message,
                DataToBrain::TextSubmit {
                    turn: u32::MAX,
                    screen: kumochi_protocol::message::ScreenChoice::None,
                    thread: Some(ThreadId(1)),
                    text: "last".into()
                }
            );
            true
        }),
        Ok(())
    );
    assert_eq!(
        runs.submit("overflow", |_| panic!("overflow cannot reach sender")),
        Err(Refused::Busy)
    );
    runs.disconnected();
    runs.connected(2);
    runs.settings(ThreadId(1));
    assert_eq!(
        typed(&mut runs, "reset"),
        DataToBrain::TextSubmit {
            screen: ScreenChoice::None,
            turn: 1,
            thread: Some(ThreadId(1)),
            text: "reset".into()
        }
    );
}

#[test]
fn blank_long_offline_and_unsent_turns_are_refused_and_not_counted() {
    let mut runs = Runs::default();
    let unexpected = |_| panic!("invalid turn must not send");
    assert_eq!(runs.submit("hi", unexpected), Err(Refused::Offline));
    runs.connected(1);
    runs.settings(ThreadId(1));
    assert_eq!(runs.submit(" \n\t ", unexpected), Err(Refused::Blank));
    let limit = Pipe::Data.max_payload() - 64;
    for (mut oversized, extra) in [("x".repeat(limit), 'y'), ("é".repeat(limit / 2), 'z')] {
        oversized.push(extra);
        assert_eq!(oversized.len(), limit + 1);
        assert_eq!(runs.submit(&oversized, unexpected), Err(Refused::TooLong));
    }
    assert_eq!(runs.submit("hi", |_| false), Err(Refused::Offline));
    assert!(!runs.working());
    let at_limit = "é".repeat(limit / 2);
    assert_eq!(
        typed(&mut runs, &at_limit),
        DataToBrain::TextSubmit {
            screen: ScreenChoice::None,
            turn: 1,
            thread: Some(ThreadId(1)),
            text: at_limit.into(),
        }
    );
}

#[test]
fn a_lost_brain_fences_what_it_knew_and_forgets_unanswered_turns() {
    let mut runs = answering(5);
    submit(&mut runs, "pending");
    data(&mut runs, text(6, "held"));
    runs.disconnected();
    assert!(!runs.working());
    assert_eq!(runs.submitted.len(), 0);
    assert_eq!(runs.submit("hi", |_| true), Err(Refused::Offline));
    data(&mut runs, text(5, "from before"));
    assert!(runs.shown().is_none());
    runs.connected(1);
    runs.settings(ThreadId(1));
    assert_eq!(
        state(&mut runs, 6, Phase::Answering, None).credit,
        0,
        "held data went with it"
    );
    assert!(runs.shown().is_none());
    assert!(runs.working());
}

#[test]
fn esc_stops_a_run_moving_during_recovery_before_it_clears() {
    let mut runs = Runs::default();
    runs.connected(1);
    runs.settings(ThreadId(1));
    let scene = SceneDescriptor {
        scene: SceneId(3),
        revision: 2,
        committed: 2,
    };
    runs.apply_scenes(&[scene]).expect("valid");
    let chunk = Chunk {
        scene: SceneId(3),
        revision: 2,
        steps: vec![Step {
            label: "restored".to_owned(),
        }],
        last: false,
        bytes: BYTES,
    };
    assert_eq!(runs.apply_snapshot(1, chunk), Ok(BYTES));
    submit(&mut runs, "new turn");
    state(
        &mut runs,
        5,
        Phase::Answering,
        Some(RunOrigin::Typed { turn: 1 }),
    );
    assert!(runs.drawing(), "the recovery is still receiving");
    assert_eq!(press(&mut runs), (Escape::Stop, Some(stop(5))));
    assert_eq!(
        press(&mut runs),
        (
            Escape::Clear,
            Some(ControlToBrain::ClearDrawing {
                scene_ids: vec![SceneId(3)]
            })
        )
    );
    assert!(!runs.drawing());
}

#[test]
fn the_view_keeps_the_end_of_a_long_answer() {
    let mut runs = answering(1);
    data(&mut runs, text(1, &"a".repeat(TEXT_KEPT)));
    data(&mut runs, text(1, "é!"));
    let expected = format!("{}é!", "a".repeat(TEXT_KEPT - 3));
    assert_eq!(shown_text(&runs), Some((RunId(1), expected.as_str())));
}
