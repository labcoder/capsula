//! Kumo's view mounted on `NativeShell`'s core with no window and no GPU: what it asks of the frame
//! clock, what it sends the renderer, and what a step of the core allocates.

use std::time::{Duration, SystemTime};

use kumochi_shell_core::presence::geometry::Position;
use kumochi_shell_core::presence::geometry::peek::Visibility;
use kumochi_shell_core::presence::kumo::Facts;
use nsh_core::element::{
    Component, IntoElement, NoEvent, ParentElement, Props, Root, Scope, signal, spawn, timer, view,
};
use nsh_core::time::{Clock, ClockGuard, FRAME, Instant};
use nsh_core::{ApproxTextEngine, Core, MountItem, Points, Size};

use super::Preset;
use super::view::on_peek;
use crate::platform::counting;
use crate::platform::shell::{DockGeometry, Told};
use crate::ui::theme;

/// A preset's name and, if the peek closes, the milliseconds until it does.
#[derive(Clone, PartialEq, Props)]
struct PeekProps {
    preset: String,
    close_after_ms: Option<u64>,
}

/// The open peek on a placed dock, as the dock's view mounts it.
struct Peek;

impl Component for Peek {
    type Props = PeekProps;
    type Event = NoEvent;

    fn view(props: PeekProps, _: Scope<NoEvent>) -> impl IntoElement {
        let open = open();
        let geometry = signal(Some(open));
        if let Some(after) = props.close_after_ms {
            spawn(async move {
                timer(Duration::from_millis(after)).await;
                geometry.set(Some(DockGeometry {
                    visibility: Some(Visibility::Rest),
                    ..open
                }));
            });
        }
        let facts = signal(Told::only(Facts::READY));
        view().children(on_peek(facts, geometry, Preset::parse(&props.preset)))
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
fn mount(preset: &str, close_after_ms: Option<u64>) -> (Mounted, Vec<MountItem>) {
    let clock = Clock::manual(SystemTime::UNIX_EPOCH);
    // An hour ahead of the system's clock, so a step that read that one comes before the mount.
    clock.advance_to(clock.now() + Duration::from_secs(3600));
    let time = clock.enter();
    let mut core = Core::new(ApproxTextEngine, Size::new(Points(404.0), Points(188.0)));
    core.set_tokens(theme::tokens().expect("the theme reads"));
    let preset = preset.to_owned();
    core.mount_root(&Root::new::<Peek>(move || PeekProps {
        preset: preset.clone(),
        close_after_ms,
    }));
    let items = core.commit().map(|batch| batch.items).unwrap_or_default();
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
        self.core
            .commit()
            .map(|batch| batch.items)
            .unwrap_or_default()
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

#[test]
fn the_dimmed_plain_kumo_has_darker_fills_and_stays_opaque() {
    let fills = |preset| {
        let (_, items) = mount(preset, None);
        items
            .iter()
            .filter_map(|item| match item {
                MountItem::ViewStyle { style, .. } => {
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
    let (mut peek, first) = mount("working", None);
    assert_eq!(texts(&first), ["Working"]);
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
    let (_, first) = mount("working", None);
    let [Some(sent)] = <[_; 1]>::try_from(layers(&first)).expect("one shader view") else {
        panic!("the cloud has a layer to draw");
    };
    // `kumo.wgsl` reads 18 words of four numbers: the pose's eight, then `K`, `REACH` and the
    // three of `PUFF`, then the palette's five. The peek's Kumo is 64 points wide.
    let place = super::place(open(), Some(64.0)).expect("the peek holds Kumo");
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
    let (mut peek, first) = mount("quiet", None);
    assert_eq!(texts(&first), ["Quiet"]);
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
    let (mut peek, _) = mount("working", Some(2000));
    // The close's timer starts on the first step, so two seconds on is the 121st: moving until
    // then, and past the warm-up.
    for _ in 0..120 {
        peek.step();
    }
    assert!(peek.core.wants_frame());
    let closing = peek.step();
    assert!(!closing.is_empty() && layers(&closing).iter().all(Option::is_none));
    assert!(!peek.core.wants_frame());
    assert_eq!(peek.core.next_task_timer(), None);
    assert!(peek.step().is_empty());
}

#[test]
fn a_still_done_turns_ready_at_its_deadline_and_a_peek_closed_before_it_drops_the_timer() {
    let (mut peek, first) = mount("done:still", None);
    assert_eq!(texts(&first), ["Done"]);
    // Done lasts a second and a half from the mount, and the 90th frame is the first past it.
    let ends = peek.at + Duration::from_millis(1500);
    for step in 0..89 {
        assert!(texts(&peek.step()).is_empty(), "step {step}");
    }
    assert_eq!(peek.core.next_task_timer(), Some(ends));
    assert_eq!(texts(&peek.step()), ["Ready"]);
    // A peek closed a second in, on its 61st step, takes Done's timer with it: the next one due
    // is the warm-up's, later than Done's end, and nothing turns Ready.
    let (mut peek, _) = mount("done:still", Some(1000));
    let ends = peek.at + Duration::from_millis(1500);
    for _ in 0..61 {
        peek.step();
    }
    assert!(peek.core.next_task_timer().is_some_and(|due| due > ends));
    for step in 61..95 {
        assert!(texts(&peek.step()).is_empty(), "step {step}");
    }
    assert_eq!(peek.core.next_task_timer(), None);
}

/// The most a moving step of the core may allocate, frame, tasks and commit together: what it
/// makes at this pin. `NativeShell` applies every bound uniform of a view again when one changes,
/// each on a copy of them all, so this view binds one.
const BUDGET: u64 = 65;

#[test]
fn a_moving_step_stays_in_its_allocation_budget_and_a_settled_kumo_allocates_nothing() {
    let (mut peek, _) = mount("working", None);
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
    let (mut quiet, _) = mount("quiet", None);
    for _ in 0..120 {
        quiet.step();
    }
    let before = counting::made();
    assert!(quiet.step().is_empty());
    assert_eq!(counting::made() - before, 0);
}
