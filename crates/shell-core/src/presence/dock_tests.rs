use std::time::{Duration, Instant};

use super::*;
use crate::presence::exclusion::machine::Slot;
use crate::presence::role::{Report, Role};

const ANSWER: Duration = Duration::from_secs(1);
const A: Position = Position::TopLeft;
const B: Position = Position::BottomRight;
const C: Position = Position::Center;
const DONE: Outcome = Outcome::Done;

/// A dock binding confirmed at `now`, and a dock with nothing asked.
fn bound(now: Instant) -> (Binding, Dock) {
    let mut binding = Binding::new(Slot::Dock);
    let bind = binding
        .bind(Report::wired(&[Role::Surfaces]), now + ANSWER)
        .expect("wired");
    assert_eq!(binding.receipt(bind.answer(DONE), now), None, "bound");
    (binding, Dock::new(ANSWER))
}

fn just_before(at: Instant) -> Instant {
    at.checked_sub(Duration::from_nanos(1))
        .expect("the instant is after the clock's start")
}

#[test]
fn a_display_refresh_cannot_replace_the_answer_to_a_newer_move() {
    let now = Instant::now();
    let (mut binding, mut dock) = bound(now);
    dock.refreshed(Shown::At(A));
    let request = dock.want(B, &mut binding, now).expect("new move");
    dock.refreshed(Shown::Uncertain);
    assert_eq!(
        (dock.shown(), dock.due()),
        (Shown::At(A), Some(now + ANSWER))
    );
    assert_eq!(dock.receipt(request.answer(DONE), &mut binding, now), None);
    assert_eq!(dock.shown(), Shown::At(B));
    dock.refreshed(Shown::Uncertain);
    assert_eq!(
        dock.want(B, &mut binding, now).expect("can re-place").op,
        Op::Place(B)
    );
}

#[test]
fn only_the_answer_to_the_request_out_says_where_the_dock_is() {
    let now = Instant::now();
    let (mut binding, mut dock) = bound(now);
    let a = dock.want(A, &mut binding, now).expect("asked at once");
    assert_eq!(a.op, Op::Place(A));
    assert_eq!(
        dock.want(B, &mut binding, now),
        None,
        "waits for the answer out"
    );
    let b = dock
        .receipt(a.answer(DONE), &mut binding, now)
        .expect("the newer want goes on the answer");
    assert_eq!((b.op, dock.shown()), (Op::Place(B), Shown::At(A)));
    assert_eq!(dock.receipt(a.answer(DONE), &mut binding, now), None);
    assert_eq!(
        (dock.shown(), dock.due()),
        (Shown::At(A), Some(now + ANSWER)),
        "the older answer again changes nothing"
    );
    assert_eq!(dock.receipt(b.answer(DONE), &mut binding, now), None);
    assert_eq!((dock.shown(), dock.due()), (Shown::At(B), None));
}

#[test]
fn an_answer_at_its_deadline_is_late_and_a_hide_goes_out_behind_it() {
    let now = Instant::now();
    let (mut binding, mut dock) = bound(now);
    let a = dock.want(A, &mut binding, now).expect("asked");
    let due = now + ANSWER;
    let hide = dock
        .receipt(a.answer(DONE), &mut binding, due)
        .expect("due: the hide goes out");
    assert_eq!(
        (hide.op, dock.shown(), dock.due()),
        (Op::Hide, Shown::Uncertain, None)
    );
    assert_eq!(dock.receipt(a.answer(DONE), &mut binding, due), None);
    assert_eq!(dock.shown(), Shown::Uncertain, "the late answer is dropped");
    assert_eq!(dock.receipt(hide.answer(DONE), &mut binding, due), None);
    assert_eq!((dock.shown(), dock.due()), (Shown::Hidden, None));
}

#[test]
fn an_overdue_place_sends_the_newer_want_instead_of_a_hide() {
    let now = Instant::now();
    let (mut binding, mut dock) = bound(now);
    let a = dock.want(A, &mut binding, now).expect("asked");
    assert_eq!(dock.want(B, &mut binding, now), None, "waits");
    let due = now + ANSWER;
    let b = dock.overdue(&mut binding, due).expect("the newer want");
    assert_eq!(
        (b.op, dock.shown(), dock.due()),
        (Op::Place(B), Shown::Uncertain, Some(due + ANSWER))
    );
    assert_eq!(dock.receipt(a.answer(DONE), &mut binding, due), None);
    assert_eq!(dock.shown(), Shown::Uncertain, "A's late answer is dropped");
}

#[test]
fn a_hide_out_is_never_due_and_its_answer_counts_whenever_it_comes() {
    let now = Instant::now();
    let (mut binding, mut dock) = bound(now);
    dock.want(A, &mut binding, now).expect("asked");
    let due = now + ANSWER;
    let hide = dock.overdue(&mut binding, due).expect("a hide behind it");
    assert_eq!(
        (hide.op, dock.due()),
        (Op::Hide, None),
        "an undo has no deadline"
    );
    let later = due + ANSWER * 100;
    assert_eq!(dock.overdue(&mut binding, later), None, "not failed");
    assert_eq!(
        dock.want(B, &mut binding, later),
        None,
        "a place waits behind it"
    );
    assert_eq!(
        dock.overdue(&mut binding, later),
        None,
        "nothing asked again"
    );
    let b = dock
        .receipt(hide.answer(DONE), &mut binding, later)
        .expect("then the place goes");
    assert_eq!((dock.shown(), b.op), (Shown::Hidden, Op::Place(B)));
}

