use std::cell::Cell;
use std::future::{pending, ready};
use std::task::{Context, Poll, Waker};

use kumochi_shell_core::platform::presence::WindowError;
use kumochi_shell_core::platform::presence::focus::Foreground;
use kumochi_shell_core::presence::exclusion::machine::Slot;
use kumochi_shell_core::presence::geometry::Position;
use kumochi_shell_core::presence::surface::{Outcome, SurfaceId};
use windows::Win32::Foundation::HWND;

use super::super::binding::tests::{Window, panel_under};
use super::super::dock::tests::inside;
use super::menu::{Handoff, Menu};
use super::serving::{Claim, SERVING, Serving, location};
use super::*;

/// A top-level window of the test's thread, 0x0 and shown without activation, as the pin
/// shows the panel.
fn shown() -> Window {
    let window = Window::top_level();
    shape::make_passive(window.0);
    presence::place(window.0, [0, 0, 0, 0]).expect("shown");
    window
}

/// An activation that counts its calls and takes nothing.
fn counted(tries: &Cell<u32>) -> impl Fn(HWND) -> Result<Option<Foreground>, WindowError> {
    move |_| {
        tries.set(tries.get() + 1);
        Ok(None)
    }
}

/// Serves `opening`; the tests have no dock to measure.
fn serve(opening: u64) {
    let frame = frame(opening, Position::Center);
    assert!(matches!(frame, Some(Err(WindowError::NotWin32))), "no dock");
}

fn hidden<const RESTORE: bool>(opening: u64) -> Option<bool> {
    hide(TypingAsk::Hide {
        opening,
        restore: RESTORE,
    })
}

#[test]
fn a_window_ref_without_a_show_refuses_once_and_does_not_revive() {
    let (send, reports) = async_channel::unbounded();
    let panel = Panel::new(send, Owner::detached());
    let now = Instant::now();
    let (arrival, stopped) = panel.begin(1, now);
    panel.window_life.set(Some(1));
    // The framework's app-root ref has no platform window and ignores close requests.
    panel
        .window
        .replace(Some(nsh_core::element::desktop::main_window()));
    let mut cx = Context::from_waker(Waker::noop());
    assert_eq!(
        pin!(panel.await_arrival(1, stopped, ready(()))).poll(&mut cx),
        Poll::Ready(())
    );
    assert!(matches!(
        reports.try_recv(),
        Ok(NativeEvent::Typing(TypingEvent::Refused(1)))
    ));
    assert!(panel.window.borrow().is_none() && panel.window_life.get().is_none());
    assert!(
        !arrival.live(now),
        "even a native call already queued is fenced"
    );
    let (next, cancelled) = panel.begin(2, now);
    panel.open(1, None);
    panel.finish(1, TypingEvent::Activated(1), now);
    assert!(reports.is_empty() && next.live(now));
    panel.finish(2, TypingEvent::Activated(2), now);
    assert!(matches!(
        reports.try_recv(),
        Ok(NativeEvent::Typing(TypingEvent::Activated(2)))
    ));
    assert_eq!(
        pin!(panel.await_arrival(2, cancelled, pending())).poll(&mut cx),
        Poll::Ready(())
    );
    assert!(reports.is_empty(), "activation cancelled the timeout");
    let (late, _stopped) = panel.begin(3, now);
    panel.finish(3, TypingEvent::Activated(3), late.due);
    assert!(matches!(
        reports.try_recv(),
        Ok(NativeEvent::Typing(TypingEvent::Refused(3)))
    ));
}

