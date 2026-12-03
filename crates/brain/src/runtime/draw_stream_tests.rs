use std::cell::RefCell;
use std::time::Duration;

use kumochi_protocol::frame::{self, Pipe};
use kumochi_protocol::message::{
    ConnectionKind, ControlToShell, DataToShell, Effort, ModelChoice, ModelInfo, ModelName,
    ModelSlug, Narration, OutputGeneration, PageEvent, PageEventKind, PageOf, RunId, SceneId,
    SegmentId, SegmentStart, SettingsOp, SpeechPcm, SpeechPromise, StepRef, ThreadId,
};
use serde_json::json;
use tokio::sync::{Notify, mpsc};
use tokio::time::timeout;

use super::data::DataQueue;
use super::{Brain, Link, Seen, window};
use crate::connections::model::sse::{Progress, Reader};
use crate::context::{ConnectionTag, InputItem, Role};
use crate::coordinator::{Availability, BuildKey, Effect, Input, Ready, StoreOp, Synthesized};
use crate::drawing::{Reply, Write};
use crate::engines::{CallId, EngineFailure, Finish, Opaque, ToolName, TurnEvent};
use crate::store::Store;
use crate::tap::Tap;
use crate::test_support::{self, Scratch};

const WAIT: Duration = Duration::from_secs(60);
const FIRST: &str = r#"{"records":[{"begin":{"v":1,"scene":"diagram","surface":"overlay","alt":"diagram"}},{"step":{"id":"s1","put":[{"shape":{"id":"a","kind":"rect","box":[0,0,10,10]}}]}}"#;
const SECOND: &str =
    r#",{"step":{"id":"s2","put":[{"shape":{"id":"b","kind":"rect","box":[20,0,10,10]}}]}}"#;
const THIRD: &str =
    r#",{"step":{"id":"s3","put":[{"shape":{"id":"c","kind":"rect","box":[40,0,10,10]}}]}}"#;
const MODEL: &str = "offline-model";

#[cfg(all(windows, debug_assertions))]
#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "the isolated fixture child is spawned under the shared spawn lock"
)]
async fn offline_sse_replay_dispatches_all_step_receipts() {
    use crate::connections::model::text_observation::draw_fixture;
    use crate::engines::responses::replay::{MODEL, Replay};
    use crate::runtime::Selected;
    use kumochi_protocol::constants::CONFIG_FILE;
    use std::process::{Command, Stdio};
    use std::sync::{Arc, Mutex};

    const CHILD: &str = "OFFLINE_DRAW_RECEIPT_CHILD";
    if std::env::var_os(CHILD).as_deref() != Some(std::ffi::OsStr::new("1")) {
        let spawn = crate::platform::spawn_lock();
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "runtime::draw_stream_tests::offline_sse_replay_dispatches_all_step_receipts",
            ])
            .env(CHILD, "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("isolated draw receipt fixture");
        drop(spawn);
        let output = child.wait_with_output().expect("draw receipt output");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed; 0 failed"),
            "{stdout}"
        );
        return;
    }

    let scratch = Scratch::new("offline-draw-replay");
    std::fs::create_dir(scratch.dir()).unwrap();
    std::fs::write(
        scratch.dir().join(CONFIG_FILE),
        format!("default_model = {{ model = \"{MODEL}\", effort = \"Low\", connection = \"ChatGpt\" }}\n"),
    ).unwrap();
    let rows = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&rows);
    let observation = draw_fixture(move |line| sink.lock().unwrap().push(line.to_owned()));
    let replay = Replay::new(&observation).unwrap();
    let mut brain = test_support::brain_on(
        &scratch,
        Selected::DrawReplay(Box::new(replay)),
        test_support::accounts(&scratch),
    );
    let (out, _controls) = mpsc::channel(64);
    let queue = RefCell::new(DataQueue::new(window()));
    let ready = Notify::new();
    let mut tap = Tap::from_env();
    let mut link = Link::new(&out, &queue, &ready, &mut tap);
    link.recovery = brain.describe(&mut link).expect("initial membership");
    let run = start(&mut brain, &mut link).await.run;
    let steps = ["plot", "timing-first", "timing-second", "timing-third"];
    let commits = timeout(WAIT, async {
        let mut commits = Vec::new();
        while commits.len() < steps.len() {
            let input = tokio::select! {
                input = brain.inputs.recv() => input,
                input = brain.engine_events.recv() => input,
            }
            .expect("the real brain's input pumps are live");
            apply(&mut brain, &mut link, input);
            for frame in frames(&queue) {
                if let DataToShell::SceneStepCommit {
                    run: owner,
                    scene,
                    index,
                    step,
                    ..
                } = frame
                {
                    assert_eq!(owner, run);
                    let narrated = step
                        .say
                        .as_ref()
                        .is_some_and(|say| !say.as_str().trim().is_empty());
                    commits.push((scene, index, step.id.as_str().to_owned(), narrated));
                }
            }
        }
        commits
    })
    .await
    .expect("offline Responses replay commits within the fixture deadline");
    let scene = commits[0].0;
    assert_eq!(
        commits,
        steps
            .into_iter()
            .zip(0..)
            .map(|(id, index)| (scene, index, id.to_owned(), index == 1))
            .collect::<Vec<_>>()
    );
    brain.close().await;
    observation.finish();
    assert_draw_receipt(&rows.lock().unwrap(), run, scene);
}

#[cfg(all(windows, debug_assertions))]
fn assert_draw_receipt(rows: &[String], run: kumochi_protocol::message::RunId, scene: SceneId) {
    assert_eq!(
        rows.len(),
        6,
        "header, four complete actual draw stamps, and final marker"
    );
    let pid = u64::from(std::process::id());
    let numeric = |line: &str, prefix: &str| {
        line.strip_prefix(prefix)
            .expect("row kind")
            .split(' ')
            .map(|field| field.parse::<u64>().expect("only numeric fields"))
            .collect::<Vec<_>>()
    };
    let ready = numeric(&rows[0], "ready ");
    let final_row = numeric(&rows[5], "final ");
    assert_eq!(&ready[..2], &[pid, 1]);
    assert_eq!(&final_row[..3], &[pid, 0, 0]);
    assert_eq!((ready.len(), final_row.len()), (3, 4));
    let mut call = None;
    for (index, row) in rows[1..5].iter().enumerate() {
        let step = numeric(row, "draw ");
        assert_eq!(step.len(), 10);
        assert_eq!(
            &step[..4],
            &[pid, run.0, scene.0, u64::try_from(index).unwrap()]
        );
        assert!(step[4] > 0);
        assert_eq!(*call.get_or_insert(step[5]), step[5]);
        assert!(ready[2] <= step[5] && step[5..].is_sorted() && step[9] <= final_row[3]);
    }
}

pub(super) fn brain(scratch: &Scratch) -> Brain {
    let mut brain = test_support::brain(scratch, "60000 text never");
    let pending = brain
        .config
        .stage(SettingsOp::SetDefaultModel(ModelChoice {
            model: ModelSlug::new(MODEL).expect("model slug"),
            effort: Effort::Low,
            connection: ConnectionKind::ChatGpt,
        }))
        .expect("scratch model choice");
    pending.write().expect("scratch settings");
    brain.config.commit(pending);
    brain.offline(provider_ready());
    brain
}

pub(super) fn provider_ready() -> Input {
    Input::Engines(
        ConnectionKind::ChatGpt,
        Availability::Ready(Ready {
            connection: ConnectionTag(0),
            models: vec![ModelInfo {
                slug: ModelSlug::new(MODEL).expect("model slug"),
                display_name: ModelName::new("Offline model").expect("model name"),
                supported_efforts: kumochi_protocol::message::EffortSet::new([
                    kumochi_protocol::message::Effort::Low,
                ]),
            }],
            trusted_draw: false,
            images: Vec::new(),
        }),
    )
}

fn apply(brain: &mut Brain, link: &mut Link<'_, '_>, input: Input) {
    let effects = brain.handle(input).expect("current input");
    brain.apply(effects, Some(link)).expect("runtime effects");
}

async fn reply(brain: &mut Brain) -> Input {
    timeout(WAIT, brain.inputs.recv())
        .await
        .expect("store reply deadline")
        .expect("store thread remains open")
}

async fn start(brain: &mut Brain, link: &mut Link<'_, '_>) -> BuildKey {
    start_on(brain, link, None).await.key
}

async fn start_on(
    brain: &mut Brain,
    link: &mut Link<'_, '_>,
    thread: Option<ThreadId>,
) -> crate::coordinator::ContextBuilt {
    apply(
        brain,
        link,
        Input::Turn {
            turn: 1,
            thread,
            text: "draw a diagram".into(),
        },
    );
    loop {
        let input = reply(brain).await;
        if let Input::ContextBuilt(built) = input {
            let request = &built.result.as_ref().expect("real context build").request;
            assert!(request.tools.iter().any(|tool| tool.name == "draw"));
            apply(brain, link, Input::ContextBuilt(built.clone()));
            assert_eq!(brain.coordinator.current_run(), Some(built.key.run));
            return built;
        }
        apply(brain, link, input);
    }
}

async fn step_landed(brain: &mut Brain, link: &mut Link<'_, '_>) -> SceneId {
    loop {
        let input = reply(brain).await;
        let scene = match &input {
            Input::DrawingWritten {
                reply: Ok(Reply::Step(scene)),
                ..
            } => Some(*scene),
            _ => None,
        };
        apply(brain, link, input);
        if let Some(scene) = scene {
            return scene;
        }
    }
}

async fn settled(brain: &mut Brain, link: &mut Link<'_, '_>) {
    timeout(WAIT, async {
        while !brain.coordinator.settled() {
            let input = reply(brain).await;
            apply(brain, link, input);
        }
    })
    .await
    .expect("closed run settlement deadline");
    assert_eq!(brain.coordinator.current_run(), None);
    assert_eq!(brain.coordinator.ending_runs(), 0);
    assert!(!brain.coordinator.drawing_in_flight());
    assert!(brain.round.is_none());
}

fn frames(queue: &RefCell<DataQueue>) -> Vec<DataToShell> {
    all_frames(queue)
        .into_iter()
        .filter(|message| {
            matches!(
                message,
                DataToShell::SceneBegin { .. }
                    | DataToShell::SceneStepCommit { .. }
                    | DataToShell::SceneEnd { .. }
            )
        })
        .collect()
}

fn all_frames(queue: &RefCell<DataQueue>) -> Vec<DataToShell> {
    let mut queue = queue.borrow_mut();
    let mut messages = Vec::new();
    while let Some(bytes) = queue.pop(std::time::Instant::now()) {
        let message = frame::read::<DataToShell>(&mut bytes.as_slice(), Pipe::Data)
            .expect("data frame")
            .expect("whole data frame");
        queue.wrote();
        messages.push(message);
    }
    messages
}

