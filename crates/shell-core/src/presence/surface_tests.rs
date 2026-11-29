use std::time::{Duration, Instant};

use super::*;

const WIRED: Report = Report::wired(&[Role::Surfaces]);
const DOCK: SurfaceId = SurfaceId {
    slot: Slot::Dock,
    life: 1,
};
const BIND: Request = Request {
    id: RequestId(2),
    surface: DOCK,
    op: Op::Bind,
};
const RETIRE: Request = Request {
    id: RequestId(3),
    surface: DOCK,
    op: Op::Retire,
};
const DONE: Outcome = Outcome::Done;

fn just_before(at: Instant) -> Instant {
    at.checked_sub(Duration::from_nanos(1))
        .expect("the instant is after the clock's start")
}

/// A dock binding whose bind is out, due at the instant returned.
fn asked() -> (Binding, Instant) {
    let due = Instant::now() + Duration::from_secs(1);
    let mut binding = Binding::new(Slot::Dock);
    assert_eq!(binding.bind(WIRED, due), Ok(BIND));
    (binding, due)
}

#[test]
fn an_unwired_role_refuses_before_anything_is_asked_and_stays_refused() {
    let due = Instant::now() + Duration::from_secs(1);
    let mut binding = Binding::new(Slot::Dock);
    assert_eq!(
        binding.bind(Report::wired(&[Role::Dock]), due),
        Err(Failure::Refused)
    );
    assert_eq!(binding.due(), None, "nothing is waiting");
    assert_eq!(binding.retire(), None, "nothing to undo");
    assert!(binding.settled());
    assert_eq!(
        binding.bind(WIRED, due),
        Err(Failure::Refused),
        "a wired report later doesn't revive it"
    );
}

#[test]
fn a_bind_confirmed_just_before_its_deadline_binds_and_retires_once() {
    let (mut binding, due) = asked();
    assert_eq!(binding.due(), Some(due));
    let just = just_before(due);
    assert_eq!(binding.receipt(BIND.answer(DONE), just), None);
    assert_eq!(binding.due(), None);
    assert!(!binding.settled(), "bound");
    assert_eq!(binding.retire(), Some(RETIRE));
    assert_eq!(binding.retire(), None, "one retire");
    assert_eq!(binding.receipt(RETIRE.answer(DONE), due), None);
    assert!(binding.settled());
}

#[test]
fn a_bind_that_timed_out_cannot_come_alive_on_a_late_success() {
    let (mut binding, due) = asked();
    assert_eq!(
        binding.receipt(BIND.answer(DONE), due),
        Some(RETIRE),
        "at its deadline the bind has failed, and its retire goes out"
    );
    assert_eq!(binding.receipt(BIND.answer(DONE), due), None, "nor later");
    assert_eq!(binding.retire(), None, "never bound, only retiring");
    assert_eq!(binding.receipt(RETIRE.answer(DONE), due), None);
    assert!(binding.settled());
    assert_eq!(binding.bind(WIRED, due), Err(Failure::Refused));
}

#[test]
fn the_deadline_alone_fails_the_bind_once() {
    let (mut binding, due) = asked();
    assert_eq!(binding.overdue(just_before(due)), None);
    assert_eq!(binding.overdue(due), Some(RETIRE));
    assert_eq!(binding.overdue(due), None, "once");
}

#[test]
fn a_wrong_life_an_unknown_id_or_a_duplicate_changes_nothing() {
    let (mut binding, due) = asked();
    let refused = Outcome::Failed(Failure::Refused);
    let other_life = Receipt {
        surface: SurfaceId { life: 2, ..DOCK },
        ..BIND.answer(refused)
    };
    let other_id = Receipt {
        id: RequestId(9),
        ..BIND.answer(refused)
    };
    let now = just_before(due);
    assert_eq!(binding.receipt(other_life, now), None);
    assert_eq!(binding.receipt(other_id, now), None);
    assert_eq!(binding.due(), Some(due), "the bind still waits");
    assert_eq!(binding.receipt(BIND.answer(DONE), now), None);
    assert_eq!(binding.receipt(BIND.answer(refused), now), None, "bound");
    assert_eq!(binding.retire(), Some(RETIRE));
    assert_eq!(
        binding.receipt(BIND.answer(DONE), now),
        None,
        "the bind's duplicate isn't the retire's answer"
    );
    assert!(!binding.settled());
    assert_eq!(binding.receipt(RETIRE.answer(DONE), now), None);
    assert!(binding.settled());
    assert_eq!(binding.receipt(RETIRE.answer(DONE), now), None);
    assert!(binding.settled(), "and its own duplicate is nothing");
}

#[test]
fn a_failed_bind_stays_failed_when_its_success_follows() {
    let (mut binding, due) = asked();
    let now = just_before(due);
    assert_eq!(
        binding.receipt(BIND.answer(Outcome::Failed(Failure::Gone)), now),
        Some(RETIRE),
        "a failure is final, and its retire goes out behind it"
    );
    assert_eq!(binding.receipt(BIND.answer(DONE), now), None);
    assert_eq!(binding.bind(WIRED, due), Err(Failure::Refused));
    assert_eq!(binding.retire(), None);
}