#[test]
fn hiding_or_refusing_a_reopen_keeps_the_mounted_field_and_fences_late_focus() {
    for refused_first in [false, true] {
        let (send, reports) = async_channel::unbounded();
        let panel = Panel::new(send, Owner::detached());
        let now = Instant::now();
        panel.window_life.set(Some(1));
        panel
            .window
            .replace(Some(nsh_core::element::desktop::main_window()));

        let (opening, _stopped) = panel.begin(2, now);
        assert!(opening.live(now));
        if refused_first {
            panel.finish(2, TypingEvent::Refused(2), now);
            assert!(matches!(
                reports.try_recv(),
                Ok(NativeEvent::Typing(TypingEvent::Refused(2)))
            ));
        }
        assert!(
            panel
                .end_opening(TypingAsk::Hide {
                    opening: 2,
                    restore: false
                })
                .is_some()
        );
        assert!(
            !opening.live(now),
            "the pending native activation is fenced"
        );

        let (reopened, _reopened_stopped) = panel.begin(3, now);
        panel.finish(2, TypingEvent::Activated(2), now);
        assert!(
            reports.is_empty(),
            "the old activation never focuses the field"
        );
        assert!(reopened.live(now));
        assert_eq!(
            panel.window_life.get(),
            Some(1),
            "draft survives; refused_first={refused_first}"
        );
        assert!(panel.window.borrow().is_some());
    }
}

/// The dock's confirmed geometry for `opening` on a work area at `scale`.
fn panel_at(opening: u64, area: [i32; 4], scale: f32) -> DockGeometry {
    DockGeometry {
        panel: Some(opening),
        ..DockGeometry::new(Position::TopCenter, area, scale, None).expect("the area fits a dock")
    }
}

#[test]
fn a_display_change_keeps_an_unfinished_arrival_until_its_placement_is_lost() {
    for (stage, name) in [
        (Admission::Placing, "placing"),
        (Admission::Shaping, "shaping"),
        (Admission::Acquiring, "acquiring"),
    ] {
        let (send, reports) = async_channel::unbounded();
        let panel = Panel::new(send, Owner::detached());
        let now = Instant::now();
        let (arrival, _stopped) = panel.begin(1, now);
        panel.window_life.set(Some(1));
        panel
            .window
            .replace(Some(nsh_core::element::desktop::main_window()));
        let first = panel_at(1, [0, 0, 1920, 1040], 1.0);
        panel.fit(|f| f.open(first.into()));
        panel.admission.set(stage);

        let moved = panel_at(1, [0, 0, 2560, 1400], 1.5);
        panel.placed(Some(moved));
        assert!(
            reports.is_empty(),
            "a valid replacement is not a refusal while {name}"
        );
        assert!(
            panel
                .arriving
                .borrow()
                .as_ref()
                .is_some_and(|a| a.opening == 1 && a.due == arrival.due && a.live(now)),
            "the same opening keeps its deadline"
        );
        assert!(panel.fit.get().wanted() == Some(moved.into()));
        assert!(panel.admission.get() == stage, "no step is repeated");

        panel.placed(None);
        assert!(matches!(
            reports.try_recv(),
            Ok(NativeEvent::Typing(TypingEvent::Refused(1)))
        ));
        assert!(panel.arriving.borrow().is_none() && !arrival.live(now));
        panel.placed(Some(first));
        assert!(reports.is_empty(), "a refusal stays refused");
        assert!(panel.fit.get().wanted() == Some(moved.into()));
    }
}

#[test]
fn tray_departure_rechecks_the_confirmed_panel_not_just_the_process() {
    let (window, proxy, unrelated) = (shown(), shown(), shown());
    let _marker = panel_under(window.0);
    let at = |front, menu| location(window.0, front, Some(proxy.0), menu);
    assert_eq!(
        at(window.0, Menu::Closed),
        Location::Panel,
        "focus restored"
    );
    assert_eq!(at(proxy.0, Menu::Open), Location::Transient, "tray menu");
    assert_eq!(
        at(window.0, Menu::Open),
        Location::Transient,
        "keep observing until the panel-owned menu closes"
    );
    assert_eq!(
        at(unrelated.0, Menu::Open),
        Location::Elsewhere(unrelated.0.0.addr()),
        "leaving through an unrelated foreground is still a departure"
    );
    assert_eq!(
        at(proxy.0, Menu::Closed),
        Location::Elsewhere(proxy.0.0.addr()),
        "menu gone"
    );
    assert_eq!(
        at(unrelated.0, Menu::Closed),
        Location::Elsewhere(unrelated.0.0.addr()),
        "same PID alone isn't ownership"
    );
    assert_eq!(
        at(HWND::default(), Menu::Closed),
        Location::Unknown,
        "null is not a departure"
    );
    presence::hide(window.0).expect("hidden");
    assert_eq!(
        at(window.0, Menu::Closed),
        Location::Elsewhere(0),
        "an invisible field isn't active"
    );
    serve(1);
    assert_eq!(departure(2), None, "another opening");
    assert_eq!(hidden::<false>(1), Some(true));
    assert_eq!(departure(1), None, "retired");
}

