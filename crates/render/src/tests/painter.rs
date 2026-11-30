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

use kumochi_protocol::message::{DataToShell, SceneId};
use kumochi_scene::{
    geom::{Rect, Vec2},
    layout::SurfaceGeometry,
    theme::Theme,
};
use kumochi_shell_core::presenter::{
    Drawn, Frames, PaintTicket, Presenter,
    fixture::{
        GENERATION, LIVE, RUN, Shaper, begin, commit_as, data, described, only_job, recovery, rect,
        snapshot,
    },
};

use super::allocation;
use crate::{
    Event, Failure, FrameLease, HostEnd, HostId, OpenFailure, Opened, Outcome, Painter, Pass,
    Renderer, Report, RequestId, Stager, Swap, Taken,
    limits::{
        BARRIER_DEADLINE, FRAME_BUFFERS, OPEN_DEADLINE, PICTURES, PRESENT_DEADLINE, RETIRE_DEADLINE,
    },
    stage::{Control, Inbox},
};

const OTHER: SceneId = SceneId(10);
const NEXT: SceneId = SceneId(30);

const OPENED: Result<Opened, OpenFailure> = Ok(Opened {
    scale: 1.0,
    size: [8, 8],
});

/// A presenter showing `ids`, each recovered with one rect and staged by this crate's stager,
/// on a shown overlay.
fn presenter(ids: &[SceneId]) -> (Presenter, Rc<RefCell<Frames>>, Instant) {
    kumochi_scene::deferred::start().expect("the dropper starts");
    let surface = SurfaceGeometry::Overlay {
        default_canvas: [1920.0, 1080.0],
    };
    let mut presenter =
        Presenter::new(surface, Arc::new(Theme::default()), Box::new(Stager::new()));
    presenter.connected(GENERATION);
    let now = Instant::now();
    assert!(described(&mut presenter, ids, now).is_empty());
    let mut effects = Vec::new();
    for id in ids {
        effects.extend(data(&mut presenter, snapshot(*id, rect("old")), now).expect("a chunk"));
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
fn shown_host(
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

/// The fake stage's answer to the oldest queued frame: each listed picture earns `outcome`.
fn answer(inbox: &Inbox, outcome: Outcome) -> Event {
    let frame = inbox.frame().expect("a frame is queued");
    let mut report = frame_report(frame.host, frame.id, None);
    if let Report::Frame { outcomes, .. } = &mut report {
        for (place, _) in outcomes.iter_mut().zip(frame.buf.pictures()) {
            *place = Some(outcome);
        }
    }
    Event::frame(inbox, report, frame.buf, frame.input)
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
    assert_eq!(home(&mut painter), (FRAME_BUFFERS - 1, true));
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
    assert!(inbox.frame().is_err());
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
    let mut counts = [0; 2];
    for round in 0..80 {
        let (pass, drawn) = allocation::activity(|| painter.paint(&frames.borrow(), now));
        assert!(pass.submitted);
        let event = answer(&inbox, Outcome::Presented);
        let (taken, took) = allocation::activity(|| painter.take(event, &frames.borrow(), now));
        assert!(taken.counted);
        if round >= 16 {
            counts = [
                counts[0] + drawn[0] + took[0],
                counts[1] + drawn[1] + took[1],
            ];
        }
    }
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
