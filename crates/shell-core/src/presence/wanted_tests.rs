use std::time::{Duration, Instant};

use super::Ending::{Dropped, Failed, Spoken};
use super::PeekEvent::{BarTapped, HoverEntered, HoverLeft, TurnBegan, TurnEnded};
use super::{
    Ask, Asker, Effect, Event, Front, Generation, Live, Opening, PanelReport, PeekHolders, Primary,
    Surface, Surfaces, Tab, Visibility, Wanted, WindowReport,
};
use crate::presence::geometry::peek::{Click, Hit, Press};

const OPEN: Option<Visibility> = Some(Visibility::Open);
const REST: Option<Visibility> = Some(Visibility::Rest);
const O1: Opening = Opening(1);
const O2: Opening = Opening(2);
const G1: Generation = Generation(1);

fn peek(event: super::PeekEvent) -> Event {
    Event::Peek(event)
}

fn panel(opening: Opening, report: PanelReport) -> Event {
    Event::Panel(opening, report)
}

fn window(generation: Generation, report: WindowReport) -> Event {
    Event::Window(generation, report)
}

fn ask_panel(opening: Opening, from: Asker) -> Effect {
    Effect::AskPanel {
        opening,
        ask: Ask {
            tab: Tab::Chat,
            from,
        },
    }
}

/// A hide that gives the foreground back to no one.
fn hide(opening: Opening) -> Effect {
    Effect::HidePanel {
        opening,
        restore: false,
    }
}

fn show_window(tab: Tab) -> Effect {
    Effect::ShowWindow {
        generation: G1,
        tab,
    }
}

/// A fake clock: each row is (milliseconds after the start, event, native request, wake in
/// milliseconds, the peek wanted after it).
type Row = (u64, Event, Option<Effect>, Option<u64>, Option<Visibility>);

struct Run {
    surfaces: Surfaces,
    start: Instant,
}

impl Run {
    fn new() -> Self {
        Self {
            surfaces: Surfaces::default(),
            start: Instant::now(),
        }
    }

    fn at(&self, ms: u64) -> Instant {
        self.start + Duration::from_millis(ms)
    }

    fn play(&mut self, rows: &[Row]) {
        for (index, &(ms, event, native, wake, peek)) in rows.iter().enumerate() {
            let got = self.surfaces.step(self.at(ms), event);
            let expected = [native, None, wake.map(|ms| Effect::Wake(self.at(ms)))];
            assert_eq!(got, expected, "row {index}: {event:?} at {ms} ms");
            assert_eq!(
                self.surfaces.wanted().peek,
                peek,
                "row {index}: peek after {event:?} at {ms} ms"
            );
        }
    }

    fn surface(&self) -> Surface {
        self.surfaces.wanted().surface
    }

    fn live(&self) -> Live {
        self.surfaces.wanted().live
    }

    /// A panel asked by a double tap at 0, shown and activated.
    fn activated() -> Self {
        let mut run = Self::new();
        run.play(&[
            (
                0,
                Event::DoubleTap,
                Some(ask_panel(O1, Asker::DoubleTap)),
                None,
                REST,
            ),
            (10, panel(O1, PanelReport::Shown), None, None, None),
            (20, panel(O1, PanelReport::Activated), None, None, None),
        ]);
        run
    }

    /// The window asked from the dock and shown at 0.
    fn window_shown() -> Self {
        let mut run = Self::new();
        run.play(&[
            (
                0,
                Event::OpenWindow(Tab::Chat),
                Some(show_window(Tab::Chat)),
                None,
                REST,
            ),
            (0, window(G1, WindowReport::Shown), None, None, None),
        ]);
        assert_eq!(run.live(), Live::Window, "the shown window is live");
        run
    }
}

#[test]
fn a_slip_across_the_strip_does_not_close_the_peek() {
    let mut run = Run::new();
    run.play(&[
        (0, peek(HoverEntered), None, None, OPEN),
        (100, peek(HoverLeft), None, Some(360), OPEN),
        (359, peek(HoverEntered), None, None, OPEN),
        (360, Event::Tick, None, None, OPEN),
        (400, peek(HoverLeft), None, Some(660), OPEN),
        (659, Event::Tick, None, None, OPEN),
        (660, Event::Tick, None, None, REST),
    ]);
}

