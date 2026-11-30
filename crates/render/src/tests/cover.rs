//! The capture cover: an open under a lease is covered before it shows, a refused cover destroys
//! the window unseen and stays failed, a restore puts back exactly the affinity its own lease's
//! cover replaced, and the host a snapshot answers for is held from the moment its open is sent.

use kumochi_protocol::message::LeaseGeneration;
use windows::Win32::UI::WindowsAndMessaging::{WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR};

use super::{
    stack::{destroy, opening, window},
    transport::{linked, open, queued},
    turn::{Rig, elsewhere, opened, rig, trace, traced},
};
use crate::{
    Event, HostEnd, HostFailure, HostId, Open, OpenFailure, Opened, Report, RequestId,
    stage::{Control, HOOK, Step, Window, probe},
};

const L1: LeaseGeneration = LeaseGeneration(1);
const L2: LeaseGeneration = LeaseGeneration(2);
const COVERED: u32 = WDA_EXCLUDEFROMCAPTURE.0;
/// A prior that isn't the default, so a restore to none fails.
const MONITOR: u32 = WDA_MONITOR.0;

/// An open topmost, covered under `lease`.
fn leased(lease: LeaseGeneration) -> Open {
    Open {
        behind: None,
        lease: Some(lease),
    }
}

/// Excludes `host` under `lease` in one turn: its one answer's `ok`, or none for any other answer.
fn exclude(rig: &mut Rig, host: HostId, lease: LeaseGeneration) -> Option<bool> {
    let request = RequestId::next();
    rig.send(Control::Exclude {
        request,
        host,
        lease,
    });
    rig.turn();
    match rig.reports()[..] {
        [
            Report::Excluded {
                request: answered,
                host: at,
                lease: under,
                ok,
            },
        ] if (answered, at, under) == (request, host, lease) => Some(ok),
        _ => None,
    }
}

/// Restores `host` under `lease` in one turn: its one answer's `ok`, or none for any other answer.
fn restore(rig: &mut Rig, host: HostId, lease: LeaseGeneration) -> Option<bool> {
    let request = RequestId::next();
    rig.send(Control::Restore {
        request,
        host,
        lease,
    });
    rig.turn();
    match rig.reports()[..] {
        [
            Report::Restored {
                request: answered,
                host: at,
                lease: under,
                ok,
            },
        ] if (answered, at, under) == (request, host, lease) => Some(ok),
        _ => None,
    }
}

/// The open's `Opened`, when it opened.
fn taken(reports: &[Report]) -> Option<Opened> {
    match reports {
        [
            Report::Opened {
                result: Ok(opened), ..
            },
        ] => Some(*opened),
        _ => None,
    }
}

#[test]
fn an_open_under_a_lease_is_covered_before_it_is_shown() {
    let mut rig = rig();
    trace();
    let (_, _, reports) = opening(&mut rig, leased(L1));
    let steps = traced();
    let hwnd = window(&mut rig);
    assert_eq!(
        (
            taken(&reports).map(|opened| opened.excluded),
            steps,
            probe::affinity(hwnd),
            probe::visible(hwnd)
        ),
        (Some(Some(L1)), vec![Step::Cover, Step::Show], COVERED, true)
    );
}

/// Gives a window a prior that isn't the default, just before its open-time cover reads it.
fn monitored(window: &Window) {
    probe::exclude(window.handle().expect("a window"), MONITOR);
}

#[test]
fn an_open_time_cover_keeps_its_prior_through_a_repeat_exclude_and_a_restore_puts_it_back() {
    let mut rig = rig();
    HOOK.set(Some((Step::Cover, monitored)));
    let (host, _, reports) = opening(&mut rig, leased(L1));
    let hwnd = window(&mut rig);
    let opened = taken(&reports).map(|opened| opened.excluded);
    assert_eq!(exclude(&mut rig, host, L1), Some(true));
    let covered = probe::affinity(hwnd);
    assert_eq!(restore(&mut rig, host, L1), Some(true));
    assert_eq!(
        (opened, covered, probe::affinity(hwnd)),
        (Some(Some(L1)), COVERED, MONITOR)
    );
}

#[test]
fn an_open_with_no_lease_is_shown_uncovered() {
    let mut rig = rig();
    trace();
    let (_, _, reports) = opening(&mut rig, Open::default());
    let steps = traced();
    let hwnd = window(&mut rig);
    assert_eq!(
        (
            taken(&reports).map(|opened| opened.excluded),
            steps,
            probe::affinity(hwnd)
        ),
        (Some(None), vec![Step::Show], 0)
    );
}

