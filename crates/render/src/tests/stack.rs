//! Where a host sits and whether it shows: the open's place, show and read-back on hidden anchor
//! windows the test makes, the restack, the hide before a retire's release, the dispatch's bound,
//! and the handle's one restack out.

use kumochi_protocol::geometry::WindowRef;
#[cfg(windows)]
use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{WINDOW_EX_STYLE, WS_EX_TOPMOST},
};

#[cfg(windows)]
use super::turn::{Rig, elsewhere, opened, rig, trace, traced};
use super::{
    contains,
    transport::{linked, open, queued},
};
use crate::{Event, HostId, Open, Report, RequestId, Stack, stage::Control};
#[cfg(windows)]
use crate::{
    HostEnd, HostFailure, OpenFailure,
    stage::{HOOK, Step, Window, dispatch, probe},
};
#[cfg(windows)]
use std::{
    sync::mpsc::{RecvTimeoutError, sync_channel},
    thread,
    time::Duration,
};

/// Where to open or restack: directly behind `hwnd`.
#[cfg(windows)]
fn behind(hwnd: HWND) -> Open {
    let value = u64::try_from(hwnd.0.expose_provenance()).expect("a handle fits 64 bits");
    Open {
        behind: Some(WindowRef(value)),
        lease: None,
    }
}

/// Opens a host where `open` asks, in one turn: the host, the request and the reports.
#[cfg(windows)]
pub(super) fn opening(rig: &mut Rig, open: Open) -> (HostId, RequestId, Vec<Report>) {
    let (host, request) = (HostId::next(), RequestId::next());
    rig.send(Control::Open {
        request,
        host,
        open,
    });
    rig.turn();
    (host, request, rig.reports())
}

/// The held host's window.
#[cfg(windows)]
pub(super) fn window(rig: &mut Rig) -> HWND {
    rig.stage
        .window()
        .and_then(|window| window.handle())
        .expect("a live window")
}

/// A restack of `host` in one turn, and its reports.
#[cfg(windows)]
fn restacked(rig: &mut Rig, host: HostId, to: Open) -> (RequestId, Vec<Report>) {
    let request = RequestId::next();
    rig.send(Control::Restack { request, host, to });
    rig.turn();
    (request, rig.reports())
}

#[cfg(windows)]
#[test]
fn an_anchor_that_is_not_a_window_fails_the_open_as_stack_before_any_show() {
    let dead = probe::anchor(WS_EX_TOPMOST);
    assert!(probe::destroy(dead), "the anchor is gone");
    let mut rig = rig();
    trace();
    let (host, request, reports) = opening(&mut rig, behind(dead));
    assert_eq!(
        (reports, traced(), probe::hosts()),
        (
            vec![Report::Opened {
                request,
                host,
                result: Err(OpenFailure {
                    kind: HostFailure::Stack,
                    gone: true
                })
            }],
            vec![Step::Destroy, Step::Release],
            0
        )
    );
}

#[cfg(windows)]
#[test]
fn an_anchor_that_is_not_topmost_fails_the_open_as_stack() {
    let low = probe::anchor(WINDOW_EX_STYLE(0));
    let mut rig = rig();
    let (host, request, reports) = opening(&mut rig, behind(low));
    assert_eq!(
        (reports, probe::hosts()),
        (
            vec![Report::Opened {
                request,
                host,
                result: Err(OpenFailure {
                    kind: HostFailure::Stack,
                    gone: true
                })
            }],
            0
        )
    );
    assert!(probe::destroy(low));
}

#[cfg(windows)]
#[test]
fn a_host_opens_shown_directly_behind_its_anchor() {
    let anchor = probe::anchor(WS_EX_TOPMOST);
    let mut rig = rig();
    let (_, _, reports) = opening(&mut rig, behind(anchor));
    assert!(
        matches!(reports[..], [Report::Opened { result: Ok(_), .. }]),
        "{reports:?}"
    );
    let hwnd = window(&mut rig);
    assert_eq!(
        (
            probe::visible(hwnd),
            probe::above(hwnd),
            probe::styles(hwnd) & WS_EX_TOPMOST.0
        ),
        (true, Some(anchor), WS_EX_TOPMOST.0)
    );
    drop(rig);
    assert!(probe::destroy(anchor));
}

