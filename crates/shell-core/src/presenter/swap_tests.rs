use std::time::Instant;

use kumochi_protocol::message::{DataToShell, SceneId};
use kumochi_scene::{
    Step,
    geom::{Rect, Vec2},
    limits::MAX_RESIDENT_BYTES,
    motion::FrameItem,
    record::Start,
};

use super::super::{Drawn, PaintTicket};
use super::{
    Broken, Charged, GENERATION, LIVE, Presenter, RUN, Shaper, Witness, begin, bound_everywhere,
    commit_as, controls, data, live, ms, only_job, paint_shown, recovering, rect, step,
};

const NEXT: SceneId = SceneId(30);

#[test]
fn owned_stop_preserves_unbound_and_unrelated_retirement_but_discards_its_bound_successor() {
    for (owner, keep) in [
        (None, true),
        (Some(RUN), false),
        (Some(kumochi_protocol::message::RunId(9)), true),
    ] {
        let (mut presenter, now) = fixture(&[LIVE]);
        let old = picture(&presenter);
        replace(&mut presenter, &[LIVE], NEXT, now);
        begin(&mut presenter, NEXT, now);
        if let Some(run) = owner {
            let job = only_job(
                commit_as(&mut presenter, run, NEXT, 0, rect("successor"), now)
                    .expect("bound successor"),
            );
            presenter
                .completed(job.run(&mut Shaper), now)
                .expect("prepared successor");
        }
        presenter.stop_owned(RUN, now).expect("owned stop");
        let expected = if keep { old } else { Vec::new() };
        assert_eq!(picture(&presenter), expected, "owner {owner:?}");
        if owner.is_none() {
            let effects = presenter
                .data_with_disposition(
                    GENERATION,
                    kumochi_scene::deferred::Deferred::new(
                        super::commit_frame(NEXT, 0, rect("stopped")),
                        0,
                    ),
                    super::FRAME,
                    crate::runs::RunDisposition::Stopped,
                    now,
                )
                .expect("first tagged commit");
            assert_eq!(picture(&presenter).len(), 0);
            let effects = presenter
                .completed(super::only_admission(effects).run(), now)
                .expect("mirrored tagged successor");
            assert!(super::jobs(effects).is_empty());
        }
    }
}

fn fixture(ids: &[SceneId]) -> (Presenter, Instant) {
    let (mut presenter, now, job) = recovering(ids.iter().map(|id| (*id, rect("old"))).collect());
    presenter.stage = Box::new(Witness);
    presenter
        .completed(job.run(&mut Shaper), now)
        .expect("recovery");
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    presenter.frames.borrow_mut().shown = true;
    (presenter, now)
}

fn replace(presenter: &mut Presenter, ids: &[SceneId], next: SceneId, now: Instant) {
    let effects = data(
        presenter,
        DataToShell::ScenesReplaced {
            scenes: ids.to_vec(),
            successor: next,
        },
        now,
    )
    .expect("replacement marker");
    assert_eq!(controls(&effects).len(), 0);
}

fn picture(presenter: &Presenter) -> Vec<Vec<FrameItem>> {
    let mut pictures = Vec::new();
    assert!(!presenter.frames.borrow().paint(|frame, _| {
        if !frame.items().is_empty() {
            pictures.push(frame.items().to_vec());
        }
        Ok::<_, ()>(())
    }));
    pictures
}

fn prepare(presenter: &mut Presenter, index: u32, drawing: Step, now: Instant) {
    let effects = commit_as(presenter, RUN, NEXT, index, drawing, now).expect("admitted");
    let effects = presenter
        .completed(only_job(effects).run(&mut Shaper), now)
        .expect("prepared");
    assert_eq!(controls(&effects).len(), 0);
}

#[test]
fn replacement_keeps_the_exact_old_sample_until_one_atomic_successor_selection() {
    let (mut presenter, now) = fixture(&[LIVE]);
    let old = picture(&presenter);
    let bytes = presenter.residency() - super::super::Activation::BYTES;
    replace(&mut presenter, &[LIVE], NEXT, now);
    assert_eq!(presenter.global.usage().objects, 0);
    assert_eq!(presenter.global.usage().scenes, 0);
    assert_eq!(presenter.residency(), bytes);
    assert_eq!(presenter.deadline(), Some(ms(now, 250)));
    assert!(
        presenter
            .sample_at(ms(now, 10))
            .expect("a sample")
            .0
            .visible
    );
    assert_eq!(picture(&presenter), old);
    assert_eq!(presenter.frames.borrow().observations(), [None; 4]);
    assert!(bound_everywhere(&presenter));
    begin(&mut presenter, NEXT, now);
    prepare(
        &mut presenter,
        0,
        step(
            r#"{"step":{"id":"new","put":[{"shape":{"id":"new","kind":"rect","box":[40,0,30,20],"enter":"none"}}]}}"#,
        ),
        now,
    );
    presenter.advance(GENERATION, now).expect("activation");
    assert_eq!(picture(&presenter), old);
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    assert_ne!(picture(&presenter), old);
    assert_eq!(picture(&presenter).len(), 1);
    assert_eq!(presenter.frames.borrow().retirement_bytes(), 0);
    assert!(bound_everywhere(&presenter));
    assert!(presenter.drawn());
}

