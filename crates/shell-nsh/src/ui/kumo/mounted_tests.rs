//! Kumo's view mounted on `NativeShell`'s core with no window and no GPU: what it asks of the frame
//! clock, what it sends the renderer, and what a step of the core allocates.

use std::cell::{Cell, RefCell};
use std::sync::Weak;
use std::time::{Duration, SystemTime};

use kumochi_shell_core::presence::geometry::Position;
use kumochi_shell_core::presence::geometry::peek::Visibility;
use kumochi_shell_core::presence::kumo::Facts;
use nsh_core::element::{
    Component, IntoElement, NoEvent, ParentElement, Props, Root, Scope, computed, signal, spawn,
    timer, view,
};
use nsh_core::time::{Clock, ClockGuard, FRAME, Instant};
use nsh_core::{
    AccessibilityRole, ApproxTextEngine, Command, Core, LiveRegion, MountItem, Points, Size,
};

use super::Preset;
use super::view::on_peek;
use crate::platform::counting;
use crate::platform::shell::{DockGeometry, PeekCopy, Told};
use crate::ui::motion::Reveal;
use crate::ui::theme::Backdrop;
use crate::ui::{card, theme};

thread_local! {
    static OFFER: RefCell<Weak<u64>> = const { RefCell::new(Weak::new()) };
    static PLACEMENTS: Cell<Vec<(u64, Option<DockGeometry>)>> = const { Cell::new(Vec::new()) };
    static GROUNDS: Cell<Vec<(u64, Choice)>> = const { Cell::new(Vec::new()) };
}

/// A later change to what the ground is asked for.
#[derive(Clone, Copy)]
enum Choice {
    Requested(Backdrop),
    Drawable(Backdrop),
}

/// The held-open peek's ground alone, Blurred on a system that can blur until `GROUNDS` says
/// otherwise.
struct Ground;

impl Component for Ground {
    type Props = ();
    type Event = NoEvent;

    fn view((): (), _: Scope<NoEvent>) -> impl IntoElement {
        let geometry = signal(Some(open()));
        let reveal = Reveal::new(geometry, Preset::parse("ready:still"));
        let requested = signal(Backdrop::Blurred);
        let drawable = signal(Backdrop::Blurred);
        for (after, choice) in GROUNDS.take() {
            spawn(async move {
                timer(Duration::from_millis(after)).await;
                match choice {
                    Choice::Requested(backdrop) => requested.set(backdrop),
                    Choice::Drawable(most) => drawable.set(most),
                }
            });
        }
        let backdrop = theme::backdrop(requested, drawable);
        view().child(card::ground(reveal, backdrop))
    }
}

/// A preset's name for the mounted view.
#[derive(Clone, PartialEq, Props)]
struct PeekProps {
    preset: String,
}

/// The open peek on a placed dock, as the dock's view mounts it.
struct Peek;

impl Component for Peek {
    type Props = PeekProps;
    type Event = NoEvent;

    fn view(props: PeekProps, _: Scope<NoEvent>) -> impl IntoElement {
        let open = open();
        let geometry = signal(Some(open));
        for (after, placed) in PLACEMENTS.take() {
            spawn(async move {
                timer(Duration::from_millis(after)).await;
                geometry.set(placed);
            });
        }
        let facts = signal(Told::only(Facts::READY));
        let preset = Preset::parse(&props.preset);
        let reveal = Reveal::new(geometry, preset);
        let copy = signal(PeekCopy {
            first: "Test failure".into(),
            state_end: None,
            second: "Retry".into(),
            retry: Some(7),
            destructive: true,
        });
        if preset.is_none() {
            spawn(async move {
                timer(Duration::from_millis(1500)).await;
                copy.set(PeekCopy::default());
            });
        }
        let ground = card::ground(reveal, computed(|| Backdrop::Solid));
        view()
            .child(ground)
            .children(on_peek(facts, geometry, preset, reveal, copy, |offer| {
                drop(OFFER.replace(offer));
            }))
    }
}