#[cfg(windows)]
#[test]
fn a_host_opened_with_no_anchor_is_shown_topmost() {
    let mut rig = rig();
    let (_, _, reports) = opening(&mut rig, Open::default());
    assert!(
        matches!(reports[..], [Report::Opened { result: Ok(_), .. }]),
        "{reports:?}"
    );
    let hwnd = window(&mut rig);
    assert_eq!(
        (probe::visible(hwnd), probe::styles(hwnd) & WS_EX_TOPMOST.0),
        (true, WS_EX_TOPMOST.0)
    );
}

#[cfg(windows)]
#[test]
fn a_restack_re_places_the_held_host_and_another_host_or_a_dead_anchor_changes_nothing() {
    let [first, second, dead] = [WS_EX_TOPMOST; 3].map(probe::anchor);
    assert!(probe::destroy(dead), "the third anchor is gone");
    let mut rig = rig();
    let (host, _, _) = opening(&mut rig, behind(first));
    let hwnd = window(&mut rig);
    let (moved, reports) = restacked(&mut rig, host, behind(second));
    assert_eq!(
        (reports, probe::above(hwnd)),
        (
            vec![Report::Restacked {
                request: moved,
                host,
                stack: Stack::Behind
            }],
            Some(second)
        )
    );
    let other = HostId::next();
    let (stale, reports) = restacked(&mut rig, other, behind(first));
    assert_eq!(
        (reports, probe::above(hwnd)),
        (
            vec![Report::Restacked {
                request: stale,
                host: other,
                stack: Stack::Wrong
            }],
            Some(second)
        ),
        "another host's restack touches nothing"
    );
    let (gone, reports) = restacked(&mut rig, host, behind(dead));
    assert_eq!(
        (reports, probe::above(hwnd)),
        (
            vec![Report::Restacked {
                request: gone,
                host,
                stack: Stack::Wrong
            }],
            Some(second)
        ),
        "a dead anchor leaves the order"
    );
    drop(rig);
    assert!(probe::destroy(first) && probe::destroy(second));
}

#[cfg(windows)]
#[test]
fn a_retire_hides_the_host_before_it_releases_and_destroys() {
    let (mut rig, host, hwnd) = opened();
    let request = RequestId::next();
    rig.send(Control::Retire { request, host });
    trace();
    rig.turn();
    assert_eq!(
        (rig.reports(), traced(), probe::exists(hwnd)),
        (
            vec![Report::Retired {
                request,
                host,
                gone: true
            }],
            vec![Step::Hide, Step::Release, Step::Destroy],
            false
        )
    );
}

#[cfg(windows)]
#[test]
fn a_dispatch_takes_at_most_its_cap_and_leaves_the_rest() {
    for _ in 0..300 {
        probe::post();
    }
    let _seen = dispatch();
    assert_eq!(probe::taken(), 300 - 256);
}

#[cfg(windows)]
#[test]
fn a_shown_host_leaves_no_paint_pending_after_one_dispatch() {
    let (_rig, _, hwnd) = opened();
    probe::invalidate(hwnd);
    assert!(probe::painting(hwnd), "a paint is pending");
    let _seen = dispatch();
    assert!(!probe::painting(hwnd), "the dispatch painted it");
}

/// Destroys the stage's window, as another program could.
#[cfg(windows)]
pub(super) fn destroy(window: &Window) {
    assert!(probe::destroy(window.handle().expect("a window")));
}

/// Moves the stage's window out of the topmost band.
#[cfg(windows)]
fn untop(window: &Window) {
    probe::untop(window.handle().expect("a window"));
}

#[cfg(windows)]
#[test]
fn a_host_moved_off_topmost_after_its_show_is_destroyed_before_its_surface_is_released() {
    let mut rig = rig();
    HOOK.set(Some((Step::Show, untop)));
    trace();
    let (host, request, reports) = opening(&mut rig, Open::default());
    assert_eq!(
        (reports, traced(), probe::hosts()),
        (
            vec![Report::Opened {
                request,
                host,
                result: Err(OpenFailure {
                    kind: HostFailure::Stack,
                    gone: true
                })
            }],
            vec![Step::Show, Step::Destroy, Step::Release],
            0
        )
    );
}

