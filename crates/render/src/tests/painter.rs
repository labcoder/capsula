//! The painter against a fake stage and a real presenter: nothing is drawn before a confirmed
//! show, an answer reaches the presenter only while it still stands, a removal never waits for a
//! buffer, every deadline fires at its due, and every lease is home or in flight.

use std::{
    cell::RefCell,
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use kumochi_protocol::{
    geometry::WindowRef,
    message::{DataToShell, LeaseGeneration, SceneDescriptorV1, SceneId, SceneSnapshotChunk},
};
use kumochi_scene::{
    SceneEvent, Step,
    geom::{Rect, Vec2},
    layout::SurfaceGeometry,
    limits::MAX_TEXT_CHARS,
    text::Bounded,
    theme::Theme,
};
use kumochi_shell_core::presenter::{
    Drawn, Frames, PaintTicket, Presenter,
    fixture::{
        GENERATION, LIVE, RUN, Shaper, begin, commit_as, data, header, only_job, recovery, rect,
        step,
    },
};

use super::allocation;
use crate::{
    Cursor, Event, Failure, FrameLease, HostEnd, HostId, Open, OpenFailure, Opened, Outcome,
    Painter, Pass, Renderer, Report, RequestId, Stack, Stager, Swap, Taken,
    limits::{
        BARRIER_DEADLINE, FRAME_BUFFERS, OPEN_DEADLINE, PICTURES, PRESENT_DEADLINE, RETIRE_DEADLINE,
    },
    stage::{Control, Inbox, Submission},
};

const OTHER: SceneId = SceneId(10);
const NEXT: SceneId = SceneId(30);

const OPENED: Result<Opened, OpenFailure> = Ok(Opened {
    scale: 1.0,
    size: [8, 8],
    excluded: None,
});

/// A presenter showing `ids`, each recovered with one rect and staged by this crate's stager,
/// on a shown overlay.
fn presenter(ids: &[SceneId]) -> (Presenter, Rc<RefCell<Frames>>, Instant) {
    presenter_of(ids.iter().map(|id| (*id, vec![rect("old")])).collect())
}

/// A presenter showing each scene recovered with its steps, staged by this crate's stager, on a
/// shown overlay.
pub(super) fn presenter_of(
    scenes: Vec<(SceneId, Vec<Step>)>,
) -> (Presenter, Rc<RefCell<Frames>>, Instant) {
    kumochi_scene::deferred::start().expect("the dropper starts");
    let surface = SurfaceGeometry::Overlay {
        default_canvas: [1920.0, 1080.0],
    };
    let mut presenter =
        Presenter::new(surface, Arc::new(Theme::default()), Box::new(Stager::new()));
    presenter.connected(GENERATION);
    let now = Instant::now();
    let steps = |steps: &[Step]| u16::try_from(steps.len()).expect("a scene's log");
    let descriptors = scenes.iter().map(|(scene, log)| {
        let count = steps(log).into();
        SceneDescriptorV1::new(*scene, count, count, steps(log)).expect("counts")
    });
    let descriptors = Bounded::new(descriptors.collect()).expect("four scenes");
    let described = presenter.described(GENERATION, &descriptors, now);
    assert!(described.expect("membership").is_empty());
    let mut effects = Vec::new();
    for (scene, log) in scenes {
        let revision = steps(&log).into();
        let events = log
            .into_iter()
            .zip(1..)
            .map(|(step, revision)| SceneEvent::Step {
                revision,
                step: Arc::new(step),
            });
        let chunk = SceneSnapshotChunk {
            scene,
            revision,
            ordinal: 0,
            header: Some(header()),
            events: Bounded::new(events.collect()).expect("a log"),
            last: true,
        };
        let snapshot = DataToShell::SceneSnapshotV1 { chunk };
        effects.extend(data(&mut presenter, snapshot, now).expect("a chunk"));
    }
    presenter
        .completed(recovery(effects).run(&mut Shaper), now)
        .expect("recovered");
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
    let frames = presenter.frames();
    frames.borrow_mut().shown = true;
    (presenter, frames, now)
}

/// Replaces `ids` with `NEXT`, which begins but has no step yet.
fn replace(presenter: &mut Presenter, ids: &[SceneId], now: Instant) {
    let marker = DataToShell::ScenesReplaced {
        scenes: ids.to_vec(),
        successor: NEXT,
    };
    data(presenter, marker, now).expect("a replacement");
    begin(presenter, NEXT, now);
}

/// Prepares and activates `NEXT`'s first step and samples it: the handoff.
fn hand_off(presenter: &mut Presenter, now: Instant) {
    let effects = commit_as(presenter, RUN, NEXT, 0, rect("new"), now).expect("admitted");
    presenter
        .completed(only_job(effects).run(&mut Shaper), now)
        .expect("prepared");
    presenter.advance(GENERATION, now).expect("activated");
    assert!(presenter.sample_at(now).expect("a sample").0.visible);
}

fn painter() -> (Painter, Inbox) {
    let (renderer, inbox) = Renderer::linked(|| {});
    (Painter::with(renderer), inbox)
}

/// Opens a host, settles its receipt and confirms its show.
pub(super) fn shown_host(
    painter: &mut Painter,
    inbox: &Inbox,
    frames: &RefCell<Frames>,
    now: Instant,
) -> HostId {
    let (host, request) = painter.open(now).expect("an open is sent");
    assert!(matches!(inbox.control(), Ok(Control::Open { .. })));
    let opened = Report::Opened {
        request,
        host,
        result: OPENED,
    };
    painter.take(Event::report(inbox, opened), &frames.borrow(), now);
    painter.shown(host);
    host
}

/// Retires `host` and settles its receipt: no window is left.
fn retired(
    painter: &mut Painter,
    inbox: &Inbox,
    host: HostId,
    frames: &RefCell<Frames>,
    now: Instant,
) {
    let request = painter.retire(host, now).expect("a retire is sent");
    assert!(matches!(inbox.control(), Ok(Control::Retire { .. })));
    let gone = Report::Retired {
        request,
        host,
        gone: true,
    };
    painter.take(Event::report(inbox, gone), &frames.borrow(), now);
}

fn frame_report(host: HostId, submission: crate::SubmissionId, outcome: Option<Outcome>) -> Report {
    Report::Frame {
        host,
        submission,
        at: Instant::now(),
        outcomes: [outcome; PICTURES],
        taken: None,
        tick: None,
    }
}

/// The fake stage's answer to the oldest queued frame: each listed picture earns `outcome`, and
/// every part of a batch that rode is built.
fn answer(inbox: &Inbox, outcome: Outcome) -> Event {
    let frame = inbox.frame().expect("a frame is queued");
    let taken = frame.input.as_ref().map(|batch| batch.parts().count());
    reply(inbox, frame, &[outcome; PICTURES], taken)
}

/// The fake stage's answer to `frame`: each listed picture earns its outcome by place, and the
/// first `taken` parts of its batch are built.
fn reply(inbox: &Inbox, frame: Submission, earned: &[Outcome], taken: Option<usize>) -> Event {
    let mut report = frame_report(frame.host, frame.id, None);
    if let Report::Frame {
        outcomes,
        taken: built,
        ..
    } = &mut report
    {
        for ((place, _), outcome) in outcomes.iter_mut().zip(frame.buf.pictures()).zip(earned) {
            *place = Some(*outcome);
        }
        *built = taken.map(|taken| u32::try_from(taken).expect("four parts"));
    }
    Event::frame(inbox, report, frame.buf, frame.input)
}

/// The parts `frame`'s batch carries, in order: each one's scene, start and stop.
fn parts(frame: &Submission) -> Vec<(SceneId, Cursor, Option<Cursor>)> {
    let Some(batch) = &frame.input else {
        return Vec::new();
    };
    let scene = |geometry| {
        let pictures = frame.buf.pictures().iter();
        let listed = pictures
            .into_iter()
            .find(|picture| picture.geometry == geometry);
        listed.expect("a part's picture is listed").scene
    };
    let parts = batch
        .parts()
        .map(|(geometry, part)| (scene(geometry), part.from, part.to));
    parts.collect()
}

/// `count` labels of the longest text, 60 to a step.
fn labels(count: usize) -> Vec<Step> {
    let text = "x".repeat(MAX_TEXT_CHARS);
    let label = |n| format!(r#"{{"text":{{"id":"t{n}","at":[0,0],"text":"{text}"}}}}"#);
    (0..count)
        .step_by(60)
        .map(|first| {
            let put: Vec<_> = (first..count.min(first + 60)).map(label).collect();
            step(&format!(
                r#"{{"step":{{"id":"s{first}","put":[{}]}}}}"#,
                put.join(",")
            ))
        })
        .collect()
}

/// The oldest queued control, which must be a barrier.
fn barrier(inbox: &Inbox) -> (RequestId, [Option<SceneId>; PICTURES], Option<Swap>) {
    let Ok(Control::Barrier {
        request,
        keep,
        swap,
    }) = inbox.control()
    else {
        panic!("a barrier is queued");
    };
    (request, keep, swap)
}

#[expect(
    clippy::fn_params_excessive_bools,
    reason = "a receipt is cleared or not"
)]
fn receipt(inbox: &Inbox, request: RequestId, cleared: bool) -> Event {
    Event::report(inbox, Report::Barrier { request, cleared })
}