/// The placed dock with its peek open.
fn open() -> DockGeometry {
    let desktop = [0, 0, 1600, 900];
    DockGeometry::new(Position::TopCenter, desktop, 1.0, Some(Visibility::Open))
        .expect("the desktop fits it")
}

/// The mounted peek, its clock and the time of its last frame.
struct Mounted {
    core: Core<ApproxTextEngine>,
    clock: Clock,
    _time: ClockGuard,
    at: Instant,
}

/// Mounts the peek on a clock that moves only with `step`: the mount and what it committed.
fn mount(preset: &str, changes: &[u64]) -> (Mounted, Vec<MountItem>) {
    let changes = changes
        .iter()
        .enumerate()
        .map(|(i, &ms)| {
            (
                ms,
                Some(DockGeometry {
                    visibility: Some(if i % 2 == 1 {
                        Visibility::Open
                    } else {
                        Visibility::Rest
                    }),
                    ..open()
                }),
            )
        })
        .collect();
    mount_placed(preset, changes)
}

fn mount_placed(
    preset: &str,
    changes: Vec<(u64, Option<DockGeometry>)>,
) -> (Mounted, Vec<MountItem>) {
    PLACEMENTS.set(changes);
    let clock = Clock::manual(SystemTime::UNIX_EPOCH);
    // An hour ahead of the system's clock, so a step that read that one comes before the mount.
    clock.advance_to(clock.now() + Duration::from_secs(3600));
    let time = clock.enter();
    let mut core = Core::new(ApproxTextEngine, Size::new(Points(584.0), Points(656.0)));
    core.set_tokens(theme::tokens().expect("the theme reads"));
    let preset = preset.to_owned();
    core.mount_root(&Root::new::<Peek>(move || PeekProps {
        preset: preset.clone(),
    }));
    let items = core.commit().map_or_default(|batch| batch.items);
    let at = clock.now();
    let mounted = Mounted {
        core,
        clock,
        _time: time,
        at,
    };
    (mounted, items)
}

impl Mounted {
    /// A display frame's time passes: the frame comes if the view asked for one, due timers
    /// fire, and what that committed comes back.
    fn step(&mut self) -> Vec<MountItem> {
        self.at += FRAME;
        self.clock.advance_to(self.at);
        if self.core.wants_frame() {
            self.core.run_frame(self.at);
        }
        self.core.run_component_tasks();
        self.core.commit().map_or_default(|batch| batch.items)
    }
}

/// The uniform buffers the renderer was sent, one per shader item.
fn layers(items: &[MountItem]) -> Vec<Option<Vec<u32>>> {
    items
        .iter()
        .filter_map(|item| match item {
            MountItem::Shader { layer, .. } => {
                Some(layer.as_ref().map(|layer| layer.uniforms.to_vec()))
            }
            _ => None,
        })
        .collect()
}

/// The words on screen, in order.
fn texts(items: &[MountItem]) -> Vec<&str> {
    items
        .iter()
        .filter_map(|item| match item {
            MountItem::Text { text, .. } => Some(&*text.text),
            _ => None,
        })
        .collect()
}