#[test]
fn tray_menu_joins_the_secondary_press_but_not_an_unrelated_taskbar_visit() {
    let before = Instant::now();
    let until = before + Duration::from_nanos(1);
    let pressed = Menu::Pressed(until);
    assert!(
        pressed.keeps_taskbar(before, || false),
        "release-to-menu handoff"
    );
    assert!(
        !pressed.keeps_taskbar(until, || false),
        "an abandoned gesture expires"
    );
    assert!(
        pressed.keeps_taskbar(until, || true),
        "still physically held on this icon"
    );
    assert!(
        Menu::Closed.keeps_taskbar(until, || true),
        "Explorer took foreground before notifying the owner"
    );
    assert!(
        Menu::Open.keeps_taskbar(until, || false),
        "tracking the menu"
    );
    assert!(
        !Menu::Closed.keeps_taskbar(until, || false),
        "menu ended; the taskbar is not generally ours"
    );
}

#[test]
fn tray_menu_uses_the_proxy_after_an_app_switch_even_before_chat_settles() {
    let panel = HWND(std::ptr::without_provenance_mut(1));
    let taskbar = HWND(std::ptr::without_provenance_mut(2));
    let other = HWND(std::ptr::without_provenance_mut(3));
    let is_tray = |w| w == taskbar;
    let mut active = Serving {
        claim: Claim::FieldConfirmed,
        active_window: Some(panel),
        ..Default::default()
    };
    active.observe(panel, 1);
    active.observe(taskbar, 2);
    assert!(active.owns_menu(panel, panel, is_tray));
    assert!(
        active.owns_menu(panel, taskbar, is_tray),
        "the explicit icon menu belongs to Chat"
    );
    assert!(
        !active.owns_menu(panel, other, is_tray),
        "only the normal proxy menu may borrow the new foreground"
    );
    assert!(
        !active.owns_menu(other, taskbar, is_tray),
        "a replaced HWND has no claim"
    );
    assert!(
        !Serving {
            claim: Claim::Tried,
            ..active
        }
        .owns_menu(panel, taskbar, is_tray),
        "no field confirmation yet"
    );
}

#[test]
fn tray_menu_continuity_is_lost_when_an_app_intervenes_before_explorer() {
    let panel = HWND(std::ptr::without_provenance_mut(1));
    let app = HWND(std::ptr::without_provenance_mut(2));
    let explorer = HWND(std::ptr::without_provenance_mut(3));
    let is_tray = |w| w == explorer;
    let mut serving = Serving {
        opening: 7,
        claim: Claim::FieldConfirmed,
        active_window: Some(panel),
        handoff: Handoff::new(30),
        ..Default::default()
    };
    assert!(serving.owns_menu(panel, panel, is_tray));
    serving.observe(panel, 29);
    serving.observe(explorer, 30);
    assert!(
        !serving.owns_menu(panel, explorer, is_tray),
        "queued events from an earlier opening are not evidence"
    );
    serving.observe(panel, 31);
    serving.observe(app, 32);
    assert!(!serving.owns_menu(panel, app, is_tray));
    serving.observe(explorer, 32);
    assert!(
        !serving.owns_menu(panel, explorer, is_tray),
        "Chat → app → Explorer is not a direct transfer from Chat, even before the two departure samples"
    );
    serving.observe(panel, 34);
    serving.observe(HWND::default(), 35);
    serving.observe(explorer, 36);
    assert!(
        !serving.owns_menu(panel, explorer, is_tray),
        "unknown breaks continuity too"
    );
    serving.observe(panel, 37);
    assert!(
        !serving.owns_menu(panel, explorer, is_tray),
        "a live taskbar sample alone cannot supply the missing event"
    );
    serving.observe(explorer, 38);
    assert!(
        serving.owns_menu(panel, explorer, is_tray),
        "the next witnessed direct handoff qualifies"
    );
}