fn keep(ids: &[SceneId]) -> [Option<SceneId>; PICTURES] {
    let mut keep = [None; PICTURES];
    for (place, id) in keep.iter_mut().zip(ids) {
        *place = Some(*id);
    }
    keep
}

/// The tickets a paint would carry now.
fn tickets(frames: &RefCell<Frames>) -> Vec<PaintTicket> {
    let mut tickets = Vec::new();
    assert!(!frames.borrow().paint_with(|ticket, _, _| {
        tickets.push(ticket);
        Ok::<_, ()>(Drawn::Later)
    }));
    tickets
}

/// How many buffers are home before none, and whether the batch is; all go back.
fn home(painter: &mut Painter) -> (usize, bool) {
    let renderer = painter.renderer();
    let buffers: Vec<FrameLease> = std::iter::from_fn(|| renderer.buffer()).collect();
    let input = renderer.input();
    let counted = (buffers.len(), input.is_some());
    for buf in buffers {
        renderer.restore_buffer(buf).expect("its own buffer");
    }
    if let Some(input) = input {
        renderer.restore_input(input).expect("its own batch");
    }
    counted
}

#[test]
fn nothing_is_submitted_before_a_confirmed_show_and_an_unchanged_first_sample_counts_once() {
    let (mut presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    let (host, request) = painter.open(now).expect("an open is sent");
    let opened = Report::Opened {
        request,
        host,
        result: OPENED,
    };
    painter.take(Event::report(&inbox, opened), &frames.borrow(), now);
    assert_eq!(painter.paint(&frames.borrow(), now), Pass::default());
    assert!(inbox.frame().is_err(), "nothing before the show");
    assert!(!painter.owed());
    painter.shown(host);
    assert!(painter.owed(), "the show owes a frame");
    assert!(!presenter.sample_at(now).expect("a sample").0.changed);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    assert!(!painter.owed());
    let taken = painter.take(answer(&inbox, Outcome::Presented), &frames.borrow(), now);
    assert!(taken.counted);
    assert!(!presenter.sample_at(now).expect("a sample").0.changed);
    assert!(!painter.owed(), "so nothing is submitted again");
}

#[test]
fn a_waiting_restack_a_receipt_lets_go_comes_out_of_take() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    let anchored = Open {
        behind: Some(WindowRef(7)),
        lease: None,
    };
    let (host, _) = painter.open_with(now, anchored).expect("an open is sent");
    assert!(matches!(
        inbox.control(),
        Ok(Control::Open { open, .. }) if open.behind == Some(WindowRef(7))
    ));
    let out = painter.restack(host, WindowRef(8)).expect("sent");
    assert_eq!(painter.restack(host, WindowRef(9)), None, "it waits");
    assert!(matches!(inbox.control(), Ok(Control::Restack { request, .. }) if request == out));
    let report = Report::Restacked {
        request: out,
        host,
        stack: Stack::Behind,
    };
    let taken = painter.take(Event::report(&inbox, report), &frames.borrow(), now);
    let sent = taken.restacked.expect("the waiting restack goes out");
    assert!(matches!(
        inbox.control(),
        Ok(Control::Restack { request, to, .. })
            if request == sent && to.behind == Some(WindowRef(9))
    ));
}

