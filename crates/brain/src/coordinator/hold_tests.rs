use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kumochi_protocol::message::{
    AssistantName, ConnectionKind, Effort, EffortSet, GestureId, HoldFailure, ModelChoice,
    ModelInfo, ModelName, ModelSlug, RunOrigin, ThreadOp,
};

use super::*;
use crate::context::{ConnectionTag, RunSnapshot};
use crate::coordinator::{Availability, HoldKey, HoldRead, HoldSnapshot, Ready};
use crate::store::Generation;

const KEY: HoldKey = HoldKey {
    epoch: 7,
    gesture: GestureId(11),
};

fn defaults() -> RunSnapshot {
    RunSnapshot {
        origin: Origin::Kumo,
        assistant: AssistantName::new("private-name-sentinel").unwrap(),
        user: None,
        choice: Some(choice("captured", Effort::High)),
        connection: ConnectionTag(99),
    }
}

fn choice(model: &str, effort: Effort) -> ModelChoice {
    ModelChoice {
        model: ModelSlug::new(model).unwrap(),
        effort,
        connection: ConnectionKind::ChatGpt,
    }
}

fn read(core: &Coordinator, thread: Option<ThreadId>) -> HoldRead {
    let StoreOp::ReadHold(read) = core
        .prepare_hold(
            KEY,
            thread,
            12,
            defaults(),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap()
    else {
        panic!("hold read")
    };
    read
}

fn prepared(core: &Coordinator, thread: Option<ThreadId>) -> HoldSnapshot {
    let mut snapshot = read(core, thread).snapshot;
    snapshot.generation = thread.map(|_| Generation(0));
    snapshot
}

#[test]
fn a_cross_task_hold_checks_the_exact_run_again_after_release() {
    let mut core = ready_for("captured");
    let typed = |turn| Input::Turn {
        turn,
        thread: Some(T),
        text: "working task".into(),
    };
    core.handle(typed(1)).unwrap();
    let stale = prepared(&core, None);

    core.handle(typed(2)).unwrap();
    let current = core.current_run();
    assert_eq!(current, Some(RunId(11)));
    assert_eq!(
        core.submit_hold(stale.clone(), "late recognized words".into(), None),
        Err(()),
    );
    assert!(stale.cancel.load(Ordering::SeqCst));
    assert_eq!(core.current_run(), current);

    let blank = prepared(&core, None);
    assert_eq!(core.submit_hold(blank.clone(), "\n ".into(), None), Err(()));
    assert_eq!(core.submit_hold(blank, "later words".into(), None), Err(()));
    assert_eq!(core.current_run(), current);

    let aborted = prepared(&core, None);
    aborted.cancel.store(true, Ordering::SeqCst);
    assert_eq!(
        core.submit_hold(aborted, "aborted words".into(), None),
        Err(())
    );
    assert_eq!(core.current_run(), current);

    core.submit_hold(prepared(&core, None), "new task".into(), None)
        .unwrap();
    assert_eq!(core.current_run(), Some(RunId(12)));
}

fn sending(core: &mut Coordinator) -> Vec<Effect> {
    core.handle_with_screen_grant(Input::SendReady {
        key: SendKey::Build(engine_key(core, R)),
        hold: None,
    })
    .unwrap()
}

#[test]
fn new_hold_allocates_only_at_submit_with_real_origin_and_no_typed_watermark() {
    let mut core = fresh();
    let read = read(&core, None);
    assert_eq!(
        (
            core.last_thread,
            core.last_run,
            core.current_run(),
            core.turns_read
        ),
        (ThreadId(3), RunId(9), None, 0)
    );
    assert_eq!(read.snapshot.thread, None);
    assert_eq!(read.snapshot.defaults.connection, ConnectionTag(0));
    let effects = core
        .submit_hold(read.snapshot, "exact recognized words".into(), None)
        .unwrap();
    assert_eq!(
        effects[0],
        Effect::Store(StoreOp::BeginTurn {
            thread: T,
            title: Some("exact recognized words".into()),
            run: R,
            text: "exact recognized words".into(),
            screen: None,
            local_default: crate::config::DefaultIntent::Other,
            local: None,
        })
    );
    assert_eq!(
        effects[1],
        Effect::Control(ControlToShell::RunState {
            run: R,
            thread: T,
            phase: Phase::Thinking,
            error: None,
            origin: Some(RunOrigin::Hold {
                gesture: KEY.gesture
            }),
        })
    );
    assert_eq!(
        effects
            .iter()
            .filter(|effect| matches!(effect, Effect::Store(StoreOp::BeginTurn { .. })))
            .count(),
        1
    );
    assert_eq!(core.turns_read, 0);
    let current = core.current.as_ref().unwrap();
    assert_eq!(current.snapshot.as_ref().unwrap().origin, Origin::Task(T));
    assert_eq!(current.hold.as_ref().unwrap().selection, 12);
    assert_eq!(
        core.handle(Input::HoldPrepared {
            key: KEY,
            result: Err(())
        }),
        Err(Stale)
    );
}

#[test]
fn preparation_refuses_pending_delete_unavailable_or_cancelled_without_revival() {
    for refusal in 0..3 {
        let mut core = fresh();
        let cancel = Arc::new(AtomicBool::new(false));
        let failure = match refusal {
            0 => {
                cancel.store(true, Ordering::SeqCst);
                HoldFailure::ChoiceChanged
            }
            1 => {
                core.availability[ConnectionKind::ChatGpt] =
                    Availability::Unavailable(super::super::availability::sign_in_needed());
                HoldFailure::NoConnection
            }
            2 => {
                core.handle(Input::Delete {
                    thread: T,
                    after_turns: 0,
                    resend: false,
                })
                .unwrap();
                HoldFailure::ChoiceChanged
            }
            _ => unreachable!(),
        };
        assert_eq!(
            core.prepare_hold(KEY, Some(T), 12, defaults(), Arc::clone(&cancel)),
            Err(failure)
        );
        core.availability[ConnectionKind::ChatGpt] = Availability::Ready(Ready::fixture());
        assert_eq!(
            core.prepare_hold(KEY, None, 12, defaults(), cancel),
            Err(HoldFailure::ChoiceChanged)
        );
        assert_eq!(
            (core.last_run, core.last_thread, core.turns_read),
            (RunId(9), ThreadId(3), 0)
        );
    }
}

#[test]
fn stale_cancel_connection_pending_delete_and_unread_target_create_no_turn() {
    for refusal in 0..5 {
        let mut core = fresh();
        let mut snapshot = prepared(&core, Some(T));
        match refusal {
            0 => snapshot.cancel.store(true, Ordering::SeqCst),
            1 => snapshot.defaults.connection = ConnectionTag(2),
            2 => {
                core.handle(Input::Delete {
                    thread: T,
                    after_turns: 3,
                    resend: false,
                })
                .unwrap();
            }
            3 => snapshot.generation = None,
            4 => {
                core.availability[ConnectionKind::ChatGpt] = Availability::Ready(Ready {
                    connection: ConnectionTag(0),
                    models: Vec::new(),
                    trusted_draw: false,
                    images: Vec::new(),
                });
            }
            _ => unreachable!(),
        }
        let retry = snapshot.clone();
        assert_eq!(core.submit_hold(snapshot, "words".into(), None), Err(()));
        core.availability[ConnectionKind::ChatGpt] = Availability::Ready(Ready::fixture());
        assert_eq!(
            core.submit_hold(retry, "later valid words".into(), None),
            Err(())
        );
        assert_eq!(
            (
                core.last_run,
                core.last_thread,
                core.turns_read,
                core.current_run()
            ),
            (RunId(9), ThreadId(3), 0, None)
        );
    }
}

#[test]
fn pinned_choice_survives_delayed_build_but_still_gets_the_first_catalog_check() {
    for listed in [false, true] {
        let mut core = fresh();
        core.submit_hold(prepared(&core, Some(T)), "words".into(), None)
            .unwrap();
        let effects = core.handle(Input::TurnStored { run: R }).unwrap();
        let [
            Effect::HoldStored(KEY),
            Effect::Store(StoreOp::BuildContext(build)),
        ] = effects.as_slice()
        else {
            panic!("build: {effects:?}")
        };
        assert!(!build.first, "a pinned build must not reread thread choice");
        let mut build = build.clone();
        let mut changed = defaults();
        changed.choice = Some(choice("later", Effort::Low));
        build.snapshot.get_or_insert(changed.clone());
        assert_eq!(
            build.snapshot.as_ref().unwrap().choice,
            Some(choice("captured", Effort::High))
        );
        core.handle(Input::Engines(
            kumochi_protocol::message::ConnectionKind::ChatGpt,
            Availability::Ready(Ready {
                connection: ConnectionTag(0),
                models: if listed {
                    vec![ModelInfo {
                        slug: ModelSlug::new("captured").unwrap(),
                        display_name: ModelName::new("captured model").unwrap(),
                        supported_efforts: kumochi_protocol::message::EffortSet::new([
                            kumochi_protocol::message::Effort::Low,
                        ]),
                    }]
                } else {
                    Vec::new()
                },
                trusted_draw: false,
                images: vec![ModelSlug::new("captured").unwrap()],
            }),
        ))
        .unwrap();
        let Input::ContextBuilt(mut done) = built(R, 1, &[T]) else {
            unreachable!()
        };
        done.snapshot = Some(changed);
        let effects = core.handle(Input::ContextBuilt(done)).unwrap();
        assert_eq!(
            effects
                .iter()
                .filter(|effect| matches!(effect, Effect::StartEngine { .. }))
                .count(),
            usize::from(listed)
        );
        if listed {
            assert_eq!(
                core.current
                    .as_ref()
                    .unwrap()
                    .snapshot
                    .as_ref()
                    .unwrap()
                    .choice,
                Some(choice("captured", Effort::High))
            );
            assert_eq!(
                sending(&mut core)
                    .iter()
                    .filter(|effect| matches!(effect, Effect::Grant(_)))
                    .count(),
                1
            );
        }
    }
}

#[test]
fn cancellation_after_begin_turn_and_model_away_back_never_grant() {
    for invalidation in 0..3 {
        let mut core = fresh();
        let snapshot = prepared(&core, Some(T));
        let cancel = Arc::clone(&snapshot.cancel);
        core.submit_hold(snapshot, "words".into(), None).unwrap();
        core.handle(Input::TurnStored { run: R }).unwrap();
        core.handle(built(R, 1, &[T])).unwrap();
        let key = engine_key(&core, R);
        match invalidation {
            0 => cancel.store(true, Ordering::SeqCst),
            1 => {
                for model in ["away", "captured"] {
                    core.handle(Input::ThreadOp(ThreadOp::SetModel {
                        request: 1,
                        thread: T,
                        choice: Some(choice(model, Effort::High)),
                    }))
                    .unwrap();
                }
            }
            2 => {
                for connection in [ConnectionTag(2), ConnectionTag(0)] {
                    core.handle(Input::Engines(
                        kumochi_protocol::message::ConnectionKind::ChatGpt,
                        Availability::Ready(Ready {
                            connection,
                            ..Ready::fixture()
                        }),
                    ))
                    .unwrap();
                }
            }
            _ => unreachable!(),
        }
        assert!(cancel.load(Ordering::SeqCst));
        assert!(
            !core
                .handle(Input::SendReady {
                    key: SendKey::Build(key),
                    hold: None
                })
                .unwrap()
                .iter()
                .any(|effect| matches!(effect, Effect::Grant(_)))
        );
        assert!(
            !core
                .handle(Input::SendReady {
                    key: SendKey::Build(key),
                    hold: None
                })
                .unwrap()
                .iter()
                .any(|effect| matches!(effect, Effect::Grant(_)))
        );
    }
}

#[test]
fn explicit_cancel_matches_epoch_and_preserves_the_typed_counter() {
    let mut core = fresh();
    core.submit_hold(prepared(&core, None), "words".into(), None)
        .unwrap();
    assert_eq!(core.cancel_hold(HoldKey { epoch: 8, ..KEY }), Vec::new());
    assert_eq!(core.current_run(), Some(R));
    assert!(!core.cancel_hold(KEY).is_empty());
    assert_eq!(core.current_run(), None);
    assert_eq!(core.turns_read, 0);
    assert_eq!(core.cancel_hold(KEY), Vec::new());
}

#[test]
fn hold_carriers_redact_content_and_ignore_execution_capabilities_in_equality() {
    let mut core = fresh();
    let read = read(&core, None);
    let mut other = read.clone();
    other.control = crate::recall::control::Control::new(std::time::Instant::now());
    other.snapshot.cancel = Arc::new(AtomicBool::new(true));
    assert_eq!(read, other);
    let prepared = Input::HoldPrepared {
        key: KEY,
        result: Ok(read.snapshot.clone()),
    };
    let failed = StoreOp::ReadHold(read.clone()).failed();
    assert_eq!(
        failed,
        Some(Input::HoldPrepared {
            key: KEY,
            result: Err(())
        })
    );
    let effects = core
        .submit_hold(
            read.snapshot.clone(),
            "zqx-transcript-sentinel".into(),
            None,
        )
        .unwrap();
    for debug in [
        format!("{:?}", StoreOp::ReadHold(read)),
        format!("{prepared:?}"),
        format!("{effects:?}"),
    ] {
        for marker in ["zqx-transcript-sentinel", "private-name-sentinel"] {
            crate::test_support::assert_no_preview(&debug, marker);
        }
    }
}

#[test]
fn a_held_runs_screen_goes_with_its_request_or_fails_the_run() {
    use crate::context::{InputItem, Jpeg, ModelRequest, Role, Screen, ScreenClass};
    let image = Jpeg::new(vec![0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
    let user = InputItem::Message {
        role: Role::User,
        text: "words".to_owned(),
    };
    let line = |text: &str| InputItem::Message {
        role: Role::Developer,
        text: text.to_owned(),
    };
    let picture = crate::context::screen_picture_line(1280, 720).expect("bundled picture line");
    let not_ready = "The screen was not included: it wasn't ready in time.";
    let cant_see = "The screen was not included: this model can't be sent images.";
    let cases = [
        (
            Some(Screen::Picture(
                image.clone(),
                None,
                crate::context::Geometry::FIXTURE,
            )),
            ConnectionKind::ChatGpt,
            Some(vec![
                user.clone(),
                InputItem::Image(image.clone()),
                line(&picture),
            ]),
        ),
        (
            Some(Screen::PictureNotIncluded(ScreenClass::NotReady)),
            ConnectionKind::ChatGpt,
            Some(vec![user.clone(), line(not_ready)]),
        ),
        (None, ConnectionKind::ChatGpt, Some(vec![user.clone()])),
        (
            Some(Screen::Picture(
                image,
                None,
                crate::context::Geometry::FIXTURE,
            )),
            ConnectionKind::AnthropicKey,
            Some(vec![user.clone(), line(cant_see)]),
        ),
    ];
    for (screen, connection, sent) in cases {
        let mut core = fresh();
        core.handle(Input::Engines(
            kumochi_protocol::message::ConnectionKind::ChatGpt,
            Availability::Ready(Ready {
                connection: ConnectionTag(0),
                models: vec![ModelInfo {
                    slug: ModelSlug::new("captured").unwrap(),
                    display_name: ModelName::new("captured model").unwrap(),
                    supported_efforts: kumochi_protocol::message::EffortSet::new([
                        kumochi_protocol::message::Effort::Low,
                    ]),
                }],
                trusted_draw: false,
                images: vec![ModelSlug::new("captured").unwrap()],
            }),
        ))
        .unwrap();
        core.submit_hold(prepared(&core, Some(T)), "words".into(), screen)
            .unwrap();
        core.handle(Input::TurnStored { run: R }).unwrap();
        let Input::ContextBuilt(mut done) = built(R, 1, &[T]) else {
            unreachable!()
        };
        done.result = Ok(Built {
            request: ModelRequest {
                choice: Some(ModelChoice {
                    connection,
                    ..choice("captured", Effort::High)
                }),
                instructions: String::new(),
                input: vec![user.clone()],
                tools: Vec::new(),
            },
            sources: vec![T],
        });
        let effects = core.handle(Input::ContextBuilt(done)).unwrap();
        let started = effects.iter().find_map(|effect| match effect {
            Effect::StartEngine { request } => Some(request.request.input.clone()),
            _ => None,
        });
        assert_eq!(started, sent);
        if sent.is_none() {
            assert!(effects.iter().any(|effect| matches!(
                effect,
                Effect::Control(ControlToShell::RunState { error: Some(error), .. })
                    if error.key() == kumochi_protocol::message::ErrorKey::ScreenUnavailable
            )));
        }
    }
}

#[test]
fn a_held_runs_image_stays_out_of_inline_compaction_and_follows_its_turn_after() {
    use kumochi_protocol::message::EventId;

    use crate::context::{InputItem, Jpeg, ModelRequest, Role, Screen};
    use crate::coordinator::{CompactBuilt, ContextBuilt, JobAsk, Unbuilt};
    let image = Jpeg::new(vec![0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
    let message = |role, text: &str| InputItem::Message {
        role,
        text: text.to_owned(),
    };
    let request = |input| ModelRequest {
        choice: Some(choice("captured", Effort::High)),
        instructions: String::new(),
        input,
        tools: Vec::new(),
    };
    let mut core = ready_for("captured");
    core.submit_hold(
        prepared(&core, Some(T)),
        "words".into(),
        Some(Screen::Picture(
            image.clone(),
            None,
            crate::context::Geometry::FIXTURE,
        )),
    )
    .unwrap();
    core.handle(Input::TurnStored { run: R }).unwrap();
    let first = engine_key(&core, R);
    let effects = core
        .handle(Input::ContextBuilt(ContextBuilt {
            key: first,
            snapshot: None,
            result: Err(Unbuilt::TooLarge { room: Some(500) }),
        }))
        .unwrap();
    assert!(matches!(
        effects[..],
        [Effect::Store(StoreOp::CompactContext(_))]
    ));
    let compacting = engine_key(&core, R);
    let summary = vec![message(Role::User, "older runs")];
    let effects = core
        .handle(Input::CompactBuilt(CompactBuilt {
            key: compacting,
            result: Ok(Some((
                JobAsk {
                    generation: Generation(5),
                    built: Built {
                        request: request(summary.clone()),
                        sources: vec![T],
                    },
                    covers: Some((EventId(20), EventId(31))),
                },
                100,
            ))),
        }))
        .unwrap();
    assert_eq!(
        started(&effects),
        vec![summary],
        "the summary goes without the image"
    );
    core.handle(Input::SendReady {
        key: SendKey::Build(compacting),
        hold: None,
    })
    .unwrap();
    core.handle(engine(compacting, TurnEvent::TextDelta("Short".to_owned())))
        .unwrap();
    core.handle(engine(compacting, TurnEvent::Finished(Finish::Completed)))
        .unwrap();
    core.handle(Input::SummaryStored {
        owner: SendKey::Build(compacting),
        applied: true,
    })
    .unwrap();
    let rebuilt = engine_key(&core, R);
    let note = message(Role::Developer, "summary of older runs");
    let user = message(Role::User, "words");
    let effects = core
        .handle(Input::ContextBuilt(ContextBuilt {
            key: rebuilt,
            snapshot: None,
            result: Ok(Built {
                request: request(vec![note.clone(), user.clone()]),
                sources: vec![T],
            }),
        }))
        .unwrap();
    assert_eq!(
        started(&effects),
        vec![vec![
            note,
            user,
            InputItem::Image(image),
            message(
                Role::Developer,
                &crate::context::screen_picture_line(1280, 720).expect("bundled picture line")
            ),
        ]]
    );
}

/// `key`'s build of `sources`: the user's words, on a model that can take an image.
fn screened(key: BuildKey, sources: &[ThreadId]) -> Input {
    use crate::context::{InputItem, ModelRequest, Role};
    Input::ContextBuilt(ContextBuilt {
        key,
        snapshot: None,
        result: Ok(Built {
            request: ModelRequest {
                choice: Some(choice("captured", Effort::High)),
                instructions: String::new(),
                input: vec![InputItem::Message {
                    role: Role::User,
                    text: "words".to_owned(),
                }],
                tools: Vec::new(),
            },
            sources: sources.to_vec(),
        }),
    })
}

fn told(effects: &[Effect]) -> Vec<&Effect> {
    effects
        .iter()
        .filter(|effect| {
            matches!(
                effect,
                Effect::Control(ControlToShell::HoldScreen { .. }) | Effect::HoldScreen { .. }
            )
        })
        .collect()
}

fn starts(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|effect| {
            matches!(
                effect,
                Effect::Store(StoreOp::BuildContext(_)) | Effect::StartEngine { .. }
            )
        })
        .count()
}

#[test]
fn a_held_turn_stores_its_screen_before_any_build_can_start() {
    use kumochi_protocol::message::HeldScreen;

    use crate::context::{Jpeg, Screen, ScreenClass};
    let image = Jpeg::new(vec![0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
    let changed = HeldScreen::NotIncluded(ScreenClass::Changed);
    for (screen, held) in [
        (
            Some(Screen::PictureNotIncluded(ScreenClass::Changed)),
            Some(changed),
        ),
        (
            Some(Screen::Picture(
                image,
                None,
                crate::context::Geometry::FIXTURE,
            )),
            Some(HeldScreen::Screen),
        ),
        (
            Some(Screen::PictureNotIncluded(ScreenClass::TooLarge)),
            Some(HeldScreen::NotIncluded(ScreenClass::TooLarge)),
        ),
        (None, None),
    ] {
        let mut core = ready_for("captured");
        let effects = core
            .submit_hold(prepared(&core, Some(T)), "words".into(), screen)
            .unwrap();
        assert_eq!(
            effects[0],
            Effect::Store(StoreOp::BeginTurn {
                thread: T,
                title: None,
                run: R,
                text: "words".into(),
                screen: held,
                local_default: crate::config::DefaultIntent::Other,
                local: None,
            })
        );
        assert_eq!(
            starts(&effects),
            0,
            "nothing builds before the turn commits"
        );
        let effects = core.handle(Input::TurnStored { run: R }).unwrap();
        assert!(matches!(
            effects[..],
            [
                Effect::HoldStored(KEY),
                Effect::Store(StoreOp::BuildContext(_))
            ]
        ));
    }
}

fn receipts(effects: &[Effect]) -> Vec<HoldKey> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::HoldStored(key) => Some(*key),
            _ => None,
        })
        .collect()
}

#[test]
fn only_the_held_runs_stored_turn_sends_its_receipt() {
    let mut core = fresh();
    let effects = core
        .submit_hold(prepared(&core, Some(T)), "words".into(), None)
        .unwrap();
    assert_eq!(
        receipts(&effects),
        [],
        "the queued turn and Thinking aren't a receipt"
    );
    let effects = core.handle(Input::TurnStored { run: R }).unwrap();
    assert_eq!(receipts(&effects), [KEY]);

    let mut core = fresh();
    let effects = core
        .handle(Input::Turn {
            turn: 1,
            thread: Some(T),
            text: "typed words".into(),
        })
        .unwrap();
    assert_eq!(receipts(&effects), []);
    let effects = core.handle(Input::TurnStored { run: R }).unwrap();
    assert_eq!(receipts(&effects), [], "a typed turn has no hold");

    let mut core = ready_for("captured");
    core.submit_hold(prepared(&core, Some(T)), "words".into(), None)
        .unwrap();
    let effects = core.handle(Input::StoreFailed { run: R }).unwrap();
    assert_eq!(receipts(&effects), []);
}

#[test]
fn a_held_turn_whose_write_fails_sends_nothing_and_fails_the_run() {
    use crate::context::{Jpeg, Screen};
    let mut core = ready_for("captured");
    let image = Jpeg::new(vec![0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
    core.submit_hold(
        prepared(&core, Some(T)),
        "words".into(),
        Some(Screen::Picture(
            image,
            None,
            crate::context::Geometry::FIXTURE,
        )),
    )
    .unwrap();
    let effects = core.handle(Input::StoreFailed { run: R }).unwrap();
    assert_eq!(starts(&effects), 0, "{effects:?}");
    assert_eq!(told(&effects), Vec::<&Effect>::new());
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::Control(ControlToShell::RunState {
            run: R,
            phase: Phase::Failed,
            ..
        })
    )));
    assert_eq!(core.current_run(), None);
    assert_eq!(core.handle(Input::TurnStored { run: R }), Err(Stale));
}

#[test]
fn a_held_runs_screen_is_told_once_and_an_image_once_its_send_may_have_written_it() {
    use kumochi_protocol::message::{Deleted, HeldScreen};

    use crate::context::{Geometry, Jpeg, Screen, ScreenClass};
    const B: ThreadId = ThreadId(2);
    let image = Jpeg::new(vec![0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
    for (screen, held, early) in [
        (
            Some(Screen::Picture(image, None, Geometry::FIXTURE)),
            Some(HeldScreen::Screen),
            false,
        ),
        (
            Some(Screen::PictureNotIncluded(ScreenClass::Changed)),
            Some(HeldScreen::NotIncluded(ScreenClass::Changed)),
            true,
        ),
        (None, None, false),
    ] {
        let mut core = ready_for("captured");
        core.submit_hold(prepared(&core, Some(T)), "words".into(), screen)
            .unwrap();
        core.handle(Input::TurnStored { run: R }).unwrap();
        let first = engine_key(&core, R);
        let effects = core.handle(screened(first, &[T, B])).unwrap();
        let expected = held.filter(|_| early).map_or_else(Vec::new, |outcome| {
            vec![Effect::Control(ControlToShell::HoldScreen {
                gesture: KEY.gesture,
                outcome,
            })]
        });
        assert_eq!(effects.len(), expected.len() + 1, "{effects:?}");
        assert_eq!(effects[..expected.len()], expected[..]);
        assert!(matches!(effects.last(), Some(Effect::StartEngine { .. })));
        core.handle(Input::Delete {
            thread: B,
            after_turns: 0,
            resend: false,
        })
        .unwrap();
        let mut later = core
            .handle(Input::SendReady {
                key: SendKey::Build(first),
                hold: None,
            })
            .unwrap();
        assert!(later.contains(&Effect::Rebuild(SendKey::Build(first))));
        later.extend(
            core.handle(Input::Deleted {
                thread: B,
                outcome: Deleted::Hidden,
                last_run: None,
            })
            .unwrap(),
        );
        let again = engine_key(&core, R);
        assert_ne!(again, first, "a new attempt");
        later.extend(core.handle(screened(again, &[T])).unwrap());
        assert_eq!(
            later
                .iter()
                .filter(|effect| matches!(effect, Effect::StartEngine { .. }))
                .count(),
            1,
            "the rebuilt request starts"
        );
        later.extend(
            core.handle_with_screen_grant(Input::SendReady {
                key: SendKey::Build(again),
                hold: None,
            })
            .unwrap(),
        );
        let lease = later
            .iter()
            .find_map(|effect| match effect {
                Effect::Grant(lease) => Some(*lease),
                _ => None,
            })
            .expect("granted");
        assert_eq!(told(&later), Vec::<&Effect>::new(), "nothing at the grant");
        let settled = core.handle(Input::SendSettled { lease }).unwrap();
        let sent: Vec<Effect> = held
            .filter(|_| !early)
            .map(|outcome| {
                [
                    Effect::HoldScreen { hold: KEY, outcome },
                    Effect::Store(StoreOp::SentScreen { run: R }),
                    Effect::EventsChanged {
                        hold: KEY,
                        thread: T,
                    },
                ]
            })
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(settled, sent, "told once");
    }
}

#[test]
fn a_held_run_that_never_starts_a_request_tells_nothing() {
    use crate::context::{Jpeg, Screen};
    let mut core = ready_for("captured");
    let image = Jpeg::new(vec![0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
    let mut effects = core
        .submit_hold(
            prepared(&core, Some(T)),
            "words".into(),
            Some(Screen::Picture(
                image,
                None,
                crate::context::Geometry::FIXTURE,
            )),
        )
        .unwrap();
    effects.extend(core.handle(Input::TurnStored { run: R }).unwrap());
    let key = engine_key(&core, R);
    effects.extend(core.cancel_hold(KEY));
    assert_eq!(core.current_run(), None);
    assert_eq!(core.handle(screened(key, &[T])), Err(Stale));
    assert_eq!(told(&effects), Vec::<&Effect>::new());
}

#[test]
fn a_picture_its_route_cant_take_goes_as_model_cant_see_before_any_send() {
    use crate::context::{InputItem, Jpeg, Role, Screen, ScreenClass};
    use kumochi_protocol::message::HeldScreen;
    let mut core = ready_for("captured");
    let image = Jpeg::new(vec![0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
    core.submit_hold(
        prepared(&core, Some(T)),
        "words".into(),
        Some(Screen::Picture(
            image,
            None,
            crate::context::Geometry::FIXTURE,
        )),
    )
    .unwrap();
    core.handle(Input::TurnStored { run: R }).unwrap();
    let key = engine_key(&core, R);
    let Input::ContextBuilt(mut done) = screened(key, &[T]) else {
        unreachable!()
    };
    done.result.as_mut().unwrap().request.choice = Some(ModelChoice {
        connection: ConnectionKind::AnthropicKey,
        ..choice("captured", Effort::High)
    });
    let effects = core.handle(Input::ContextBuilt(done)).unwrap();
    let started = effects.iter().find_map(|effect| match effect {
        Effect::StartEngine { request } => Some(request.request.input.clone()),
        _ => None,
    });
    assert_eq!(
        started,
        Some(vec![
            InputItem::Message {
                role: Role::User,
                text: "words".to_owned(),
            },
            InputItem::Message {
                role: Role::Developer,
                text: "The screen was not included: this model can't be sent images.".to_owned(),
            },
        ])
    );
    assert!(effects.contains(&Effect::Store(StoreOp::CantSeeScreen { run: R })));
    let cant_see = Effect::Control(ControlToShell::HoldScreen {
        gesture: KEY.gesture,
        outcome: HeldScreen::NotIncluded(ScreenClass::ModelCantSee),
    });
    assert_eq!(told(&effects), [&cant_see]);
    assert!(!effects.iter().any(|effect| matches!(
        effect,
        Effect::Control(ControlToShell::RunState { error: Some(_), .. })
    )));
}

/// A local route takes no screen: a held turn on it fails before any request starts, rather
/// than going without its screen.
#[test]
fn a_held_screen_on_a_local_route_fails_the_run_before_any_send() {
    use crate::context::{Jpeg, Screen};
    let mut core = fresh();
    core.handle(Input::Engines(
        ConnectionKind::LocalChat,
        Availability::Ready(Ready {
            connection: ConnectionTag(0),
            models: vec![ModelInfo {
                slug: ModelSlug::new("captured").unwrap(),
                display_name: ModelName::new("captured model").unwrap(),
                supported_efforts: EffortSet::new([Effort::High]),
            }],
            trusted_draw: false,
            images: Vec::new(),
        }),
    ))
    .unwrap();
    let local = ModelChoice {
        connection: ConnectionKind::LocalChat,
        ..choice("captured", Effort::High)
    };
    let StoreOp::ReadHold(read) = core
        .prepare_hold(
            KEY,
            Some(T),
            12,
            RunSnapshot {
                choice: Some(local.clone()),
                ..defaults()
            },
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap()
    else {
        panic!("hold read")
    };
    let mut snapshot = read.snapshot;
    snapshot.generation = Some(Generation(0));
    let image = Jpeg::new(vec![0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
    core.submit_hold(
        snapshot,
        "words".into(),
        Some(Screen::Picture(
            image,
            None,
            crate::context::Geometry::FIXTURE,
        )),
    )
    .unwrap();
    core.handle(Input::TurnStored { run: R }).unwrap();
    let Input::ContextBuilt(mut done) = screened(engine_key(&core, R), &[T]) else {
        unreachable!()
    };
    done.result.as_mut().unwrap().request.choice = Some(local);
    let effects = core.handle(Input::ContextBuilt(done)).unwrap();
    assert_eq!(starts(&effects), 0);
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::Control(ControlToShell::RunState { error: Some(error), .. })
            if error.key() == kumochi_protocol::message::ErrorKey::ScreenUnavailable
    )));
}

/// A coordinator whose engines are ready with `model` listed.
fn held_catalog(model: &str, effort: Effort) -> Input {
    Input::Engines(
        ConnectionKind::ChatGpt,
        Availability::Ready(Ready {
            connection: ConnectionTag(0),
            models: vec![ModelInfo {
                slug: ModelSlug::new(model).unwrap(),
                display_name: ModelName::new("captured model").unwrap(),
                supported_efforts: EffortSet::new([effort]),
            }],
            trusted_draw: false,
            images: vec![ModelSlug::new(model).unwrap()],
        }),
    )
}

fn ready_for(model: &str) -> Coordinator {
    let mut core = fresh();
    core.handle(held_catalog(model, Effort::Low)).unwrap();
    core
}

#[test]
fn held_round_one_reentry_keeps_its_granted_effort_and_raw_fence() {
    const B: ThreadId = ThreadId(2);
    let mut core = ready_for("captured");
    let hold = prepared(&core, Some(T));
    assert_eq!(hold.defaults.choice, Some(choice("captured", Effort::High)));
    core.submit_hold(hold, "words".into(), None).unwrap();
    core.handle(Input::TurnStored { run: R }).unwrap();
    let first = engine_key(&core, R);
    let body = |effects: &[Effect]| {
        let request = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::StartEngine { request } => Some(&request.request),
                _ => None,
            })
            .expect("an eligible request starts");
        crate::engines::responses::body(request).unwrap()
    };
    let started = core.handle(screened(first, &[T, B])).unwrap();
    assert_eq!(body(&started)["reasoning"]["effort"], "low");
    core.handle(held_catalog("captured", Effort::Medium))
        .unwrap();
    core.handle(Input::Delete {
        thread: B,
        after_turns: 0,
        resend: false,
    })
    .unwrap();
    assert!(
        core.handle(Input::SendReady {
            key: SendKey::Build(first),
            hold: None,
        })
        .unwrap()
        .contains(&Effect::Rebuild(SendKey::Build(first)))
    );
    let effects = core
        .handle(Input::Deleted {
            thread: B,
            outcome: kumochi_protocol::message::Deleted::Hidden,
            last_run: None,
        })
        .unwrap();
    let rebuild = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Store(StoreOp::BuildContext(rebuild)) => Some(rebuild),
            _ => None,
        })
        .expect("the deleted source is rebuilt");
    assert_ne!(rebuild.key, first);
    assert_eq!(rebuild.key.round, 1);
    assert_eq!(
        rebuild.snapshot.as_ref().unwrap().choice,
        Some(choice("captured", Effort::Low)),
    );
    let restarted = core.handle(screened(rebuild.key, &[T])).unwrap();
    let body = body(&restarted);
    assert_eq!(body["model"], "captured");
    assert_eq!(body["reasoning"]["effort"], "low");
    let granted = core
        .handle(Input::SendReady {
            key: SendKey::Build(rebuild.key),
            hold: None,
        })
        .unwrap();
    assert!(granted.iter().any(|effect| matches!(
        effect, Effect::Grant(lease) if lease.key == SendKey::Build(rebuild.key)
    )));
}

/// The inputs of every engine start in `effects`.
fn started(effects: &[Effect]) -> Vec<Vec<crate::context::InputItem>> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::StartEngine { request } => Some(request.request.input.clone()),
            _ => None,
        })
        .collect()
}

fn image() -> crate::context::Screen {
    crate::context::Screen::Picture(
        crate::context::Jpeg::new(vec![0xFF, 0xD8, 0xFF, 0xD9]).unwrap(),
        None,
        crate::context::Geometry::FIXTURE,
    )
}

/// The runs whose screen `effects` mark withdrawn.
fn withdrawals(effects: &[Effect]) -> Vec<RunId> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Store(
                StoreOp::WithdrawScreen { run }
                | StoreOp::RepairScreen {
                    run,
                    correction: crate::store::UnsentScreen::Withdrawn,
                },
            ) => Some(*run),
            _ => None,
        })
        .collect()
}

