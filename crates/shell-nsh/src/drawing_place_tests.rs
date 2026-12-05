//! Placement: the dock's settled geometry gives the drawings their stage, in its scale's units, and
//! a frame goes out only while the open host shows at that scale.

use kumochi_protocol::message::SceneDescriptorV1;
use kumochi_render::HostEnd;
use kumochi_scene::geom::{Rect, Vec2};
use kumochi_shell_core::presence::geometry::Position;

use super::*;
use crate::platform::shell::DockGeometry;

/// A 2560 by 1400 work area at the screen's origin.
const AREA: [i32; 4] = [0, 0, 2560, 1400];

const fn stage(x: f32, y: f32, width: f32, height: f32) -> Rect {
    Rect {
        origin: Vec2::new(x, y),
        size: Vec2::new(width, height),
    }
}

/// Above a bottom-centre dock at scale 1, inside the 32-pixel clearance: Kumo's square tops the
/// footprint at 1,214 (card at 1,278, less 64), so the band is 1,214 high.
const ABOVE: Rect = stage(32.0, 32.0, 2496.0, 1150.0);

/// The same with the docked panel open: its 600-pixel rectangle tops the footprint at 776.
const ABOVE_PANEL: Rect = stage(32.0, 32.0, 2496.0, 712.0);

fn dock(position: Position, scale: f32) -> DockGeometry {
    DockGeometry::new(position, AREA, scale, None).expect("the area fits a dock")
}

/// A bottom-centre dock whose overlay draws an open panel's glass.
fn with_panel() -> DockGeometry {
    DockGeometry {
        panel: Some(1),
        ..dock(Position::BottomCenter, 1.0)
    }
}

impl Rig {
    /// Opens the host at `scale`, settles its receipt and confirms its show.
    fn show_at(&mut self, scale: f32) {
        self.drawings.open();
        let [(host, request)] = opens(&self.stage().controls())[..] else {
            panic!("one open is sent");
        };
        let opened = self.stage().opened_at(host, request, scale);
        self.driver().stage(opened);
    }

    /// A's first step, a rectangle with no entrance so each change is one frame, committed and
    /// prepared, then settled.
    fn commit(&mut self) {
        let still = step(
            r#"{"step":{"id":"a","put":[{"shape":{"id":"a","kind":"rect","box":[0,0,10,10],"enter":"none"}}]}}"#,
        );
        self.frame(1, begin(A), 10);
        self.frame(1, commit_frame(A, 0, still), 20);
        self.work();
        self.driver().settle();
    }

    fn docked(&mut self, g: DockGeometry) {
        self.driver().docked(g);
        self.driver().settle();
    }
}

#[test]
fn a_settled_dock_gives_drawings_the_free_stage_above_it_clear_of_kumo() {
    let mut rig = Rig::new();
    rig.docked(dock(Position::BottomCenter, 1.0));
    assert_eq!(rig.drawings.stage(), Some(ABOVE));
}

#[test]
fn a_scale_change_places_in_the_new_units_and_paints_only_while_the_host_agrees() {
    let mut rig = Rig::new();
    rig.docked(dock(Position::BottomCenter, 1.0));
    rig.show();
    rig.commit();
    let painted = rig.answer(Outcome::Presented);
    rig.docked(dock(Position::BottomCenter, 1.5));
    let moved = rig.drawings.stage().expect("a stage");
    rig.clear();
    let withheld = rig.answer(Outcome::Presented);
    rig.docked(dock(Position::BottomCenter, 1.0));
    let agreed = rig.answer(Outcome::Presented);
    // At 1.5 the work area is 1,706.67 by 933.33 logical pixels and Kumo's 96-pixel square tops
    // the footprint at 1,121 physical (card at 1,217), so 747.33 logical.
    let expected = stage(32.0, 32.0, 2560.0 / 1.5 - 64.0, 1121.0 / 1.5 - 64.0);
    let close = |a: f32, b: f32| (a - b).abs() < 1e-3;
    assert!(
        close(moved.origin.x, expected.origin.x)
            && close(moved.origin.y, expected.origin.y)
            && close(moved.size.x, expected.size.x)
            && close(moved.size.y, expected.size.y),
        "{moved:?} against {expected:?}"
    );
    assert_eq!((painted, withheld, agreed), (1, 0, 1));
}