#[test]
fn an_answer_from_before_the_fence_reaches_no_presenter_method() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    painter.cut(&frames.borrow(), now);
    let (request, ..) = barrier(&inbox);
    let before = answer(&inbox, Outcome::Failed(Failure::Build));
    painter.take(receipt(&inbox, request, true), &frames.borrow(), now);
    assert!(painter.owed(), "the receipt owes a frame");
    let taken = painter.take(before, &frames.borrow(), now);
    assert_eq!((taken.failed, taken.counted), (false, false));
    assert!(painter.paint(&frames.borrow(), now).submitted);
    let after = painter.take(answer(&inbox, Outcome::Presented), &frames.borrow(), now);
    assert!(
        after.counted,
        "the scene isn't failed, and a frame at the fence counts"
    );
    assert_eq!(home(&mut painter), (FRAME_BUFFERS, true));
}

#[test]
fn an_answer_of_another_connection_or_host_changes_nothing() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    let host = shown_host(&mut painter, &inbox, &frames, now);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    painter.reconnect();
    let taken = painter.take(
        answer(&inbox, Outcome::Failed(Failure::Build)),
        &frames.borrow(),
        now,
    );
    assert!(!taken.failed, "another connection's failure");
    assert!(painter.paint(&frames.borrow(), now).submitted);
    retired(&mut painter, &inbox, host, &frames, now);
    shown_host(&mut painter, &inbox, &frames, now);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    painter.take(answer(&inbox, Outcome::Dropped), &frames.borrow(), now);
    assert!(
        !painter.owed(),
        "the old host's drop owes the new one nothing"
    );
    let taken = painter.take(answer(&inbox, Outcome::Presented), &frames.borrow(), now);
    assert!(taken.counted, "the scene never failed");
    assert_eq!(home(&mut painter), (FRAME_BUFFERS, true));
}