#[test]
fn an_open_whose_cover_fails_is_destroyed_unseen_as_exclusion_and_stays_failed() {
    let mut rig = rig();
    HOOK.set(Some((Step::Cover, destroy)));
    trace();
    let (host, request, reports) = opening(&mut rig, leased(L1));
    assert_eq!(
        (reports, traced(), probe::hosts()),
        (
            vec![Report::Opened {
                request,
                host,
                result: Err(OpenFailure {
                    kind: HostFailure::Exclusion,
                    gone: true
                })
            }],
            vec![Step::Cover, Step::Destroy, Step::Release],
            0
        )
    );
    assert_eq!(exclude(&mut rig, host, L1), Some(false));
    assert_eq!(restore(&mut rig, host, L1), Some(true));
}

#[test]
fn a_restore_puts_back_the_exact_prior_affinity() {
    let (mut rig, host, hwnd) = opened();
    probe::exclude(hwnd, MONITOR);
    assert_eq!(exclude(&mut rig, host, L1), Some(true));
    let covered = probe::affinity(hwnd);
    assert_eq!(restore(&mut rig, host, L1), Some(true));
    assert_eq!((covered, probe::affinity(hwnd)), (COVERED, MONITOR));
}

#[test]
fn a_restore_queued_behind_its_unanswered_exclude_puts_back_the_prior() {
    let (mut rig, host, hwnd) = opened();
    probe::exclude(hwnd, MONITOR);
    let [out, back] = [(); 2].map(|()| RequestId::next());
    rig.send(Control::Exclude {
        request: out,
        host,
        lease: L1,
    });
    rig.send(Control::Restore {
        request: back,
        host,
        lease: L1,
    });
    rig.turn();
    assert_eq!(
        (rig.reports(), probe::affinity(hwnd)),
        (
            vec![
                Report::Excluded {
                    request: out,
                    host,
                    lease: L1,
                    ok: true
                },
                Report::Restored {
                    request: back,
                    host,
                    lease: L1,
                    ok: true
                }
            ],
            MONITOR
        )
    );
}

#[test]
fn a_restore_with_no_cover_under_its_lease_touches_nothing_and_says_yes() {
    let (mut rig, host, hwnd) = opened();
    probe::exclude(hwnd, MONITOR);
    assert_eq!(restore(&mut rig, host, L1), Some(true));
    assert_eq!(probe::affinity(hwnd), MONITOR);
}

#[test]
fn a_late_restore_of_an_older_lease_leaves_the_newer_cover_and_its_prior() {
    let (mut rig, host, hwnd) = opened();
    probe::exclude(hwnd, MONITOR);
    assert_eq!(exclude(&mut rig, host, L1), Some(true));
    assert_eq!(restore(&mut rig, host, L1), Some(true));
    probe::exclude(hwnd, 0);
    assert_eq!(exclude(&mut rig, host, L2), Some(true));
    assert_eq!(restore(&mut rig, host, L1), Some(true));
    let late = probe::affinity(hwnd);
    assert_eq!(restore(&mut rig, host, L2), Some(true));
    assert_eq!((late, probe::affinity(hwnd)), (COVERED, 0));
}

#[test]
fn an_exclude_under_another_lease_changes_nothing_and_says_no() {
    let (mut rig, host, hwnd) = opened();
    probe::exclude(hwnd, MONITOR);
    assert_eq!(exclude(&mut rig, host, L1), Some(true));
    assert_eq!(exclude(&mut rig, host, L2), Some(false));
    assert_eq!(restore(&mut rig, host, L2), Some(true));
    let kept = probe::affinity(hwnd);
    assert_eq!(restore(&mut rig, host, L1), Some(true));
    assert_eq!((kept, probe::affinity(hwnd)), (COVERED, MONITOR));
}

#[test]
fn an_exclude_that_can_neither_cover_nor_put_back_answers_no_and_keeps_the_prior_for_a_restore() {
    let (mut rig, host, hwnd) = opened();
    probe::exclude(hwnd, MONITOR);
    let child = probe::child(hwnd);
    let own = rig.stage.window().expect("a live host").adopt(child);
    let unsure = exclude(&mut rig, host, L1);
    let refused = restore(&mut rig, host, L1);
    let own = own.expect("a window");
    rig.stage.window().expect("a live host").adopt(own);
    let restored = restore(&mut rig, host, L1);
    assert_eq!(
        (unsure, refused, restored, probe::affinity(hwnd)),
        (Some(false), Some(false), Some(true), 0)
    );
}

#[test]
fn a_cover_request_for_a_host_not_held_touches_nothing() {
    let (mut rig, host, hwnd) = opened();
    probe::exclude(hwnd, MONITOR);
    let other = HostId::next();
    assert_eq!(exclude(&mut rig, other, L1), Some(false));
    assert_eq!(restore(&mut rig, other, L1), Some(true));
    let uncovered = probe::affinity(hwnd);
    assert_eq!(exclude(&mut rig, host, L1), Some(true));
    assert_eq!(restore(&mut rig, other, L1), Some(true));
    assert_eq!((uncovered, probe::affinity(hwnd)), (MONITOR, COVERED));
}