/// The runs whose stored screen `effects` clear because no request carried it.
fn forgotten(effects: &[Effect]) -> Vec<RunId> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Store(
                StoreOp::RepairScreen {
                    run,
                    correction: crate::store::UnsentScreen::Clear,
                }
                | StoreOp::EndRun {
                    run,
                    screen: Some(crate::store::UnsentScreen::Clear),
                    ..
                },
            ) => Some(*run),
            _ => None,
        })
        .collect()
}

/// Ends the current run R: 0 the user's cancel, 1 a Stop, 2 its turn's failed store write, 3 its
/// engine failing once a request has started, 4 its model connection failing, 5 its body refused
/// as too large, or 6 no bearer for its connection.
fn ended(core: &mut Coordinator, how: usize) -> Vec<Effect> {
    use crate::engines::{EngineFailure, Finish};
    match how {
        0 => core.cancel_hold(KEY),
        1 => core
            .handle(Input::Stop {
                run: R,
                revealed: Vec::new(),
            })
            .expect("current"),
        3 => core
            .handle(engine(
                engine_key(core, R),
                TurnEvent::Finished(Finish::Failed(EngineFailure::Provider)),
            ))
            .expect("current"),
        4 => core
            .handle(engine(
                engine_key(core, R),
                TurnEvent::Finished(Finish::Failed(EngineFailure::Stream(
                    crate::connections::model::error::Failure::Transport,
                ))),
            ))
            .expect("current"),
        5 => core
            .handle(engine(
                engine_key(core, R),
                TurnEvent::Finished(Finish::Failed(EngineFailure::Stream(
                    crate::connections::model::error::Failure::Request,
                ))),
            ))
            .expect("current"),
        6 => core
            .handle(engine(
                engine_key(core, R),
                TurnEvent::Finished(Finish::Failed(EngineFailure::Access(None))),
            ))
            .expect("current"),
        _ => core.handle(Input::StoreFailed { run: R }).expect("current"),
    }
}