fn chat_text(frames: &[DataToShell], run: RunId) -> String {
    frames
        .iter()
        .filter_map(|frame| match frame {
            DataToShell::AssistantText { run: owner, delta } if *owner == run => {
                Some(delta.as_str())
            }
            _ => None,
        })
        .collect()
}

fn drawing_rows(conn: &rusqlite::Connection) -> Vec<String> {
    conn.prepare(
        "SELECT kind || coalesce(':' || json_extract(body, '$.step.id'), '')
         FROM events WHERE kind LIKE 'scene_%' ORDER BY id",
    )
    .expect("drawing history")
    .query_map([], |row| row.get(0))
    .expect("drawing rows")
    .collect::<Result<_, _>>()
    .expect("durable drawing history")
}

fn delta(bytes: &str) -> TurnEvent {
    TurnEvent::ToolArgsDelta {
        call: CallId::new("provider-draw").expect("call id"),
        delta: bytes.to_owned(),
    }
}

fn assert_staged_speech(messages: &[DataToShell], owner: RunId, segments: &[u32]) {
    let assigned: Vec<_> = messages
        .iter()
        .filter_map(|frame| match frame {
            DataToShell::SegmentQueued {
                run,
                step: Some(step),
                ..
            } if *run == owner => Some(step.index),
            _ => None,
        })
        .collect();
    assert_eq!(assigned, segments);
    let promises: Vec<_> = messages
        .iter()
        .filter_map(|frame| match frame {
            DataToShell::SceneStepCommit { run, speech, .. } if *run == owner => Some(*speech),
            _ => None,
        })
        .collect();
    let expected_promises = [0, 1, 2].map(|index| {
        segments.contains(&index).then_some(SpeechPromise {
            output_generation: OutputGeneration(1),
            segment: SegmentId(0),
        })
    });
    assert_eq!(promises, expected_promises);
}

async fn staged_say(brain: &mut Brain, narration: [&str; 2], expected: &[&str], segments: &[u32]) {
    let (out, mut controls) = mpsc::channel(64);
    let ready = Notify::new();
    let mut tap = Tap::from_env();
    let queue = RefCell::new(DataQueue::new(window()));
    let mut link = Link::new(&out, &queue, &ready, &mut tap);
    link.recovery = brain.describe(&mut link).expect("initial membership");
    let key = start(brain, &mut link).await;
    let thread = loop {
        let bytes = controls.try_recv().expect("the staged run is named");
        if let Some(ControlToShell::RunState { run, thread, .. }) =
            frame::read(&mut bytes.as_slice(), Pipe::Control).expect("control frame")
            && run == key.run
        {
            break thread;
        }
    };
    apply(
        brain,
        &mut link,
        Input::Engine {
            key,
            event: TurnEvent::ToolCallStarted {
                call: CallId::new("provider-draw").expect("call id"),
                name: ToolName::Draw,
            },
        },
    );
    let mut prefix = FIRST.split_once(",{\"step\"").expect("first record").0;
    for (index, say) in narration.into_iter().chain([" \t "]).enumerate() {
        let record = json!({"step":{
            "id": format!("s{index}"), "say": say,
            "put": [{"shape":{"id":format!("r{index}"),"kind":"rect","box":[index * 20,0,10,10]}}]
        }});
        let args = format!("{prefix},{record}");
        prefix = "";
        apply(
            brain,
            &mut link,
            Input::Engine {
                key,
                event: delta(&args),
            },
        );
        step_landed(brain, &mut link).await;
    }
    let messages = all_frames(&queue);
    let paragraphs = expected
        .iter()
        .enumerate()
        .map(|(at, text)| {
            if at == 0 {
                (*text).to_owned()
            } else {
                format!("\n\n{text}")
            }
        })
        .collect::<Vec<_>>();
    let live: Vec<_> = messages
        .iter()
        .filter_map(|frame| match frame {
            DataToShell::AssistantText { run, delta } if *run == key.run => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_staged_speech(&messages, key.run, segments);
    assert_eq!(live, paragraphs, "Chat lines from the live steps");

    brain.offline(Input::ShellLost);
    settled(brain, &mut link).await;
    let queue = RefCell::new(DataQueue::new(window()));
    brain.coordinator.begin_session();
    let mut link = Link::new(&out, &queue, &ready, &mut tap);
    link.recovery = brain.describe(&mut link).expect("reconnect membership");
    brain.queue_recovery(&mut link).expect("snapshot");
    let snapshots = all_frames(&queue);
    assert!(matches!(
        snapshots.as_slice(),
        [DataToShell::SceneSnapshotV1 { .. }]
    ));
    let lines = read_chat_page(brain, &mut link, thread, 1).await;
    assert_eq!(
        lines
            .iter()
            .map(|event| event.text.as_str())
            .collect::<Vec<_>>(),
        paragraphs,
    );
    assert!(lines.iter().all(|event| event.run == Some(key.run)));
    assert_eq!(read_chat_page(brain, &mut link, thread, 2).await, lines);
}

async fn read_chat_page(
    brain: &mut Brain,
    link: &mut Link<'_, '_>,
    thread: ThreadId,
    request: u32,
) -> Vec<PageEvent> {
    let key = link
        .queue
        .borrow_mut()
        .admit_page(1, request)
        .expect("admit");
    apply(
        brain,
        link,
        Input::ReadPage {
            key,
            page: PageOf::Events {
                thread,
                before: None,
            },
        },
    );
    let input = reply(brain).await;
    apply(brain, link, input);
    let mut page = all_frames(link.queue);
    assert_eq!(page.len(), 1);
    let DataToShell::Page {
        request: got,
        thread: of,
        events,
        next: None,
    } = page.pop().expect("page")
    else {
        panic!("expected one complete history page");
    };
    assert_eq!((got, of), (request, thread));
    events
        .into_iter()
        .rev()
        .filter(|event| event.kind == PageEventKind::AssistantText)
        .collect()
}

fn submit_unspoken_step(brain: &mut Brain, link: &mut Link<'_, '_>, key: BuildKey) -> String {
    submit_narrating_step(brain, link, key, "One Chat line.")
}

fn submit_narrating_step(
    brain: &mut Brain,
    link: &mut Link<'_, '_>,
    key: BuildKey,
    say: &str,
) -> String {
    apply(
        brain,
        link,
        Input::Engine {
            key,
            event: TurnEvent::ToolCallStarted {
                call: CallId::new("provider-draw").expect("call id"),
                name: ToolName::Draw,
            },
        },
    );
    let record = FIRST.replace(
        "\"id\":\"s1\",",
        &format!("\"id\":\"s1\",\"say\":{},", json!(say)),
    );
    apply(
        brain,
        link,
        Input::Engine {
            key,
            event: delta(&record),
        },
    );
    record
}

async fn first_unspoken_write(brain: &mut Brain, link: &mut Link<'_, '_>) -> Input {
    let key = start(brain, link).await;
    apply(
        brain,
        link,
        Input::Engine {
            key,
            event: TurnEvent::TextDelta("Unflushed prefix.".into()),
        },
    );
    submit_unspoken_step(brain, link, key);
    loop {
        let input = reply(brain).await;
        if matches!(
            input,
            Input::DrawingWritten {
                reply: Ok(Reply::Step(_)) | Err(()),
                ..
            }
        ) {
            return input;
        }
        apply(brain, link, input);
    }
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "the offline child is spawned under platform::spawn_lock"
)]
async fn unspoken_crash_keeps_the_step_without_an_unsettled_reply() {
    const CHILD: &str = "KUMOCHI_TEST_UNSPOKEN_CRASH_DIR";
    if let Some(root) = std::env::var_os(CHILD) {
        let root = std::path::PathBuf::from(root);
        let scratch = Scratch::under(&root, "child");
        let mut brain = brain(&scratch);
        let (out, _controls) = mpsc::channel(64);
        let ready = Notify::new();
        let mut tap = Tap::from_env();
        let queue = RefCell::new(DataQueue::new(window()));
        let mut link = Link::new(&out, &queue, &ready, &mut tap);
        link.recovery = brain.describe(&mut link).expect("initial membership");
        let receipt = first_unspoken_write(&mut brain, &mut link).await;
        assert!(matches!(
            receipt,
            Input::DrawingWritten {
                reply: Ok(Reply::Step(_)),
                ..
            }
        ));
        apply(&mut brain, &mut link, receipt);
        let run = brain.coordinator.current_run().expect("unsettled run");
        assert_eq!(
            chat_text(&all_frames(&queue), run),
            "Unflushed prefix.\n\nOne Chat line."
        );
        std::fs::write(
            root.join("writing-marker"),
            scratch.db().as_os_str().to_str().expect("test path"),
        )
        .expect("signal the committed step");
        std::fs::rename(root.join("writing-marker"), root.join("committed"))
            .expect("publish marker");
        tokio::time::sleep(WAIT * 2).await;
        return;
    }
    let scratch = Scratch::new("unspoken-crash-parent");
    std::fs::create_dir_all(scratch.dir()).expect("private parent scratch");
    let mut child = {
        let _spawning = crate::platform::spawn_lock();
        std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", "runtime::draw_stream_tests::unspoken_crash_keeps_the_step_without_an_unsettled_reply"])
            .env(CHILD, scratch.dir())
            .spawn()
            .expect("child fixture")
    };
    let marker = scratch.dir().join("committed");
    let deadline = std::time::Instant::now() + WAIT;
    let ready = loop {
        if marker.exists() {
            break true;
        }
        if child.try_wait().expect("child status").is_some()
            || std::time::Instant::now() >= deadline
        {
            break false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    if child.try_wait().expect("child status").is_none() {
        child.kill().expect("kill the owned fixture");
    }
    let status = child.wait().expect("reap the owned fixture");
    test_support::propagate_scratch_publication(status);
    assert!(!status.success());
    assert!(ready, "the child reached the commit before it was killed");
    let db = std::fs::read_to_string(marker).expect("committed store path");
    let mut store = Store::open(std::path::Path::new(&db)).expect("reopen after crash");
    store.recover().expect("crash recovery");
    assert_eq!(
        drawing_rows(store.conn_for_tests()),
        ["scene_begin", "scene_step:s1"]
    );
    let DataToShell::Page { events, .. } = store
        .pages()
        .read_page(
            1,
            PageOf::Events {
                thread: ThreadId(2),
                before: None,
            },
        )
        .expect("recovered Chat page")
    else {
        panic!("expected a page")
    };
    assert!(
        !events
            .iter()
            .any(|event| event.kind == PageEventKind::AssistantText)
    );
}

#[tokio::test]
async fn unspoken_reply_write_failure_keeps_the_already_committed_step() {
    let scratch = Scratch::new("unspoken-atomic-failure");
    let mut brain = brain(&scratch);
    let conn = rusqlite::Connection::open(scratch.db()).expect("fixture database");
    conn.execute_batch(
        "CREATE TRIGGER fail_chat BEFORE INSERT ON events
         WHEN new.kind = 'assistant_text' AND trim(new.text, char(10)) = 'One Chat line.'
         BEGIN SELECT RAISE(ABORT, 'fixture narration failure'); END;",
    )
    .expect("install fault");
    let (out, _controls) = mpsc::channel(64);
    let ready = Notify::new();
    let mut tap = Tap::from_env();
    let queue = RefCell::new(DataQueue::new(window()));
    let mut link = Link::new(&out, &queue, &ready, &mut tap);
    link.recovery = brain.describe(&mut link).expect("initial membership");
    let input = first_unspoken_write(&mut brain, &mut link).await;
    assert!(matches!(
        input,
        Input::DrawingWritten {
            reply: Ok(Reply::Step(_)),
            ..
        }
    ));
    apply(&mut brain, &mut link, input);
    brain.offline(Input::ShellLost);
    settled(&mut brain, &mut link).await;
    brain.close().await;
    assert_eq!(drawing_rows(&conn), ["scene_begin", "scene_step:s1"]);
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM events WHERE kind = 'assistant_text'",
            [],
            |row| row.get::<_, u32>(0)
        )
        .expect("count"),
        0
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one real write race covers live Chat, history and the next request"
)]
async fn unspoken_line_preserves_reply_order_while_the_drawing_write_is_held() {
    let scratch = Scratch::new("unspoken-order");
    let mut brain = brain(&scratch);
    let mut observed = brain.observe();
    let (out, _controls) = mpsc::channel(64);
    let ready = Notify::new();
    let mut tap = Tap::from_env();
    let queue = RefCell::new(DataQueue::new(window()));
    let mut link = Link::new(&out, &queue, &ready, &mut tap);
    link.recovery = brain.describe(&mut link).expect("initial membership");
    let key = start(&mut brain, &mut link).await;
    let prefix = "Before the drawing.";
    let between = "Between the steps.";
    let expected =
        "Before the drawing.\n\nOne Chat line.\n\nBetween the steps.\n\nA second Chat line.";
    apply(
        &mut brain,
        &mut link,
        Input::Engine {
            key,
            event: TurnEvent::TextDelta(prefix.into()),
        },
    );
    let release = brain.hold_store(|op| {
        matches!(
            op,
            StoreOp::Drawing {
                write: Write::Step { revision: 1, .. },
                ..
            }
        )
    });
    let record = submit_unspoken_step(&mut brain, &mut link, key);
    let input = reply(&mut brain).await;
    assert!(matches!(
        input,
        Input::DrawingWritten {
            reply: Ok(Reply::Lookup(None)),
            ..
        }
    ));
    apply(&mut brain, &mut link, input);
    let serial = timeout(WAIT, async {
        loop {
            if let Seen::StoreOpStarted(StoreOp::Drawing {
                serial,
                write: Write::Step { revision: 1, .. },
            }) = observed.recv().await.expect("store observation")
            {
                break serial;
            }
        }
    })
    .await
    .expect("first step at the real write gate");
    apply(
        &mut brain,
        &mut link,
        Input::Engine {
            key,
            event: TurnEvent::TextDelta(between.into()),
        },
    );
    let early = all_frames(&queue);
    assert_eq!(chat_text(&early, key.run), prefix);
    release.send(()).expect("release the step write");
    let scene = step_landed(&mut brain, &mut link).await;
    assert!(
        brain
            .handle(Input::DrawingWritten {
                serial,
                reply: Ok(Reply::Step(scene))
            })
            .is_none()
    );
    apply(
        &mut brain,
        &mut link,
        Input::Drawing(crate::drawing::Input::StepReady {
            run: key.run,
            scene,
            index: 0,
        }),
    );
    let second = SECOND.replace(
        "\"id\":\"s2\",",
        "\"id\":\"s2\",\"say\":\"A second Chat line.\",",
    );
    apply(
        &mut brain,
        &mut link,
        Input::Engine {
            key,
            event: delta(&second),
        },
    );
    assert_eq!(step_landed(&mut brain, &mut link).await, scene);
    apply(
        &mut brain,
        &mut link,
        Input::Drawing(crate::drawing::Input::StepReady {
            run: key.run,
            scene,
            index: 1,
        }),
    );
    let end = r#",{"end":{}}]}"#;
    let args = format!("{record}{second}{end}");
    let provider_prefix = json!({"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":prefix}]});
    let provider_call = json!({"type":"function_call","id":"item-draw","call_id":"provider-draw",
        "name":"draw","arguments":args});
    let provider_between = json!({"type":"message","role":"assistant","content":[
        {"type":"output_text","text":between},
        {"type":"refusal","refusal":"fixture non-text output"},
        {"type":"output_text","text":"Final-only words."}
    ]});
    let call = CallId::new("provider-draw").expect("call id");
    apply(
        &mut brain,
        &mut link,
        Input::Engine {
            key,
            event: delta(end),
        },
    );
    apply(
        &mut brain,
        &mut link,
        Input::Engine {
            key,
            event: TurnEvent::ToolCallReady {
                call,
                args: args.clone(),
            },
        },
    );
    for (index, item) in [&provider_prefix, &provider_call, &provider_between]
        .into_iter()
        .enumerate()
    {
        let item =
            Opaque::new(serde_json::to_vec(&item).expect("fixture JSON")).expect("fixture item");
        let index = u32::try_from(index).expect("fixture index");
        apply(
            &mut brain,
            &mut link,
            Input::Engine {
                key,
                event: TurnEvent::OutputItem { index, item },
            },
        );
    }
    apply(
        &mut brain,
        &mut link,
        Input::Engine {
            key,
            event: TurnEvent::Finished(Finish::Completed),
        },
    );
    timeout(WAIT, async {
        while brain.coordinator.current_run().is_some() || brain.coordinator.ending_runs() != 0 {
            let input = reply(&mut brain).await;
            apply(&mut brain, &mut link, input);
        }
    })
    .await
    .expect("the clean draw ends the run");
    apply(
        &mut brain,
        &mut link,
        Input::Turn {
            turn: 2,
            thread: Some(ThreadId(2)),
            text: "next".into(),
        },
    );
    let next = timeout(WAIT, async {
        loop {
            let input = reply(&mut brain).await;
            if let Input::ContextBuilt(built) = input {
                break built.result.expect("next model context").request.input;
            }
            apply(&mut brain, &mut link, input);
        }
    })
    .await
    .expect("next request");
    let live = early
        .into_iter()
        .chain(all_frames(&queue))
        .filter_map(|message| match message {
            DataToShell::AssistantText { run, delta } if run == key.run => {
                Some(delta.into_string())
            }
            _ => None,
        })
        .collect::<String>();
    let history = read_chat_page(&mut brain, &mut link, ThreadId(2), 1).await;
    let stored: String = history.iter().map(|event| event.text.as_str()).collect();
    let replay: Vec<serde_json::Value> = next
        .into_iter()
        .filter_map(|item| match item {
            InputItem::Message {
                role: Role::Assistant,
                text,
            } => Some(json!({"local":text})),
            InputItem::Native(item) => {
                Some(serde_json::from_slice(item.bytes()).expect("native input"))
            }
            InputItem::FunctionOutput { call, .. } => Some(json!({"result":call.as_str()})),
            _ => None,
        })
        .collect();
    brain.offline(Input::ShellLost);
    brain.close().await;
    assert_eq!((live.as_str(), stored.as_str()), (expected, expected));
    assert_eq!(
        replay,
        [
            provider_prefix,
            provider_call,
            json!({"local":"\n\nOne Chat line.\n\nA second Chat line."}),
            provider_between,
            json!({"result":"provider-draw"}),
        ]
    );
}