#[test]
fn holders_overlap_and_end_in_any_order_and_no_deadline_shortens_another() {
    for order in [
        [HoverEntered, TurnBegan, HoverLeft, TurnEnded(Dropped)],
        [TurnBegan, HoverEntered, TurnEnded(Dropped), HoverLeft],
        [HoverEntered, TurnBegan, TurnEnded(Dropped), HoverLeft],
        [TurnBegan, HoverEntered, HoverLeft, TurnEnded(Dropped)],
    ] {
        let mut run = Run::new();
        // Each holder ends a second after the last; only the final end starts a deadline.
        let last = order[3];
        let grace = (last == HoverLeft).then_some(3260);
        run.play(&[
            (0, peek(order[0]), None, None, OPEN),
            (1000, peek(order[1]), None, None, OPEN),
            (2000, peek(order[2]), None, None, OPEN),
            (
                3000,
                peek(last),
                None,
                grace,
                if grace.is_some() { OPEN } else { REST },
            ),
        ]);
    }
    let mut run = Run::new();
    run.play(&[
        (0, peek(TurnBegan), None, None, OPEN),
        (1000, peek(TurnEnded(Failed)), None, Some(7000), OPEN),
        (2000, peek(HoverEntered), None, None, OPEN),
        (3000, peek(HoverLeft), None, Some(7000), OPEN),
        (6999, Event::Tick, None, None, OPEN),
        (7000, Event::Tick, None, None, REST),
        (8000, peek(TurnBegan), None, None, OPEN),
        (8500, peek(BarTapped), None, None, OPEN),
        (9000, peek(TurnEnded(Spoken)), None, Some(14_500), OPEN),
        (14_499, Event::Tick, None, None, OPEN),
        (14_500, Event::Tick, None, None, REST),
    ]);
}

#[test]
fn a_hold_while_the_window_is_minimized_peeks() {
    let mut run = Run::window_shown();
    run.play(&[
        (100, peek(TurnBegan), None, None, None),
        (200, window(G1, WindowReport::Minimized), None, None, OPEN),
        (1000, peek(TurnEnded(Spoken)), None, Some(2500), OPEN),
        (2500, Event::Tick, None, None, REST),
        (3000, peek(TurnBegan), None, None, OPEN),
        (3100, peek(TurnEnded(Dropped)), None, None, REST),
    ]);
    assert_eq!(
        run.surface(),
        Surface::Window { minimized: true },
        "still minimized"
    );
    assert_eq!(
        run.live(),
        Live::Dock,
        "the dock paints Kumo while minimized"
    );
}

#[test]
fn a_late_tick_does_nothing() {
    let mut run = Run::new();
    run.play(&[
        (0, peek(HoverEntered), None, None, OPEN),
        (0, peek(HoverLeft), None, Some(260), OPEN),
        (100, peek(HoverEntered), None, None, OPEN),
        (200, peek(HoverLeft), None, Some(460), OPEN),
        (260, Event::Tick, None, None, OPEN),
        (460, Event::Tick, None, None, REST),
        (1000, peek(BarTapped), None, Some(7000), OPEN),
        // The first peek's 260 ms timer, delivered late, finds the tap's deadline running.
        (1200, Event::Tick, None, None, OPEN),
    ]);
}

#[test]
fn a_click_or_tap_on_the_bar_yields_no_request_to_type() {
    for touch_or_pen in [false, true] {
        let press = Press {
            hit: Hit::Bar,
            touch_or_pen,
        };
        let click = press.released_on(Some(press));
        assert_eq!(
            click,
            touch_or_pen.then_some(Click::BarTapped),
            "a mouse click on the bar is dropped before it reaches the dock's state"
        );
    }
    let mut run = Run::new();
    run.play(&[
        (0, Event::PeekClicked, None, None, REST),
        (0, peek(BarTapped), None, Some(6000), OPEN),
    ]);
    let passive = [
        peek(HoverEntered),
        peek(HoverLeft),
        peek(BarTapped),
        peek(TurnBegan),
        peek(TurnEnded(Spoken)),
        peek(TurnEnded(Failed)),
        Event::Tick,
        Event::Fullscreen(Primary::Fullscreen),
        Event::Fullscreen(Primary::Clear),
        Event::Fullscreen(Primary::Unknown),
        panel(O1, PanelReport::Shown),
        panel(O1, PanelReport::Activated),
        window(G1, WindowReport::Shown),
    ];
    for event in passive {
        assert_eq!(
            run.surfaces.step(run.at(100), event)[0],
            None,
            "{event:?} makes no request"
        );
    }
    assert_eq!(run.surface(), Surface::Dock, "nothing was asked");
}