#[test]
fn tray_menu_ignores_terminal_picks_from_a_retired_opening_or_icon() {
    use kumochi_shell_core::platform::presence::TrayPick;
    let panel = HWND(std::ptr::without_provenance_mut(1));
    let opened = Serving {
        opening: 8,
        active_window: Some(panel),
        claim: Claim::FieldConfirmed,
        menu: Menu::Open,
        ..Default::default()
    };
    let finish = |ticket, live: bool| {
        menu::finish_menu(ticket, panel, live.then_some(Ok(Some(TrayPick::Quit))))
            .expect("a menu pick")
    };
    SERVING.set(Some(opened));
    assert_eq!(
        finish(7, true),
        None,
        "the same HWND now serves a different opening"
    );
    assert_eq!(
        finish(8, true),
        Some(TrayPick::Quit),
        "its current menu was not disturbed"
    );
    assert_eq!(finish(8, true), None, "once only");
    SERVING.set(Some(opened));
    assert_eq!(
        finish(8, false),
        None,
        "the icon or panel retired inside the nested loop"
    );
    assert_eq!(finish(8, true), None, "a stale answer stays dropped");
    SERVING.set(None);
    assert_eq!(finish(8, true), None, "quit retired the opening");
}

#[test]
fn a_discarded_fields_late_edit_cannot_overwrite_the_root_draft() {
    let (send, _) = async_channel::unbounded();
    let panel = Panel::new(send, Owner::detached());
    panel.opening.set(Some(1));
    panel.window_life.set(Some(1));
    panel.edited(1, "draft");
    panel.discard();
    panel.edited(1, "retired");
    panel.window_life.set(Some(2));
    panel.edited(1, "stale");
    assert_eq!(*panel.draft.borrow(), "draft");
    panel.edited(2, "");
    assert!(
        panel.draft.borrow().is_empty(),
        "clearing the draft is also an edit"
    );
}

#[test]
fn an_opening_activates_once() {
    let window = shown();
    let _marker = panel_under(window.0);
    let tries = Cell::new(0);
    serve(1);
    let activated = Some(TypingEvent::Activated(1));
    assert_eq!(show(1, counted(&tries), || window.0), activated);
    let again = show(1, counted(&tries), || window.0);
    assert_eq!(again, Some(TypingEvent::Shown(1)), "once");
    assert_eq!(tries.get(), 1);
}

#[test]
fn foreground_transaction_refuses_a_mouse_active_window_before_sampling_the_front() {
    let window = Window::top_level();
    presence::place(window.0, [0, 0, 0, 0]).expect("shown");
    let _marker = panel_under(window.0);
    serve(1);
    let tries = Cell::new(0);
    assert_eq!(
        show(1, counted(&tries), || window.0),
        Some(TypingEvent::Refused(1))
    );
    assert_eq!(
        tries.get(),
        0,
        "a click could already have replaced the foreground"
    );
}