#[tokio::test]
async fn unspoken_receipt_publishes_chat_after_presenter_retires_scene() {
    Box::pin(held_say_with_interruption(BeforeReceipt::Retired)).await;
}

#[tokio::test]
async fn unspoken_held_receipt_does_not_lose_accepted_ordinary_text_on_shell_loss() {
    Box::pin(held_say_with_interruption(BeforeReceipt::ShellLost)).await;
}

enum BeforeReceipt {
    Retired,
    ShellLost,
}

#[expect(
    clippy::too_many_lines,
    reason = "both cases share the real held receipt and wire fixture"
)]
async fn held_say_with_interruption(before: BeforeReceipt) {
    const PREFIX: &str = "Before the second step.";
    const SUFFIX: &str = "After the second step.";
    const SAY: &str = "Narration of the second step.";
    let shell_lost = matches!(before, BeforeReceipt::ShellLost);
    let scratch = Scratch::new(if shell_lost {
        "unspoken-shell-lost"
    } else {
        "unspoken-retired"
    });
    let mut brain = brain(&scratch);
    let mut observed = brain.observe();
    let (out, _controls) = mpsc::channel(64);
    let ready = Notify::new();
    let mut tap = Tap::from_env();
    let queue = RefCell::new(DataQueue::new(window()));
    let mut link = Link::new(&out, &queue, &ready, &mut tap);
    link.recovery = brain.describe(&mut link).expect("initial membership");
    let key = start(&mut brain, &mut link).await;
    for event in [
        TurnEvent::ToolCallStarted {
            call: CallId::new("provider-draw").expect("call id"),
            name: ToolName::Draw,
        },
        delta(FIRST),
        TurnEvent::TextDelta(PREFIX.into()),
    ] {
        apply(&mut brain, &mut link, Input::Engine { key, event });
    }
    let scene = step_landed(&mut brain, &mut link).await;
    let release = brain.hold_store(|op| {
        matches!(
            op,
            StoreOp::Drawing {
                write: Write::Step { revision: 2, .. },
                ..
            }
        )
    });
    let second = SECOND.replace(
        "\"id\":\"s2\",",
        &format!("\"id\":\"s2\",\"say\":{},", json!(SAY)),
    );
    apply(
        &mut brain,
        &mut link,
        Input::Engine {
            key,
            event: delta(&second),
        },
    );
    timeout(WAIT, async {
        while !matches!(
            observed.recv().await.expect("store observation"),
            Seen::StoreOpStarted(StoreOp::Drawing {
                write: Write::Step { revision: 2, .. },
                ..
            })
        ) {}
    })
    .await
    .expect("second step reaches the real write gate");
    apply(
        &mut brain,
        &mut link,
        Input::Engine {
            key,
            event: TurnEvent::TextDelta(SUFFIX.into()),
        },
    );
    assert_eq!(chat_text(&all_frames(&queue), key.run), PREFIX);
    if shell_lost {
        brain.offline(Input::ShellLost);
    } else {
        apply(
            &mut brain,
            &mut link,
            Input::Drawing(crate::drawing::Input::SceneFailed { scene }),
        );
        assert_eq!(brain.coordinator.current_run(), Some(key.run));
    }
    release.send(()).expect("release second step");
    if shell_lost {
        settled(&mut brain, &mut link).await;
    } else {
        assert_eq!(step_landed(&mut brain, &mut link).await, scene);
    }
    let late = all_frames(&queue);
    if !shell_lost {
        assert!(
            !late
                .iter()
                .any(|frame| matches!(frame, DataToShell::SceneStepCommit { index: 1, .. }))
        );
        brain.offline(Input::ShellLost);
        settled(&mut brain, &mut link).await;
    }
    brain.close().await;
    let store = Store::open(&scratch.db()).expect("reopen the stored partial reply");
    let (page, _) = store
        .pages()
        .events_page(ThreadId(2), None, 20)
        .expect("history");
    let history = page
        .iter()
        .rev()
        .filter(|event| event.kind == PageEventKind::AssistantText)
        .map(|event| event.text.as_str())
        .collect::<String>();
    if shell_lost {
        assert_eq!(chat_text(&late, key.run), "");
        assert_eq!(history, format!("{PREFIX}{SUFFIX}"));
    } else {
        let expected = format!("\n\n{SAY}\n\n{SUFFIX}");
        assert_eq!(chat_text(&late, key.run), expected);
        assert_eq!(history, format!("{PREFIX}{expected}"));
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one real source deletion checks rebuilt request, page and search"
)]
async fn unspoken_invalidated_attempt_leaves_no_reply_in_rebuild_history_or_search() {
    const MAIN: ThreadId = ThreadId(1);
    const SOURCE: ThreadId = ThreadId(2);
    const PREFIX: &str = "discardprefixmarker";
    const NARRATION: &str = "discardnarrationmarker";
    let scratch = Scratch::new("unspoken-delete-source");
    let mut store = Store::open(&scratch.db()).expect("scratch store");
    store.recover().expect("main thread");
    store
        .begin_turn(SOURCE, Some("Source"), RunId(1), "original source")
        .expect("source turn");
    store
        .end_run(SOURCE, RunId(1), &[], crate::store::RunEnd::Done)
        .expect("settled source");
    store
        .begin_turn(MAIN, None, RunId(2), "Recall the source")
        .expect("prior main turn");
    store.append_round(
        (MAIN, RunId(2)), crate::context::Route { kind: ConnectionKind::ChatGpt, tag: ConnectionTag(0) },
        None,
        &[Opaque::new(br#"{"type":"function_call","call_id":"read-source","name":"read_history","arguments":"{}"}"#.to_vec()).expect("prior call")],
        &[(CallId::new("read-source").expect("prior id"), crate::dispatch::ToolOutput::Recall(
            crate::recall::Selection::Read { task: SOURCE.0, first_shown: Some(1), last_shown: Some(1), cut: None, next: None }
        ))],
    ).expect("real source reference");
    store
        .end_run(MAIN, RunId(2), &[], crate::store::RunEnd::Done)
        .expect("settled prior turn");
    drop(store);
    let mut brain = brain(&scratch);
    let (out, _controls) = mpsc::channel(64);
    let ready = Notify::new();
    let mut tap = Tap::from_env();
    let queue = RefCell::new(DataQueue::new(window()));
    let mut link = Link::new(&out, &queue, &ready, &mut tap);
    link.recovery = brain.describe(&mut link).expect("initial membership");
    let first = start_on(&mut brain, &mut link, Some(MAIN)).await;
    assert!(
        first
            .result
            .expect("admitted request")
            .sources
            .contains(&SOURCE)
    );
    let key = first.key;
    apply(
        &mut brain,
        &mut link,
        Input::Engine {
            key,
            event: TurnEvent::TextDelta(PREFIX.into()),
        },
    );
    let _ = submit_narrating_step(&mut brain, &mut link, key, NARRATION);
    step_landed(&mut brain, &mut link).await;
    assert_eq!(
        chat_text(&all_frames(&queue), key.run),
        format!("{PREFIX}\n\n{NARRATION}")
    );
    apply(
        &mut brain,
        &mut link,
        Input::Delete {
            thread: SOURCE,
            after_turns: 1,
            resend: false,
        },
    );
    let rebuilt = timeout(WAIT, async {
        loop {
            let input = reply(&mut brain).await;
            if let Input::ContextBuilt(built) = input {
                assert_eq!((built.key.run, built.key.round), (key.run, key.round));
                assert_ne!(built.key.attempt, key.attempt);
                let made = built.result.as_ref().expect("replacement request");
                assert!(!made.sources.contains(&SOURCE));
                let encoded = crate::engines::responses::body(&made.request)
                    .expect("real offline request payload")
                    .to_string();
                apply(&mut brain, &mut link, Input::ContextBuilt(built));
                break encoded;
            }
            apply(&mut brain, &mut link, input);
        }
    })
    .await
    .expect("real rebuilt request");
    brain.offline(Input::ShellLost);
    settled(&mut brain, &mut link).await;
    brain.close().await;
    let store = Store::open(&scratch.db()).expect("reopen surviving thread");
    let (page, _) = store
        .pages()
        .events_page(MAIN, None, 20)
        .expect("surviving history");
    let has_markers = [PREFIX, NARRATION].map(|marker| {
        (
            rebuilt.contains(marker),
            page.iter().any(|event| event.text.contains(marker)),
            !store
                .pages()
                .search_ids(marker)
                .expect("real search")
                .is_empty(),
        )
    });
    assert_eq!(has_markers, [(false, false, false); 2]);
}

#[tokio::test]
async fn a_plain_queued_pair_hears_a_speech_step_as_a_plain_segment() {
    let scratch = Scratch::new("plain-queued-say");
    let mut brain = brain(&scratch);
    brain.offline(Input::SpokenReplies { loaded: true });
    let (out, _controls) = mpsc::channel(64);
    let queue = RefCell::new(DataQueue::new(window()));
    let ready = Notify::new();
    let mut tap = Tap::from_env();
    let registration = std::cell::Cell::new(super::Registration::Awaiting);
    let mut link = Link::new(&out, &queue, &ready, &mut tap);
    link.registration = Some(&registration);
    link.recovery = brain.describe(&mut link).expect("initial membership");
    let output = OutputGeneration(17);
    let register = kumochi_protocol::message::ControlToBrain::QueuedAudioOutput(
        24_000,
        output,
        Narration::Plain,
    );
    assert!(matches!(
        brain.control_frame(register, 0, &mut link, &mut None),
        Ok(None)
    ));
    let key = start(&mut brain, &mut link).await;
    submit_narrating_step(&mut brain, &mut link, key, "Narrate this.");
    let scene = step_landed(&mut brain, &mut link).await;

    let frames = all_frames(&queue);
    let commits: Vec<_> = frames
        .iter()
        .filter_map(|frame| match frame {
            DataToShell::SceneStepCommit { run, speech, .. } => Some((*run, *speech)),
            _ => None,
        })
        .collect();
    assert_eq!(
        commits,
        [(key.run, None)],
        "no speech promise on a Plain pair"
    );
    let announced: Vec<_> = frames
        .iter()
        .filter_map(|frame| match frame {
            DataToShell::SegmentQueued {
                run,
                segment,
                step,
                start,
                output_generation,
            } => Some((*run, *segment, *step, *start, *output_generation)),
            _ => None,
        })
        .collect();
    assert_eq!(
        announced,
        [(
            key.run,
            SegmentId(0),
            Some(StepRef { scene, index: 0 }),
            SegmentStart::Plain,
            output
        )],
        "the step's line is an ordinary Plain segment"
    );
    brain.close().await;
}

#[tokio::test]
async fn a_conducted_registration_promises_the_step_and_times_a_later_pump() {
    use crate::voice::pump::Pump;
    use crate::voice::tts::{Engine, TtsError, TtsHandle};

    struct Silence;
    impl Engine for Silence {
        type Stream = std::iter::Empty<Result<Vec<f32>, TtsError>>;
        fn stream(&self, _text: &str) -> Result<Self::Stream, TtsError> {
            Ok(std::iter::empty())
        }
    }

    let scratch = Scratch::new("conducted-queued-say");
    let mut brain = brain(&scratch);
    brain.offline(Input::SpokenReplies { loaded: true });
    let (out, _controls) = mpsc::channel(64);
    let queue = RefCell::new(DataQueue::new(window()));
    let ready = Notify::new();
    let mut tap = Tap::from_env();
    let registration = std::cell::Cell::new(super::Registration::Awaiting);
    let mut link = Link::new(&out, &queue, &ready, &mut tap);
    link.registration = Some(&registration);
    link.recovery = brain.describe(&mut link).expect("initial membership");
    let output = OutputGeneration(17);
    let register = kumochi_protocol::message::ControlToBrain::QueuedAudioOutput(
        24_000,
        output,
        Narration::Conducted,
    );
    assert!(brain.pump.is_none());
    assert!(matches!(
        brain.control_frame(register, 0, &mut link, &mut None),
        Ok(None)
    ));
    let (reports, _) = crate::voice::Reports::new();
    let tts = TtsHandle::spawn_with(
        tokio::runtime::Handle::current(),
        reports,
        |_: &std::path::Path| Ok(Silence),
    )
    .expect("synthetic owner");
    tts.load("models".into(), 1);
    brain.pump = Some(Pump::new(tts));
    let key = start(&mut brain, &mut link).await;
    tokio::time::pause();
    apply(
        &mut brain,
        &mut link,
        Input::Engine {
            key,
            event: TurnEvent::TextDelta("Ready now. ".into()),
        },
    );
    let due = brain.pump.as_ref().and_then(Pump::first_pcm_deadline);
    assert_eq!(
        due.map(|due| due.at),
        Some(tokio::time::Instant::now() + Duration::from_secs(5)),
        "a conducted Speak is timed"
    );
    tokio::time::resume();
    submit_narrating_step(&mut brain, &mut link, key, "Narrate this.");
    let scene = step_landed(&mut brain, &mut link).await;
    let frames = all_frames(&queue);
    let commits: Vec<_> = frames
        .iter()
        .filter_map(|frame| match frame {
            DataToShell::SceneStepCommit { run, speech, .. } => Some((*run, *speech)),
            _ => None,
        })
        .collect();
    let promise = SpeechPromise {
        output_generation: output,
        segment: SegmentId(1),
    };
    assert_eq!(commits, [(key.run, Some(promise))]);
    let announced: Vec<_> = frames
        .iter()
        .filter_map(|frame| match frame {
            DataToShell::SegmentQueued {
                run,
                segment,
                step,
                start,
                output_generation,
            } => Some((*run, *segment, *step, *start, *output_generation)),
            _ => None,
        })
        .collect();
    assert_eq!(
        announced,
        [
            (key.run, SegmentId(0), None, SegmentStart::Plain, output),
            (
                key.run,
                SegmentId(1),
                Some(StepRef { scene, index: 0 }),
                SegmentStart::Speech,
                output
            )
        ]
    );
    brain.close().await;
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "a real run makes the scene, reconnects and draws on it again"
)]
async fn a_turn_on_a_recovered_scene_queues_its_snapshot_before_the_promise() {
    use crate::voice::pump::Pump;
    use crate::voice::tts::{Engine, TtsError, TtsHandle};

    struct Silence;
    impl Engine for Silence {
        type Stream = std::iter::Empty<Result<Vec<f32>, TtsError>>;
        fn stream(&self, _text: &str) -> Result<Self::Stream, TtsError> {
            Ok(std::iter::empty())
        }
    }

    let scratch = Scratch::new("recovered-scene-promise");
    let mut brain = brain(&scratch);
    brain.offline(Input::SpokenReplies { loaded: true });
    let (out, mut controls) = mpsc::channel(64);
    let ready = Notify::new();
    let mut tap = Tap::from_env();
    let queue = RefCell::new(DataQueue::new(window()));
    let mut link = Link::new(&out, &queue, &ready, &mut tap);
    link.recovery = brain.describe(&mut link).expect("initial membership");
    let key = start(&mut brain, &mut link).await;
    let thread = loop {
        let bytes = controls.try_recv().expect("the first run is named");
        if let Some(ControlToShell::RunState { run, thread, .. }) =
            frame::read(&mut bytes.as_slice(), Pipe::Control).expect("control frame")
            && run == key.run
        {
            break thread;
        }
    };
    submit_unspoken_step(&mut brain, &mut link, key);
    let scene = step_landed(&mut brain, &mut link).await;
    brain.offline(Input::ShellLost);
    settled(&mut brain, &mut link).await;

    let queue = RefCell::new(DataQueue::new(window()));
    brain.coordinator.begin_session();
    let registration = std::cell::Cell::new(super::Registration::Awaiting);
    let mut link = Link::new(&out, &queue, &ready, &mut tap);
    link.registration = Some(&registration);
    link.recovery = brain.describe(&mut link).expect("reconnect membership");
    let register = kumochi_protocol::message::ControlToBrain::QueuedAudioOutput(
        24_000,
        OutputGeneration(17),
        Narration::Conducted,
    );
    assert!(matches!(
        brain.control_frame(register, 0, &mut link, &mut None),
        Ok(None)
    ));
    let (reports, _) = crate::voice::Reports::new();
    let tts = TtsHandle::spawn_with(
        tokio::runtime::Handle::current(),
        reports,
        |_: &std::path::Path| Ok(Silence),
    )
    .expect("synthetic owner");
    tts.load("models".into(), 1);
    brain.pump = Some(Pump::new(tts));
    let key = start_on(&mut brain, &mut link, Some(thread)).await.key;
    apply(
        &mut brain,
        &mut link,
        Input::Engine {
            key,
            event: TurnEvent::ToolCallStarted {
                call: CallId::new("provider-draw").expect("call id"),
                name: ToolName::Draw,
            },
        },
    );
    let begin = FIRST.split_once(",{\"step\"").expect("first record").0;
    let record = json!({"step":{
        "id": "s2", "say": "Narrate this.",
        "put": [{"shape":{"id":"b","kind":"rect","box":[20,0,10,10]}}]
    }});
    apply(
        &mut brain,
        &mut link,
        Input::Engine {
            key,
            event: delta(&format!("{begin},{record}")),
        },
    );
    assert_eq!(step_landed(&mut brain, &mut link).await, scene);
    while Brain::feeds(&link) {
        brain.queue_recovery(&mut link).expect("snapshot");
    }
    let order: Vec<_> = all_frames(&queue)
        .into_iter()
        .filter_map(|frame| match frame {
            DataToShell::SceneSnapshotV1 { chunk } if chunk.scene == scene => {
                Some(("snapshot", u32::from(chunk.ordinal), chunk.last))
            }
            DataToShell::SceneStepCommit {
                scene: owner,
                index,
                speech,
                ..
            } if owner == scene => Some(("commit", index, speech.is_some())),
            _ => None,
        })
        .collect();
    assert_eq!(order, [("snapshot", 0, true), ("commit", 1, true)]);
    brain.close().await;
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "the same real replacement runs at each data-writer boundary"
)]
async fn same_run_replacement_keeps_the_promised_delivery_boundary() {
    use super::data::Owner;

    const END: &str = r#",{"end":{}}]}"#;

    for handed in 0..=2 {
        let scratch = Scratch::new("queued-speech-replacement");
        let mut brain = brain(&scratch);
        let output = OutputGeneration(17);
        brain.offline(Input::SpokenReplies { loaded: true });
        assert_eq!(
            brain
                .coordinator
                .register_queued_output(24_000, output, Narration::Conducted),
            Ok(vec![])
        );
        let (out, _controls) = mpsc::channel(64);
        let queue = RefCell::new(DataQueue::new(window()));
        let ready = Notify::new();
        let mut tap = Tap::from_env();
        let registration = std::cell::Cell::new(super::Registration::Applied(output));
        let mut link = Link::new(&out, &queue, &ready, &mut tap);
        link.registration = Some(&registration);
        link.recovery = brain.describe(&mut link).expect("initial membership");
        if handed == 0 {
            queue.borrow_mut().push(Owner::Marker, vec![0; window()]);
            assert_eq!(
                queue
                    .borrow_mut()
                    .pop(std::time::Instant::now())
                    .unwrap()
                    .len(),
                window()
            );
            queue.borrow_mut().wrote();
        }
        let key = start(&mut brain, &mut link).await;
        let run = key.run;
        let first = submit_narrating_step(&mut brain, &mut link, key, "Narrate this.");
        let old = step_landed(&mut brain, &mut link).await;
        let label = |message: &DataToShell| match message {
            DataToShell::SceneStepCommit {
                run: r,
                scene,
                index: 0,
                speech: Some(promise),
                ..
            } if *r == run
                && *scene == old
                && *promise
                    == (SpeechPromise {
                        output_generation: output,
                        segment: SegmentId(0),
                    }) =>
            {
                Some("promise")
            }
            DataToShell::SegmentQueued {
                run: r,
                segment: SegmentId(0),
                start: SegmentStart::Speech,
                step: Some(step),
                output_generation,
            } if *r == run
                && step.scene == old
                && step.index == 0
                && *output_generation == output =>
            {
                Some("announcement")
            }
            DataToShell::SpeechPcm(pcm)
                if pcm.run == run
                    && pcm.output_generation == output
                    && pcm.segment == SegmentId(0)
                    && pcm.seq == 0
                    && pcm.samples.is_empty()
                    && pcm.last == Some(0) =>
            {
                Some("empty final")
            }
            DataToShell::ScenesReplaced { scenes, .. } if scenes.as_slice() == [old] => {
                Some("replacement")
            }
            DataToShell::SceneStepCommit {
                run: r,
                scene,
                speech: None,
                ..
            } if *r == run && *scene != old => Some("successor"),
            _ => None,
        };
        let now = std::time::Instant::now();
        if handed == 0 {
            assert_eq!(
                queue.borrow_mut().pop(now),
                None,
                "no initial credit remains"
            );
        } else {
            let mut metadata = Vec::new();
            while metadata.len() < handed {
                let next = queue.borrow_mut().pop(now).expect("credited metadata");
                let message = frame::read::<DataToShell>(&mut next.as_slice(), Pipe::Data)
                    .unwrap()
                    .unwrap();
                metadata.extend(label(&message));
                if metadata.len() < handed {
                    queue.borrow_mut().wrote();
                }
            }
            assert_eq!(metadata, ["promise", "announcement"][..handed]);
        }

        apply(
            &mut brain,
            &mut link,
            Input::Engine {
                key,
                event: delta(END),
            },
        );
        let replace = CallId::new("replace-in-run").unwrap();
        let argument = FIRST.replace("diagram", "successor");
        for event in [
            TurnEvent::ToolCallReady {
                call: CallId::new("provider-draw").unwrap(),
                args: format!("{first}{END}"),
            },
            TurnEvent::ToolCallStarted {
                call: replace.clone(),
                name: ToolName::Draw,
            },
            TurnEvent::ToolArgsDelta {
                call: replace,
                delta: argument,
            },
        ] {
            apply(&mut brain, &mut link, Input::Engine { key, event });
        }
        assert_ne!(step_landed(&mut brain, &mut link).await, old);
        if handed == 0 {
            assert_eq!(
                queue.borrow_mut().pop(now),
                None,
                "replacement must not mint credit"
            );
            queue.borrow_mut().grant(u32::try_from(window()).unwrap());
        } else {
            queue.borrow_mut().wrote();
        }
        let retained = all_frames(&queue);
        let mut expected = vec!["replacement"];
        expected.extend_from_slice(&["promise", "announcement"][handed..]);
        expected.extend_from_slice(&["empty final", "successor"]);
        assert_eq!(
            retained.iter().filter_map(label).collect::<Vec<_>>(),
            expected,
            "replacement must fence the retained speech obligation: {handed} handed out"
        );
        assert!(
            !retained.iter().any(
                |frame| matches!(frame, DataToShell::SceneBegin { scene, .. } if *scene == old)
            )
        );
        brain.close().await;
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "the same stopped run is checked at three writer boundaries and under metadata pressure"
)]
async fn stopped_narrated_run_end_follows_surviving_metadata_even_when_a_successor_is_named() {
    use kumochi_protocol::message::RunOrigin;

    for (handed, saturated) in [(0, false), (1, false), (2, false), (0, true)] {
        let scratch = Scratch::new("queued-speech-run-end");
        let mut brain = brain(&scratch);
        let output = OutputGeneration(17);
        brain.offline(Input::SpokenReplies { loaded: true });
        assert_eq!(
            brain
                .coordinator
                .register_queued_output(24_000, output, Narration::Conducted),
            Ok(vec![])
        );
        let (out, mut controls) = mpsc::channel(64);
        let queue = RefCell::new(DataQueue::new(window()));
        let ready = Notify::new();
        let mut tap = Tap::from_env();
        let registration = std::cell::Cell::new(super::Registration::Applied(output));
        let mut link = Link::new(&out, &queue, &ready, &mut tap);
        link.registration = Some(&registration);
        link.recovery = brain.describe(&mut link).expect("initial membership");
        let key = start(&mut brain, &mut link).await;
        let run = key.run;
        submit_narrating_step(&mut brain, &mut link, key, "Narrate this.");
        let scene = step_landed(&mut brain, &mut link).await;
        let label = |frame: &DataToShell| match frame {
            DataToShell::SceneStepCommit {
                run: source,
                scene: target,
                index: 0,
                speech: Some(promise),
                ..
            } if (*source, *target, *promise)
                == (
                    run,
                    scene,
                    SpeechPromise {
                        output_generation: output,
                        segment: SegmentId(0),
                    },
                ) =>
            {
                Some("promise")
            }
            DataToShell::SegmentQueued {
                run: source,
                output_generation,
                segment: SegmentId(0),
                start: SegmentStart::Speech,
                step:
                    Some(StepRef {
                        scene: target,
                        index: 0,
                    }),
            } if (*source, *output_generation, *target) == (run, output, scene) => {
                Some("announcement")
            }
            DataToShell::RunEnd { run: ended } if *ended == run => Some("end"),
            _ => None,
        };
        let now = std::time::Instant::now();
        let mut popped = Vec::new();
        while popped.len() < handed {
            let next = queue.borrow_mut().pop(now).expect("credited metadata");
            let frame = frame::read::<DataToShell>(&mut next.as_slice(), Pipe::Data)
                .unwrap()
                .unwrap();
            popped.extend(label(&frame));
            if popped.len() < handed {
                queue.borrow_mut().wrote();
            }
        }
        assert_eq!(popped, ["promise", "announcement"][..handed]);
        if saturated {
            stop_under_metadata_pressure(&mut brain, link, &mut controls, run, label).await;
            brain.close().await;
            continue;
        }
        apply(
            &mut brain,
            &mut link,
            Input::Stop {
                run,
                revealed: Vec::new(),
            },
        );
        apply(
            &mut brain,
            &mut link,
            Input::SpeechStopped { run, cursor: None },
        );
        apply(
            &mut brain,
            &mut link,
            Input::Turn {
                turn: 2,
                thread: None,
                text: "next".into(),
            },
        );
        let successor = brain.coordinator.current_run().expect("successor");
        assert!(successor > run);
        let named = |bytes: Vec<u8>| {
            matches!(
                frame::read::<ControlToShell>(&mut bytes.as_slice(), Pipe::Control).unwrap(),
                Some(ControlToShell::RunState { run, origin: Some(RunOrigin::Typed { turn: 2 }), .. })
                    if run == successor
            )
        };
        while !std::iter::from_fn(|| controls.try_recv().ok()).any(named) {
            let next = reply(&mut brain).await;
            apply(&mut brain, &mut link, next);
        }
        while brain.coordinator.ending_runs() != 0 {
            let next = reply(&mut brain).await;
            apply(&mut brain, &mut link, next);
        }
        if handed > 0 {
            queue.borrow_mut().wrote();
        }
        assert_eq!(
            all_frames(&queue)
                .iter()
                .filter_map(label)
                .collect::<Vec<_>>(),
            if handed == 0 {
                &["promise", "end"][..]
            } else {
                &["end"][..]
            },
            "revoke the unstarted announcement and fence A's surviving metadata"
        );
        brain.close().await;
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "the same stopped run and writer stay in scope through the ordered drain"
)]
async fn stop_under_metadata_pressure(
    brain: &mut Brain,
    link: Link<'_, '_>,
    controls: &mut mpsc::Receiver<Vec<u8>>,
    run: RunId,
    label: impl Fn(&DataToShell) -> Option<&'static str>,
) {
    use kumochi_protocol::message::{ControlToBrain, MAX_STEP_LABEL, MAX_STEPS, Phase, Step};

    let (queue, ready) = (link.queue, link.ready);
    let scene = SceneId(u64::MAX);
    let snapshot = DataToShell::SceneSnapshot {
        scene,
        revision: 1,
        chunk: vec![
            Step {
                label: "m".repeat(MAX_STEP_LABEL),
            };
            MAX_STEPS
        ],
        last: true,
    };
    let bytes = frame::encode(&snapshot, Pipe::Data).expect("bounded metadata frame");
    let mut queued = 0;
    while queue.borrow().bytes() < super::DATA_CAP {
        queue
            .borrow_mut()
            .push(super::data::Owner::Scene(scene), bytes.clone());
        queued += 1;
    }
    assert!(queued > 1, "multiple metadata frames fill the queue");

    let (send, mut incoming) = mpsc::channel(2);
    let (_turns, mut turns) = mpsc::channel(1);
    let (_pages, mut pages) = mpsc::channel(1);
    let room = Notify::new();
    for message in [
        ControlToBrain::Stop {
            run,
            revealed: Vec::new(),
        },
        ControlToBrain::SpeechStopped { run, cursor: None },
    ] {
        send.try_send((message, 0))
            .expect("the control lane is ready");
    }
    let core = brain.core::<false>(
        &mut incoming,
        &mut turns,
        &mut pages,
        &room,
        link,
        None,
        None::<std::pin::Pin<&mut std::future::Pending<()>>>,
    );
    let receive = async {
        loop {
            let bytes = controls.recv().await.expect("the control lane is open");
            let message = frame::read::<ControlToShell>(&mut bytes.as_slice(), Pipe::Control)
                .expect("control frame");
            if matches!(message, Some(ControlToShell::RunState { run: owner, phase: Phase::Interrupted, .. }) if owner == run)
            {
                break;
            }
        }
        assert!(
            queue.borrow().bytes() >= super::DATA_CAP,
            "Stop must be served before the receiver drains any pressure"
        );

        let (mut writer, mut receiver) = tokio::io::duplex(4096);
        let drain = async {
            let mut ordered = Vec::new();
            loop {
                let (message, len) =
                    crate::ipc::read_sized::<DataToShell>(&mut receiver, Pipe::Data)
                        .await
                        .expect("a complete data frame")
                        .expect("the writer stays open through RunEnd");
                if let DataToShell::RunEnd { run: ended } = message {
                    assert_eq!(ended, run, "the decoded fence belongs to the stopped run");
                    break;
                }
                if message == snapshot {
                    ordered.push("metadata");
                } else {
                    ordered.extend(label(&message));
                }
                queue
                    .borrow_mut()
                    .grant(u32::try_from(len + frame::HEADER_LEN).expect("bounded credit"));
                ready.notify_one();
            }
            let mut expected = vec!["promise"];
            expected.extend(std::iter::repeat_n("metadata", queued));
            assert_eq!(ordered, expected, "the surviving prefix precedes RunEnd");
        };
        tokio::select! {
            () = drain => {}
            ended = super::write_data(&mut writer, queue, ready, &room) => {
                panic!("the data writer ended before RunEnd: {ended:?}");
            }
        }
    };
    timeout(WAIT, async {
        tokio::select! {
            () = receive => {}
            ended = core => panic!("the core ended before RunEnd: {ended:?}"),
        }
    })
    .await
    .expect("Stop and the matching RunEnd make progress under queued metadata pressure");
}