#[test]
fn both_orders_of_the_tray_click_and_the_departure_end_closed() {
    let open = |run: &mut Run| {
        run.play(&[
            (
                0,
                Event::TrayClicked,
                Some(ask_panel(O1, Asker::Tray)),
                None,
                REST,
            ),
            (10, panel(O1, PanelReport::Shown), None, None, None),
            (20, panel(O1, PanelReport::Activated), None, None, None),
        ]);
    };
    let mut click_first = Run::new();
    open(&mut click_first);
    click_first.play(&[
        (1000, Event::TrayClicked, Some(hide(O1)), None, REST),
        (
            1010,
            panel(O1, PanelReport::Left(Front::Other)),
            None,
            None,
            REST,
        ),
    ]);
    assert_eq!(
        click_first.surface(),
        Surface::Dock,
        "click, then departure"
    );

    let mut departure_first = Run::new();
    open(&mut departure_first);
    departure_first.play(&[
        (
            1000,
            panel(O1, PanelReport::Left(Front::Ours)),
            None,
            None,
            None,
        ),
        (
            1000,
            panel(O1, PanelReport::Left(Front::Other)),
            Some(hide(O1)),
            None,
            REST,
        ),
        (1249, Event::TrayClicked, None, None, REST),
        (
            1300,
            Event::TrayClicked,
            Some(ask_panel(O2, Asker::Tray)),
            None,
            REST,
        ),
    ]);

    let mut apart = Run::new();
    open(&mut apart);
    apart.play(&[
        (
            1000,
            panel(O1, PanelReport::Left(Front::Other)),
            Some(hide(O1)),
            None,
            REST,
        ),
        (
            1250,
            Event::TrayClicked,
            Some(ask_panel(O2, Asker::Tray)),
            None,
            REST,
        ),
        (1260, panel(O2, PanelReport::Shown), None, None, None),
        (
            1270,
            panel(O2, PanelReport::Dismissed),
            Some(hide(O2)),
            None,
            REST,
        ),
    ]);

    let mut double_tap = Run::activated();
    double_tap.play(&[(
        30,
        panel(O1, PanelReport::Dismissed),
        Some(Effect::HidePanel {
            opening: O1,
            restore: true,
        }),
        None,
        REST,
    )]);
}

#[test]
fn an_explicit_tray_open_is_not_joined_to_a_departure_or_toggled_closed() {
    let mut run = Run::activated();
    run.play(&[
        (
            100,
            panel(O1, PanelReport::Left(Front::Other)),
            Some(hide(O1)),
            None,
            REST,
        ),
        (
            110,
            Event::TrayOpen,
            Some(ask_panel(O2, Asker::Tray)),
            None,
            REST,
        ),
        (120, Event::TrayOpen, None, None, REST),
        (130, panel(O2, PanelReport::Shown), None, None, None),
        (140, panel(O2, PanelReport::Activated), None, None, None),
        (150, Event::TrayOpen, None, None, None),
        (160, Event::TrayClicked, Some(hide(O2)), None, REST),
    ]);
}

