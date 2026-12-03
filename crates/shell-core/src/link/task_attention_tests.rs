use kumochi_protocol::frame::{self, Pipe};
use kumochi_protocol::message::{
    ControlToShell, RunId, TaskFact, TaskRun, TaskRunOutcome, TaskState, ThreadId, ThreadKind,
    ThreadRow,
};

use super::LinkEvent;
use super::fixture::{attended_from, connected, next, patient};

#[test]
fn the_control_pipe_fences_committed_attention_and_its_clear_to_the_pair() {
    let link = attended_from("task-attention", 7);
    let events = patient(link.events);
    let session = connected(next(&events));
    let row = Box::new(ThreadRow {
        id: ThreadId(5),
        title: "A committed title".into(),
        updated_ms: 5,
        kind: ThreadKind::Thread,
        choice: None,
        task: Some(TaskFact {
            latest_run: Some(TaskRun {
                id: RunId(22),
                outcome: TaskRunOutcome::Done,
            }),
            last_activity_ms: 8,
            state: TaskState::Done,
        }),
    });

    for (expected, completion) in [(Some(row.clone()), None), (None, Some(row)), (None, None)] {
        frame::write(
            &mut &link.control,
            &ControlToShell::TaskAttention {
                task: expected.clone(),
                completed: completion.clone(),
            },
            Pipe::Control,
        )
        .expect("write the committed snapshot");
        let event = next(&events);
        assert!(event.stale(Some(7)));
        assert!(!event.stale(Some(session.generation())));
        let LinkEvent::TaskAttention {
            generation,
            task,
            completed,
        } = event
        else {
            panic!("the control frame must be delivered as task attention");
        };
        assert_eq!(generation, 8);
        assert_eq!(task, expected);
        assert_eq!(completed, completion);
    }
    drop(link.control);
    drop(link.data);
    assert!(link.link.join().expect("link joined"));
}