#[test]
fn a_pose_failure_from_before_a_re_placement_is_dropped_and_owes_a_frame() {
    let stage = |x: f32| Rect {
        origin: Vec2::new(x, 0.0),
        size: Vec2::new(400.0, 300.0),
    };
    let (mut presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    let mut outcome = |presenter: &mut Presenter, x: Option<f32>, outcome: Outcome| {
        assert!(painter.paint(&frames.borrow(), now).submitted);
        if let Some(x) = x {
            assert!(presenter.set_stage(stage(x)));
        }
        let taken = painter.take(answer(&inbox, outcome), &frames.borrow(), now);
        (taken, painter.owed())
    };
    let (budget, owed) = outcome(&mut presenter, Some(1.0), Outcome::Failed(Failure::Budget));
    assert_eq!((budget.failed, owed), (false, true));
    let (earned, _) = outcome(&mut presenter, Some(2.0), Outcome::Presented);
    assert!(earned.counted, "a paint earned before a move counts");
    let (build, _) = outcome(&mut presenter, Some(3.0), Outcome::Failed(Failure::Build));
    assert!(build.failed, "a build failure doesn't depend on the pose");

    let (_presenter, frames, now) = self::presenter(&[LIVE]);
    let (mut painter, inbox) = self::painter();
    shown_host(&mut painter, &inbox, &frames, now);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    let taken = painter.take(
        answer(&inbox, Outcome::Failed(Failure::Budget)),
        &frames.borrow(),
        now,
    );
    assert!(taken.failed, "a pose failure with no move since applies");
}

#[test]
fn a_label_failure_from_before_a_re_placement_still_fails_its_picture() {
    let (mut presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    assert!(presenter.set_stage(Rect {
        origin: Vec2::new(1.0, 0.0),
        size: Vec2::new(400.0, 300.0),
    }));
    let taken = painter.take(
        answer(&inbox, Outcome::Failed(Failure::Label)),
        &frames.borrow(),
        now,
    );
    assert!(
        taken.failed,
        "labels are shaped at their logical size, so a move can't help"
    );
    assert!(!painter.owed(), "nothing is retried");
}

#[test]
fn a_failure_stays_failed_after_a_later_valid_presentation() {
    let (mut presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    let failed = painter.take(
        answer(&inbox, Outcome::Failed(Failure::Build)),
        &frames.borrow(),
        now,
    );
    assert!(failed.failed);
    assert!(
        !presenter.paint_failed().is_empty(),
        "the failure is reported"
    );
    let later = painter.take(answer(&inbox, Outcome::Presented), &frames.borrow(), now);
    assert!(!later.counted);
}

#[test]
fn a_picture_leaving_with_every_buffer_out_is_cut_by_one_barrier() {
    let (mut presenter, frames, now) = presenter(&[OTHER, LIVE]);
    let (mut painter, inbox) = painter();
    let host = shown_host(&mut painter, &inbox, &frames, now);
    for _ in 0..FRAME_BUFFERS {
        assert!(painter.paint(&frames.borrow(), now).submitted);
    }
    assert!(frames.borrow().mark_failed(tickets(&frames)[0]));
    assert!(!presenter.paint_failed().is_empty());
    assert_eq!(painter.paint(&frames.borrow(), now), Pass::default());
    assert!(painter.owed());
    let (first, kept, _) = barrier(&inbox);
    assert_eq!(kept, keep(&[LIVE]));
    assert!(inbox.control().is_err(), "one barrier");
    painter.cut(&frames.borrow(), now);
    assert!(
        inbox.control().is_err(),
        "a second cut waits for the receipt"
    );
    for _ in 0..FRAME_BUFFERS {
        painter.take(answer(&inbox, Outcome::Dropped), &frames.borrow(), now);
    }
    assert_eq!(painter.paint(&frames.borrow(), now), Pass::default());
    painter.take(receipt(&inbox, first, true), &frames.borrow(), now);
    let (second, ..) = barrier(&inbox);
    assert_eq!(painter.paint(&frames.borrow(), now), Pass::default());
    assert!(inbox.frame().is_err(), "nothing between the two cuts");
    painter.take(receipt(&inbox, second, false), &frames.borrow(), now);
    assert_eq!(
        painter.overdue(now),
        Some(host),
        "the released barrier was sent for the host"
    );
}

#[test]
fn a_handoff_with_no_buffer_free_owes_a_frame_and_a_cancelled_one_is_cut() {
    let (mut presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    for _ in 0..FRAME_BUFFERS {
        assert!(painter.paint(&frames.borrow(), now).submitted);
    }
    replace(&mut presenter, &[LIVE], now);
    hand_off(&mut presenter, now);
    assert_eq!(frames.borrow().on_screen(), keep(&[NEXT]));
    assert_eq!(painter.paint(&frames.borrow(), now), Pass::default());
    assert!(painter.owed());
    assert!(
        inbox.control().is_err(),
        "the swap carries the frozen picture"
    );
    presenter.discard_replacement();
    assert_eq!(painter.paint(&frames.borrow(), now), Pass::default());
    assert_eq!(barrier(&inbox).1, keep(&[NEXT]));
}

#[test]
fn the_frame_and_the_barrier_carry_the_waiting_swap() {
    let (mut presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    replace(&mut presenter, &[LIVE], now);
    let swap = Some(Swap {
        successor: NEXT,
        replaced: keep(&[LIVE]),
        until: now + Duration::from_millis(250),
    });
    assert!(painter.paint(&frames.borrow(), now).submitted);
    let frame = inbox.frame().expect("a frame is queued");
    assert_eq!(frame.buf.swap(), swap);
    painter.cut(&frames.borrow(), now);
    assert_eq!(barrier(&inbox).2, swap);
}

#[test]
fn an_uncleared_barrier_makes_the_host_uncertain_until_it_is_retired() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    let host = shown_host(&mut painter, &inbox, &frames, now);
    painter.cut(&frames.borrow(), now);
    let (request, ..) = barrier(&inbox);
    painter.take(receipt(&inbox, request, false), &frames.borrow(), now);
    assert!(!painter.owed());
    assert_eq!(painter.overdue(now), Some(host));
    painter.shown(host);
    assert_eq!(painter.paint(&frames.borrow(), now), Pass::default());
    assert!(
        inbox.frame().is_err(),
        "nothing is drawn on an uncertain host"
    );
    retired(&mut painter, &inbox, host, &frames, now);
    assert_eq!(painter.overdue(now), None);
    let next = shown_host(&mut painter, &inbox, &frames, now);
    assert_ne!(next, host);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    assert_eq!(painter.overdue(now), None);
}

#[test]
fn each_deadline_fires_at_its_due_and_not_a_nanosecond_before() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let before = |due: Instant| {
        due.checked_sub(Duration::from_nanos(1))
            .expect("a deadline is past the clock's start")
    };
    let (mut opening, _inbox) = painter();
    let (host, _) = opening.open(now).expect("an open is sent");
    assert_eq!(opening.overdue(before(now + OPEN_DEADLINE)), None);
    assert_eq!(opening.overdue(now + OPEN_DEADLINE), Some(host));

    let (mut retiring, inbox) = painter();
    let host = shown_host(&mut retiring, &inbox, &frames, now);
    retiring.retire(host, now).expect("a retire is sent");
    assert_eq!(retiring.overdue(before(now + RETIRE_DEADLINE)), None);
    assert_eq!(retiring.overdue(now + RETIRE_DEADLINE), Some(host));
    assert_eq!(
        retiring.overdue(now + RETIRE_DEADLINE),
        None,
        "a late retire is named once"
    );

    let (mut cutting, inbox) = painter();
    let host = shown_host(&mut cutting, &inbox, &frames, now);
    cutting.cut(&frames.borrow(), now);
    assert_eq!(cutting.overdue(before(now + BARRIER_DEADLINE)), None);
    assert_eq!(cutting.overdue(now + BARRIER_DEADLINE), Some(host));

    let (mut drawing, inbox) = painter();
    let host = shown_host(&mut drawing, &inbox, &frames, now);
    assert!(drawing.paint(&frames.borrow(), now).submitted);
    assert_eq!(drawing.overdue(before(now + PRESENT_DEADLINE)), None);
    assert_eq!(drawing.overdue(now + PRESENT_DEADLINE), Some(host));

    let (mut replaced, inbox) = painter();
    let host = shown_host(&mut replaced, &inbox, &frames, now);
    assert!(replaced.paint(&frames.borrow(), now).submitted);
    retired(&mut replaced, &inbox, host, &frames, now);
    shown_host(&mut replaced, &inbox, &frames, now);
    assert_eq!(
        replaced.overdue(now + PRESENT_DEADLINE),
        None,
        "an old host's frame is no one's deadline"
    );
}

#[test]
fn an_ended_host_drops_its_frames_and_the_next_owes_only_on_its_own_show() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    let host = shown_host(&mut painter, &inbox, &frames, now);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    painter.take(answer(&inbox, Outcome::Dropped), &frames.borrow(), now);
    assert!(painter.owed());
    let ended = Report::Ended {
        host,
        why: HostEnd::Window,
    };
    painter.take(Event::report(&inbox, ended), &frames.borrow(), now);
    assert!(!painter.owed(), "an ended host's debt ends with it");
    let taken = painter.take(answer(&inbox, Outcome::Presented), &frames.borrow(), now);
    assert!(!taken.counted, "its frames drop");
    assert_eq!(painter.paint(&frames.borrow(), now), Pass::default());
    retired(&mut painter, &inbox, host, &frames, now);
    let (next, request) = painter.open(now).expect("an open is sent");
    let opened = Report::Opened {
        request,
        host: next,
        result: OPENED,
    };
    painter.take(Event::report(&inbox, opened), &frames.borrow(), now);
    painter.shown(host);
    assert!(!painter.owed(), "the old host's show is no one's");
    assert_eq!(painter.paint(&frames.borrow(), now), Pass::default());
    assert!(inbox.frame().is_err(), "nothing before the new show");
    painter.shown(next);
    assert!(painter.owed());
    assert!(painter.paint(&frames.borrow(), now).submitted);
    painter.hidden(host);
    assert!(
        painter.paint(&frames.borrow(), now).submitted,
        "the old host's hide leaves the new show"
    );
}

/// Answers the oldest frame without its buffer, as a stage that lost it would.
fn lose_buffer(painter: &mut Painter, inbox: &Inbox, frames: &RefCell<Frames>, now: Instant) {
    let frame = inbox.frame().expect("a frame is queued");
    let report = frame_report(frame.host, frame.id, None);
    drop(frame);
    painter.take(Event::report(inbox, report), &frames.borrow(), now);
}

#[test]
fn every_lease_is_home_or_in_flight_and_a_lost_one_closes_the_painter() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    let first = answer(&inbox, Outcome::Presented);
    painter.take(answer(&inbox, Outcome::Presented), &frames.borrow(), now);
    assert_eq!(
        home(&mut painter),
        (FRAME_BUFFERS - 1, false),
        "the batch rides the first frame"
    );
    painter.take(first, &frames.borrow(), now);
    assert_eq!(home(&mut painter), (FRAME_BUFFERS, true));

    let (mut closing, inbox) = self::painter();
    shown_host(&mut closing, &inbox, &frames, now);
    drop(inbox);
    assert!(!closing.paint(&frames.borrow(), now).submitted);
    assert!(closing.closed());
    assert_eq!(
        home(&mut closing),
        (FRAME_BUFFERS, true),
        "refused as closed"
    );

    let (mut losing, inbox) = self::painter();
    shown_host(&mut losing, &inbox, &frames, now);
    for _ in 1..FRAME_BUFFERS {
        assert!(losing.paint(&frames.borrow(), now).submitted);
        lose_buffer(&mut losing, &inbox, &frames, now);
    }
    assert!(losing.paint(&frames.borrow(), now).submitted);
    assert_eq!(losing.paint(&frames.borrow(), now), Pass::default());
    assert!(!losing.closed(), "the last buffer is in flight");
    lose_buffer(&mut losing, &inbox, &frames, now);
    let lost = catch_unwind(AssertUnwindSafe(|| losing.paint(&frames.borrow(), now)));
    assert_eq!(lost.is_err(), cfg!(debug_assertions), "debug builds assert");
    assert!(losing.closed(), "release builds fail closed");
    assert_eq!(losing.paint(&frames.borrow(), now), Pass::default());
    assert_eq!(
        inbox.frame().err(),
        Some(std::sync::mpsc::TryRecvError::Disconnected),
        "the stage finds its queues closed, so it ends and posts its stop"
    );
}

#[test]
fn an_event_of_another_painter_changes_nothing() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    let frame = inbox.frame().expect("a frame is queued");
    let (_other, stranger) = Renderer::linked(|| {});
    let failed = frame_report(frame.host, frame.id, Some(Outcome::Failed(Failure::Build)));
    let taken = painter.take(Event::report(&stranger, failed), &frames.borrow(), now);
    assert_eq!(taken, Taken::default());
    let presented = frame_report(frame.host, frame.id, Some(Outcome::Presented));
    let own = Event::frame(&inbox, presented, frame.buf, frame.input);
    assert!(
        painter.take(own, &frames.borrow(), now).counted,
        "its flight is untouched"
    );
}