#[test]
fn a_display_change_fences_the_old_receipt_and_the_reopened_host_counts_once() {
    let mut rig = Rig::new();
    rig.docked(dock(Position::BottomCenter, 1.0));
    rig.show();
    rig.commit();
    rig.docked(dock(Position::BottomCenter, 1.5));
    let cleared = rig.clear();
    let late = rig.answer(Outcome::Presented);
    let before = rig.heard();
    let host = rig.drawings.host.tracked().expect("the host is open");
    let ended = rig.stage().report(Report::Ended {
        host,
        why: HostEnd::Display,
    });
    rig.driver().stage(ended);
    rig.driver().settle();
    let [request] = retires(&rig.stage().controls())[..] else {
        panic!("the ended host is retired");
    };
    let retired = rig.stage().report(Report::Retired {
        request,
        host,
        gone: true,
    });
    rig.driver().stage(retired);
    rig.driver().settle();
    let [(host, request)] = opens(&rig.stage().controls())[..] else {
        panic!("one host reopens");
    };
    let opened = rig.stage().opened_at(host, request, 1.5);
    rig.driver().stage(opened);
    rig.driver().settle();
    let painted = rig.answer(Outcome::Presented);
    let shown_only = |heard: Vec<ControlToBrain>| -> Vec<_> {
        let shown = |control: &ControlToBrain| matches!(control, ControlToBrain::StepShown { .. });
        heard.into_iter().filter(shown).collect()
    };
    assert_eq!(
        (
            cleared,
            late,
            shown_only(before),
            painted,
            shown_only(rig.heard())
        ),
        (1, 1, vec![], 1, vec![shown(A, 0)])
    );
}

#[test]
fn a_mismatch_past_its_wait_refuses_the_drawing_and_agreement_brings_nothing_back() {
    let mut rig = Rig::new();
    rig.docked(dock(Position::BottomCenter, 1.0));
    let started = Instant::now();
    rig.show_at(1.5);
    rig.commit();
    rig.clear();
    let asked = Instant::now();
    let wait = rig.driver().settle().expect("the scale wait is armed");
    let early_by = Duration::from_millis(1);
    let before = wait
        .checked_sub(early_by)
        .expect("the wait is two seconds out");
    rig.driver().due(before);
    rig.driver().settle();
    let early = failures(&rig.heard());
    rig.driver().due(wait);
    rig.driver().settle();
    let refused = failures(&rig.heard());
    rig.docked(dock(Position::BottomCenter, 1.5));
    let painted = rig.answer(Outcome::Presented);
    assert!(
        started + SCALE_WAIT <= wait && wait <= asked + SCALE_WAIT,
        "{wait:?} between {started:?} and {asked:?}"
    );
    assert_eq!(
        (early, refused, painted, failures(&rig.heard())),
        (0, 1, 0, 0)
    );
}

#[test]
fn a_host_lost_unproved_while_the_scales_disagree_keeps_no_scale_wait() {
    let mut rig = Rig::new();
    rig.docked(dock(Position::BottomCenter, 1.0));
    rig.show_at(1.5);
    rig.commit();
    rig.clear();
    let armed = rig.drawings.mismatch.is_some();
    let host = rig.drawings.host.tracked().expect("the host is open");
    let stopped = rig.stage().report(Report::Stopped {
        host: Some(host),
        gone: false,
    });
    rig.driver().stage(stopped);
    let deadline = rig.driver().settle();
    assert_eq!(
        (
            armed,
            failures(&rig.heard()),
            rig.drawings.host.tracked(),
            deadline,
        ),
        (true, 1, Some(host), None)
    );
}

#[test]
fn a_host_at_another_scale_paints_once_the_dock_settles_at_its_scale() {
    let mut rig = Rig::new();
    rig.docked(dock(Position::BottomCenter, 1.0));
    rig.show_at(1.5);
    rig.commit();
    rig.clear();
    let withheld = rig.answer(Outcome::Presented);
    rig.docked(dock(Position::BottomCenter, 1.5));
    let agreed = rig.answer(Outcome::Presented);
    assert_eq!((withheld, agreed), (0, 1));
}

#[test]
fn a_stage_change_at_the_same_scale_draws_the_drawing_again() {
    let mut rig = Rig::new();
    rig.docked(dock(Position::BottomCenter, 1.0));
    rig.show();
    rig.commit();
    let painted = rig.answer(Outcome::Presented);
    rig.docked(with_panel());
    let moved = rig.answer(Outcome::Presented);
    assert_eq!(
        (painted, rig.drawings.stage(), moved),
        (1, Some(ABOVE_PANEL), 1)
    );
}