#[tokio::test]
async fn narrated_class_survives_scene_revocation_on_the_shared_fifo() {
    for (authored, class, revoke) in [
        (json!("speech"), SegmentStart::Speech, true),
        (json!("speech"), SegmentStart::Speech, false),
        (json!("now"), SegmentStart::Plain, false),
        (json!("now"), SegmentStart::Plain, true),
        (json!({"after":"s1","ms":10}), SegmentStart::Plain, false),
        (json!({"after":"s1","ms":10}), SegmentStart::Plain, true),
    ] {
        let scratch = Scratch::new("narration-owner");
        let mut brain = brain(&scratch);
        let generation = OutputGeneration(17);
        brain.offline(Input::SpokenReplies { loaded: true });
        brain.offline(Input::AudioOutput {
            rate: 24_000,
            generation,
        });
        let (out, _controls) = mpsc::channel(64);
        let queue = RefCell::new(DataQueue::new(window()));
        let ready = Notify::new();
        let mut tap = Tap::from_env();
        let mut link = Link::new(&out, &queue, &ready, &mut tap);
        link.recovery = brain.describe(&mut link).expect("initial membership");
        let key = start(&mut brain, &mut link).await;
        let run = key.run;
        submit_narrating_step(&mut brain, &mut link, key, "");
        let scene = step_landed(&mut brain, &mut link).await;
        let _ = all_frames(&queue);
        let next = json!({"step":{"id":"s2","start":authored,"say":"This is the output.",
            "put":[{"shape":{"id":"b","kind":"rect","box":[20,0,10,10]}}]}});
        apply(
            &mut brain,
            &mut link,
            Input::Engine {
                key,
                event: delta(&format!(",{next}")),
            },
        );
        assert_eq!(step_landed(&mut brain, &mut link).await, scene);
        let segment = SegmentId(0);
        apply(
            &mut brain,
            &mut link,
            Input::Tts {
                run,
                segment,
                made: Synthesized::Audio(vec![1; 8]),
            },
        );
        if revoke {
            brain
                .apply(
                    vec![Effect::RevokeScenes {
                        scenes: vec![scene],
                    }],
                    Some(&mut link),
                )
                .expect("runtime scene revocation");
        }
        let mut delivered = all_frames(&queue).into_iter();
        if !revoke {
            let Some(DataToShell::SceneStepCommit {
                run: owner,
                scene: committed,
                index,
                speech,
                ..
            }) = delivered.next()
            else {
                panic!("the durable scene commit precedes speech");
            };
            assert_eq!((owner, committed, index), (run, scene, 1));
            let expected = (class == SegmentStart::Speech).then_some(SpeechPromise {
                output_generation: generation,
                segment,
            });
            assert_eq!(speech, expected);
        }
        assert_eq!(
            delivered.collect::<Vec<_>>(),
            [
                DataToShell::SegmentQueued {
                    run,
                    segment,
                    step: Some(StepRef { scene, index: 1 }),
                    start: class,
                    output_generation: generation,
                },
                DataToShell::SpeechPcm(SpeechPcm {
                    run,
                    segment,
                    output_generation: generation,
                    seq: 0,
                    samples: vec![1; 8],
                    last: None,
                }),
            ]
        );
        brain.close().await;
    }
}

