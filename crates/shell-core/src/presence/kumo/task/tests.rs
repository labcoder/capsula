use super::*;
use crate::link::{LinkState, Session};
use crate::presence::kumo::Voice;
use kumochi_protocol::message::{Incarnation, RunOrigin, TaskRun};

const MAIN: ThreadId = ThreadId(41);
const TASK: ThreadId = ThreadId(42);
const OTHER: ThreadId = ThreadId(43);
const AT: i64 = 1_000_000;
const QUIET_MS: i64 = TaskFact::QUIET_MS;

fn wall(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

fn row(thread: ThreadId, run: u64, state: TaskState, outcome: TaskRunOutcome) -> ThreadRow {
    ThreadRow {
        id: thread,
        title: "An exact task title".into(),
        updated_ms: AT,
        kind: ThreadKind::Thread,
        choice: None,
        task: Some(TaskFact {
            latest_run: Some(TaskRun {
                id: RunId(run),
                outcome,
            }),
            last_activity_ms: AT,
            state,
        }),
    }
}

fn pair(attention: &mut Attention, generation: u64, at: Instant) {
    attention.apply(
        &LinkEvent::Connected(Session::detached(generation, Incarnation(generation))),
        || (at, wall(AT)),
    );
    attention.main = Some(MAIN);
}

fn phase(
    attention: &mut Attention,
    generation: u64,
    thread: ThreadId,
    run: u64,
    phase: Phase,
    origin: Option<RunOrigin>,
) {
    attention.apply(
        &LinkEvent::RunState {
            generation,
            thread,
            run: RunId(run),
            phase,
            origin,
            error: None,
        },
        || panic!("run phases do not read the notice clock"),
    );
}

fn snapshot(
    attention: &mut Attention,
    generation: u64,
    task: Option<ThreadRow>,
    now: Instant,
    ms: i64,
) {
    publish(attention, generation, task, None, now, ms);
}

fn publish(
    attention: &mut Attention,
    generation: u64,
    task: Option<ThreadRow>,
    completed: Option<ThreadRow>,
    now: Instant,
    ms: i64,
) {
    attention.apply(
        &LinkEvent::TaskAttention {
            generation,
            task: task.map(Box::new),
            completed: completed.map(Box::new),
        },
        || (now, wall(ms)),
    );
}

fn view(attention: &Attention, now: Instant, ms: i64) -> Projection<'_> {
    attention.project(Facts::READY, now, wall(ms))
}

#[test]
fn only_the_current_authoritatively_announced_task_is_working() {
    let now = Instant::now();
    let mut attention = Attention::default();
    pair(&mut attention, 1, now);
    let typed = Some(RunOrigin::Typed { turn: 4 });
    phase(&mut attention, 1, MAIN, 1, Phase::Thinking, typed);
    assert_eq!(attention.working(), None);
    phase(&mut attention, 1, TASK, 2, Phase::Thinking, typed);
    let working = WorkingTask {
        thread: TASK,
        run: RunId(2),
    };
    assert_eq!(attention.working(), Some(working));
    let old = row(TASK, 1, TaskState::Done, TaskRunOutcome::Done);
    assert_eq!(
        attention.state(1, &old, wall(AT)),
        Some(Status::Working(working))
    );
    assert_eq!(attention.state(0, &old, wall(AT)), None);
    assert_eq!(
        working_title(
            working,
            &row(TASK, 2, TaskState::Earlier, TaskRunOutcome::Active)
        ),
        Some("An exact task title")
    );
    assert_eq!(
        working_title(
            working,
            &row(TASK, 1, TaskState::Earlier, TaskRunOutcome::Active)
        ),
        None
    );
    phase(&mut attention, 1, OTHER, 3, Phase::Thinking, typed);
    phase(&mut attention, 1, TASK, 2, Phase::Interrupted, None);
    assert_eq!(
        attention.working(),
        Some(WorkingTask {
            thread: OTHER,
            run: RunId(3)
        })
    );
    phase(&mut attention, 1, OTHER, 3, Phase::Failed, None);
    phase(&mut attention, 1, OTHER, 3, Phase::Thinking, typed);
    assert_eq!(attention.working(), None);
    assert_eq!(view(&attention, now, AT).notice, None);
    assert_eq!(view(&attention, now, AT).facts, Facts::READY);
}