#[test]
fn a_run_that_ends_before_its_first_request_stores_no_picture() {
    use crate::context::{Jpeg, Screen, ScreenClass};
    let picture = || {
        Screen::Picture(
            Jpeg::new(vec![0xFF, 0xD8, 0xFF, 0xD9]).unwrap(),
            None,
            crate::context::Geometry::FIXTURE,
        )
    };
    for how in 0..3 {
        for (screen, cleared) in [
            (picture(), vec![R]),
            (Screen::PictureNotIncluded(ScreenClass::Changed), vec![]),
        ] {
            let mut core = ready_for("captured");
            core.submit_hold(prepared(&core, Some(T)), "words".into(), Some(screen))
                .unwrap();
            if how != 2 {
                core.handle(Input::TurnStored { run: R }).unwrap();
            }
            let effects = ended(&mut core, how);
            assert_eq!(core.current_run(), None, "{how}");
            assert_eq!(
                forgotten(&effects),
                if how == 2 { vec![] } else { cleared },
                "{how}"
            );
        }
    }
}

#[test]
fn a_run_whose_first_send_was_granted_keeps_its_picture_however_it_ends() {
    for how in [0, 1, 3, 4] {
        let mut core = ready_for("captured");
        core.submit_hold(prepared(&core, Some(T)), "words".into(), Some(image()))
            .unwrap();
        core.handle(Input::TurnStored { run: R }).unwrap();
        let first = engine_key(&core, R);
        assert_eq!(starts(&core.handle(screened(first, &[T])).unwrap()), 1);
        assert!(
            sending(&mut core)
                .iter()
                .any(|effect| matches!(effect, Effect::Grant(_)))
        );
        let effects = ended(&mut core, how);
        assert_eq!(core.current_run(), None, "{how}");
        assert_eq!(forgotten(&effects), [], "{how}");
    }
}