#[tokio::test]
async fn unspoken_text_drawing_lines_appear_once_in_chat_and_history() {
    let scratch = Scratch::new("drawing-text-say");
    let mut brain = brain(&scratch);
    let lines = ["Name the input.", "Mark the output."];
    staged_say(&mut brain, lines, &lines, &[]).await;
    brain.close().await;
}

#[tokio::test]
async fn first_pcm_deadline_is_taken_with_a_full_fifo_but_loses_to_output_change() {
    for at in [AtFirstPcm::Silent, AtFirstPcm::NewOutput] {
        Box::pin(first_pcm_with_full_fifo(at)).await;
    }
}

#[tokio::test]
async fn a_ready_stop_wins_first_pcm_expiry_before_pruning_the_fifo() {
    Box::pin(first_pcm_with_full_fifo(AtFirstPcm::Stop)).await;
}

#[tokio::test]
async fn unloading_a_blocked_speak_still_settles_narration_without_bumping_again() {
    Box::pin(first_pcm_with_full_fifo(AtFirstPcm::Unloaded)).await;
}

#[tokio::test]
async fn first_pcm_expiry_keeps_ready_events_behind_the_full_fifo() {
    for at in [
        AtFirstPcm::Pcm,
        AtFirstPcm::Done,
        AtFirstPcm::Failed,
        AtFirstPcm::Eof,
    ] {
        Box::pin(first_pcm_with_full_fifo(at)).await;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AtFirstPcm {
    Silent,
    Unloaded,
    Stop,
    NewOutput,
    Pcm,
    Done,
    Failed,
    Eof,
}

#[expect(
    clippy::too_many_lines,
    reason = "one saturated core loop fixture checks the distinct expiry outcomes and predecessors"
)]
async fn first_pcm_with_full_fifo(at: AtFirstPcm) {
    use std::future::poll_fn;
    use std::path::Path;
    use std::sync::{Arc, Mutex, mpsc as native};
    use std::task::Poll;

    use kumochi_protocol::message::{ControlToBrain, DATA_WINDOW};

    use super::DATA_CAP;
    use super::data::Owner;
    use crate::voice::pump::Pump;
    use crate::voice::tts::{Engine, TtsError, TtsEvent, TtsHandle};

    type Frames = native::Receiver<Result<Vec<f32>, TtsError>>;

    #[derive(Clone)]
    struct PausedSynth {
        frames: Arc<Mutex<Frames>>,
        entered: native::Sender<()>,
    }
    impl Iterator for PausedSynth {
        type Item = Result<Vec<f32>, TtsError>;
        fn next(&mut self) -> Option<Self::Item> {
            self.entered.send(()).ok();
            self.frames.lock().expect("test owner").recv().ok()
        }
    }
    impl Engine for PausedSynth {
        type Stream = Self;
        fn stream(&self, _text: &str) -> Result<Self::Stream, TtsError> {
            Ok(self.clone())
        }
    }

    let scratch = Scratch::new("first-pcm-full-fifo");
    let mut brain = brain(&scratch);
    let mut seen = brain.observe();
    let (frames, native) = native::channel();
    let mut frames = Some(frames);
    let (entered, inside_next) = native::channel();
    let (loading, entering_load) = native::channel();
    let synth = PausedSynth {
        frames: Arc::new(Mutex::new(native)),
        entered,
    };
    let step = |received: &native::Receiver<()>| {
        received
            .recv_timeout(Duration::from_secs(5))
            .expect("owner reaches the barrier");
    };
    let (reports, _) = crate::voice::Reports::new();
    let tts = TtsHandle::spawn_with(
        tokio::runtime::Handle::current(),
        reports,
        move |_: &Path| {
            loading.send(()).ok();
            Ok(synth.clone())
        },
    )
    .expect("synthetic owner");
    tts.load("models".into(), 1);
    brain.pump = Some(Pump::new(tts));
    let generation = OutputGeneration(7);
    brain.offline(Input::SpokenReplies { loaded: true });
    assert_eq!(
        brain
            .coordinator
            .register_queued_output(24_000, generation, Narration::Conducted),
        Ok(vec![])
    );
    let (out, _keep_controls) = mpsc::channel(64);
    let (control, mut controls) = mpsc::channel(2);
    let (_turns, mut turns) = mpsc::channel(1);
    let (_pages, mut pages) = mpsc::channel(1);
    let (ready, room) = (Notify::new(), Notify::new());
    let mut tap = Tap::from_env();
    let queue = RefCell::new(DataQueue::new(window()));
    queue.borrow_mut().push(Owner::Marker, vec![0; window()]);
    assert_eq!(
        queue
            .borrow_mut()
            .pop(std::time::Instant::now())
            .expect("initial credit")
            .len(),
        window()
    );
    queue.borrow_mut().wrote();
    let mut link = Link::new(&out, &queue, &ready, &mut tap);
    link.recovery = brain.describe(&mut link).expect("initial membership");
    let key = start(&mut brain, &mut link).await;
    let run = key.run;
    tokio::time::pause();
    apply(
        &mut brain,
        &mut link,
        Input::Engine {
            key,
            event: TurnEvent::TextDelta("Ready now. Another".into()),
        },
    );
    let due = brain
        .pump
        .as_ref()
        .and_then(Pump::first_pcm_deadline)
        .expect("open Speak")
        .at;
    step(&entering_load);
    step(&inside_next);
    let tts = brain.pump.as_ref().expect("pump").tts();
    let original_generation = tts.generation();
    let ready_event = match at {
        AtFirstPcm::Unloaded => {
            tts.unload(1);
            None
        }
        AtFirstPcm::Pcm => {
            frames
                .as_ref()
                .expect("open input")
                .send(Ok(vec![0.0; 2]))
                .expect("owner waits");
            step(&inside_next);
            Some(TtsEvent::Pcm {
                segment: 0,
                samples: vec![0; 2],
            })
        }
        AtFirstPcm::Done | AtFirstPcm::Failed | AtFirstPcm::Eof => {
            if at == AtFirstPcm::Failed {
                frames
                    .as_ref()
                    .expect("open input")
                    .send(Err(TtsError::Synthesis))
                    .expect("owner waits");
            }
            if at == AtFirstPcm::Eof {
                tts.cancel();
            }
            drop(frames.take());
            tts.load("models".into(), 2);
            step(&entering_load);
            Some(if at == AtFirstPcm::Done {
                TtsEvent::Done {
                    segment: 0,
                    total: 0,
                }
            } else {
                TtsEvent::Failed {
                    segment: 0,
                    error: TtsError::Synthesis,
                }
            })
        }
        AtFirstPcm::Silent | AtFirstPcm::Stop | AtFirstPcm::NewOutput => None,
    };
    let generation_at_expiry = tts.generation();
    if at == AtFirstPcm::Unloaded {
        assert_eq!(generation_at_expiry, original_generation + 1);
    }
    {
        let mut queue = queue.borrow_mut();
        let fill = frame::encode(
            &DataToShell::AssistantText {
                run,
                delta: "x".repeat(240_000).into(),
            },
            Pipe::Data,
        )
        .expect("bounded frame");
        for _ in 0..3 {
            queue.push(Owner::Marker, fill.clone());
        }
        assert!(queue.bytes() >= DATA_CAP);
    }
    {
        let core = brain.core::<false>(
            &mut controls,
            &mut turns,
            &mut pages,
            &room,
            link,
            None,
            None::<std::pin::Pin<&mut std::future::Pending<()>>>,
        );
        tokio::pin!(core);
        assert!(poll_fn(|cx| Poll::Ready(core.as_mut().poll(cx).is_pending())).await);
        tokio::time::advance(due - tokio::time::Instant::now() + Duration::from_millis(1)).await;
        assert!(
            queue
                .borrow_mut()
                .pop(tokio::time::Instant::now().into_std())
                .is_none(),
            "the writer has no credit at expiry"
        );
        control
            .try_send((ControlToBrain::Pong, 0))
            .expect("a live shell");
        if matches!(at, AtFirstPcm::Stop | AtFirstPcm::NewOutput) {
            let message = if at == AtFirstPcm::NewOutput {
                ControlToBrain::AudioOutput {
                    rate: 24_000,
                    generation: OutputGeneration(8),
                }
            } else {
                ControlToBrain::Stop {
                    run,
                    revealed: Vec::new(),
                }
            };
            control
                .try_send((message, 0))
                .expect("control is ready at expiry");
        }
        assert!(poll_fn(|cx| Poll::Ready(core.as_mut().poll(cx).is_pending())).await);
    }
    assert_eq!(brain.pump.as_ref().and_then(Pump::first_pcm_deadline), None);
    let did_expire = matches!(at, AtFirstPcm::Silent | AtFirstPcm::Unloaded);
    let mut expiries = 0;
    while let Ok(observed) = seen.try_recv() {
        expiries += usize::from(matches!(observed, Seen::FirstPcmExpired));
    }
    assert_eq!(expiries, usize::from(did_expire));
    if at == AtFirstPcm::Unloaded {
        assert_eq!(
            brain.pump.as_ref().expect("pump").tts().generation(),
            generation_at_expiry
        );
    }
    assert!(
        queue.borrow_mut().pop(std::time::Instant::now()).is_none(),
        "no byte credit"
    );
    let mut terminals = Vec::new();
    while queue.borrow().bytes() > 0 {
        queue.borrow_mut().grant(DATA_WINDOW);
        terminals.extend(
            all_frames(&queue)
                .into_iter()
                .filter(|message| matches!(message, DataToShell::SpeechPcm(_))),
        );
    }
    let expected = did_expire.then_some(DataToShell::SpeechPcm(SpeechPcm {
        run,
        segment: SegmentId(0),
        output_generation: generation,
        seq: 0,
        samples: Vec::new(),
        last: Some(0),
    }));
    assert_eq!(terminals, expected.into_iter().collect::<Vec<_>>());
    if let Some(event) = ready_event {
        let pump = brain.pump.as_mut().expect("pump");
        assert_eq!(
            tokio::time::timeout(Duration::from_millis(100), pump.next()).await,
            Ok((run, event))
        );
    }
    if did_expire {
        assert_eq!(brain.coordinator.current_run(), Some(run));
        assert_eq!(
            brain.handle(Input::Engine {
                key,
                event: TurnEvent::TextDelta(" sentence. More".into()),
            }),
            Some(vec![Effect::Data(DataToShell::AssistantText {
                run,
                delta: " sentence. More".into(),
            })]),
        );
    }
    tokio::time::resume();
    drop(frames);
    brain.offline(Input::ShellLost);
    brain.close().await;
}