#[cfg(windows)]
#[test]
fn a_host_destroyed_after_its_show_fails_the_open_before_its_surface_is_released() {
    let mut rig = rig();
    HOOK.set(Some((Step::Show, destroy)));
    trace();
    let (host, request, reports) = opening(&mut rig, Open::default());
    assert_eq!(
        (reports, traced(), probe::hosts()),
        (
            vec![Report::Opened {
                request,
                host,
                result: Err(OpenFailure {
                    kind: HostFailure::Stack,
                    gone: true
                })
            }],
            vec![Step::Show, Step::Destroy, Step::Release],
            0
        )
    );
}

#[cfg(windows)]
#[test]
fn a_hide_that_fails_at_a_retire_destroys_the_window_before_the_release() {
    let (mut rig, host, _) = opened();
    let request = RequestId::next();
    rig.send(Control::Retire { request, host });
    HOOK.set(Some((Step::Hide, destroy)));
    trace();
    rig.turn();
    assert_eq!(
        (rig.reports(), traced()),
        (
            vec![Report::Retired {
                request,
                host,
                gone: true
            }],
            vec![Step::Hide, Step::Destroy, Step::Release, Step::Destroy]
        )
    );
}

#[cfg(windows)]
#[test]
fn a_hide_that_fails_as_the_host_ends_destroys_the_window() {
    let (mut rig, host, hwnd) = opened();
    elsewhere(&mut rig);
    HOOK.set(Some((Step::Hide, destroy)));
    trace();
    probe::display(hwnd);
    rig.turn();
    assert_eq!(
        (rig.reports(), traced()),
        (
            vec![Report::Ended {
                host,
                why: HostEnd::Display
            }],
            vec![Step::Hide, Step::Destroy]
        )
    );
}

#[cfg(windows)]
#[test]
fn a_restack_to_a_sentinel_value_moves_nothing() {
    let anchor = probe::anchor(WS_EX_TOPMOST);
    let mut rig = rig();
    let (host, _, _) = opening(&mut rig, behind(anchor));
    let hwnd = window(&mut rig);
    for value in [1, u64::MAX, u64::MAX - 1, 0] {
        let to = Open {
            behind: Some(WindowRef(value)),
            lease: None,
        };
        let (request, reports) = restacked(&mut rig, host, to);
        assert_eq!(
            (reports, probe::above(hwnd)),
            (
                vec![Report::Restacked {
                    request,
                    host,
                    stack: Stack::Wrong
                }],
                Some(anchor)
            ),
            "{value}"
        );
    }
    drop(rig);
    assert!(probe::destroy(anchor));
}

#[cfg(windows)]
#[test]
fn a_host_opens_behind_an_anchor_another_thread_pumps() {
    let (made, raw) = sync_channel(1);
    let (finish, finished) = sync_channel::<()>(1);
    let helper = thread::spawn(move || {
        let anchor = probe::anchor(WS_EX_TOPMOST);
        made.send(anchor.0.expose_provenance())
            .expect("the test waits for it");
        while let Err(RecvTimeoutError::Timeout) = finished.recv_timeout(Duration::from_millis(5)) {
            let _seen = dispatch();
        }
        probe::destroy(anchor)
    });
    let anchor = HWND(std::ptr::with_exposed_provenance_mut(
        raw.recv().expect("an anchor of another thread"),
    ));
    let mut rig = rig();
    let (_, _, reports) = opening(&mut rig, behind(anchor));
    let placed = rig.stage.window().map(|window| {
        let shown = window.handle().map(probe::visible);
        (shown, window.stack(behind(anchor).behind))
    });
    drop(rig);
    finish.send(()).expect("the helper waits");
    let gone = helper.join().expect("the helper ends");
    assert!(
        matches!(reports[..], [Report::Opened { result: Ok(_), .. }]),
        "{reports:?}"
    );
    assert_eq!((placed, gone), (Some((Some(true), Stack::Behind)), true));
}