#[test]
fn turning_showing_the_screen_off_before_the_first_request_records_the_turn_withdrawn() {
    use crate::context::{Screen, ScreenClass};
    let mut core = ready_for("captured");
    core.submit_hold(prepared(&core, Some(T)), "words".into(), Some(image()))
        .unwrap();
    core.handle(Input::TurnStored { run: R }).unwrap();
    assert_eq!(
        withdrawals(&core.handle(Input::ShowScreenOff).unwrap()),
        [R]
    );
    assert!(matches!(core.current_screen(), Some(Screen::Withdrawn)));
    assert_eq!(
        withdrawals(&core.handle(Input::ShowScreenOff).unwrap()),
        [],
        "written once"
    );

    let mut core = ready_for("captured");
    let closed = Screen::PictureNotIncluded(ScreenClass::Changed);
    core.submit_hold(prepared(&core, Some(T)), "words".into(), Some(closed))
        .unwrap();
    core.handle(Input::TurnStored { run: R }).unwrap();
    assert_eq!(withdrawals(&core.handle(Input::ShowScreenOff).unwrap()), []);
    assert!(matches!(
        core.current_screen(),
        Some(Screen::PictureNotIncluded(ScreenClass::Changed))
    ));
}

#[test]
fn a_turn_still_queued_behind_an_older_run_is_stored_withdrawn() {
    use kumochi_protocol::message::HeldScreen;
    const NEXT: RunId = RunId(R.0 + 1);
    let mut core = ready_for("captured");
    core.submit_hold(prepared(&core, Some(T)), "first".into(), None)
        .unwrap();
    let queued = core
        .submit_hold(prepared(&core, Some(T)), "second".into(), Some(image()))
        .unwrap();
    assert!(
        !queued
            .iter()
            .any(|effect| matches!(effect, Effect::Store(StoreOp::BeginTurn { .. }))),
        "{queued:?}"
    );
    assert_eq!(withdrawals(&core.handle(Input::ShowScreenOff).unwrap()), []);
    let effects = core.handle(Input::TurnStored { run: R }).unwrap();
    assert!(
        effects.contains(&Effect::Store(StoreOp::BeginTurn {
            thread: T,
            title: None,
            run: NEXT,
            text: "second".into(),
            screen: Some(HeldScreen::Withdrawn),
            local_default: crate::config::DefaultIntent::Other,
            local: None,
        })),
        "{effects:?}"
    );
}