#[test]
fn a_recent_standing_done_keeps_its_title_on_reconnect_without_a_hop() {
    let now = Instant::now();
    let mut attention = Attention::default();
    pair(&mut attention, 1, now);
    let done = row(TASK, 2, TaskState::Done, TaskRunOutcome::Done);
    phase(&mut attention, 1, TASK, 2, Phase::Thinking, None);
    phase(&mut attention, 1, TASK, 2, Phase::Done, None);
    assert_eq!(view(&attention, now, AT).notice, None);
    publish(
        &mut attention,
        1,
        Some(done.clone()),
        Some(done.clone()),
        now,
        AT,
    );
    assert_eq!(view(&attention, now, AT).facts.run, Run::Done(now));
    attention.apply(&LinkEvent::State(LinkState::Reconnecting), || {
        panic!("disconnect does not read the notice clock")
    });
    assert_eq!(view(&attention, now, AT).notice, None);
    assert_eq!(attention.acknowledge_open(1, &done, wall(AT)), None);
    let later = now + Duration::from_millis(200);
    pair(&mut attention, 2, later);
    publish(
        &mut attention,
        1,
        Some(done.clone()),
        Some(done.clone()),
        later,
        AT + 200,
    );
    assert_eq!(view(&attention, later, AT + 200).notice, None);
    publish(
        &mut attention,
        2,
        Some(done.clone()),
        Some(done.clone()),
        later,
        AT + 200,
    );
    assert_eq!(attention.acknowledge_open(1, &done, wall(AT + 200)), None);
    let restored = view(&attention, later, AT + 200);
    assert_eq!(restored.notice, Some(&done));
    assert_eq!(restored.facts.mood(later), Mood::Ready);
    assert_eq!(restored.hop_ends, None);
    assert_eq!(
        attention.acknowledge_open(2, &done, wall(AT + 200)),
        Some(ThreadOp::AcknowledgeDone {
            thread: TASK,
            run: RunId(2)
        })
    );
    snapshot(&mut attention, 2, None, later, AT + 200);
    assert_eq!(view(&attention, later, AT + 200).notice, None);
}

#[test]
fn reread_and_rename_preserve_notice_time_until_strict_sleep_expiry() {
    let now = Instant::now();
    let mut attention = Attention::default();
    pair(&mut attention, 1, now);
    let needs_you = row(TASK, 2, TaskState::NeedsYou, TaskRunOutcome::Interrupted);
    snapshot(&mut attention, 1, Some(needs_you.clone()), now, AT);
    let renamed = ThreadRow {
        title: "Renamed task".into(),
        ..needs_you
    };
    let later = now + Duration::from_millis(500);
    snapshot(&mut attention, 1, Some(renamed.clone()), later, AT + 700);
    assert_eq!(view(&attention, later, AT + 700).notice, Some(&renamed));
    assert_eq!(
        view(&attention, later, AT + 700).facts.run,
        Run::NeedsYou(now)
    );
    assert_eq!(
        view(&attention, later, AT + QUIET_MS).notice,
        Some(&renamed)
    );
    assert_eq!(view(&attention, later, AT + QUIET_MS + 1).notice, None);
    assert_eq!(
        attention.state(1, &renamed, wall(AT + QUIET_MS + 1)),
        Some(Status::Saved(TaskState::Sleeping))
    );
}

#[test]
fn an_unstored_follow_up_leaves_the_previous_done_visible_and_openable() {
    let now = Instant::now();
    let mut attention = Attention::default();
    pair(&mut attention, 1, now);
    let done = row(TASK, 2, TaskState::Done, TaskRunOutcome::Done);
    snapshot(&mut attention, 1, Some(done.clone()), now, AT);

    phase(&mut attention, 1, TASK, 3, Phase::Thinking, None);
    let stale = row(TASK, 1, TaskState::Done, TaskRunOutcome::Done);
    snapshot(&mut attention, 1, Some(stale), now, AT);
    assert_eq!(view(&attention, now, AT).facts.run, Run::Working);
    assert_eq!(view(&attention, now, AT).notice, None);
    assert_eq!(attention.acknowledge_open(1, &done, wall(AT)), None);

    phase(&mut attention, 1, TASK, 3, Phase::Failed, None);
    assert_eq!(view(&attention, now, AT).notice, Some(&done));
    assert_eq!(
        attention.state(1, &done, wall(AT)),
        Some(Status::Saved(TaskState::Done))
    );
    assert_eq!(
        attention.acknowledge_open(1, &done, wall(AT)),
        Some(ThreadOp::AcknowledgeDone {
            thread: TASK,
            run: RunId(2)
        })
    );
}