#[tokio::test]
async fn unspoken_lines_in_a_spoken_drawing_exclude_assigned_and_blank_say() {
    let scratch = Scratch::new("drawing-spoken-say");
    let mut brain = brain(&scratch);
    brain.offline(Input::SpokenReplies { loaded: true });
    brain.offline(Input::AudioOutput {
        rate: 24_000,
        generation: OutputGeneration(1),
    });
    let unassigned = "界".repeat(350);
    staged_say(
        &mut brain,
        ["Name the input.", &unassigned],
        &[&unassigned],
        &[0],
    )
    .await;
    brain.close().await;
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one real held FIFO covers stop and clear settlement together"
)]
async fn a_held_provider_step_survives_stop_but_clear_suppresses_its_late_frames() {
    for clear in [false, true] {
        let scratch = Scratch::new(if clear {
            "provider-stop-clear"
        } else {
            "provider-stop"
        });
        let mut brain = brain(&scratch);
        let mut observed = brain.observe();
        let (out, _controls) = mpsc::channel(64);
        let queue = RefCell::new(DataQueue::new(window()));
        let ready = Notify::new();
        let mut tap = Tap::from_env();
        let mut link = Link::new(&out, &queue, &ready, &mut tap);
        link.recovery = brain.describe(&mut link).expect("initial membership");
        let key = start(&mut brain, &mut link).await;
        apply(
            &mut brain,
            &mut link,
            Input::Engine {
                key,
                event: TurnEvent::ToolCallStarted {
                    call: CallId::new("provider-draw").expect("call id"),
                    name: ToolName::Draw,
                },
            },
        );
        apply(
            &mut brain,
            &mut link,
            Input::Engine {
                key,
                event: delta(FIRST),
            },
        );
        let scene = step_landed(&mut brain, &mut link).await;
        let first = frames(&queue);
        assert!(matches!(
            first.as_slice(),
            [DataToShell::SceneBegin { scene: began, .. },
             DataToShell::SceneStepCommit { scene: committed, index: 0, step, .. }]
                if *began == scene && *committed == scene && step.id.as_str() == "s1"
        ));

        let release = brain.hold_store(|op| {
            matches!(
                op,
                StoreOp::Drawing {
                    write: Write::Step { revision: 2, .. },
                    ..
                }
            )
        });
        apply(
            &mut brain,
            &mut link,
            Input::Engine {
                key,
                event: delta(SECOND),
            },
        );
        timeout(WAIT, async {
            while !matches!(
                observed.recv().await.expect("store observation"),
                Seen::StoreOpStarted(StoreOp::Drawing {
                    write: Write::Step { revision: 2, .. },
                    ..
                })
            ) {}
        })
        .await
        .expect("second step reaches actual FIFO gate");
        apply(
            &mut brain,
            &mut link,
            Input::Engine {
                key,
                event: delta(THIRD),
            },
        );
        apply(
            &mut brain,
            &mut link,
            Input::Stop {
                run: key.run,
                revealed: Vec::new(),
            },
        );
        if clear {
            apply(
                &mut brain,
                &mut link,
                Input::Clear {
                    scenes: vec![scene],
                },
            );
        }
        let reader = rusqlite::Connection::open(scratch.db()).expect("read held prefix");
        assert_eq!(drawing_rows(&reader), ["scene_begin", "scene_step:s1"]);
        drop(reader);
        assert_eq!(frames(&queue), []);
        release.send(()).expect("release actual second write");
        settled(&mut brain, &mut link).await;
        let late = frames(&queue);
        if clear {
            assert_eq!(late, []);
        } else {
            assert!(matches!(
                late.as_slice(),
                [DataToShell::SceneStepCommit { scene: committed, index: 1, step, .. },
                 DataToShell::SceneEnd { scene: ended, complete: false, .. }]
                    if *committed == scene && *ended == scene && step.id.as_str() == "s2"
            ));
        }
        for event in [
            delta(",{\"end\":{}}]}"),
            TurnEvent::ToolCallReady {
                call: CallId::new("provider-draw").expect("call id"),
                args: format!("{FIRST}{SECOND}{THIRD},{{\"end\":{{}}}}]}}"),
            },
            TurnEvent::Finished(Finish::Completed),
        ] {
            assert!(brain.handle(Input::Engine { key, event }).is_none());
        }
        assert_eq!(frames(&queue), []);
        assert!(brain.coordinator.settled());
        brain.close().await;
        let store = Store::open(&scratch.db()).expect("reopen after closed runtime");
        let expected = if clear {
            vec![
                "scene_begin",
                "scene_step:s1",
                "scene_step:s2",
                "scene_cleared",
            ]
        } else {
            vec!["scene_begin", "scene_step:s1", "scene_step:s2"]
        };
        assert_eq!(drawing_rows(store.conn_for_tests()), expected);
        let recovered = store.drawing_scenes().expect("recover durable prefix");
        assert_eq!(recovered.skipped, []);
        assert_eq!(
            recovered
                .scenes
                .iter()
                .map(|held| held.scene)
                .collect::<Vec<_>>(),
            if clear { vec![] } else { vec![scene] }
        );
        let outcome: (String, String) = store
            .conn_for_tests()
            .query_row(
                "SELECT state, reason FROM runs WHERE id=?1",
                [i64::try_from(key.run.0).expect("small run id")],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("durable stop");
        assert_eq!(outcome, ("interrupted".into(), "stop".into()));
    }
}

#[tokio::test]
async fn a_mapper_changed_final_item_keeps_the_prefix_without_a_new_tool_result() {
    let scratch = Scratch::new("provider-mapper-changed-item");
    let mut brain = brain(&scratch);
    let (out, _controls) = mpsc::channel(64);
    let queue = RefCell::new(DataQueue::new(window()));
    let ready = Notify::new();
    let mut tap = Tap::from_env();
    let mut link = Link::new(&out, &queue, &ready, &mut tap);
    link.recovery = brain.describe(&mut link).expect("initial membership");
    let key = start(&mut brain, &mut link).await;
    let args = format!("{FIRST},{{\"end\":{{}}}}]}}");
    let mut reader = Reader::default();
    let mut mapper = crate::engines::responses::Round::default();
    for value in [
        json!({"type":"response.output_item.added","item":{"type":"function_call","id":"item-1","call_id":"provider-draw","name":"draw"}}),
        json!({"type":"response.function_call_arguments.delta","item_id":"item-1","delta":args}),
    ] {
        let bytes = format!("data: {value}\n\n");
        assert_eq!(
            reader.feed(bytes.as_bytes(), &mut |event| mapper.event(event)),
            Ok(Progress::More)
        );
        for event in mapper.take() {
            apply(&mut brain, &mut link, Input::Engine { key, event });
        }
    }
    let scene = step_landed(&mut brain, &mut link).await;
    let prefix = frames(&queue);
    assert!(matches!(
        prefix.as_slice(),
        [DataToShell::SceneBegin { .. },
         DataToShell::SceneStepCommit { scene: committed, index: 0, step, .. }]
            if *committed == scene && step.id.as_str() == "s1"
    ));
    let changed = json!({"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","id":"item-1","call_id":"provider-draw","name":"draw","arguments":args.replace("s1", "changed")}});
    let bytes = format!("data: {changed}\n\n");
    assert_eq!(
        reader.feed(bytes.as_bytes(), &mut |event| mapper.event(event)),
        Ok(Progress::More)
    );
    assert_eq!(mapper.take(), []);
    let failed = mapper
        .end(Ok(Progress::More))
        .expect("mapper rejects changed final item");
    assert_eq!(
        failed,
        TurnEvent::Finished(Finish::Failed(EngineFailure::Stream(
            crate::connections::model::error::Failure::Protocol
        )))
    );
    apply(&mut brain, &mut link, Input::Engine { key, event: failed });
    settled(&mut brain, &mut link).await;
    assert!(matches!(
        frames(&queue).as_slice(),
        [DataToShell::SceneEnd { scene: ended, complete: false, .. }] if *ended == scene
    ));
    assert!(
        brain
            .handle(Input::Engine {
                key,
                event: TurnEvent::Finished(Finish::Completed),
            })
            .is_none()
    );
    brain.close().await;
    let store = Store::open(&scratch.db()).expect("reopen after failed round");
    assert_eq!(
        drawing_rows(store.conn_for_tests()),
        ["scene_begin", "scene_step:s1"]
    );
    let results: u32 = store
        .conn_for_tests()
        .query_row("SELECT count(*) FROM tool_calls", [], |row| row.get(0))
        .expect("no unsubmitted result transaction");
    assert_eq!(results, 0);
    let outcome: (String, String) = store
        .conn_for_tests()
        .query_row(
            "SELECT state, reason FROM runs WHERE id=?1",
            [i64::try_from(key.run.0).expect("small run id")],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("durable provider failure");
    assert_eq!(outcome, ("failed".into(), "engine".into()));
    assert_eq!(
        store
            .drawing_scenes()
            .expect("retained failed prefix")
            .scenes
            .iter()
            .map(|held| held.scene)
            .collect::<Vec<_>>(),
        [scene]
    );
}

#[tokio::test]
async fn a_provider_step_is_laid_out_on_the_preparation_thread_before_its_write() {
    let scratch = Scratch::new("provider-prepare");
    let mut brain = brain(&scratch);
    brain.coordinator.defer_drawing_preparation();
    let (out, _controls) = mpsc::channel(64);
    let queue = RefCell::new(DataQueue::new(window()));
    let ready = Notify::new();
    let mut tap = Tap::from_env();
    let mut link = Link::new(&out, &queue, &ready, &mut tap);
    link.recovery = brain.describe(&mut link).expect("initial membership");
    let key = start(&mut brain, &mut link).await;
    apply(
        &mut brain,
        &mut link,
        Input::Engine {
            key,
            event: TurnEvent::ToolCallStarted {
                call: CallId::new("provider-draw").expect("call id"),
                name: ToolName::Draw,
            },
        },
    );
    apply(
        &mut brain,
        &mut link,
        Input::Engine {
            key,
            event: delta(FIRST),
        },
    );
    let mut laid_out = false;
    let scene = loop {
        let input = reply(&mut brain).await;
        laid_out |= matches!(
            input,
            Input::Drawing(crate::drawing::Input::Prepared {
                outcome: crate::drawing::Prepared::Layout { .. },
                ..
            })
        );
        let landed = match &input {
            Input::DrawingWritten {
                reply: Ok(Reply::Step(scene)),
                ..
            } => Some(*scene),
            _ => None,
        };
        apply(&mut brain, &mut link, input);
        if let Some(scene) = landed {
            break scene;
        }
    };
    assert!(
        laid_out,
        "the layout came back from its thread before the write"
    );
    assert!(matches!(
        frames(&queue).as_slice(),
        [DataToShell::SceneBegin { scene: began, .. },
         DataToShell::SceneStepCommit { scene: committed, index: 0, .. }]
            if *began == scene && *committed == scene
    ));
}