#[test]
fn a_turn_still_queued_when_its_run_ends_is_stored_with_no_picture() {
    const NEXT: RunId = RunId(R.0 + 1);
    let mut core = ready_for("captured");
    core.submit_hold(prepared(&core, Some(T)), "first".into(), None)
        .unwrap();
    core.submit_hold(prepared(&core, Some(T)), "second".into(), Some(image()))
        .unwrap();
    let stopped = core
        .handle(Input::Stop {
            run: NEXT,
            revealed: Vec::new(),
        })
        .unwrap();
    assert_eq!(forgotten(&stopped), []);
    let effects = core.handle(Input::TurnStored { run: R }).unwrap();
    assert!(
        effects.contains(&Effect::Store(StoreOp::BeginTurn {
            thread: T,
            title: None,
            run: NEXT,
            text: "second".into(),
            screen: None,
            local_default: crate::config::DefaultIntent::Other,
            local: None,
        })),
        "{effects:?}"
    );
}

#[test]
fn turning_showing_the_screen_off_after_the_first_granted_send_keeps_the_turn_attached() {
    use crate::context::Screen;
    let mut core = ready_for("captured");
    core.submit_hold(prepared(&core, Some(T)), "words".into(), Some(image()))
        .unwrap();
    core.handle(Input::TurnStored { run: R }).unwrap();
    let first = engine_key(&core, R);
    assert_eq!(starts(&core.handle(screened(first, &[T])).unwrap()), 1);
    assert!(
        sending(&mut core)
            .iter()
            .any(|effect| matches!(effect, Effect::Grant(_)))
    );
    assert_eq!(withdrawals(&core.handle(Input::ShowScreenOff).unwrap()), []);
    assert!(
        matches!(core.current_screen(), Some(Screen::Withdrawn)),
        "the image still drops"
    );
}