#[test]
fn shown_then_refused_leaves_the_window_live() {
    let mut run = Run::window_shown();
    run.play(&[
        (
            10,
            Event::BackToDock(Tab::Settings),
            Some(Effect::AskPanel {
                opening: O1,
                ask: Ask {
                    tab: Tab::Settings,
                    from: Asker::BackToDock,
                },
            }),
            None,
            None,
        ),
        (20, panel(O1, PanelReport::Shown), None, None, None),
        (
            30,
            panel(O1, PanelReport::Refused),
            Some(hide(O1)),
            None,
            None,
        ),
    ]);
    assert_eq!(
        run.surface(),
        Surface::Window { minimized: false },
        "the window stays"
    );
    assert_eq!(run.live(), Live::Window, "and keeps live");

    run.play(&[
        (
            40,
            Event::BackToDock(Tab::Chat),
            Some(ask_panel(O2, Asker::BackToDock)),
            None,
            None,
        ),
        (50, panel(O2, PanelReport::Shown), None, None, None),
        (55, window(G1, WindowReport::Shown), None, None, None),
        (56, Event::DoubleTap, None, None, None),
    ]);
    assert_eq!(
        run.surfaces.wanted(),
        Wanted {
            surface: Surface::Panel(Ask {
                tab: Tab::Chat,
                from: Asker::BackToDock
            }),
            peek: None,
            live: Live::Window
        },
        "a request to type during the handover is dropped and the window stays live"
    );
    assert_eq!(
        run.live(),
        Live::Window,
        "only the arriving panel's activation hands over"
    );
    run.play(&[(
        60,
        panel(O2, PanelReport::Activated),
        Some(Effect::HideWindow(G1)),
        None,
        None,
    )]);
    assert_eq!(run.live(), Live::Dock, "the handover moved live");
    assert!(
        matches!(run.surface(), Surface::Panel(_)),
        "the docked panel is wanted"
    );
}

#[test]
fn a_late_report_after_a_reopen_hides_nothing() {
    let mut run = Run::new();
    run.play(&[
        (
            0,
            Event::DoubleTap,
            Some(ask_panel(O1, Asker::DoubleTap)),
            None,
            REST,
        ),
        (10, Event::TrayClicked, Some(hide(O1)), None, REST),
        (
            20,
            Event::DoubleTap,
            Some(ask_panel(O2, Asker::DoubleTap)),
            None,
            REST,
        ),
        (30, panel(O1, PanelReport::Shown), None, None, REST),
        (31, panel(O1, PanelReport::Activated), None, None, REST),
        (32, panel(O1, PanelReport::Dismissed), None, None, REST),
        (
            33,
            panel(O1, PanelReport::Left(Front::Other)),
            None,
            None,
            REST,
        ),
        (34, panel(O1, PanelReport::Refused), None, None, REST),
        (40, panel(O2, PanelReport::Shown), None, None, None),
    ]);
    assert!(
        matches!(run.surface(), Surface::Panel(_)),
        "the reopening stands"
    );
}

#[test]
fn a_fullscreen_report_closes_the_panel_in_either_order_with_the_departure() {
    let mut fullscreen_first = Run::activated();
    fullscreen_first.play(&[
        (
            100,
            Event::Fullscreen(Primary::Fullscreen),
            Some(hide(O1)),
            None,
            None,
        ),
        (
            110,
            panel(O1, PanelReport::Left(Front::Other)),
            None,
            None,
            None,
        ),
    ]);
    assert_eq!(
        fullscreen_first.surface(),
        Surface::Dock,
        "fullscreen, then departure"
    );

    let mut departure_first = Run::activated();
    departure_first.play(&[
        (
            100,
            panel(O1, PanelReport::Left(Front::Other)),
            Some(hide(O1)),
            None,
            REST,
        ),
        (
            110,
            Event::Fullscreen(Primary::Fullscreen),
            None,
            None,
            None,
        ),
    ]);
    assert_eq!(
        departure_first.surface(),
        Surface::Dock,
        "departure, then fullscreen"
    );

    let mut asked = Run::new();
    asked.play(&[
        (0, peek(HoverEntered), None, None, OPEN),
        (
            10,
            Event::PeekClicked,
            Some(ask_panel(O1, Asker::Peek)),
            None,
            OPEN,
        ),
        (
            20,
            Event::Fullscreen(Primary::Fullscreen),
            Some(hide(O1)),
            None,
            None,
        ),
        (30, peek(HoverEntered), None, None, None),
        (40, Event::DoubleTap, None, None, None),
        (50, Event::Fullscreen(Primary::Clear), None, None, REST),
    ]);

    let mut window = Run::window_shown();
    window.play(&[(10, Event::Fullscreen(Primary::Fullscreen), None, None, None)]);
    assert_eq!(
        window.surface(),
        Surface::Window { minimized: false },
        "left alone"
    );
}