#[test]
fn paint_and_take_allocate_nothing_once_warm() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    let (mut counts, mut batches) = ([0; 2], 0);
    for round in 0..80 {
        let (pass, drawn) = allocation::activity(|| painter.paint(&frames.borrow(), now));
        assert!(pass.submitted);
        let frame = inbox.frame().expect("a frame is queued");
        let rode = frame.input.as_ref().map(|batch| batch.parts().count());
        let outcome = [Outcome::Dropped, Outcome::Presented][usize::from(round % 4 != 0)];
        let event = reply(&inbox, frame, &[outcome], rode);
        let (taken, took) = allocation::activity(|| painter.take(event, &frames.borrow(), now));
        assert_eq!(taken.counted, outcome == Outcome::Presented);
        if round >= 16 {
            batches += usize::from(rode.is_some());
            counts = [
                counts[0] + drawn[0] + took[0],
                counts[1] + drawn[1] + took[1],
            ];
        }
    }
    assert_eq!(
        batches, 16,
        "a whole geometry dropped is copied again in the next round"
    );
    assert_eq!(counts, [0, 0], "64 warm rounds");
}

#[test]
fn an_answer_after_a_hide_counts_nothing_and_the_hide_owes_nothing() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    let host = shown_host(&mut painter, &inbox, &frames, now);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    painter.take(answer(&inbox, Outcome::Dropped), &frames.borrow(), now);
    assert!(painter.owed());
    painter.hidden(host);
    assert!(!painter.owed(), "a hide ends the debt");
    let taken = painter.take(answer(&inbox, Outcome::Presented), &frames.borrow(), now);
    assert!(!taken.counted, "a hidden host's paint counts nothing");
    assert_eq!(painter.paint(&frames.borrow(), now), Pass::default());
}

#[test]
fn an_answer_from_before_a_hide_counts_nothing_after_the_host_is_shown_again() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    let host = shown_host(&mut painter, &inbox, &frames, now);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    painter.hidden(host);
    painter.shown(host);
    assert!(painter.owed(), "the show owes a frame again");
    let taken = painter.take(answer(&inbox, Outcome::Presented), &frames.borrow(), now);
    assert!(!taken.counted, "it was presented while the host was hidden");
    assert!(painter.paint(&frames.borrow(), now).submitted);
    let taken = painter.take(answer(&inbox, Outcome::Presented), &frames.borrow(), now);
    assert!(taken.counted, "a frame after the show counts");
}

#[test]
fn an_answer_after_the_host_went_uncertain_counts_nothing_and_it_is_never_shown_again() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    let host = shown_host(&mut painter, &inbox, &frames, now);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    assert_eq!(painter.overdue(now + PRESENT_DEADLINE), Some(host));
    let taken = painter.take(answer(&inbox, Outcome::Presented), &frames.borrow(), now);
    assert!(!taken.counted, "an uncertain host's paint counts nothing");
    painter.shown(host);
    assert!(!painter.owed(), "an uncertain host's show owes nothing");
}

#[test]
fn a_dropped_picture_that_stands_owes_a_frame() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    assert!(!painter.owed());
    painter.take(answer(&inbox, Outcome::Dropped), &frames.borrow(), now);
    assert!(painter.owed());
}