#[test]
fn a_zero_alpha_first_sample_hands_off_and_its_paint_starts_the_entrance_clock() {
    let (mut presenter, now) = fixture(&[LIVE]);
    replace(&mut presenter, &[LIVE], NEXT, now);
    begin(&mut presenter, NEXT, now);
    prepare(
        &mut presenter,
        0,
        step(
            r#"{"step":{"id":"fade","put":[{"shape":{"id":"new","kind":"rect","box":[0,0,10,10],"enter":"fade","dur":100}}]}}"#,
        ),
        now,
    );
    presenter.advance(GENERATION, now).expect("activation");
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    assert_eq!(
        presenter.frames.borrow().retirement_bytes(),
        0,
        "the outgoing picture stops charging before the first paint"
    );
    let picture_at_start = picture(&presenter);
    let [items] = picture_at_start.as_slice() else {
        panic!("only the successor paints")
    };
    let [first] = items.as_slice() else {
        panic!("one successor shape")
    };
    assert_eq!(first.opacity, 0.0);
    paint_shown(&mut presenter, now);
    assert!(
        presenter
            .sample_at(ms(now, 100))
            .expect("a sample")
            .0
            .visible
    );
    let picture_at_end = picture(&presenter);
    let [items] = picture_at_end.as_slice() else {
        panic!("only the successor paints")
    };
    let [last] = items.as_slice() else {
        panic!("one successor shape")
    };
    assert_eq!(last.opacity, 1.0);
}