fn announcements(items: &[MountItem]) -> Vec<&str> {
    items
        .iter()
        .filter_map(|item| match item {
            MountItem::Command {
                command: Command::Announce(text),
                ..
            } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn the_dimmed_plain_kumo_has_darker_fills_and_stays_opaque() {
    let fills = |preset| {
        let (_, items) = mount(preset, &[]);
        let card = card_id(&items);
        items
            .iter()
            .filter_map(|item| match item {
                MountItem::ViewStyle { id, style } if *id != card => {
                    assert_eq!(style.opacity.to_bits(), 1.0_f32.to_bits(), "{preset}");
                    let fill = style.background_color.0.to_be_bytes();
                    (fill[3] != 0).then_some(fill)
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let ready = fills("ready:plain");
    assert_eq!(ready.len(), 6);
    assert_eq!(fills("listening:plain"), ready, "Listening keeps its ink");
    let quiet = fills("quiet:plain");
    let offline = fills("offline:plain");
    assert_eq!(quiet.len(), 6);
    assert_eq!(offline.len(), 6);
    for ((ready, quiet), offline) in ready.iter().zip(&quiet).zip(&offline) {
        assert_eq!([quiet[3], offline[3]], [255; 2]);
        for channel in 0..3 {
            assert!(offline[channel] < quiet[channel] && quiet[channel] < ready[channel]);
        }
    }
    for [r, g, b, _] in &offline[..4] {
        assert_eq!(r, g, "Offline's body uses the shader's cool grey");
        assert!(b > r && b - r <= 15, "Offline's body is not saturated");
    }
}

#[test]
fn a_moving_kumo_takes_a_frame_at_a_time_and_sends_the_renderer_one_new_layer_a_step() {
    let (mut peek, first) = mount("working", &[]);
    assert_eq!(
        texts(&first),
        ["Working", "Voice configured · Default: Example model"]
    );
    let [Some(mut shown)] = <[_; 1]>::try_from(layers(&first)).expect("one shader view") else {
        panic!("the cloud has a layer to draw");
    };
    // The first step starts the view's task, which asks for its first frame.
    assert!(peek.step().is_empty());
    for step in 0..20 {
        assert!(peek.core.wants_frame(), "step {step}");
        let items = peek.step();
        let [Some(next)] = <[_; 1]>::try_from(layers(&items)).expect("one layer a step") else {
            panic!("the cloud keeps its layer");
        };
        assert_eq!(items.len(), 1, "step {step}");
        assert_ne!(next, shown, "step {step}");
        shown = next;
    }
}

#[test]
fn the_renderer_gets_the_placement_words_at_the_expected_offsets() {
    let (_, first) = mount("working", &[]);
    let [Some(sent)] = <[_; 1]>::try_from(layers(&first)).expect("one shader view") else {
        panic!("the cloud has a layer to draw");
    };
    // `kumo.wgsl` reads 18 words of four numbers: the pose's eight, then `K`, `REACH` and the
    // three of `PUFF`, then the palette's five. The peek's Kumo is 64 points wide.
    let place = super::place(open(), Some(64.0), 1.0, 0.0).expect("the peek holds Kumo");
    let [near, mid, far] = place.puffs;
    let placed = [place.k, [place.reach, 0.0, 0.0, 0.0], near, mid, far];
    assert_eq!(sent.len(), 4 * 18);
    assert_eq!(
        sent[4 * 8..4 * 13],
        placed
            .as_flattened()
            .iter()
            .map(|number| number.to_bits())
            .collect::<Vec<_>>()
    );
}

#[test]
fn the_warm_up_draws_its_point_after_half_a_second_for_one_second_and_a_settled_kumo_has_no_clock()
{
    let (mut peek, first) = mount("quiet", &[]);
    assert_eq!(
        texts(&first),
        ["Quiet", "Voice off · Default: Example model"]
    );
    let drawn: Vec<(usize, Vec<bool>)> = (0..120)
        .filter_map(|step| {
            let items = peek.step();
            let layers = layers(&items).iter().map(Option::is_some).collect();
            (!items.is_empty()).then_some((step, layers))
        })
        .collect();
    // The placed dock's first frame is the second step's. 500 ms on is 32 frames from the mount,
    // and a second more is 92: the point comes on the step that reaches each.
    assert_eq!(drawn, [(31, vec![true]), (91, vec![])]);
    assert!(!peek.core.wants_frame());
    assert_eq!(peek.core.next_task_timer(), None);
}

#[test]
fn a_closed_peek_leaves_no_frame_and_no_timer_behind() {
    let (mut peek, _) = mount("working", &[2000]);
    // The close's timer starts on the first step, so two seconds on is the 121st: moving until
    // then, and past the warm-up.
    for _ in 0..120 {
        peek.step();
    }
    assert!(peek.core.wants_frame());
    peek.step();
    assert!(peek.core.wants_frame(), "the return is visible");
    for _ in 0..40 {
        peek.step();
    }
    assert!(!peek.core.wants_frame());
    assert_eq!(peek.core.next_task_timer(), None);
    assert!(peek.step().is_empty());
}

#[test]
fn a_still_done_turns_ready_at_its_deadline_and_a_peek_closed_before_it_drops_the_timer() {
    let (mut peek, first) = mount("done:still", &[]);
    assert!(
        announcements(&first).is_empty(),
        "the shell announces an opening from the dock's window, not the framework's hidden host"
    );
    assert_eq!(
        texts(&first),
        [
            "Done · Example task",
            "Voice configured · Default: Example model"
        ]
    );
    let sentence = first
        .iter()
        .find_map(|item| match item {
            MountItem::Text { text, .. } if text.text == "Done · Example task" => Some(text),
            _ => None,
        })
        .expect("one sentence for the live region");
    let [state, detail] = sentence.spans.as_slice() else {
        panic!("the state and notice have their own ink");
    };
    assert_eq!(
        (
            state.end,
            detail.start,
            state.style.font_weight,
            detail.style.font_weight
        ),
        (4, 4, 600, 400)
    );
    assert_ne!(state.style.color, detail.style.color);
    // Done lasts a second and a half from the mount, and the 90th frame is the first past it.
    let ends = peek.at + Duration::from_millis(1500);
    for step in 0..89 {
        assert!(texts(&peek.step()).is_empty(), "step {step}");
    }
    assert_eq!(peek.core.next_task_timer(), Some(ends));
    let ready = peek.step();
    assert_eq!(texts(&ready), ["Ready"]);
    assert!(
        announcements(&ready).is_empty(),
        "the mounted polite region owns updates"
    );
    // The return fade ends before Done's deadline and takes its timer with it: the next one due
    // is the warm-up's, later than Done's end, and nothing turns Ready.
    let (mut peek, _) = mount("done:still", &[1000]);
    let ends = peek.at + Duration::from_millis(1500);
    for _ in 0..70 {
        peek.step();
    }
    assert!(peek.core.next_task_timer().is_some_and(|due| due > ends));
    for step in 70..95 {
        assert!(texts(&peek.step()).is_empty(), "step {step}");
    }
    assert_eq!(peek.core.next_task_timer(), None);
}

fn card_id(items: &[MountItem]) -> u32 {
    items
        .iter()
        .find_map(|item| match item {
            MountItem::Frame { id, frame }
                if frame.size == Size::new(Points(340.0), Points(92.0)) =>
            {
                Some(*id)
            }
            _ => None,
        })
        .expect("a settled card")
}

#[test]
fn the_panel_survives_mask_surrender_and_reversal_until_placement_ends() {
    let dock = open();
    let panel = DockGeometry {
        panel: Some(11),
        ..dock
    };
    let closed = DockGeometry {
        panel: None,
        visibility: Some(Visibility::Rest),
        ..panel
    };
    let (mut mounted, first) = mount_placed(
        "quiet",
        vec![
            (100, Some(panel)),
            (
                150,
                Some(DockGeometry {
                    visibility: None,
                    ..panel
                }),
            ),
            (230, Some(closed)),
            (
                300,
                Some(DockGeometry {
                    panel: Some(12),
                    visibility: None,
                    ..panel
                }),
            ),
            (1000, Some(closed)),
            (1035, None),
        ],
    );
    let card = card_id(&first);
    let mut widths = vec![340.0];
    for _ in 0..57 {
        for item in mounted.step() {
            if let MountItem::Frame { id, frame } = item
                && id == card
            {
                widths.push(frame.size.width.0);
            }
        }
    }
    assert!(
        widths.iter().any(|w| (345.0..510.0).contains(w)),
        "{widths:?}"
    );
    assert!(widths.windows(2).any(|w| w[1] < w[0]), "{widths:?}");
    assert!(
        widths.windows(2).all(|w| (w[1] - w[0]).abs() < 100.0),
        "{widths:?}"
    );
    assert_eq!(widths.last(), Some(&520.0));
    for _ in 0..9 {
        mounted.step();
    }
    assert!(!mounted.core.wants_frame());
}

#[test]
fn a_display_change_lands_on_the_new_panel_and_a_reduced_close_keeps_it_still() {
    let dock = open();
    let other = DockGeometry::new(Position::MiddleRight, [0, 0, 800, 900], 2.0, None)
        .expect("a second display");
    let panel = |d: DockGeometry| DockGeometry {
        panel: Some(7),
        ..d
    };
    let new = panel(other);
    let width = new.local_shape(new.shapes.panel())[2];
    let closed = DockGeometry {
        panel: None,
        visibility: Some(Visibility::Rest),
        ..new
    };
    for preset in ["quiet", "quiet:still"] {
        let (mut mounted, first) = mount_placed(
            preset,
            vec![
                (100, Some(panel(dock))),
                (175, Some(new)),
                (500, Some(closed)),
            ],
        );
        let card = card_id(&first);
        let mut drawn = 340.0;
        for frame in 0..75 {
            for item in mounted.step() {
                if let MountItem::Frame { id, frame } = item
                    && id == card
                {
                    drawn = frame.size.width.0;
                }
            }
            if (13..30).contains(&frame) || (preset == "quiet:still" && (32..36).contains(&frame)) {
                assert_eq!(drawn.to_bits(), width.to_bits(), "{preset} at {frame}");
            }
        }
        assert!(!mounted.core.wants_frame());
    }
}

#[test]
fn an_open_withdrawn_before_its_first_frame_leaves_no_clock_running() {
    let rest = DockGeometry {
        visibility: Some(Visibility::Rest),
        ..open()
    };
    let panel = DockGeometry {
        panel: Some(19),
        ..rest
    };
    let (mut mounted, _) = mount_placed(
        "quiet",
        vec![
            (100, Some(rest)),
            (802, Some(panel)),
            (
                803,
                Some(DockGeometry {
                    panel: None,
                    ..panel
                }),
            ),
        ],
    );
    for _ in 0..51 {
        mounted.step();
    }
    assert!(!mounted.core.wants_frame());
}

#[test]
fn reversing_a_closing_card_keeps_its_position_and_settles_without_a_clock() {
    let (mut peek, first) = mount("quiet", &[1700, 1800]);
    let card = card_id(&first);
    let mut widths = vec![340.0];
    for _ in 0..155 {
        for item in peek.step() {
            if let MountItem::Frame { id, frame } = item
                && id == card
            {
                widths.push(frame.size.width.0);
            }
        }
    }
    let narrowest = widths.iter().copied().fold(340.0, f32::min);
    assert!((64.0..275.0).contains(&narrowest), "{widths:?}");
    assert!(
        widths.windows(2).all(|w| (w[0] - w[1]).abs() < 65.0),
        "{widths:?}"
    );
    assert_eq!(widths.last(), Some(&340.0));
    assert!(!peek.core.wants_frame());
    assert_eq!(peek.core.next_task_timer(), None);
}

#[test]
fn reduced_motion_fades_the_full_card_for_120_ms_without_moving_it() {
    let (mut peek, first) = mount("quiet:still", &[2000]);
    let card = card_id(&first);
    for _ in 0..121 {
        peek.step();
    }
    let mut opacity = 1.0;
    for step in 1_u8..=7 {
        for item in peek.step() {
            match item {
                MountItem::Frame { id, frame } if id == card => {
                    assert_eq!(frame.size, Size::new(Points(340.0), Points(92.0)));
                }
                MountItem::ViewStyle { id, style } if id == card => opacity = style.opacity,
                _ => {}
            }
        }
        let expected = 1.0 - (FRAME.as_secs_f32() * f32::from(step) / 0.120);
        assert!(
            (opacity - expected).abs() < 0.025,
            "frame {step}: {opacity}"
        );
    }
    peek.step();
    assert!(!peek.core.wants_frame());
    assert_eq!(peek.core.next_task_timer(), None);
}

#[test]
fn live_lines_are_passive_and_retry_is_centered_in_the_proxy_target() {
    let (_, items) = mount("", &[]);
    assert_eq!(texts(&items), ["Test failure", "Retry"]);
    assert!(items.iter().any(|i| matches!(i, MountItem::ViewProps { props, .. }
        if props.accessibility.role == AccessibilityRole::Group && props.accessibility.label.as_deref() == Some("Kumo"))));
    let first = items
        .iter()
        .find_map(|i| match i {
            MountItem::Text { id, text, .. } if &*text.text == "Test failure" => Some(*id),
            _ => None,
        })
        .expect("the state line");
    assert!(
        items
            .iter()
            .any(|i| matches!(i, MountItem::ViewProps { id, props }
        if *id == first && props.accessibility.live_region == LiveRegion::None)),
        "no live region: its change would be read unasked with the task's title"
    );
    assert!(
        items
            .iter()
            .any(|i| matches!(i, MountItem::Frame { frame, .. }
        if frame.origin.x == Points(130.0) && frame.origin.y == Points(50.0)
            && frame.size == Size::new(Points(80.0), Points(24.0))))
    );
}

#[test]
fn the_passive_peek_names_its_keyboard_counterparts() {
    let (_, items) = mount("", &[]);
    for (role, name, hint) in [
        (
            AccessibilityRole::Group,
            "Open Kumochi",
            "Double-tap the shortcut, or choose Open Kumochi in the notification area menu.",
        ),
        (
            AccessibilityRole::Text,
            "Retry",
            "Choose Retry in the notification area menu.",
        ),
    ] {
        let (id, props) = items
            .iter()
            .find_map(|item| match item {
                MountItem::ViewProps { id, props }
                    if props.accessibility.role == role
                        && props.accessibility.label.as_deref() == Some(name) =>
                {
                    Some((id, props))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("the HUD should name {name}"));
        let press = items.iter().any(|item| {
            matches!(
                item, MountItem::Events { id: node, events }
                    if node == id && events.contains(nsh_core::EventKind::Press)
            )
        });
        assert!(!press, "a passive node must not report Invoke");
        assert_eq!(props.accessibility.actions.as_slice(), &[]);
        assert!(!props.focus_stop(press));
        assert_eq!(props.accessibility.hint.as_deref(), Some(hint));
    }
    let (_, without_offer) = mount("failed", &[]);
    assert!(!without_offer.iter().any(|item| matches!(
        item, MountItem::ViewProps { props, .. }
            if props.accessibility.label.as_deref() == Some("Retry")
                || props.accessibility.hint.as_deref() == Some("Choose Retry in the notification area menu.")
    )));
}

#[test]
fn the_offer_lives_only_for_the_committed_retry_row() {
    let (mut peek, _) = mount("", &[100, 700]);
    for publish in peek.core.take_main_thread_tasks() {
        publish.run();
    }
    let first = OFFER.with_borrow(Clone::clone);
    assert_eq!(first.upgrade().as_deref(), Some(&7));
    let mut reopened = false;
    for frame in 1..=75 {
        let items = peek.step();
        for publish in peek.core.take_main_thread_tasks() {
            publish.run();
        }
        if frame >= 8 {
            assert!(first.upgrade().is_none(), "the closing row cannot rearm");
            reopened |= texts(&items).contains(&"Retry");
            assert_eq!(
                OFFER.with_borrow(|offer| offer.upgrade().as_deref().copied()),
                reopened.then_some(7)
            );
        }
    }
    assert!(reopened);
    for _ in 0..25 {
        peek.step();
    }
    assert!(OFFER.with_borrow(|offer| offer.upgrade().is_none()));
}

/// The most a moving step of the core may allocate, frame, tasks and commit together: what it
/// makes at this pin. `NativeShell` applies every bound uniform of a view again when one changes,
/// each on a copy of them all, so this view binds one.
const BUDGET: u64 = 65;

#[test]
fn a_moving_step_stays_in_its_allocation_budget_and_a_settled_kumo_allocates_nothing() {
    let (mut peek, _) = mount("working", &[]);
    // Past the warm-up and every first growth.
    for _ in 0..120 {
        peek.step();
    }
    for step in 0..60 {
        let before = counting::made();
        let items = peek.step();
        let made = counting::made() - before;
        assert!(made <= BUDGET, "step {step} made {made}");
        // The step that was counted is one that moved the cloud.
        assert!(matches!(*layers(&items), [Some(_)]), "step {step}");
        assert_eq!(items.len(), 1, "step {step}");
    }
    let (mut quiet, _) = mount("quiet", &[]);
    for _ in 0..120 {
        quiet.step();
    }
    let before = counting::made();
    assert!(quiet.step().is_empty());
    assert_eq!(counting::made() - before, 0);
}

#[test]
fn the_open_ground_follows_the_choice_and_the_system_in_place() {
    GROUNDS.set(vec![
        (100, Choice::Requested(Backdrop::Solid)),
        (200, Choice::Requested(Backdrop::Blurred)),
        (300, Choice::Drawable(Backdrop::Solid)),
        (400, Choice::Drawable(Backdrop::Blurred)),
    ]);
    let clock = Clock::manual(SystemTime::UNIX_EPOCH);
    clock.advance_to(clock.now() + Duration::from_secs(3600));
    let _time = clock.enter();
    let mut core = Core::new(ApproxTextEngine, Size::new(Points(584.0), Points(656.0)));
    core.set_tokens(theme::tokens().expect("the theme reads"));
    core.set_appearance(theme::Look::Dusk.appearance());
    core.mount_root(&Root::new::<Ground>(|| ()));
    let mut items = core.commit().map_or_default(|batch| batch.items);
    let (mut at, start) = (clock.now(), clock.now());
    let mut ground = None;
    let mut seen = Vec::new();
    for checkpoint in [50, 150, 250, 350, 450] {
        while at < start + Duration::from_millis(checkpoint) {
            at += FRAME;
            clock.advance_to(at);
            if core.wants_frame() {
                core.run_frame(at);
            }
            core.run_component_tasks();
            items.extend(core.commit().map_or_default(|batch| batch.items));
        }
        let mut styles = items.iter().filter_map(|item| match item {
            MountItem::ViewStyle { id, style } => Some((*id, style)),
            _ => None,
        });
        // The ground is the one view that ever asks for the blur, so the first one asked for.
        let id = *ground.get_or_insert_with(|| {
            styles
                .clone()
                .find_map(|(id, style)| style.windows_backdrop.map(|_| id))
                .expect("the ground asks for the blur at first")
        });
        let (_, style) = styles
            .rfind(|(node, _)| *node == id)
            .expect("the ground's style");
        seen.push((style.background_color.0, style.windows_backdrop.is_some()));
        assert!(
            !items
                .iter()
                .any(|item| matches!(item, MountItem::Remove { id: gone } | MountItem::Delete { id: gone } if *gone == id)),
            "the open ground repaints in place"
        );
    }
    // Dusk's `glass`, #121218 at 80%, over the blur; its `background`, #14131C, without.
    let (glass, solid) = ((0x1212_18CC, true), (0x1413_1CFF, false));
    assert_eq!(seen, [glass, solid, glass, solid, glass]);
}