#[test]
fn both_tray_requests_respect_fullscreen_without_disabling_the_tray() {
    for request in [Event::TrayClicked, Event::TrayOpen] {
        let mut dock = Run::new();
        dock.play(&[
            (0, Event::Fullscreen(Primary::Fullscreen), None, None, None),
            (10, request, None, None, None),
            (20, Event::Fullscreen(Primary::Clear), None, None, REST),
            (30, request, Some(ask_panel(O1, Asker::Tray)), None, REST),
        ]);
        let mut window = Run::window_shown();
        window.play(&[
            (0, Event::Fullscreen(Primary::Fullscreen), None, None, None),
            (10, request, Some(show_window(Tab::Chat)), None, None),
        ]);
    }
}

#[test]
fn an_unknown_fullscreen_state_counts_as_clear() {
    let mut run = Run::new();
    assert_eq!(run.surfaces.wanted().peek, REST, "before the first report");
    run.play(&[
        (0, Event::Fullscreen(Primary::Fullscreen), None, None, None),
        (10, Event::DoubleTap, None, None, None),
        (11, peek(TurnBegan), None, None, None),
        (12, peek(TurnEnded(Spoken)), None, Some(1512), None),
        (20, Event::Fullscreen(Primary::Unknown), None, None, REST),
        (
            30,
            Event::DoubleTap,
            Some(ask_panel(O1, Asker::DoubleTap)),
            None,
            REST,
        ),
    ]);
}

#[test]
fn minimize_brings_the_bar_back_and_every_ask_restores_the_window() {
    let mut run = Run::window_shown();
    run.play(&[
        (10, peek(HoverEntered), None, None, None),
        (
            20,
            Event::DoubleTap,
            Some(show_window(Tab::Chat)),
            None,
            None,
        ),
        (30, window(G1, WindowReport::Minimized), None, None, REST),
        (40, peek(HoverEntered), None, None, OPEN),
        (
            50,
            Event::PeekClicked,
            Some(show_window(Tab::Chat)),
            None,
            OPEN,
        ),
        (
            51,
            Event::TrayClicked,
            Some(show_window(Tab::Chat)),
            None,
            OPEN,
        ),
        (
            52,
            Event::DoubleTap,
            Some(show_window(Tab::Chat)),
            None,
            OPEN,
        ),
        (60, window(G1, WindowReport::Shown), None, None, None),
    ]);
    assert_eq!(run.live(), Live::Window, "the restore gives live back");
    run.play(&[(70, window(G1, WindowReport::Minimized), None, None, REST)]);
    assert_eq!(run.live(), Live::Dock, "a minimize gives it to the dock");
    run.play(&[
        (80, window(G1, WindowReport::Closed), None, None, REST),
        (
            90,
            Event::DoubleTap,
            Some(ask_panel(O1, Asker::DoubleTap)),
            None,
            REST,
        ),
    ]);
}

#[test]
fn opening_as_a_window_hands_over_at_its_report() {
    let mut run = Run::activated();
    run.play(&[(
        30,
        Event::OpenWindow(Tab::Chat),
        Some(show_window(Tab::Chat)),
        None,
        None,
    )]);
    assert_eq!(
        run.live(),
        Live::Dock,
        "the panel stays live until the window is shown"
    );
    run.play(&[(40, window(G1, WindowReport::Closed), None, None, None)]);
    assert!(
        matches!(run.surface(), Surface::Panel(_)),
        "a refused window leaves the panel"
    );
    run.play(&[
        (
            50,
            Event::OpenWindow(Tab::Settings),
            Some(Effect::ShowWindow {
                generation: Generation(2),
                tab: Tab::Settings,
            }),
            None,
            None,
        ),
        (
            60,
            window(Generation(2), WindowReport::Shown),
            Some(hide(O1)),
            None,
            None,
        ),
    ]);
    assert_eq!(run.live(), Live::Window, "the handover moved live");
}