#[cfg(windows)]
#[test]
fn a_window_of_another_thread_between_the_host_and_its_anchor_reads_wrong() {
    let anchor = probe::anchor(WS_EX_TOPMOST);
    let mut rig = rig();
    let (_, _, reports) = opening(&mut rig, behind(anchor));
    assert!(
        matches!(reports[..], [Report::Opened { result: Ok(_), .. }]),
        "{reports:?}"
    );
    let raw = anchor.0.expose_provenance();
    let (placed, between) = sync_channel(1);
    let (finish, finished) = sync_channel::<()>(1);
    let helper = thread::spawn(move || {
        let foreign = probe::anchor(WS_EX_TOPMOST);
        probe::place(foreign, HWND(std::ptr::with_exposed_provenance_mut(raw)));
        placed.send(()).expect("the test waits for it");
        while let Err(RecvTimeoutError::Timeout) = finished.recv_timeout(Duration::from_millis(5)) {
            let _seen = dispatch();
        }
        probe::destroy(foreign)
    });
    while let Err(RecvTimeoutError::Timeout) = between.recv_timeout(Duration::from_millis(5)) {
        let _seen = dispatch();
    }
    let stack = rig
        .stage
        .window()
        .map(|window| window.stack(behind(anchor).behind));
    drop(rig);
    finish.send(()).expect("the helper waits");
    let gone = helper.join().expect("the helper ends");
    assert!(probe::destroy(anchor));
    assert_eq!((stack, gone), (Some(Stack::Wrong), true));
}

#[cfg(windows)]
#[test]
fn a_host_window_is_made_fully_opaque() {
    let mut window = Window::open().expect("a host");
    let layered = probe::layered(window.handle().expect("a window"));
    assert!(window.destroy());
    assert_eq!(layered, Some((255, 2)), "alpha 255 under LWA_ALPHA");
}

/// The control the fake stage takes next, if it is a restack: its request, host and anchor.
fn next_restack(inbox: &crate::stage::Inbox) -> Option<(RequestId, HostId, Option<WindowRef>)> {
    match inbox.control() {
        Ok(Control::Restack { request, host, to }) => Some((request, host, to.behind)),
        _ => None,
    }
}

#[test]
fn a_restack_while_one_is_out_keeps_only_the_newest() {
    let (mut renderer, inbox, _) = linked();
    let host = open(&mut renderer, &inbox);
    let out = renderer.restack(host, WindowRef(1)).expect("sent");
    let waiting = [
        renderer.restack(host, WindowRef(2)),
        renderer.restack(host, WindowRef(3)),
    ];
    assert_eq!(
        (waiting, next_restack(&inbox), queued(&inbox)),
        ([None, None], Some((out, host, Some(WindowRef(1)))), vec![])
    );
    let settled = |renderer: &mut crate::Renderer, request| {
        let report = Report::Restacked {
            request,
            host,
            stack: Stack::Behind,
        };
        renderer
            .settle(Event::report(&inbox, report))
            .expect("our own report")
            .restacked
    };
    let sent = settled(&mut renderer, out).expect("the newest goes out");
    assert_eq!(
        (next_restack(&inbox), queued(&inbox)),
        (Some((sent, host, Some(WindowRef(3)))), vec![])
    );
    assert_eq!(settled(&mut renderer, sent), None, "nothing more waits");
}

#[test]
fn no_restack_after_a_retire() {
    let (mut renderer, inbox, _) = linked();
    let host = open(&mut renderer, &inbox);
    let out = renderer.restack(host, WindowRef(1)).expect("sent");
    assert_eq!(renderer.restack(host, WindowRef(2)), None, "it waits");
    renderer.retire(host).expect("sent");
    let report = Report::Restacked {
        request: out,
        host,
        stack: Stack::Behind,
    };
    let answer = renderer
        .settle(Event::report(&inbox, report))
        .expect("our own report");
    assert_eq!(
        (
            answer.restacked,
            renderer.restack(host, WindowRef(3)),
            queued(&inbox)
        ),
        (None, None, vec!["restack", "retire"])
    );
}

#[test]
fn an_open_and_a_restack_print_no_window_value() {
    let value = 0x5EED_0000_C0DE_u64;
    let open = Open {
        behind: Some(WindowRef(value)),
        lease: None,
    };
    let restack = Control::Restack {
        request: RequestId::next(),
        host: HostId::next(),
        to: open,
    };
    let printed = [
        format!("{open:?}"),
        format!("{open:#?}"),
        format!("{restack:?}"),
        format!("{restack:#?}"),
    ];
    for text in &printed {
        for marker in [
            value.to_string(),
            format!("{value:x}"),
            format!("{value:X}"),
        ] {
            assert!(
                !text.contains(&marker) && !contains(text.as_bytes(), marker.as_bytes()),
                "{text}"
            );
        }
    }
    assert_eq!(printed[0], "Open { anchored: true, lease: None }");
}