#[test]
fn a_barrier_sent_with_no_host_leaves_the_next_host_certain() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    painter.cut(&frames.borrow(), now);
    let (request, ..) = barrier(&inbox);
    let host = shown_host(&mut painter, &inbox, &frames, now);
    painter.take(receipt(&inbox, request, false), &frames.borrow(), now);
    assert_eq!(
        painter.overdue(now),
        None,
        "the stage answered with no host to draw to"
    );
    assert!(painter.paint(&frames.borrow(), now).submitted);
    assert_eq!(
        painter.overdue(now + PRESENT_DEADLINE),
        Some(host),
        "its frame's own deadline"
    );
}

#[test]
fn a_receipt_for_a_cut_made_before_a_hide_owes_nothing() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    let host = shown_host(&mut painter, &inbox, &frames, now);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    painter.cut(&frames.borrow(), now);
    let (request, ..) = barrier(&inbox);
    painter.hidden(host);
    painter.take(receipt(&inbox, request, true), &frames.borrow(), now);
    assert!(!painter.owed(), "nothing can be drawn until the next show");
    painter.shown(host);
    assert!(painter.owed());
}

const A: SceneId = SceneId(41);
const B: SceneId = SceneId(42);
const RECT: SceneId = SceneId(43);

/// Two scenes of 400 longest labels each and a rect: a batch takes the first whole and stops the
/// second's copy where its text runs out, so nothing of the rect follows.
fn two_long() -> (Presenter, Rc<RefCell<Frames>>, Instant) {
    presenter_of(vec![
        (A, labels(400)),
        (B, labels(400)),
        (RECT, vec![rect("small")]),
    ])
}

/// Paints, which must submit, and takes the frame off the queue.
fn painted(
    painter: &mut Painter,
    inbox: &Inbox,
    frames: &RefCell<Frames>,
    now: Instant,
) -> Submission {
    assert!(painter.paint(&frames.borrow(), now).submitted);
    inbox.frame().expect("a frame is queued")
}

/// `two_long`'s first frame: `A` whole, then `B` up to the cursor it returns.
fn split(
    painter: &mut Painter,
    inbox: &Inbox,
    frames: &RefCell<Frames>,
    now: Instant,
) -> (Submission, Cursor) {
    let frame = painted(painter, inbox, frames, now);
    let parts = parts(&frame);
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0], (A, Cursor::START, None));
    let (scene, from, to) = parts[1];
    assert_eq!((scene, from), (B, Cursor::START));
    (frame, to.expect("B needs a second batch"))
}

#[test]
fn a_part_the_stage_didnt_take_starts_again_from_its_first_primitive() {
    let (_presenter, frames, now) = two_long();
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    let (frame, _) = split(&mut painter, &inbox, &frames, now);
    let event = reply(
        &inbox,
        frame,
        &[Outcome::Presented, Outcome::Dropped],
        Some(1),
    );
    painter.take(event, &frames.borrow(), now);
    let next = painted(&mut painter, &inbox, &frames, now);
    assert_eq!(
        parts(&next),
        [(B, Cursor::START, None), (RECT, Cursor::START, None)],
        "A is built, B starts again"
    );
}

#[test]
fn an_unfinished_geometry_continues_first_and_a_whole_one_dropped_is_copied_again() {
    let (_presenter, frames, now) = two_long();
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    let (frame, cut) = split(&mut painter, &inbox, &frames, now);
    let event = reply(
        &inbox,
        frame,
        &[Outcome::Dropped, Outcome::Dropped],
        Some(2),
    );
    painter.take(event, &frames.borrow(), now);
    assert!(painter.owed());
    let next = painted(&mut painter, &inbox, &frames, now);
    let start = Cursor::START;
    assert_eq!(
        parts(&next),
        [(B, cut, None), (A, start, None), (RECT, start, None)]
    );
}

#[test]
fn only_a_part_built_and_not_dropped_is_held_and_a_held_one_is_skipped() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    let whole = [(LIVE, Cursor::START, None)];
    let frame = painted(&mut painter, &inbox, &frames, now);
    assert_eq!(parts(&frame), whole);
    let event = reply(&inbox, frame, &[Outcome::Presented], Some(0));
    painter.take(event, &frames.borrow(), now);
    let frame = painted(&mut painter, &inbox, &frames, now);
    assert_eq!(
        parts(&frame),
        whole,
        "a presentation holds nothing the stage didn't build"
    );
    let event = reply(&inbox, frame, &[Outcome::Dropped], Some(1));
    painter.take(event, &frames.borrow(), now);
    let frame = painted(&mut painter, &inbox, &frames, now);
    assert_eq!(
        parts(&frame),
        whole,
        "built whole, then dropped and given back"
    );
    let event = reply(&inbox, frame, &[Outcome::Presented], Some(1));
    painter.take(event, &frames.borrow(), now);
    let frame = painted(&mut painter, &inbox, &frames, now);
    assert!(frame.input.is_none(), "a held geometry is skipped");
    let event = reply(&inbox, frame, &[Outcome::Presented], None);
    painter.take(event, &frames.borrow(), now);
    assert_eq!(home(&mut painter), (FRAME_BUFFERS, true));
}

#[test]
fn a_copy_that_stored_nothing_adds_no_part_and_keeps_no_cursor() {
    let (c, d) = (SceneId(43), SceneId(44));
    let scenes = vec![
        (A, labels(328)),
        (B, labels(327)),
        (c, labels(1)),
        (d, vec![rect("small")]),
    ];
    let (_presenter, frames, now) = presenter_of(scenes);
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    let start = Cursor::START;
    let frame = painted(&mut painter, &inbox, &frames, now);
    assert_eq!(
        parts(&frame),
        [(A, start, None), (B, start, None), (d, start, None)],
        "C's first label is past the batch's text, and D still fits"
    );
    let earned = [Outcome::Presented, Outcome::Presented, Outcome::Dropped];
    let event = reply(&inbox, frame, &earned, Some(3));
    painter.take(event, &frames.borrow(), now);
    let next = painted(&mut painter, &inbox, &frames, now);
    assert_eq!(parts(&next), [(c, start, None)]);
}