#[test]
fn on_screen_names_the_pictures_that_paint_through_a_handoff() {
    let scenes = |presenter: &Presenter| {
        let mut scenes: Vec<_> = presenter.on_screen().into_iter().flatten().collect();
        scenes.sort_unstable();
        scenes
    };
    let (mut presenter, now) = fixture(&[SceneId(10), LIVE]);
    let mut before = vec![SceneId(10), LIVE];
    before.sort_unstable();
    assert_eq!(scenes(&presenter), before);
    replace(&mut presenter, &[LIVE], NEXT, now);
    begin(&mut presenter, NEXT, now);
    prepare(
        &mut presenter,
        0,
        step(r#"{"step":{"id":"empty","start":"now"}}"#),
        now,
    );
    let second = step(
        r#"{"step":{"id":"new","start":"now","put":[{"shape":{"id":"new","kind":"rect","box":[40,0,30,20],"enter":"none"}}]}}"#,
    );
    prepare(&mut presenter, 1, second, now);
    presenter
        .advance(GENERATION, now)
        .expect("empty activation");
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    assert_eq!(
        scenes(&presenter),
        before,
        "the frozen picture still paints"
    );
    presenter.advance(GENERATION, now).expect("next prefix");
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    let mut after = vec![SceneId(10), NEXT];
    after.sort_unstable();
    assert_eq!(scenes(&presenter), after);
    presenter.frames.borrow_mut().hide();
    assert_eq!(scenes(&presenter), []);
}

#[test]
fn a_survivor_does_not_trigger_handoff_and_an_empty_prefix_can_advance() {
    let (mut presenter, now) = fixture(&[SceneId(10), LIVE]);
    let old = picture(&presenter);
    replace(&mut presenter, &[LIVE], NEXT, now);
    begin(&mut presenter, NEXT, now);
    prepare(
        &mut presenter,
        0,
        step(r#"{"step":{"id":"empty","start":"now"}}"#),
        now,
    );
    let second = step(
        r#"{"step":{"id":"new","start":"now","put":[{"shape":{"id":"new","kind":"rect","box":[40,0,30,20],"enter":"none"}}]}}"#,
    );
    prepare(&mut presenter, 1, second, now);
    presenter
        .advance(GENERATION, now)
        .expect("empty activation");
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    assert_eq!(picture(&presenter), old);
    assert!(presenter.frames.borrow().retirement_bytes() > 0);
    presenter.advance(GENERATION, now).expect("next prefix");
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    assert_eq!(presenter.frames.borrow().retirement_bytes(), 0);
    let current = picture(&presenter);
    let [survivor, successor] = current.as_slice() else {
        panic!("only the survivor and successor paint");
    };
    assert_eq!(survivor, &old[0]);
    assert_ne!(successor, &old[1], "the frozen picture no longer paints");
    let shown: Vec<_> = presenter
        .take_shown(GENERATION)
        .into_iter()
        .flatten()
        .map(|ack| (ack.generation, ack.run, ack.scene, ack.index))
        .collect();
    assert_eq!(shown, [(GENERATION, RUN, NEXT, 1)]);
    assert_eq!(presenter.scenes[&NEXT].view.activated(), 2);
}

#[test]
fn a_stage_change_drops_the_frozen_picture_before_its_expiry() {
    let (mut presenter, now) = fixture(&[SceneId(10), LIVE]);
    let old = picture(&presenter);
    replace(&mut presenter, &[LIVE], NEXT, now);
    begin(&mut presenter, NEXT, now);
    prepare(
        &mut presenter,
        0,
        step(r#"{"step":{"id":"empty","start":"now"}}"#),
        now,
    );
    presenter
        .advance(GENERATION, now)
        .expect("empty activation");
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    assert_eq!(picture(&presenter), old);
    assert!(presenter.set_stage(Rect {
        origin: Vec2::new(20.0, 30.0),
        size: Vec2::new(58.0, 58.0),
    }));
    assert_eq!(presenter.frames.borrow().retirement_bytes(), 0);
    assert_eq!(
        picture(&presenter).len(),
        1,
        "only the survivor paints; the frozen picture is gone"
    );
}

#[test]
fn the_selected_epoch_waits_only_for_its_first_paint_or_the_original_expiry() {
    let (mut presenter, now) = fixture(&[LIVE]);
    replace(&mut presenter, &[LIVE], NEXT, now);
    begin(&mut presenter, NEXT, now);
    prepare(
        &mut presenter,
        0,
        step(
            r#"{"step":{"id":"first","put":[{"shape":{"id":"first","kind":"rect","box":[0,0,10,10],"enter":"none"}}]}}"#,
        ),
        now,
    );
    let mut second = rect("second");
    second.start = Start::Now;
    prepare(&mut presenter, 1, second, now);
    presenter.advance(GENERATION, now).expect("first");
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    assert!(!presenter.animating(now));
    assert_eq!(presenter.next_wake(now), None);
    presenter
        .advance(GENERATION, ms(now, 249))
        .expect("guarded");
    assert_eq!(presenter.scenes[&NEXT].view.activated(), 1);
    assert_eq!(presenter.next_wake(ms(now, 249)), None);
    assert_eq!(presenter.deadline(), Some(ms(now, 250)));
    presenter
        .advance(GENERATION, ms(now, 250))
        .expect("expired guard");
    assert_eq!(presenter.scenes[&NEXT].view.activated(), 2);
    assert_eq!(
        presenter.deadline(),
        None,
        "the original guard no longer needs a wake"
    );
}

#[test]
fn a_missing_successor_expires_without_a_failure_and_cannot_revive_old_ids() {
    let (mut presenter, now) = fixture(&[LIVE]);
    replace(&mut presenter, &[LIVE], NEXT, now);
    assert!(
        presenter
            .sample_at(ms(now, 249))
            .expect("a sample")
            .0
            .visible
    );
    let effects = presenter.tick(ms(now, 250)).expect("expiry");
    assert_eq!(controls(&effects).len(), 0);
    assert!(
        !presenter
            .sample_at(ms(now, 250))
            .expect("a sample")
            .0
            .visible
    );
    assert_eq!(presenter.residency(), 0);
    assert_eq!(presenter.deadline(), None);
    begin(&mut presenter, LIVE, ms(now, 251));
    assert!(!presenter.scenes.contains_key(&LIVE));
    assert!(
        !presenter
            .sample_at(ms(now, 251))
            .expect("a sample")
            .0
            .visible
    );
}

#[test]
fn a_later_admission_does_not_reset_visual_expiry_and_its_own_failure_stays_final() {
    use kumochi_protocol::message::ControlToBrain;
    let (mut presenter, now) = fixture(&[LIVE]);
    replace(&mut presenter, &[LIVE], NEXT, now);
    begin(&mut presenter, NEXT, now);
    let effects = super::arrive(
        &mut presenter,
        super::commit_frame(NEXT, 0, rect("late")),
        ms(now, 30),
    )
    .expect("admission");
    let job = super::only_admission(effects);
    assert_eq!(presenter.deadline(), Some(ms(now, 250)));
    let effects = presenter.tick(ms(now, 250)).expect("visual expiry only");
    assert_eq!(controls(&effects).len(), 0);
    assert_eq!(presenter.deadline(), Some(ms(now, 280)));
    let effects = presenter.tick(ms(now, 280)).expect("admission expiry");
    assert_eq!(
        controls(&effects),
        [&ControlToBrain::SceneFailed { scene: NEXT }]
    );
    let effects = presenter
        .completed(job.run(), ms(now, 281))
        .expect("late answer");
    assert_eq!(controls(&effects).len(), 0);
    assert!(!presenter.scenes.contains_key(&NEXT));
    assert!(
        !presenter
            .sample_at(ms(now, 281))
            .expect("a sample")
            .0
            .visible
    );
}

#[test]
fn stop_before_successor_begin_names_only_the_successor_and_drains_its_late_commit() {
    use kumochi_protocol::message::ControlToBrain;
    let (mut presenter, now) = fixture(&[LIVE]);
    replace(&mut presenter, &[LIVE], NEXT, now);
    let effects = presenter
        .stop(RUN, now)
        .expect("stop without successor run");
    let [ControlToBrain::StopScenes { run, cuts }] = controls(&effects).as_slice() else {
        panic!("one covering stop");
    };
    assert_eq!(*run, RUN);
    assert_eq!(
        cuts.iter()
            .map(|cut| (cut.scene, cut.cut.activated))
            .collect::<Vec<_>>(),
        [(NEXT, 0)]
    );
    begin(&mut presenter, NEXT, now);
    let effects =
        commit_as(&mut presenter, RUN, NEXT, 0, rect("late"), now).expect("fenced commit");
    assert!(super::jobs(effects).is_empty());
    assert!(!presenter.sample_at(now).expect("a sample").0.visible);
    assert_eq!(picture(&presenter).len(), 0);
    assert!(presenter.take_shown(GENERATION).iter().all(Option::is_none));
    assert_eq!(presenter.frames.borrow().retirement_bytes(), 0);
}

#[test]
fn clear_before_successor_begin_preserves_the_clear_intent_for_late_traffic() {
    let (mut presenter, now) = fixture(&[LIVE]);
    replace(&mut presenter, &[LIVE], NEXT, now);
    presenter.clear(now).expect("clear retiring-only ink");
    begin(&mut presenter, NEXT, now);
    let effects = commit_as(&mut presenter, RUN, NEXT, 0, rect("late"), now).expect("cleared step");
    assert!(super::jobs(effects).is_empty());
    assert!(!presenter.scenes.contains_key(&NEXT));
    assert!(!presenter.sample_at(now).expect("a sample").0.visible);
    assert_eq!(presenter.residency(), 0);
}

#[test]
fn a_refused_host_reports_only_current_members_and_the_unbegun_successor_as_failures() {
    use kumochi_protocol::message::ControlToBrain;
    let (mut presenter, now) = fixture(&[SceneId(10), LIVE]);
    replace(&mut presenter, &[LIVE], NEXT, now);
    let effects = presenter.refuse_all(now).expect("refused host");
    assert_eq!(
        controls(&effects),
        [
            &ControlToBrain::SceneFailed { scene: SceneId(10) },
            &ControlToBrain::SceneFailed { scene: NEXT },
        ]
    );
    begin(&mut presenter, NEXT, now);
    assert!(!presenter.sample_at(now).expect("a sample").0.visible);
    assert_eq!(presenter.residency(), 0);
}

#[test]
fn retained_and_incoming_objects_share_the_cap_without_refusing_the_new_scene() {
    let labels = |count: usize| {
        step(&format!(
            r#"{{"step":{{"id":"many","put":[{}]}}}}"#,
            (0..count)
                .map(|id| format!(r#"{{"text":{{"id":"n{id}","at":[0,0],"text":"x"}}}}"#))
                .collect::<Vec<_>>()
                .join(",")
        ))
    };
    for extra in [0, 1] {
        let (mut presenter, now, job) = recovering(vec![
            (SceneId(10), labels(450 + extra)),
            (LIVE, labels(450)),
        ]);
        presenter
            .completed(job.run(&mut Shaper), now)
            .expect("900 outgoing objects");
        assert!(presenter.sample_at(now).expect("a sample").0.visible);
        let old = picture(&presenter);
        assert_eq!(old.len(), 2);
        replace(&mut presenter, &[SceneId(10), LIVE], NEXT, now);
        begin(&mut presenter, NEXT, now);
        prepare(&mut presenter, 0, labels(600), now);
        assert_eq!(presenter.global.usage().objects, 600);
        let expected = if extra == 0 { old } else { Vec::new() };
        assert_eq!(picture(&presenter), expected, "extra objects: {extra}");
        presenter
            .advance(GENERATION, now)
            .expect("new scene fits after retirement");
        assert_eq!(presenter.scenes[&NEXT].view.activated(), 1);
        assert!(presenter.sample_at(now).expect("a sample").0.visible);
    }
}

#[test]
fn stop_clear_disconnect_removal_and_a_second_marker_dispose_the_first_attempt() {
    for terminal in 0..5 {
        let (mut presenter, now) = fixture(&[LIVE]);
        replace(&mut presenter, &[LIVE], NEXT, now);
        match terminal {
            0 => {
                presenter.stop(RUN, now).expect("stop before run binding");
            }
            1 => {
                presenter.clear(now).expect("clear");
            }
            2 => presenter.disconnected(),
            3 => {
                data(
                    &mut presenter,
                    DataToShell::ScenesRemoved { scenes: vec![NEXT] },
                    now,
                )
                .expect("remove");
            }
            _ => replace(&mut presenter, &[NEXT], SceneId(40), now),
        }
        assert!(!presenter.sample_at(now).expect("a sample").0.visible);
        assert_eq!(presenter.residency(), 0, "terminal case {terminal}");
        assert_eq!(picture(&presenter).len(), 0);
        assert!(presenter.take_shown(GENERATION).iter().all(Option::is_none));
    }
}

#[test]
fn malformed_and_stale_markers_cannot_take_current_owners() {
    for victims in [
        vec![],
        vec![LIVE; 2],
        vec![NEXT],
        (1..=5).map(SceneId).collect(),
    ] {
        let (mut presenter, now) = fixture(&[LIVE]);
        let old = picture(&presenter);
        assert_eq!(
            data(
                &mut presenter,
                DataToShell::ScenesReplaced {
                    scenes: victims,
                    successor: NEXT
                },
                now
            )
            .err(),
            Some(Broken::Scenes)
        );
        assert_eq!(picture(&presenter), old);
        assert_eq!(
            presenter.global.usage().scenes,
            1,
            "the current scene keeps its slot"
        );
    }
    let (mut presenter, now) = fixture(&[LIVE]);
    let old = picture(&presenter);
    let effects = presenter
        .data(
            GENERATION + 1,
            kumochi_scene::deferred::Deferred::new(
                DataToShell::ScenesReplaced {
                    scenes: vec![LIVE],
                    successor: NEXT,
                },
                0,
            ),
            40,
            now,
        )
        .expect("stale frame");
    assert_eq!(controls(&effects).len(), 0);
    assert_eq!(picture(&presenter), old);
    let effects = commit_as(&mut presenter, RUN, LIVE, 1, rect("still-current"), now)
        .expect("the current scene is still writable");
    assert_eq!(only_job(effects).scene(), LIVE);
}

#[test]
fn residency_at_the_limit_keeps_retirement_and_one_over_falls_back_without_refusal() {
    let (mut empty, now) = live();
    begin(&mut empty, NEXT, now);
    let incoming = empty.residency();
    for extra in [0, 1] {
        let (mut presenter, now) = fixture(&[LIVE]);
        let old = picture(&presenter);
        let outgoing = presenter.residency() - super::super::Activation::BYTES;
        replace(&mut presenter, &[LIVE], NEXT, now);
        presenter.stage = Box::new(Charged(MAX_RESIDENT_BYTES - incoming - outgoing + extra));
        let effects = begin(&mut presenter, NEXT, now);
        assert_eq!(controls(&effects).len(), 0);
        let expected = if extra == 0 { old } else { Vec::new() };
        assert_eq!(picture(&presenter), expected, "extra bytes: {extra}");
        assert!(presenter.residency() <= MAX_RESIDENT_BYTES);
        assert_eq!(
            data(
                &mut presenter,
                DataToShell::SceneBegin {
                    scene: NEXT,
                    header: super::header()
                },
                now,
            )
            .err(),
            Some(Broken::Order),
            "a duplicate header is refused because the successor was admitted"
        );
    }
}

#[test]
fn unrelated_activation_residency_refusal_preserves_frozen_retirement() {
    use kumochi_protocol::message::{ControlToBrain, SceneFailure};

    let (mut presenter, now) = fixture(&[LIVE]);
    let old = picture(&presenter);
    replace(&mut presenter, &[LIVE], NEXT, now);
    let unrelated = SceneId(31);
    assert_eq!(controls(&begin(&mut presenter, unrelated, now)).len(), 0);
    let job = only_job(
        commit_as(&mut presenter, RUN, unrelated, 0, rect("unrelated"), now)
            .expect("admitted unrelated step"),
    );
    presenter
        .completed(job.run(&mut Shaper), now)
        .expect("prepared unrelated step");
    assert_eq!(picture(&presenter), old);
    let frozen = presenter.frames.borrow().retirement_bytes();
    assert_ne!(frozen, 0);

    presenter.stage = Box::new(Charged(MAX_RESIDENT_BYTES));
    let effects = presenter
        .advance(GENERATION, now)
        .expect("terminal residency refusal");
    assert_eq!(
        controls(&effects),
        [&ControlToBrain::StepFailed {
            run: RUN,
            scene: unrelated,
            index: 0,
            reason: SceneFailure::Residency,
            cut: kumochi_scene::StopCut {
                activated: 0,
                revealed: kumochi_scene::text::Bounded::default(),
            },
        }]
    );
    assert_eq!(
        picture(&presenter),
        old,
        "unrelated refusal lost the frozen picture"
    );
    assert_eq!(presenter.frames.borrow().retirement_bytes(), frozen);
}

#[test]
fn activation_at_the_residency_limit_discards_retirement_before_sampling() {
    let prepared = || {
        let (mut presenter, now) = fixture(&[SceneId(10), LIVE]);
        let old = picture(&presenter);
        replace(&mut presenter, &[LIVE], NEXT, now);
        assert_eq!(controls(&begin(&mut presenter, NEXT, now)).len(), 0);
        prepare(&mut presenter, 0, rect("successor"), now);
        (presenter, now, old)
    };
    let (mut twin, twin_now, _) = prepared();
    twin.frames.borrow_mut().discard_retirement();
    let consumed = twin
        .consume_ready(NEXT, 0, twin_now, 0, 0)
        .expect("unpressured activation");
    assert_eq!(
        controls(&consumed.effects.expect("unpressured effects")).len(),
        0
    );
    let with_owner = twin.residency();
    drop(consumed.step);
    let returned = with_owner - twin.residency();
    assert!(returned > 0);

    let (mut presenter, now, old) = prepared();
    assert_eq!(old.len(), 2);
    assert_eq!(picture(&presenter), old);
    assert!(presenter.frames.borrow().retirement_bytes() > 0);
    let usage = presenter.global.usage();
    presenter.stage = Box::new(Charged(MAX_RESIDENT_BYTES - with_owner));
    assert!(presenter.residency() < MAX_RESIDENT_BYTES);

    let effects = presenter.advance(GENERATION, now).expect("activation fits");
    assert_eq!(controls(&effects).len(), 0);
    assert_eq!(presenter.scenes[&NEXT].view.activated(), 1);
    assert_eq!(
        presenter.frames.borrow().retirement_bytes(),
        0,
        "activation must release retirement before sampling"
    );
    assert_eq!(picture(&presenter), old[..1]);
    assert_eq!(presenter.residency(), MAX_RESIDENT_BYTES - returned);
    assert_eq!(presenter.global.usage(), usage);
}

#[test]
fn a_refused_successor_header_reports_failure_without_guessing_a_run() {
    use kumochi_protocol::message::ControlToBrain;
    let (mut presenter, now) = fixture(&[LIVE]);
    replace(&mut presenter, &[LIVE], NEXT, now);
    presenter.stage = Box::new(Charged(MAX_RESIDENT_BYTES));
    let effects = begin(&mut presenter, NEXT, now);
    assert_eq!(
        controls(&effects),
        [&ControlToBrain::SceneFailed { scene: NEXT }]
    );
    assert!(!presenter.holds_scenes());
    presenter.stage = Box::new(Witness);
    let late = begin(&mut presenter, NEXT, now);
    assert_eq!(controls(&late).len(), 0);
    assert!(
        !presenter.holds_scenes(),
        "a later valid header cannot revive the refusal"
    );
    assert!(!presenter.sample_at(now).expect("a sample").0.visible);
    assert_eq!(picture(&presenter).len(), 0);
    assert!(presenter.take_shown(GENERATION).iter().all(Option::is_none));
}

#[test]
fn combined_paint_work_at_the_limit_keeps_the_hold_and_one_over_relinquishes_it() {
    use kumochi_scene::display::PaintWork;
    for extra in [0, 1] {
        let (mut presenter, now) = fixture(&[LIVE]);
        replace(&mut presenter, &[LIVE], NEXT, now);
        presenter.make_room(
            presenter.residency(),
            PaintWork {
                fill_vertices: PaintWork::LIMITS.fill_vertices + extra,
                ..PaintWork::default()
            },
        );
        assert_eq!(presenter.frames.borrow().retirement.is_some(), extra == 0);
        assert_eq!(presenter.global.usage().objects, 0);
    }
}

#[test]
fn frozen_text_is_redacted_by_its_outer_owners_and_reconnect_cannot_recover_it() {
    let marker = "PRIVATE_SWAP_SENTINEL";
    let (mut presenter, now, job) = recovering(vec![(LIVE, super::label("old", marker))]);
    presenter
        .completed(job.run(&mut Shaper), now)
        .expect("text recovery");
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    replace(&mut presenter, &[LIVE], NEXT, now);
    let debug = format!("{presenter:?} {:?}", presenter.frames.borrow().retirement);
    assert!(!debug.contains(marker));
    assert!(!debug.contains(&format!("{:?}", marker.as_bytes())));
    presenter.connected(GENERATION + 1);
    assert_eq!(presenter.residency(), 0);
    assert!(!presenter.sample_at(now).expect("a sample").0.visible);
}

#[test]
fn a_cancelled_old_worker_cannot_replace_the_frozen_sample_or_acknowledge_it() {
    let (mut presenter, now) = fixture(&[LIVE]);
    let old = picture(&presenter);
    let effects = commit_as(&mut presenter, RUN, LIVE, 1, rect("queued"), now).expect("old work");
    let job = only_job(effects);
    replace(&mut presenter, &[LIVE], NEXT, now);
    let effects = presenter
        .completed(job.run(&mut Shaper), now)
        .expect("late old answer");
    assert_eq!(controls(&effects).len(), 0);
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    assert_eq!(picture(&presenter), old);
    assert!(presenter.take_shown(GENERATION).iter().all(Option::is_none));
}

#[test]
fn stop_or_clear_after_handoff_cannot_deliver_a_deferred_paint_acknowledgement() {
    use kumochi_protocol::message::ControlToBrain;
    for clear in [false, true] {
        let (mut presenter, now) = fixture(&[LIVE]);
        replace(&mut presenter, &[LIVE], NEXT, now);
        begin(&mut presenter, NEXT, now);
        prepare(
            &mut presenter,
            0,
            step(
                r#"{"step":{"id":"first","put":[{"shape":{"id":"first","kind":"rect","box":[0,0,10,10],"enter":"none"}}]}}"#,
            ),
            now,
        );
        presenter
            .advance(GENERATION, now)
            .expect("selected successor");
        assert!(presenter.sample_at(now).expect("a sample").0.visible);
        assert!(!presenter.frames.borrow().paint(|_, _| Ok::<_, ()>(())));
        let effects = if clear {
            presenter.clear(now)
        } else {
            presenter.stop(RUN, now)
        }
        .expect("terminal local action");
        if clear {
            assert_eq!(
                controls(&effects),
                [&ControlToBrain::ClearDrawing {
                    scene_ids: vec![NEXT]
                }]
            );
        } else {
            let controls = controls(&effects);
            let [ControlToBrain::StopScenes { run, cuts }] = controls.as_slice() else {
                panic!("one covering stop");
            };
            assert_eq!(*run, RUN);
            assert_eq!(cuts.len(), 1);
            assert_eq!(cuts[0].scene, NEXT);
            assert_eq!(cuts[0].cut.activated, 1);
            assert_eq!(
                &*cuts[0].cut.revealed,
                &[kumochi_scene::Handle::new(1, 0).expect("first object")]
            );
        }
        assert_eq!(presenter.take_shown(GENERATION), [None; 4]);
        assert_eq!(presenter.frames.borrow().retirement_bytes(), 0);
    }
}

#[test]
fn an_incoming_success_prepared_before_a_second_marker_or_reconnect_stays_stale() {
    let after = SceneId(40);
    for reconnect in [false, true] {
        let (mut presenter, now) = fixture(&[LIVE]);
        replace(&mut presenter, &[LIVE], NEXT, now);
        begin(&mut presenter, NEXT, now);
        let effects =
            commit_as(&mut presenter, RUN, NEXT, 0, rect("late"), now).expect("incoming work");
        let answer = only_job(effects).run(&mut Shaper);
        if reconnect {
            presenter.connected(GENERATION + 1);
        } else {
            replace(&mut presenter, &[NEXT], after, now);
            begin(&mut presenter, after, now);
            let effects = commit_as(&mut presenter, RUN, after, 0, rect("current"), now)
                .expect("current work");
            presenter
                .completed(only_job(effects).run(&mut Shaper), now)
                .expect("current answer");
            presenter
                .advance(GENERATION, now)
                .expect("current activation");
            assert!(presenter.sample_at(now).expect("a sample").0.visible);
        }
        let before = picture(&presenter);
        let mut shown = [None; 4];
        if !reconnect {
            shown[0] = Some(super::super::activation::Shown {
                generation: GENERATION,
                run: RUN,
                scene: after,
                index: 0,
            });
        }
        assert_eq!(presenter.take_shown(GENERATION), shown);
        let effects = presenter
            .completed(answer, now)
            .expect("late incoming answer");
        assert!(effects.is_empty());
        assert_eq!(picture(&presenter), before);
        assert!(
            bound_everywhere(&presenter),
            "the paint accepts the current frame/cache pair"
        );
        assert_eq!(
            presenter.take_shown(if reconnect {
                GENERATION + 1
            } else {
                GENERATION
            }),
            [None; 4]
        );
        if reconnect {
            assert!(!presenter.sample_at(now).expect("a sample").0.visible);
            assert_eq!(presenter.residency(), 0);
        } else {
            assert_eq!(presenter.scenes[&after].view.activated(), 1);
            let stale = commit_as(&mut presenter, RUN, NEXT, 1, rect("stale-suffix"), now)
                .expect("the removed owner's suffix is drained");
            assert!(matches!(
                stale.as_slice(),
                [super::Effect::Credit(super::FRAME)]
            ));
        }
    }
}

#[test]
fn four_retiring_frames_never_paint_a_fifth_and_their_failures_emit_no_old_ack() {
    let ids = [SceneId(1), SceneId(2), SceneId(3), SceneId(4)];
    let (mut presenter, now) = fixture(&ids);
    replace(&mut presenter, &ids, NEXT, now);
    begin(&mut presenter, NEXT, now);
    assert_eq!(picture(&presenter).len(), 4);
    assert_eq!(presenter.frames.borrow().observations(), [None; 4]);
    assert!(presenter.frames.borrow().paint(|_, _| Err(())));
    assert_eq!(controls(&presenter.paint_failed()).len(), 0);
    assert_eq!(presenter.frames.borrow().retirement_bytes(), 0);
    assert!(!presenter.sample_at(now).expect("a sample").0.visible);
}

const NEVER: SceneId = SceneId(11);
const OTHER: SceneId = SceneId(10);

fn replaced(presenter: &Presenter) -> Option<(SceneId, Vec<SceneId>, Instant)> {
    let swap = presenter.frames.borrow().swap()?;
    Some((
        swap.successor,
        swap.replaced.into_iter().flatten().collect(),
        swap.until,
    ))
}

#[test]
fn the_swap_names_only_the_pictures_frozen_with_the_retirement_s_expiry() {
    let (mut presenter, now) = fixture(&[LIVE]);
    begin(&mut presenter, NEVER, now);
    assert_eq!(replaced(&presenter), None);
    replace(&mut presenter, &[LIVE, NEVER], NEXT, now);
    assert_eq!(
        replaced(&presenter),
        Some((NEXT, vec![LIVE], ms(now, 250))),
        "a scene never sampled froze no picture"
    );
}

#[test]
fn the_swap_outlives_the_handoff_and_ends_at_the_successor_s_first_paint() {
    let (mut presenter, now) = fixture(&[LIVE]);
    replace(&mut presenter, &[LIVE], NEXT, now);
    begin(&mut presenter, NEXT, now);
    prepare(&mut presenter, 0, rect("new"), now);
    presenter.advance(GENERATION, now).expect("activation");
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    assert_eq!(
        presenter.frames.borrow().retirement_bytes(),
        0,
        "handed off"
    );
    assert_eq!(replaced(&presenter), Some((NEXT, vec![LIVE], ms(now, 250))));
    paint_shown(&mut presenter, now);
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    assert_eq!(replaced(&presenter), None);
}

#[test]
fn a_frozen_picture_that_fails_leaves_the_swap() {
    let (mut presenter, now) = fixture(&[OTHER, LIVE]);
    replace(&mut presenter, &[OTHER, LIVE], NEXT, now);
    begin(&mut presenter, NEXT, now);
    let frozen = later(&presenter);
    assert_eq!(frozen[1].scene, LIVE);
    assert!(presenter.frames.borrow().mark_failed(frozen[1]));
    assert_eq!(controls(&presenter.paint_failed()).len(), 0);
    assert_eq!(
        replaced(&presenter),
        Some((NEXT, vec![OTHER], ms(now, 250)))
    );
    assert!(presenter.frames.borrow().mark_failed(later(&presenter)[0]));
    assert_eq!(controls(&presenter.paint_failed()).len(), 0);
    assert_eq!(replaced(&presenter), None, "every frozen picture failed");
}

#[test]
fn no_swap_without_a_frozen_picture_after_expiry_or_after_a_discard() {
    let (mut presenter, now) = fixture(&[LIVE]);
    begin(&mut presenter, NEVER, now);
    replace(&mut presenter, &[NEVER], NEXT, now);
    assert_eq!(presenter.deadline(), Some(ms(now, 250)), "a retirement");
    assert_eq!(replaced(&presenter), None);
    for discard in [false, true] {
        let (mut presenter, now) = fixture(&[LIVE]);
        replace(&mut presenter, &[LIVE], NEXT, now);
        assert!(replaced(&presenter).is_some());
        if discard {
            presenter.discard_replacement();
        } else {
            presenter.tick(ms(now, 250)).expect("expiry");
        }
        assert_eq!(replaced(&presenter), None, "discarded {discard}");
    }
}

fn later(presenter: &Presenter) -> Vec<PaintTicket> {
    let mut tickets = Vec::new();
    assert!(!presenter.frames.borrow().paint_with(|ticket, _, _| {
        tickets.push(ticket);
        Ok::<_, ()>(Drawn::Later)
    }));
    tickets
}

fn holds(tickets: &[PaintTicket]) -> Vec<(SceneId, Option<Instant>)> {
    tickets.iter().map(|t| (t.scene, t.hold_until)).collect()
}

#[test]
fn a_frozen_picture_s_ticket_holds_until_expiry_and_never_counts() {
    const SURVIVOR: SceneId = SceneId(10);
    let (mut presenter, now) = fixture(&[SURVIVOR, LIVE]);
    assert_eq!(holds(&later(&presenter)), [(SURVIVOR, None), (LIVE, None)]);
    replace(&mut presenter, &[LIVE], NEXT, now);
    begin(&mut presenter, NEXT, now);
    let frozen = later(&presenter);
    assert_eq!(
        holds(&frozen),
        [(SURVIVOR, None), (LIVE, Some(ms(now, 250)))]
    );
    assert!(!presenter.frames.borrow().presented(frozen[1]));
    assert_eq!(presenter.frames.borrow().painted(LIVE), None);
    prepare(&mut presenter, 0, rect("new"), now);
    presenter.advance(GENERATION, now).expect("activation");
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    assert_eq!(
        holds(&later(&presenter)),
        [(SURVIVOR, None), (NEXT, None)],
        "after the handoff no frozen picture paints"
    );
    assert!(!presenter.frames.borrow().presented(frozen[1]));
}

#[test]
fn a_late_failure_for_a_frozen_picture_retires_it_and_no_live_scene() {
    const SURVIVOR: SceneId = SceneId(10);
    for frozen_since in [false, true] {
        let (mut presenter, now) = fixture(&[SURVIVOR, LIVE]);
        let made_live = later(&presenter);
        let survivor = picture(&presenter).swap_remove(0);
        replace(&mut presenter, &[LIVE], NEXT, now);
        begin(&mut presenter, NEXT, now);
        let made_frozen = later(&presenter);
        let ticket = if frozen_since {
            made_live[1]
        } else {
            made_frozen[1]
        };
        assert_eq!(ticket.scene, LIVE);
        assert!(!presenter.frames.borrow().presented(ticket));
        assert!(presenter.frames.borrow().mark_failed(ticket));
        assert!(!presenter.frames.borrow().presented(ticket));
        assert!(
            controls(&presenter.paint_failed()).is_empty(),
            "no old-scene failure"
        );
        assert_eq!(presenter.frames.borrow().retirement_bytes(), 0);
        assert_eq!(
            picture(&presenter),
            [survivor],
            "frozen since {frozen_since}"
        );
        assert!(presenter.scenes.contains_key(&SURVIVOR));
        assert_eq!(presenter.take_shown(GENERATION), [None; 4]);
        assert!(!presenter.frames.borrow().mark_failed(ticket), "retired");
    }
}

#[test]
fn an_older_view_s_late_failure_leaves_the_newer_frozen_picture_in_place() {
    const SURVIVOR: SceneId = SceneId(10);
    let (mut presenter, now) = fixture(&[SURVIVOR, LIVE]);
    let older = later(&presenter)[1];
    let before = presenter.frames.borrow().epoch(LIVE);
    let job =
        only_job(commit_as(&mut presenter, RUN, LIVE, 1, rect("newer"), now).expect("commit"));
    presenter
        .completed(job.run(&mut Shaper), now)
        .expect("prepared");
    presenter.advance(GENERATION, now).expect("a newer view");
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    assert_ne!(presenter.frames.borrow().epoch(LIVE), before);
    replace(&mut presenter, &[LIVE], NEXT, now);
    begin(&mut presenter, NEXT, now);
    let pictures = picture(&presenter);
    let bytes = presenter.frames.borrow().retirement_bytes();
    assert_eq!(pictures.len(), 2);
    assert!(bytes > 0);

    assert_eq!(older.scene, LIVE);
    assert!(
        !presenter.frames.borrow().mark_failed(older),
        "an older view"
    );
    assert!(presenter.paint_failed().is_empty());
    assert_eq!(picture(&presenter), pictures);
    assert_eq!(presenter.frames.borrow().retirement_bytes(), bytes);

    let frozen = later(&presenter)[1];
    assert!(presenter.frames.borrow().mark_failed(frozen));
    assert!(presenter.paint_failed().is_empty(), "no old-scene failure");
    assert_eq!(presenter.frames.borrow().retirement_bytes(), 0);
    assert_eq!(picture(&presenter).len(), 1);
}

#[test]
fn paint_and_paint_with_answering_now_draw_and_record_the_same() {
    const SURVIVOR: SceneId = SceneId(25);
    let setup = |handoff: bool| {
        let (mut presenter, now, job) =
            recovering(vec![(LIVE, super::pair()), (SURVIVOR, rect("survivor"))]);
        presenter
            .completed(job.run(&mut Shaper), now)
            .expect("recovery");
        assert!(presenter.sample_at(now).expect("a sample").0.visible);
        presenter.frames.borrow_mut().shown = true;
        if handoff {
            replace(&mut presenter, &[LIVE], NEXT, now);
            begin(&mut presenter, NEXT, now);
        }
        presenter
    };
    // One paint through either entry, failing the two-item pair when asked: whether a frame
    // newly failed, each frame drawn, and what is observed afterwards.
    let drawn = |presenter: &Presenter, with: bool, fail: bool| {
        let mut items = Vec::new();
        let mut draw = |frame: &kumochi_scene::Frame| {
            items.push(frame.items().to_vec());
            if fail && frame.items().len() == 2 {
                Err(())
            } else {
                Ok(())
            }
        };
        let frames = presenter.frames.borrow();
        let failed = if with {
            frames.paint_with(|_, frame, _| draw(frame).map(|()| Drawn::Now))
        } else {
            frames.paint(|frame, _| draw(frame))
        };
        (failed, items, frames.observations())
    };
    let counts = |items: &[Vec<FrameItem>]| items.iter().map(Vec::len).collect::<Vec<_>>();
    let bounds = |observations: [Option<(SceneId, u64, u32)>; 4]| {
        observations
            .into_iter()
            .flatten()
            .map(|(scene, _, bound)| (scene, bound))
            .collect::<Vec<_>>()
    };
    for (handoff, painted, cleared) in [
        (false, vec![(LIVE, 1), (SURVIVOR, 1)], vec![LIVE]),
        (true, vec![(SURVIVOR, 1)], vec![]),
    ] {
        let by_paint = drawn(&setup(handoff), false, false);
        assert!(!by_paint.0);
        assert_eq!(
            counts(&by_paint.1),
            [2, 1],
            "the live or frozen pair, then the survivor, in scene order"
        );
        assert_eq!(bounds(by_paint.2), painted, "handoff {handoff}");
        assert_eq!(
            drawn(&setup(handoff), true, false),
            by_paint,
            "handoff {handoff}"
        );

        let failing = |with: bool| {
            let mut presenter = setup(handoff);
            let first = drawn(&presenter, with, true);
            let next = drawn(&presenter, with, false);
            let failed: Vec<_> = presenter
                .paint_failed()
                .into_iter()
                .filter_map(|effect| match effect {
                    super::Effect::Control(
                        kumochi_protocol::message::ControlToBrain::SceneFailed { scene },
                    ) => Some(scene),
                    _ => None,
                })
                .collect();
            (first, next, failed)
        };
        let by_paint = failing(false);
        assert!(by_paint.0.0, "the pair newly failed");
        assert_eq!(counts(&by_paint.0.1), [2, 1]);
        assert_eq!(
            bounds(by_paint.0.2),
            [(SURVIVOR, 1)],
            "the survivor's record"
        );
        assert_eq!(counts(&by_paint.1.1), [1], "the failed pair paints no more");
        assert_eq!(by_paint.2, cleared, "handoff {handoff}");
        assert_eq!(failing(true), by_paint, "handoff {handoff}");
    }
}