#[test]
fn the_retire_outlives_the_deadline_and_stays_owed_after_a_lost_answer() {
    let (mut binding, due) = asked();
    assert_eq!(
        binding.retire(),
        Some(RETIRE),
        "queued behind the bind, whose answer never comes"
    );
    let later = due + Duration::from_secs(3600);
    assert_eq!(binding.overdue(later), None, "the retire has no deadline");
    assert!(!binding.settled());
    assert_eq!(
        binding.receipt(RETIRE.answer(Outcome::Failed(Failure::Lost)), later),
        None
    );
    assert!(!binding.settled(), "a lost answer leaves it owed");
    assert_eq!(binding.overdue(later + Duration::from_secs(3600)), None);
    assert_eq!(binding.retire(), None);
    assert!(!binding.settled(), "and nothing forgives it");
}

#[test]
fn a_destruction_settles_a_bound_binding_and_nothing_after_counts() {
    let (mut binding, due) = asked();
    let now = just_before(due);
    assert_eq!(binding.receipt(BIND.answer(DONE), now), None);
    assert!(binding.destroyed(DOCK), "the bound window's end settles it");
    assert!(binding.settled());
    assert_eq!(binding.retire(), None, "nothing is left to retire");
    assert!(!binding.destroyed(DOCK), "a duplicate is nothing");
    assert_eq!(
        binding.bind(WIRED, due),
        Err(Failure::Refused),
        "nor does a bind revive it"
    );
    assert!(binding.settled());
}

#[test]
fn a_destruction_settles_a_retire_out_or_owed_in_either_order_with_its_answer() {
    let (mut binding, due) = asked();
    let now = just_before(due);
    assert_eq!(binding.receipt(BIND.answer(DONE), now), None);
    assert_eq!(binding.retire(), Some(RETIRE));
    assert!(binding.destroyed(DOCK), "the retire out settles");
    assert!(binding.settled());
    assert_eq!(
        binding.receipt(RETIRE.answer(DONE), now),
        None,
        "its answer after is nothing"
    );
    assert!(binding.settled());

    let (mut binding, due) = asked();
    let now = just_before(due);
    assert_eq!(binding.receipt(BIND.answer(DONE), now), None);
    assert_eq!(binding.retire(), Some(RETIRE));
    assert_eq!(binding.receipt(RETIRE.answer(DONE), now), None);
    assert!(binding.settled());
    assert!(
        !binding.destroyed(DOCK),
        "the notice after its answer is nothing"
    );
    assert!(binding.settled());

    let (mut binding, due) = asked();
    let now = just_before(due);
    assert_eq!(binding.receipt(BIND.answer(DONE), now), None);
    assert_eq!(binding.retire(), Some(RETIRE));
    let lost = RETIRE.answer(Outcome::Failed(Failure::Lost));
    assert_eq!(binding.receipt(lost, now), None);
    assert!(!binding.settled(), "owed");
    assert!(binding.destroyed(DOCK), "the proof settles the owed retire");
    assert!(binding.settled());
    assert_eq!(binding.retire(), None);
}

#[test]
fn a_destruction_of_another_life_or_of_nothing_changes_nothing() {
    let due = Instant::now() + Duration::from_secs(1);
    let mut binding = Binding::new(Slot::Dock);
    assert!(!binding.destroyed(DOCK), "never asked");
    assert_eq!(binding.bind(WIRED, due), Ok(BIND), "still fresh");
    let other = SurfaceId { life: 2, ..DOCK };
    assert!(!binding.destroyed(other), "another life");
    let elsewhere = SurfaceId {
        slot: Slot::Proxy,
        ..DOCK
    };
    assert!(!binding.destroyed(elsewhere), "another slot's same life");
    assert_eq!(binding.due(), Some(due), "the bind still waits");
    assert_eq!(binding.receipt(BIND.answer(DONE), just_before(due)), None);
    assert!(!binding.destroyed(other));
    assert!(!binding.settled(), "still bound");
    assert_eq!(binding.retire(), Some(RETIRE));
}

#[test]
fn a_destruction_while_the_bind_is_out_ends_it_and_no_answer_binds() {
    let (mut binding, due) = asked();
    let now = just_before(due);
    assert!(
        binding.destroyed(DOCK),
        "the notice can overtake the bind's answer"
    );
    assert_eq!(binding.due(), None, "nothing waits");
    assert!(binding.settled());
    assert_eq!(
        binding.receipt(BIND.answer(DONE), now),
        None,
        "a success after is nothing"
    );
    assert!(binding.settled());
    assert_eq!(binding.bind(WIRED, due), Err(Failure::Refused));

    let (mut binding, due) = asked();
    let now = just_before(due);
    assert_eq!(
        binding.receipt(BIND.answer(Outcome::Failed(Failure::Gone)), now),
        Some(RETIRE)
    );
    assert!(binding.destroyed(DOCK), "the failed bind's retire settles");
    assert!(binding.settled());
    assert_eq!(
        binding.receipt(BIND.answer(DONE), now),
        None,
        "the failure stays failed"
    );
    assert_eq!(binding.bind(WIRED, due), Err(Failure::Refused));
}