#[test]
fn a_cut_keeps_whole_geometries_on_screen_and_restarts_an_unfinished_one() {
    let (_presenter, frames, now) = two_long();
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    let (frame, _) = split(&mut painter, &inbox, &frames, now);
    let event = reply(
        &inbox,
        frame,
        &[Outcome::Presented, Outcome::Dropped],
        Some(2),
    );
    painter.take(event, &frames.borrow(), now);
    painter.cut(&frames.borrow(), now);
    let (request, ..) = barrier(&inbox);
    painter.take(receipt(&inbox, request, true), &frames.borrow(), now);
    let next = painted(&mut painter, &inbox, &frames, now);
    let again = [(B, Cursor::START, None), (RECT, Cursor::START, None)];
    assert_eq!(parts(&next), again);
}

#[test]
fn the_successors_geometry_is_the_batchs_first_part() {
    let (mut presenter, frames, now) = presenter(&[LIVE, OTHER]);
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    replace(&mut presenter, &[LIVE], now);
    hand_off(&mut presenter, now);
    let frame = painted(&mut painter, &inbox, &frames, now);
    let scenes: Vec<_> = parts(&frame).into_iter().map(|(scene, ..)| scene).collect();
    assert_eq!(scenes, [NEXT, OTHER]);
}

#[test]
fn a_pose_failure_restarts_its_geometry_and_a_failed_build_is_not_copied_again() {
    let (mut presenter, frames, now) = two_long();
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    let (frame, _) = split(&mut painter, &inbox, &frames, now);
    let moved = Rect {
        origin: Vec2::new(1.0, 0.0),
        size: Vec2::new(400.0, 300.0),
    };
    assert!(presenter.set_stage(moved));
    let budget = Outcome::Failed(Failure::Budget);
    let event = reply(&inbox, frame, &[Outcome::Presented, budget], Some(2));
    painter.take(event, &frames.borrow(), now);
    assert!(painter.owed());
    let frame = painted(&mut painter, &inbox, &frames, now);
    let again = [(B, Cursor::START, None), (RECT, Cursor::START, None)];
    assert_eq!(parts(&frame), again);
    let build = Outcome::Failed(Failure::Build);
    let event = reply(&inbox, frame, &[Outcome::Presented, build], Some(2));
    assert!(painter.take(event, &frames.borrow(), now).failed);
    let frame = painted(&mut painter, &inbox, &frames, now);
    let listed: Vec<_> = frame.buf.pictures().iter().map(|p| p.scene).collect();
    assert_eq!(listed, [A, RECT]);
    assert!(frame.input.is_none(), "B's failed build isn't copied again");
}

#[test]
fn a_new_host_is_sent_every_geometry_again() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    let host = shown_host(&mut painter, &inbox, &frames, now);
    let whole = [(LIVE, Cursor::START, None)];
    let frame = painted(&mut painter, &inbox, &frames, now);
    assert_eq!(parts(&frame), whole);
    let event = reply(&inbox, frame, &[Outcome::Presented], Some(1));
    painter.take(event, &frames.borrow(), now);
    let ended = Report::Ended {
        host,
        why: HostEnd::Window,
    };
    painter.take(Event::report(&inbox, ended), &frames.borrow(), now);
    retired(&mut painter, &inbox, host, &frames, now);
    shown_host(&mut painter, &inbox, &frames, now);
    let frame = painted(&mut painter, &inbox, &frames, now);
    assert_eq!(parts(&frame), whole, "the new host holds nothing");
}

#[test]
fn nothing_is_owed_on_an_uncertain_host_and_unshown_frames_settle() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    let host = shown_host(&mut painter, &inbox, &frames, now);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    painter.take(answer(&inbox, Outcome::Dropped), &frames.borrow(), now);
    assert!(painter.owed());
    assert_eq!(painter.overdue(now + PRESENT_DEADLINE), Some(host));
    assert!(
        !painter.owed(),
        "nothing can be submitted on an uncertain host"
    );

    let (_presenter, frames, now) = presenter(&[LIVE]);
    frames.borrow_mut().shown = false;
    let (mut painter, inbox) = self::painter();
    shown_host(&mut painter, &inbox, &frames, now);
    let frame = painted(&mut painter, &inbox, &frames, now);
    assert_eq!(parts(&frame), [(LIVE, Cursor::START, None)]);
    let event = reply(&inbox, frame, &[Outcome::Presented], Some(1));
    let taken = painter.take(event, &frames.borrow(), now);
    assert_eq!((taken.counted, painter.owed()), (false, false));
    let frame = painted(&mut painter, &inbox, &frames, now);
    assert!(
        frame.input.is_none(),
        "the geometry is held, so nothing is copied again"
    );
}

#[test]
fn next_due_is_none_while_no_deadline_of_the_current_host_is_out() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut cutting, inbox) = painter();
    assert_eq!(cutting.next_due(), None, "no host");
    cutting.cut(&frames.borrow(), now);
    barrier(&inbox);
    assert_eq!(cutting.next_due(), None, "a barrier sent with no host");
    shown_host(&mut cutting, &inbox, &frames, now);
    assert_eq!(
        cutting.next_due(),
        None,
        "an answered open, and a barrier sent with no host"
    );

    let (mut stale, inbox) = painter();
    let first = shown_host(&mut stale, &inbox, &frames, now);
    stale.cut(&frames.borrow(), now);
    barrier(&inbox);
    retired(&mut stale, &inbox, first, &frames, now);
    shown_host(&mut stale, &inbox, &frames, now);
    assert_eq!(
        stale.next_due(),
        None,
        "a barrier sent while an old host stood"
    );

    let (mut replaced, inbox) = painter();
    let host = shown_host(&mut replaced, &inbox, &frames, now);
    assert!(replaced.paint(&frames.borrow(), now).submitted);
    retired(&mut replaced, &inbox, host, &frames, now);
    shown_host(&mut replaced, &inbox, &frames, now);
    assert_eq!(replaced.next_due(), None, "an old host's frame");
}