#[test]
fn foreground_transaction_keeps_the_acquired_window_until_field_rollback() {
    for (stage, late) in [
        (Admission::Acquiring, false),
        (Admission::Focusing, false),
        (Admission::Confirming, true),
    ] {
        let (send, reports) = async_channel::unbounded();
        let panel = Panel::new(send, Owner::detached());
        let now = Instant::now();
        let (arrival, _stopped) = panel.begin(7, now);
        panel.window_life.set(Some(7));
        panel
            .window
            .replace(Some(nsh_core::element::desktop::main_window()));
        panel.admission.set(stage);
        if late {
            panel.finish(7, TypingEvent::Activated(7), arrival.due);
        } else {
            panel.finish(7, TypingEvent::Refused(7), now);
        }
        assert!(matches!(
            reports.try_recv(),
            Ok(NativeEvent::Typing(TypingEvent::Refused(7)))
        ));
        assert_eq!(
            panel.window_life.get(),
            Some(7),
            "the acquired HWND must survive until rollback"
        );
        panel.finish(7, TypingEvent::Activated(7), now);
        assert!(
            reports.is_empty(),
            "a late callback cannot complete a refused opening"
        );
        assert_eq!(
            panel.end_opening(TypingAsk::Hide {
                opening: 7,
                restore: false
            }),
            Some(TypingAsk::Hide {
                opening: 7,
                restore: true
            })
        );
        assert_eq!(
            panel.end_opening(TypingAsk::Hide {
                opening: 7,
                restore: true
            }),
            None,
            "the failed opening retires only once"
        );
        assert_eq!(
            panel.window_life.get(),
            Some(7),
            "hide must not discard before its native restore turn"
        );
    }
}

#[test]
fn foreground_transaction_confirmed_and_cancelled_openings_respect_the_dismissal_origin() {
    for (restore, confirmed, expected_restore) in [
        (false, true, false),
        (true, true, true),
        (false, false, true),
    ] {
        let (send, reports) = async_channel::unbounded();
        let panel = Panel::new(send, Owner::detached());
        let now = Instant::now();
        let (_arrival, _stopped) = panel.begin(2, now);
        panel.admission.set(Admission::Confirming);
        if confirmed {
            panel.finish(2, TypingEvent::Activated(2), now);
            assert!(matches!(
                reports.try_recv(),
                Ok(NativeEvent::Typing(TypingEvent::Activated(2)))
            ));
        }
        assert_eq!(
            panel.end_opening(TypingAsk::Hide {
                opening: 1,
                restore: !restore
            }),
            None,
            "a stale close does not change ownership"
        );
        assert_eq!(
            panel.end_opening(TypingAsk::Hide {
                opening: 2,
                restore
            }),
            Some(TypingAsk::Hide {
                opening: 2,
                restore: expected_restore
            })
        );
        panel.finish(2, TypingEvent::Activated(2), now);
        assert!(reports.is_empty(), "a late receipt cannot reactivate");
    }
}

#[test]
fn foreground_transaction_returns_only_from_the_verified_panel_that_still_owns_focus() {
    // These handles are identity tokens only; no OS call ever receives them.
    let panel = HWND(std::ptr::without_provenance_mut(1));
    let other = HWND(std::ptr::without_provenance_mut(2));
    let held = Serving {
        active_window: Some(panel),
        ..Default::default()
    };
    assert_eq!(held.return_owner(Some(panel), panel), Some(panel));
    assert_eq!(
        held.return_owner(Some(panel), other),
        None,
        "the user switched away"
    );
    assert_eq!(
        held.return_owner(Some(other), other),
        None,
        "a replacement marker is not the acquired window"
    );
    assert_eq!(
        held.return_owner(None, panel),
        None,
        "a discarded window no longer proves ownership"
    );
    assert_eq!(
        Serving::default().return_owner(Some(panel), panel),
        None,
        "the panel never acquired focus"
    );
}

#[test]
fn foreground_transaction_a_reopen_waits_for_the_deferred_native_retirement() {
    let active = HWND(std::ptr::without_provenance_mut(1));
    SERVING.set(Some(Serving {
        opening: 1,
        claim: Claim::Tried,
        active_window: Some(active),
        ..Default::default()
    }));
    let surface = SurfaceId {
        slot: Slot::Dock,
        life: 1,
    };
    assert_eq!(
        inside(surface, HWND::default(), Outcome::Done, || assert_eq!(
            hidden::<true>(1),
            None
        )),
        Outcome::Done
    );
    assert!(
        frame(2, Position::Center).is_none(),
        "the next frame cannot replace the unretired claim"
    );
    assert_eq!(
        hidden::<true>(1),
        Some(true),
        "rollback still owns the first ticket"
    );
    serve(2);
    assert_eq!(hidden::<false>(2), Some(true));
}