#[test]
fn a_committed_follow_up_retires_the_old_done_and_respects_foreground_feedback() {
    let now = Instant::now();
    let mut attention = Attention::default();
    pair(&mut attention, 1, now);
    let done = row(TASK, 2, TaskState::Done, TaskRunOutcome::Done);
    snapshot(&mut attention, 1, Some(done.clone()), now, AT);
    phase(
        &mut attention,
        1,
        TASK,
        3,
        Phase::Thinking,
        Some(RunOrigin::Typed { turn: 4 }),
    );
    snapshot(&mut attention, 1, None, now, AT);
    snapshot(&mut attention, 1, Some(done.clone()), now, AT);
    assert_eq!(view(&attention, now, AT).notice, None);
    assert_eq!(attention.acknowledge_open(1, &done, wall(AT)), None);
    assert_eq!(view(&attention, now, AT).facts.mood(now), Mood::Working);
    phase(&mut attention, 1, TASK, 3, Phase::Interrupted, None);
    assert_eq!(view(&attention, now, AT).facts, Facts::READY);
    assert_eq!(view(&attention, now, AT).notice, None);

    let needs_you = row(TASK, 3, TaskState::NeedsYou, TaskRunOutcome::Interrupted);
    snapshot(&mut attention, 1, Some(needs_you.clone()), now, AT);
    assert_eq!(view(&attention, now, AT).notice, Some(&needs_you));
    assert_eq!(view(&attention, now, AT).facts.run, Run::NeedsYou(now));
    assert_eq!(attention.acknowledge_open(1, &needs_you, wall(AT)), None);
    let foreground = Facts {
        run: Run::Done(now),
        ..Facts::READY
    };
    assert_eq!(attention.project(foreground, now, wall(AT)).notice, None);
    let after_hop = attention.project(foreground, now + DONE, wall(AT + 1500));
    assert_eq!(after_hop.notice, Some(&needs_you));
    assert_eq!(after_hop.facts.mood(now + DONE), Mood::NeedsYou);
    for (facts, mood) in [
        (
            Facts {
                listening: true,
                ..Facts::READY
            },
            Mood::Listening,
        ),
        (
            Facts {
                voice: Voice::Speaking,
                ..Facts::READY
            },
            Mood::Speaking,
        ),
        (
            Facts {
                run: Run::Thinking,
                ..Facts::READY
            },
            Mood::Thinking,
        ),
        (
            Facts {
                run: Run::Failed(now),
                ..Facts::READY
            },
            Mood::Failed,
        ),
    ] {
        let got = attention.project(facts, now, wall(AT));
        assert_eq!(got.facts.mood(now), mood);
        assert_eq!(got.notice, None);
    }
}

#[test]
fn committed_filing_without_a_run_is_needs_you_and_never_done_acknowledgeable() {
    let now = Instant::now();
    let mut attention = Attention::default();
    pair(&mut attention, 1, now);
    let mut filing = row(TASK, 2, TaskState::NeedsYou, TaskRunOutcome::Active);
    filing.task.as_mut().unwrap().latest_run = None;
    snapshot(&mut attention, 1, Some(filing.clone()), now, AT);
    assert_eq!(view(&attention, now, AT).notice, Some(&filing));
    assert_eq!(
        attention.state(1, &filing, wall(AT)),
        Some(Status::Saved(TaskState::NeedsYou))
    );
    assert_eq!(view(&attention, now, AT).facts.run, Run::NeedsYou(now));
    assert_eq!(attention.acknowledge_open(1, &filing, wall(AT)), None);
}

#[test]
fn a_delayed_completion_keeps_its_standing_title_without_playing_the_hop() {
    let now = Instant::now();
    let mut attention = Attention::default();
    pair(&mut attention, 1, now);
    let done = row(TASK, 2, TaskState::Done, TaskRunOutcome::Done);
    let ms = AT + 1_500;
    phase(&mut attention, 1, TASK, 2, Phase::Thinking, None);
    phase(&mut attention, 1, TASK, 2, Phase::Done, None);
    publish(
        &mut attention,
        1,
        Some(done.clone()),
        Some(done.clone()),
        now,
        ms,
    );
    assert_eq!(view(&attention, now, ms).notice, Some(&done));
    assert_eq!(view(&attention, now, ms).facts, Facts::READY);
    assert_eq!(
        attention.acknowledge_open(1, &done, wall(AT + QUIET_MS + 1)),
        None
    );
}