#[test]
fn a_started_requests_send_is_refused_once_showing_the_screen_is_off() {
    let mut core = ready_for("captured");
    core.submit_hold(prepared(&core, Some(T)), "words".into(), Some(image()))
        .unwrap();
    core.handle(Input::TurnStored { run: R }).unwrap();
    let first = engine_key(&core, R);
    assert_eq!(starts(&core.handle(screened(first, &[T])).unwrap()), 1);
    let mut effects = core.handle(Input::ShowScreenOff).unwrap();
    effects.extend(
        core.handle(Input::SendReady {
            key: SendKey::Build(first),
            hold: None,
        })
        .unwrap(),
    );
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Grant(_))),
        "{effects:?}"
    );
    assert!(effects.contains(&Effect::Rebuild(SendKey::Build(first))));
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::Control(ControlToShell::RunState { run: R, error: Some(error), .. })
            if error.key() == kumochi_protocol::message::ErrorKey::ScreenUnavailable
    )));
    assert_eq!(
        withdrawals(&effects),
        [R],
        "no send was granted, so the turn says withdrawn"
    );
    assert_eq!(told(&effects), Vec::<&Effect>::new());
    assert_eq!(core.current_run(), None);
}

#[test]
fn a_run_still_ending_has_its_image_withdrawn_too() {
    let mut core = ready_for("captured");
    core.submit_hold(prepared(&core, Some(T)), "words".into(), Some(image()))
        .unwrap();
    core.handle(Input::TurnStored { run: R }).unwrap();
    core.cancel_hold(KEY);
    assert_eq!(core.current_run(), None);
    assert_eq!(
        withdrawals(&core.handle(Input::ShowScreenOff).unwrap()),
        [R]
    );
}