#[test]
fn reentry_cancels_leave_and_a_duplicate_leave_does_not_restart_grace() {
    let mut peek = PeekHolders::default();
    let now = Instant::now();
    let ms = |n| now + Duration::from_millis(n);
    peek.update(HoverLeft, now);
    assert_eq!(peek.visibility(now), Visibility::Rest, "no hover to leave");
    peek.update(HoverEntered, now);
    peek.update(HoverLeft, now);
    assert_eq!(
        peek.visibility(now),
        Visibility::Open,
        "crossing the corner"
    );
    assert_eq!(peek.deadline(now), Some(ms(260)), "the grace");
    peek.update(HoverEntered, ms(100));
    assert_eq!(peek.deadline(ms(100)), None, "re-entry");
    peek.update(HoverLeft, ms(200));
    peek.update(HoverLeft, ms(250));
    assert_eq!(
        peek.visibility(ms(260)),
        Visibility::Open,
        "the second grace runs"
    );
    assert_eq!(
        peek.deadline(ms(260)),
        Some(ms(460)),
        "from the first leave"
    );
    assert_eq!(peek.visibility(ms(459)), Visibility::Open, "one before");
    assert_eq!(
        peek.visibility(ms(460)),
        Visibility::Rest,
        "at the deadline"
    );
    assert_eq!(peek.deadline(ms(460)), None, "spent");
}

#[test]
fn a_tap_renews_six_seconds_independently_of_hover_and_a_turn() {
    let mut peek = PeekHolders::default();
    let now = Instant::now();
    let sec = |n| now + Duration::from_secs(n);
    peek.update(BarTapped, now);
    assert_eq!(peek.deadline(now), Some(sec(6)), "a tap");
    peek.update(BarTapped, sec(2));
    peek.update(HoverEntered, sec(3));
    peek.update(HoverLeft, sec(4));
    assert_eq!(peek.visibility(sec(6)), Visibility::Open, "renewed");
    assert_eq!(peek.deadline(sec(6)), Some(sec(8)), "by the second tap");
    assert_eq!(peek.visibility(sec(8)), Visibility::Rest, "at its end");
    peek.update(TurnBegan, sec(8));
    peek.update(BarTapped, sec(9));
    assert_eq!(peek.deadline(sec(9)), None, "a turn holds");
    assert_eq!(peek.visibility(sec(15)), Visibility::Open, "past the tap");
    peek.update(TurnEnded(Dropped), sec(15));
    assert_eq!(
        peek.visibility(sec(15)),
        Visibility::Rest,
        "a dropped turn lingers not"
    );
}

#[test]
fn a_failure_outside_a_turn_holds_until_its_own_deadline_or_a_later_tap() {
    let mut run = Run::new();
    let failure = peek(super::PeekEvent::Failed(run.at(10)));
    run.play(&[
        (10, failure, None, Some(6010), OPEN),
        (20, peek(BarTapped), None, Some(6020), OPEN),
        (6010, Event::Tick, None, None, OPEN),
        (6020, Event::Tick, None, None, REST),
        (6030, failure, None, None, REST),
    ]);
}

#[test]
fn closing_the_live_window_mid_handover_ends_the_arriving_panel() {
    let mut run = Run::window_shown();
    run.play(&[
        (
            10,
            Event::BackToDock(Tab::Chat),
            Some(ask_panel(O1, Asker::BackToDock)),
            None,
            None,
        ),
        (20, panel(O1, PanelReport::Shown), None, None, None),
        (
            30,
            window(G1, WindowReport::Closed),
            Some(hide(O1)),
            None,
            REST,
        ),
        (40, panel(O1, PanelReport::Activated), None, None, REST),
    ]);
    assert_eq!(
        run.surfaces.wanted(),
        Wanted {
            surface: Surface::Dock,
            peek: REST,
            live: Live::Dock
        },
        "close leaves the bar"
    );
}