#[test]
fn completion_names_its_task_until_the_standing_blocker_returns_at_the_deadline() {
    let now = Instant::now();
    for completion_first in [false, true] {
        let mut attention = Attention::default();
        pair(&mut attention, 1, now);
        let blocker = ThreadRow {
            title: "Task A".into(),
            ..row(TASK, 2, TaskState::NeedsYou, TaskRunOutcome::Interrupted)
        };
        let done = ThreadRow {
            title: "Task B".into(),
            ..row(OTHER, 3, TaskState::Done, TaskRunOutcome::Done)
        };
        phase(&mut attention, 1, OTHER, 3, Phase::Thinking, None);
        if completion_first {
            publish(&mut attention, 1, None, Some(done.clone()), now, AT);
            snapshot(&mut attention, 1, Some(blocker.clone()), now, AT);
            phase(&mut attention, 1, OTHER, 3, Phase::Done, None);
        } else {
            snapshot(&mut attention, 1, Some(blocker.clone()), now, AT);
            phase(&mut attention, 1, OTHER, 3, Phase::Done, None);
            publish(
                &mut attention,
                1,
                Some(blocker.clone()),
                Some(done.clone()),
                now,
                AT,
            );
        }
        let deadline = now + Duration::from_millis(1500);
        publish(
            &mut attention,
            1,
            Some(blocker.clone()),
            Some(done),
            now + Duration::from_millis(500),
            AT,
        );
        let last = view(
            &attention,
            deadline.checked_sub(Duration::from_nanos(1)).unwrap(),
            AT + 1499,
        );
        assert_eq!(last.notice.map(|row| row.title.as_str()), Some("Task B"));
        assert_eq!(last.facts.run, Run::Done(now));
        assert_eq!(last.hop_ends, Some(deadline));

        let expired = view(&attention, deadline, AT + 1500);
        assert_eq!(expired.notice.map(|row| row.title.as_str()), Some("Task A"));
        assert_eq!(expired.facts.run, Run::NeedsYou(now));
        assert_eq!(expired.hop_ends, None);
    }
}

#[test]
fn exact_open_delete_and_newer_work_each_retire_the_hop_without_replay() {
    let now = Instant::now();
    for action in [0, 1, 2] {
        let mut attention = Attention::default();
        pair(&mut attention, 1, now);
        let blocker = row(TASK, 2, TaskState::NeedsYou, TaskRunOutcome::Failed);
        let done = row(OTHER, 3, TaskState::Done, TaskRunOutcome::Done);
        phase(&mut attention, 1, OTHER, 3, Phase::Thinking, None);
        phase(&mut attention, 1, OTHER, 3, Phase::Done, None);
        publish(
            &mut attention,
            1,
            Some(blocker.clone()),
            Some(done.clone()),
            now,
            AT,
        );
        assert_eq!(view(&attention, now, AT).notice, Some(&done));
        match action {
            0 => {
                let old = row(OTHER, 2, TaskState::Done, TaskRunOutcome::Done);
                assert_eq!(attention.acknowledge_open(1, &old, wall(AT)), None);
                assert_eq!(view(&attention, now, AT).notice, Some(&done));
                assert_eq!(
                    attention.acknowledge_open(1, &done, wall(AT)),
                    Some(ThreadOp::AcknowledgeDone {
                        thread: OTHER,
                        run: RunId(3)
                    })
                );
            }
            1 => {
                let deleted = |generation, run| LinkEvent::ThreadDeleted {
                    generation,
                    thread: OTHER,
                    outcome: Deleted::Removed,
                    last_run: Some(RunId(run)),
                };
                attention.apply(&deleted(0, 3), || (now, wall(AT)));
                attention.apply(&deleted(1, 2), || (now, wall(AT)));
                assert_eq!(view(&attention, now, AT).notice, Some(&done));
                attention.apply(&deleted(1, 3), || (now, wall(AT)));
                publish(
                    &mut attention,
                    1,
                    Some(done.clone()),
                    Some(done.clone()),
                    now,
                    AT,
                );
            }
            _ => {
                phase(&mut attention, 1, OTHER, 4, Phase::Thinking, None);
                assert_eq!(view(&attention, now, AT).facts.run, Run::Working);
                assert_eq!(view(&attention, now, AT).notice, None);
                phase(&mut attention, 1, OTHER, 4, Phase::Failed, None);
            }
        }
        assert_eq!(view(&attention, now, AT).notice, Some(&blocker));
        publish(
            &mut attention,
            1,
            Some(blocker.clone()),
            Some(done),
            now,
            AT,
        );
        assert_eq!(view(&attention, now, AT).notice, Some(&blocker));
    }
}

#[test]
fn task_titles_are_never_diagnostic_content() {
    let now = Instant::now();
    let mut attention = Attention::default();
    pair(&mut attention, 1, now);
    let mut done = row(TASK, 2, TaskState::Done, TaskRunOutcome::Done);
    done.title = "PRIVATE-TASK-918".into();
    let bytes = format!("{:?}", done.title.as_bytes());
    phase(&mut attention, 1, TASK, 2, Phase::Thinking, None);
    phase(&mut attention, 1, TASK, 2, Phase::Done, None);
    let event = LinkEvent::TaskAttention {
        generation: 1,
        task: Some(Box::new(done.clone())),
        completed: Some(Box::new(done)),
    };
    attention.apply(&event, || (now, wall(AT)));
    let projection = view(&attention, now, AT);
    assert_eq!(projection.facts.run, Run::Done(now));
    for formatted in [
        format!("{event:?}"),
        format!("{attention:?}"),
        format!("{projection:?}"),
    ] {
        assert!(!formatted.contains("PRIVATE-TASK-918"));
        assert!(!formatted.contains(&bytes));
    }
}