#[test]
fn a_withdrawn_run_fails_with_screen_unavailable_before_any_request() {
    let mut core = ready_for("captured");
    core.submit_hold(prepared(&core, Some(T)), "words".into(), Some(image()))
        .unwrap();
    core.handle(Input::TurnStored { run: R }).unwrap();
    let key = engine_key(&core, R);
    let mut effects = core.handle(Input::ShowScreenOff).unwrap();
    effects.extend(core.handle(screened(key, &[T])).unwrap());
    assert_eq!(starts(&effects), 0, "{effects:?}");
    assert_eq!(told(&effects), Vec::<&Effect>::new());
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::Control(ControlToShell::RunState { run: R, error: Some(error), .. })
            if error.key() == kumochi_protocol::message::ErrorKey::ScreenUnavailable
    )));
    assert_eq!(core.current_run(), None);
}

#[test]
fn only_a_screen_hold_s_picture_makes_a_run_store_its_items_without_boxes() {
    use crate::context::{Jpeg, Screen, ScreenClass};
    let image = Jpeg::new(vec![0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
    for (screen, pictured) in [
        (
            Some(Screen::PictureNotIncluded(ScreenClass::Changed)),
            false,
        ),
        (
            Some(Screen::Picture(
                image,
                None,
                crate::context::Geometry::FIXTURE,
            )),
            true,
        ),
        (
            Some(Screen::PictureNotIncluded(ScreenClass::TooLarge)),
            false,
        ),
        (None, false),
    ] {
        let mut core = ready_for("captured");
        core.submit_hold(prepared(&core, Some(T)), "words".into(), screen)
            .unwrap();
        assert_eq!(core.current.as_ref().expect("run").pictured, pictured);
    }
}

/// A request admitted but never granted its send, such as one whose body was refused as too large
/// or whose sign-in couldn't be read, sent nothing of the hold's screen.
#[test]
fn a_run_admitted_but_never_granted_a_send_stores_no_picture_and_tells_nothing() {
    use crate::context::{Jpeg, Screen};
    let picture = || {
        Screen::Picture(
            Jpeg::new(vec![0xFF, 0xD8, 0xFF, 0xD9]).unwrap(),
            None,
            crate::context::Geometry::FIXTURE,
        )
    };
    for how in [0, 1, 3, 5, 6] {
        for screen in [image(), picture()] {
            let mut core = ready_for("captured");
            core.submit_hold(prepared(&core, Some(T)), "words".into(), Some(screen))
                .unwrap();
            core.handle(Input::TurnStored { run: R }).unwrap();
            let first = engine_key(&core, R);
            let admitted = core.handle(screened(first, &[T])).unwrap();
            assert_eq!(starts(&admitted), 1);
            let effects = ended(&mut core, how);
            assert_eq!(core.current_run(), None, "{how}");
            assert_eq!(forgotten(&effects), [R], "{how}");
            assert_eq!(told(&admitted), Vec::<&Effect>::new(), "{how}");
            assert_eq!(told(&effects), Vec::<&Effect>::new(), "{how}");
        }
    }
}

/// An inline compaction's request holds only text, so its grant leaves the image untold: a Stop
/// then clears the stored picture, sharing turned off records it withdrawn, and the image's own
/// send afterwards tells once it may have written it.
#[test]
fn an_inline_compaction_s_grant_leaves_a_held_image_untold() {
    use kumochi_protocol::message::{EventId, HeldScreen};

    use crate::coordinator::{CompactBuilt, JobAsk, Unbuilt};
    for after in ["a stop", "sharing off", "the image's send"] {
        let mut core = ready_for("captured");
        core.submit_hold(prepared(&core, Some(T)), "words".into(), Some(image()))
            .unwrap();
        core.handle(Input::TurnStored { run: R }).unwrap();
        let first = engine_key(&core, R);
        core.handle(Input::ContextBuilt(ContextBuilt {
            key: first,
            snapshot: None,
            result: Err(Unbuilt::TooLarge { room: Some(500) }),
        }))
        .unwrap();
        let compaction = engine_key(&core, R);
        let started = core
            .handle(Input::CompactBuilt(CompactBuilt {
                key: compaction,
                result: Ok(Some((
                    JobAsk {
                        generation: Generation(5),
                        built: crate::context::Built {
                            request: request(),
                            sources: vec![T],
                        },
                        covers: Some((EventId(20), EventId(31))),
                    },
                    100,
                ))),
            }))
            .unwrap();
        assert_eq!(starts(&started), 1, "{after}");
        let granted = core
            .handle(Input::SendReady {
                key: SendKey::Build(compaction),
                hold: None,
            })
            .unwrap();
        assert!(
            granted
                .iter()
                .any(|effect| matches!(effect, Effect::Grant(_))),
            "{after}"
        );
        assert_eq!(told(&granted), Vec::<&Effect>::new(), "{after}");
        match after {
            "a stop" => {
                let effects = ended(&mut core, 1);
                assert_eq!(forgotten(&effects), [R]);
                assert_eq!(told(&effects), Vec::<&Effect>::new());
            }
            "sharing off" => assert_eq!(
                withdrawals(&core.handle(Input::ShowScreenOff).unwrap()),
                [R]
            ),
            _ => {
                core.handle(engine(compaction, TurnEvent::TextDelta("Short".to_owned())))
                    .unwrap();
                core.handle(engine(compaction, TurnEvent::Finished(Finish::Completed)))
                    .unwrap();
                core.handle(Input::SummaryStored {
                    owner: SendKey::Build(compaction),
                    applied: true,
                })
                .unwrap();
                let built = engine_key(&core, R);
                assert_ne!(built, compaction);
                assert_eq!(starts(&core.handle(screened(built, &[T])).unwrap()), 1);
                let granted = sending(&mut core);
                assert_eq!(told(&granted), Vec::<&Effect>::new());
                let lease = granted
                    .iter()
                    .find_map(|effect| match effect {
                        Effect::Grant(lease) => Some(*lease),
                        _ => None,
                    })
                    .expect("granted");
                assert_eq!(
                    core.handle(Input::SendSettled { lease }).unwrap(),
                    [
                        Effect::HoldScreen {
                            hold: KEY,
                            outcome: HeldScreen::Screen,
                        },
                        Effect::Store(StoreOp::SentScreen { run: R }),
                        Effect::EventsChanged {
                            hold: KEY,
                            thread: T,
                        },
                    ]
                );
            }
        }
    }
}

#[path = "screen_sent_tests.rs"]
mod sent;

#[test]
fn turning_showing_the_screen_off_before_any_send_is_granted_records_the_turn_withdrawn() {
    let mut core = ready_for("captured");
    core.submit_hold(prepared(&core, Some(T)), "words".into(), Some(image()))
        .unwrap();
    core.handle(Input::TurnStored { run: R }).unwrap();
    let first = engine_key(&core, R);
    assert_eq!(starts(&core.handle(screened(first, &[T])).unwrap()), 1);
    assert_eq!(
        withdrawals(&core.handle(Input::ShowScreenOff).unwrap()),
        [R]
    );
}

/// A `SetModel` that cancels a held run fails its bound launch's gate in that same transition.
/// A Clear does the same, and its failed write revives nothing.
#[test]
fn a_set_model_that_cancels_a_held_run_fails_its_launchs_gate_at_once() {
    for write in [Some(choice("away", Effort::High)), None] {
        set_model_fails_the_gate(write);
    }
}

fn set_model_fails_the_gate(write: Option<kumochi_protocol::message::ModelChoice>) {
    let mut core = fresh();
    let snapshot = prepared(&core, Some(T));
    core.submit_hold(snapshot, "words".into(), None).unwrap();
    core.handle(Input::TurnStored { run: R }).unwrap();
    core.handle(built(R, 1, &[T])).unwrap();
    let gate = crate::engines::claude_code::audit::AuditGate::new();
    gate.pass();
    let bind = crate::engines::claude_code::launch::Bind {
        build: engine_key(&core, R),
        launch: crate::bridge::LaunchId(1),
        offer: crate::engines::claude_code::launch::Offer::for_tests(Origin::Task(T), Vec::new()),
        until: std::time::Instant::now() + std::time::Duration::from_secs(60),
        reply: tokio::sync::oneshot::channel().0,
    };
    assert!(core.mcp_bound(&bind, T, gate.clone()).is_some());
    core.handle(Input::ThreadOp(ThreadOp::SetModel {
        request: 1,
        thread: T,
        choice: write,
    }))
    .unwrap();
    assert!(!gate.may_call());
    core.handle(Input::ModelSet {
        session: core.model_session(),
        request: 1,
        thread: T,
        result: kumochi_protocol::message::ChoiceRead::Failed,
    })
    .unwrap();
    assert!(!gate.may_call(), "a failed write doesn't reopen the gate");
}