#[test]
fn a_window_minimized_or_closed_before_it_arrives_leaves_the_panel_live() {
    let mut run = Run::activated();
    run.play(&[(
        30,
        Event::OpenWindow(Tab::Chat),
        Some(show_window(Tab::Chat)),
        None,
        None,
    )]);
    assert_eq!(
        run.surfaces.wanted(),
        Wanted {
            surface: Surface::Window { minimized: false },
            peek: None,
            live: Live::Dock
        },
        "the window is wanted, the panel still live"
    );
    run.play(&[
        (
            40,
            window(G1, WindowReport::Minimized),
            Some(Effect::HideWindow(G1)),
            None,
            None,
        ),
        (50, window(G1, WindowReport::Shown), None, None, None),
    ]);
    assert!(
        matches!(run.surface(), Surface::Panel(_)) && run.live() == Live::Dock,
        "the panel never handed over"
    );
}

#[test]
fn an_old_generation_report_after_a_reopen_changes_nothing() {
    let mut run = Run::window_shown();
    let g2 = Generation(2);
    run.play(&[
        (10, window(G1, WindowReport::Closed), None, None, REST),
        (
            20,
            Event::OpenWindow(Tab::Chat),
            Some(Effect::ShowWindow {
                generation: g2,
                tab: Tab::Chat,
            }),
            None,
            REST,
        ),
        (30, window(g2, WindowReport::Shown), None, None, None),
        (40, window(G1, WindowReport::Closed), None, None, None),
        (50, window(G1, WindowReport::Minimized), None, None, None),
    ]);
    assert_eq!(run.live(), Live::Window, "the second window stays live");
}

#[test]
fn a_duplicate_shown_keeps_the_linger() {
    let mut run = Run::window_shown();
    run.play(&[
        (100, peek(TurnBegan), None, None, None),
        (1000, peek(TurnEnded(Spoken)), None, Some(2500), None),
        (1100, window(G1, WindowReport::Shown), None, None, None),
        (2000, window(G1, WindowReport::Minimized), None, None, OPEN),
        (2500, Event::Tick, None, None, REST),
    ]);
}

#[test]
fn a_window_asked_while_a_panel_arrives_waits_for_its_activation() {
    let mut run = Run::window_shown();
    run.play(&[
        (
            10,
            Event::BackToDock(Tab::Chat),
            Some(ask_panel(O1, Asker::BackToDock)),
            None,
            None,
        ),
        (20, panel(O1, PanelReport::Shown), None, None, None),
        (30, Event::OpenWindow(Tab::Settings), None, None, None),
        (35, Event::OpenWindow(Tab::Tasks), None, None, None),
    ]);
    let g2 = Generation(2);
    assert_eq!(
        run.surfaces
            .step(run.at(40), panel(O1, PanelReport::Activated)),
        [
            Some(Effect::HideWindow(G1)),
            Some(Effect::ShowWindow {
                generation: g2,
                tab: Tab::Tasks
            }),
            None
        ],
        "the newest window ask runs once the handover lands"
    );
    run.play(&[(
        50,
        window(g2, WindowReport::Shown),
        Some(hide(O1)),
        None,
        None,
    )]);
    assert_eq!(run.live(), Live::Window, "the window ends live");

    let mut refused = Run::new();
    refused.play(&[
        (
            0,
            Event::DoubleTap,
            Some(ask_panel(O1, Asker::DoubleTap)),
            None,
            REST,
        ),
        (10, Event::OpenWindow(Tab::Chat), None, None, REST),
        (
            20,
            panel(O1, PanelReport::Refused),
            Some(hide(O1)),
            None,
            REST,
        ),
        (30, panel(O1, PanelReport::Activated), None, None, REST),
    ]);
    assert_eq!(
        refused.surface(),
        Surface::Dock,
        "a refusal drops the waiting ask"
    );

    let mut arriving = Run::new();
    arriving.play(&[
        (
            0,
            Event::OpenWindow(Tab::Chat),
            Some(show_window(Tab::Chat)),
            None,
            REST,
        ),
        (10, Event::OpenWindow(Tab::Settings), None, None, REST),
        (20, Event::DoubleTap, None, None, REST),
        (30, window(G1, WindowReport::Minimized), None, None, REST),
        (
            40,
            Event::DoubleTap,
            Some(show_window(Tab::Chat)),
            None,
            REST,
        ),
    ]);
}