#[test]
fn an_activation_that_asks_again_inside_it_is_not_repeated() {
    let window = shown();
    let _marker = panel_under(window.0);
    let tries = Cell::new(0);
    let inner = Cell::new(None);
    serve(1);
    let reentered = |hwnd| {
        assert_eq!(
            hidden::<true>(1),
            None,
            "retirement waits for the saved foreground"
        );
        assert!(
            frame(2, Position::Center).is_none(),
            "a superseding ticket cannot erase an in-flight claim"
        );
        inner.set(show(1, counted(&tries), || window.0));
        counted(&tries)(hwnd)
    };
    let activated = Some(TypingEvent::Activated(1));
    assert_eq!(show(1, reentered, || window.0), activated);
    assert_eq!(inner.get(), Some(TypingEvent::Shown(1)), "latched before");
    assert_eq!(tries.get(), 1);
}

#[test]
fn the_field_is_offered_only_once_the_panel_is_read_back_in_front() {
    let window = shown();
    let _marker = panel_under(window.0);
    serve(1);
    let refused = show(1, |_| Ok(None), HWND::default);
    assert_eq!(refused, Some(TypingEvent::Refused(1)), "not in front");
    serve(2);
    let refused = show(2, |_| Err(WindowError::Activate), || window.0);
    assert_eq!(refused, Some(TypingEvent::Refused(2)), "kept out");
    serve(3);
    let activated = show(3, |_| Ok(None), || window.0);
    assert_eq!(activated, Some(TypingEvent::Activated(3)));
}

#[test]
fn an_unidentified_or_hidden_panel_is_refused() {
    let window = Window::top_level();
    let tries = Cell::new(0);
    serve(1);
    let refused = show(1, counted(&tries), || window.0);
    assert_eq!(refused, Some(TypingEvent::Refused(1)), "no marker");
    let _marker = panel_under(window.0);
    serve(2);
    let refused = show(2, counted(&tries), || window.0);
    assert_eq!(refused, Some(TypingEvent::Refused(2)), "not shown");
    assert_eq!(tries.get(), 0, "never activated");
}

#[test]
fn an_older_openings_asks_do_nothing() {
    let window = shown();
    let _marker = panel_under(window.0);
    let tries = Cell::new(0);
    serve(1);
    serve(2);
    let stale = show(1, counted(&tries), || window.0);
    assert_eq!(stale, Some(TypingEvent::Shown(1)));
    assert_eq!(hidden::<true>(1), Some(false));
    assert_eq!(tries.get(), 0, "never activated for the older one");
    let activated = Some(TypingEvent::Activated(2));
    assert_eq!(show(2, counted(&tries), || window.0), activated);
    assert_eq!(hidden::<false>(2), Some(true));
    assert_eq!(hidden::<false>(2), Some(false), "served once");
}

#[test]
fn a_typing_ask_inside_a_dock_turn_waits_for_it() {
    let window = shown();
    let _marker = panel_under(window.0);
    let dock = Window::top_level();
    let surface = SurfaceId {
        slot: Slot::Dock,
        life: 1,
    };
    let turn = inside(surface, dock.0, Outcome::Done, || {
        assert!(frame(1, Position::Center).is_none());
        assert_eq!(show(1, |_| Ok(None), || window.0), None);
        assert_eq!(hidden::<false>(1), None);
    });
    assert_eq!(turn, Outcome::Done);
    serve(1);
    let activated = show(1, |_| Ok(None), || window.0);
    assert_eq!(activated, Some(TypingEvent::Activated(1)));
    assert_eq!(hidden::<false>(1), Some(true));
}