#[test]
fn a_drag_preview_leaves_the_stage_where_it_was() {
    let mut rig = Rig::new();
    rig.docked(dock(Position::BottomCenter, 1.0));
    rig.docked(DockGeometry {
        preview: Some(Position::TopCenter),
        ..dock(Position::TopCenter, 1.0)
    });
    assert_eq!(rig.drawings.stage(), Some(ABOVE));
}

#[test]
fn an_open_panel_pushes_the_stage_and_closing_it_keeps_only_a_shown_drawing() {
    let mut empty = Rig::new();
    empty.docked(with_panel());
    let pushed = empty.drawings.stage();
    empty.docked(dock(Position::BottomCenter, 1.0));
    let freed = empty.drawings.stage();
    let mut held = Rig::new();
    held.docked(with_panel());
    held.commit();
    held.docked(dock(Position::BottomCenter, 1.0));
    assert_eq!(
        (pushed, freed, held.drawings.stage()),
        (Some(ABOVE_PANEL), Some(ABOVE), Some(ABOVE_PANEL))
    );
}

/// A drawing shown while the panel was open, kept on that stage once it closed.
fn kept() -> Rig {
    let mut rig = Rig::new();
    rig.docked(with_panel());
    rig.commit();
    rig.docked(dock(Position::BottomCenter, 1.0));
    assert_eq!(
        rig.drawings.stage(),
        Some(ABOVE_PANEL),
        "the shown drawing keeps its stage"
    );
    rig
}

#[test]
fn a_drawing_recovered_on_a_new_session_takes_the_best_stage() {
    let mut rig = kept();
    rig.session = Some(Session::detached(2, Incarnation(2)));
    rig.driver().connected();
    let descriptor = SceneDescriptorV1::new(A, 1, 1, 1).expect("one recovered scene");
    let scenes = Bounded::new(vec![descriptor]).expect("one descriptor");
    rig.driver().described(2, &scenes);
    assert!(
        rig.drawings.presenter.holds_scenes(),
        "the scene is recovering"
    );
    rig.frame(2, begin(B), 10);
    assert_eq!(rig.drawings.stage(), Some(ABOVE));
}

#[test]
fn a_new_scene_after_a_removal_takes_the_best_stage_and_a_stale_frame_places_nothing() {
    let mut rig = kept();
    rig.frame(1, DataToShell::ScenesRemoved { scenes: vec![A] }, 10);
    assert!(!rig.drawings.presenter.holds_scenes(), "A is gone");
    rig.frame(0, begin(B), 10);
    let stale = rig.drawings.stage();
    rig.frame(1, begin(B), 10);
    assert_eq!(
        (stale, rig.drawings.stage()),
        (Some(ABOVE_PANEL), Some(ABOVE))
    );
}

#[cfg(windows)]
#[test]
fn the_started_owner_prepares_a_labelled_step_on_its_own_threads() {
    kumochi_scene::deferred::start().expect("the dropper starts");
    let (answered, answers) = std::sync::mpsc::channel();
    let (mut drawings, _events) = Drawings::start(move |done| {
        answered.send(done).ok();
    })
    .expect("the preparation threads start");
    let mut link = LinkHandle::detached();
    let heard = link.record_controls();
    let mut session = Some(Session::detached(1, Incarnation(1)));
    let prefs = Settings::default();
    let mut driver = Driver {
        link: &link,
        session: &mut session,
        prefs: &prefs,
        drawings: &mut drawings,
    };
    driver.connected();
    driver.described(1, &Bounded::default());
    driver.scene(1, Deferred::new(begin(A), 0), 10);
    let labelled = r#"{"step":{"id":"s","put":[{"shape":{"id":"a","kind":"rect","box":[0,0,120,40],"label":"Hello"}}]}}"#;
    driver.scene(1, Deferred::new(commit_frame(A, 0, step(labelled)), 0), 20);
    while let Ok(done) = answers.recv_timeout(Duration::from_secs(5)) {
        driver.prepared(done);
        if driver.drawings.sample.is_some_and(|sample| sample.visible) {
            break;
        }
    }
    let failed = std::iter::from_fn(|| heard.try_recv().ok())
        .filter(failure)
        .count();
    assert_eq!(
        (drawings.sample.map(|sample| sample.visible), failed),
        (Some(true), 0)
    );
}