#[test]
fn an_ended_host_refuses_an_exclude_and_its_restore_still_puts_back_the_prior() {
    let (mut rig, host, hwnd) = opened();
    probe::exclude(hwnd, MONITOR);
    assert_eq!(exclude(&mut rig, host, L1), Some(true));
    elsewhere(&mut rig);
    probe::display(hwnd);
    rig.turn();
    let ended = rig.reports();
    assert_eq!(exclude(&mut rig, host, L2), Some(false));
    assert_eq!(restore(&mut rig, host, L1), Some(true));
    let restored = probe::affinity(hwnd);
    assert_eq!(exclude(&mut rig, host, L2), Some(false));
    assert_eq!(
        (ended, restored, probe::affinity(hwnd)),
        (
            vec![Report::Ended {
                host,
                why: HostEnd::Display
            }],
            MONITOR,
            MONITOR
        )
    );
}

#[test]
fn a_host_is_unproved_from_the_moment_its_open_is_sent() {
    let (mut renderer, inbox, _) = linked();
    let none = renderer.unproved();
    let (host, request) = renderer.open_with(leased(L1)).expect("an open is sent");
    let sent = renderer.unproved();
    let opened = Opened {
        scale: 1.0,
        size: [8, 8],
        excluded: Some(L1),
    };
    let report = Report::Opened {
        request,
        host,
        result: Ok(opened),
    };
    renderer.settle(Event::report(&inbox, report));
    let answered = renderer.unproved();
    let retire = renderer.retire(host).expect("a retire is sent");
    let gone = Report::Retired {
        request: retire,
        host,
        gone: true,
    };
    renderer.settle(Event::report(&inbox, gone));
    assert_eq!(
        (none, sent, answered, renderer.unproved()),
        (None, Some(host), Some(host), None)
    );
}

#[test]
fn one_exclude_and_one_restore_go_out_at_a_time_and_only_for_the_unproved_host() {
    let (mut renderer, inbox, _) = linked();
    let host = open(&mut renderer, &inbox);
    let out = renderer.exclude(host, L1).expect("an exclude is sent");
    assert!(
        renderer.restore(host, L1).is_some(),
        "a restore goes beside it"
    );
    assert_eq!(
        (
            renderer.exclude(host, L2),
            renderer.restore(host, L2),
            renderer.exclude(HostId::next(), L1),
            queued(&inbox)
        ),
        (None, None, None, vec!["exclude", "restore"])
    );
    let answer = Report::Excluded {
        request: out,
        host,
        lease: L1,
        ok: true,
    };
    renderer.settle(Event::report(&inbox, answer));
    assert!(
        renderer.exclude(host, L2).is_some(),
        "the next goes once it is answered"
    );
}

#[test]
fn a_restore_reaches_a_host_a_retire_left_and_only_its_own_receipt_lets_the_next_go() {
    let (mut proved, proved_inbox, _) = linked();
    let gone = open(&mut proved, &proved_inbox);
    let retire = proved.retire(gone).expect("a retire is sent");
    let answer = Report::Retired {
        request: retire,
        host: gone,
        gone: true,
    };
    proved.settle(Event::report(&proved_inbox, answer));
    let (mut renderer, inbox, _) = linked();
    let host = open(&mut renderer, &inbox);
    let retire = renderer.retire(host).expect("a retire is sent");
    let left = Report::Retired {
        request: retire,
        host,
        gone: false,
    };
    renderer.settle(Event::report(&inbox, left));
    let out = renderer.exclude(host, L1).expect("an exclude is sent");
    let back = renderer
        .restore(host, L1)
        .expect("a restore reaches the window left");
    let strays = [
        Report::Excluded {
            request: RequestId::next(),
            host,
            lease: L1,
            ok: true,
        },
        Report::Restored {
            request: RequestId::next(),
            host,
            lease: L1,
            ok: true,
        },
    ];
    for stray in strays {
        renderer.settle(Event::report(&inbox, stray));
    }
    let held = (renderer.exclude(host, L1), renderer.restore(host, L1));
    let answers = [
        Report::Excluded {
            request: out,
            host,
            lease: L1,
            ok: false,
        },
        Report::Restored {
            request: back,
            host,
            lease: L1,
            ok: true,
        },
    ];
    for answer in answers {
        renderer.settle(Event::report(&inbox, answer));
    }
    let next = (
        renderer.exclude(host, L1).is_some(),
        renderer.restore(host, L1).is_some(),
    );
    assert_eq!(
        (proved.restore(gone, L1), held, next),
        (None, (None, None), (true, true))
    );
}