#[test]
fn next_due_names_one_deadline_and_clears_once_it_is_answered() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    let (host, request) = painter.open(now).expect("an open is sent");
    assert!(matches!(inbox.control(), Ok(Control::Open { .. })));
    assert_eq!(painter.next_due(), Some(now + OPEN_DEADLINE));
    let opened = Report::Opened {
        request,
        host,
        result: OPENED,
    };
    painter.take(Event::report(&inbox, opened), &frames.borrow(), now);
    assert_eq!(painter.next_due(), None, "opened");
    painter.shown(host);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    assert_eq!(painter.next_due(), Some(now + PRESENT_DEADLINE));
    painter.take(answer(&inbox, Outcome::Presented), &frames.borrow(), now);
    assert_eq!(painter.next_due(), None, "presented");
    let request = painter.retire(host, now).expect("a retire is sent");
    assert_eq!(painter.next_due(), Some(now + RETIRE_DEADLINE));
    let gone = Report::Retired {
        request,
        host,
        gone: true,
    };
    painter.take(Event::report(&inbox, gone), &frames.borrow(), now);
    assert_eq!(painter.next_due(), None, "retired");
}

#[test]
fn next_due_names_the_earliest_of_several_without_allocating() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    let (early, late) = (
        now + Duration::from_millis(200),
        now + Duration::from_millis(300),
    );
    assert!(painter.paint(&frames.borrow(), late).submitted);
    assert!(painter.paint(&frames.borrow(), early).submitted);
    painter.cut(&frames.borrow(), now);
    let (due, counts) = allocation::activity(|| painter.next_due());
    assert_eq!(due, Some(now + BARRIER_DEADLINE));
    assert_eq!(counts, [0, 0]);
    let (request, ..) = barrier(&inbox);
    painter.take(receipt(&inbox, request, true), &frames.borrow(), now);
    assert_eq!(
        painter.next_due(),
        Some(early + PRESENT_DEADLINE),
        "the earlier frame, though it went out second"
    );
}

#[test]
fn a_successors_presented_frame_is_acknowledged_once() {
    let (mut presenter, frames, now) = presenter(&[LIVE]);
    let (mut painter, inbox) = painter();
    shown_host(&mut painter, &inbox, &frames, now);
    replace(&mut presenter, &[LIVE], now);
    hand_off(&mut presenter, now);
    let mut shown = || {
        let shown = presenter.take_shown(GENERATION).into_iter().flatten();
        shown
            .map(|shown| (shown.run, shown.scene, shown.index))
            .collect::<Vec<_>>()
    };
    assert!(painter.paint(&frames.borrow(), now).submitted);
    assert!(shown().is_empty(), "nothing counts before the presentation");
    let taken = painter.take(answer(&inbox, Outcome::Presented), &frames.borrow(), now);
    assert!(taken.counted);
    assert_eq!(shown(), [(RUN, NEXT, 0)]);
    assert!(painter.paint(&frames.borrow(), now).submitted);
    let taken = painter.take(answer(&inbox, Outcome::Presented), &frames.borrow(), now);
    assert!(taken.counted, "a later paint counts too");
    assert!(shown().is_empty(), "but its step is acknowledged once");
}

#[test]
fn next_due_is_where_overdue_first_names_the_host() {
    let (_presenter, frames, now) = presenter(&[LIVE]);
    let agrees = |painter: &mut Painter, host: HostId, due: Instant, case: &str| {
        assert_eq!(painter.next_due(), Some(due), "{case}");
        let before = due.checked_sub(Duration::from_nanos(1)).expect("a due");
        assert_eq!(painter.overdue(before), None, "{case}");
        assert_eq!(painter.overdue(due), Some(host), "{case}");
    };
    let (mut opening, _inbox) = painter();
    let (host, _) = opening.open(now).expect("an open is sent");
    agrees(&mut opening, host, now + OPEN_DEADLINE, "open");

    let (mut drawing, inbox) = painter();
    let host = shown_host(&mut drawing, &inbox, &frames, now);
    assert!(drawing.paint(&frames.borrow(), now).submitted);
    agrees(&mut drawing, host, now + PRESENT_DEADLINE, "frame");

    let (mut cutting, inbox) = painter();
    let host = shown_host(&mut cutting, &inbox, &frames, now);
    cutting.cut(&frames.borrow(), now);
    agrees(&mut cutting, host, now + BARRIER_DEADLINE, "barrier");

    let (mut retiring, inbox) = painter();
    let host = shown_host(&mut retiring, &inbox, &frames, now);
    retiring.retire(host, now).expect("a retire is sent");
    agrees(&mut retiring, host, now + RETIRE_DEADLINE, "retire");

    let much_later = now + Duration::from_secs(3600);
    let (mut replaced, inbox) = painter();
    let host = shown_host(&mut replaced, &inbox, &frames, now);
    assert!(replaced.paint(&frames.borrow(), now).submitted);
    retired(&mut replaced, &inbox, host, &frames, now);
    shown_host(&mut replaced, &inbox, &frames, now);
    assert_eq!(replaced.next_due(), None);
    assert_eq!(replaced.overdue(much_later), None, "an old host's frame");

    let (mut unhosted, inbox) = painter();
    unhosted.cut(&frames.borrow(), now);
    barrier(&inbox);
    shown_host(&mut unhosted, &inbox, &frames, now);
    assert_eq!(unhosted.next_due(), None);
    assert_eq!(
        unhosted.overdue(much_later),
        None,
        "a barrier sent with no host"
    );

    let (mut doubted, inbox) = painter();
    let host = shown_host(&mut doubted, &inbox, &frames, now);
    doubted.cut(&frames.borrow(), now);
    let (request, ..) = barrier(&inbox);
    doubted.take(receipt(&inbox, request, false), &frames.borrow(), now);
    assert_eq!(
        doubted.next_due(),
        None,
        "an uncertain host has no deadline"
    );
    assert_eq!(doubted.overdue(now), Some(host));
    assert_eq!(
        doubted.overdue(much_later),
        Some(host),
        "only the uncertain host"
    );
}

#[test]
fn the_painter_passes_unproved_exclude_and_restore_through() {
    let (mut painter, inbox) = painter();
    let (host, _) = painter.open(Instant::now()).expect("an open is sent");
    let lease = LeaseGeneration(1);
    let sent = (
        painter.unproved(),
        painter.exclude(host, lease).is_some(),
        painter.restore(host, lease).is_some(),
    );
    assert_eq!(sent, (Some(host), true, true));
    assert!(matches!(inbox.control(), Ok(Control::Open { .. })));
    assert!(matches!(inbox.control(), Ok(Control::Exclude { .. })));
    assert!(matches!(inbox.control(), Ok(Control::Restore { .. })));
}