#[test]
fn an_answer_just_before_its_deadline_counts() {
    let now = Instant::now();
    let (mut binding, mut dock) = bound(now);
    let a = dock.want(A, &mut binding, now).expect("asked");
    let late = just_before(now + ANSWER);
    assert_eq!(dock.overdue(&mut binding, late), None, "not yet due");
    assert_eq!(dock.receipt(a.answer(DONE), &mut binding, late), None);
    assert_eq!((dock.shown(), dock.due()), (Shown::At(A), None));
}

#[test]
fn asking_shows_nothing_and_only_a_confirmed_place_says_where() {
    let now = Instant::now();
    let (mut binding, mut dock) = bound(now);
    let a = dock.want(A, &mut binding, now).expect("asked");
    assert_eq!(dock.shown(), Shown::Hidden, "asked, not yet shown");
    let failed = a.answer(Outcome::Failed(Failure::Os));
    assert_eq!(dock.receipt(failed, &mut binding, now), None);
    assert_eq!(dock.shown(), Shown::Uncertain);
    let again = dock.want(A, &mut binding, now).expect("asked again");
    assert_eq!(dock.receipt(again.answer(DONE), &mut binding, now), None);
    assert_eq!(dock.shown(), Shown::At(A));
    assert_eq!(dock.want(A, &mut binding, now), None, "already there");
}

#[test]
fn a_failed_hide_leaves_the_dock_uncertain_and_asked_again() {
    let now = Instant::now();
    let (mut binding, mut dock) = bound(now);
    dock.want(A, &mut binding, now).expect("asked");
    let due = now + ANSWER;
    let hide = dock.overdue(&mut binding, due).expect("a hide behind it");
    let failed = hide.answer(Outcome::Failed(Failure::Os));
    assert_eq!(dock.receipt(failed, &mut binding, due), None);
    assert_eq!(dock.shown(), Shown::Uncertain, "not hidden");
    let again = dock
        .want(A, &mut binding, due)
        .expect("an uncertain dock is asked again");
    assert_eq!(again.op, Op::Place(A));
}

#[test]
fn a_refusal_or_a_gone_window_stops_the_dock_for_good() {
    for failure in [Failure::Refused, Failure::Gone] {
        let now = Instant::now();
        let (mut binding, mut dock) = bound(now);
        let a = dock.want(A, &mut binding, now).expect("asked");
        let failed = a.answer(Outcome::Failed(failure));
        assert_eq!(dock.receipt(failed, &mut binding, now), None);
        assert_eq!((dock.shown(), dock.due()), (Shown::Uncertain, None));
        assert_eq!(
            dock.want(B, &mut binding, now),
            None,
            "{failure:?}: stopped"
        );
        assert_eq!(dock.receipt(a.answer(DONE), &mut binding, now), None);
        assert_eq!(
            dock.shown(),
            Shown::Uncertain,
            "{failure:?}: a good answer after doesn't revive it"
        );
        assert_eq!(
            dock.want(B, &mut binding, now),
            None,
            "{failure:?}: still stopped"
        );
    }
}

#[test]
fn one_request_is_out_and_the_newest_want_goes_next() {
    let now = Instant::now();
    let (mut binding, mut dock) = bound(now);
    let a = dock.want(A, &mut binding, now).expect("asked");
    assert_eq!(dock.want(B, &mut binding, now), None);
    assert_eq!(dock.want(C, &mut binding, now), None);
    let c = dock
        .receipt(a.answer(DONE), &mut binding, now)
        .expect("the newest");
    assert_eq!(c.op, Op::Place(C));
    assert_eq!(
        dock.receipt(c.answer(DONE), &mut binding, now),
        None,
        "B was replaced"
    );
}

#[test]
fn only_a_bound_window_is_asked_and_never_under_a_used_id() {
    let now = Instant::now();
    let mut binding = Binding::new(Slot::Dock);
    assert_eq!(binding.ask(Op::Hide), None, "never bound");
    let bind = binding
        .bind(Report::wired(&[Role::Surfaces]), now + ANSWER)
        .expect("wired");
    assert_eq!(binding.ask(Op::Hide), None, "the bind is out");
    assert_eq!(binding.receipt(bind.answer(DONE), now), None);
    let place = binding.ask(Op::Place(A)).expect("bound");
    let hide = binding.ask(Op::Hide).expect("bound");
    let retire = binding.retire().expect("bound");
    let ids = [bind.id, place.id, hide.id, retire.id];
    for (index, id) in ids.iter().enumerate() {
        assert!(
            !ids[index + 1..].contains(id),
            "{id:?} is used once: {ids:?}"
        );
    }
    assert_eq!((place.surface, hide.surface), (bind.surface, bind.surface));
    assert_eq!(binding.ask(Op::Hide), None, "retiring");
}

#[test]
fn a_stop_ends_the_request_out_and_nothing_is_asked_after() {
    let now = Instant::now();
    let (mut binding, mut dock) = bound(now);
    let a = dock.want(A, &mut binding, now).expect("asked");
    dock.stop();
    assert_eq!(dock.due(), None, "nothing waits");
    assert_eq!(dock.receipt(a.answer(DONE), &mut binding, now), None);
    assert_eq!(dock.shown(), Shown::Hidden, "its answer counts for nothing");
    assert_eq!(dock.want(B, &mut binding, now), None);
}
