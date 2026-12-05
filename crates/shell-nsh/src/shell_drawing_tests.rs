//! The pump with the drawing owner in place of the refuser: its three routes, its one timer and
//! what each event owes the drawing, over a fake stage.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Wake, Waker};

use kumochi_protocol::message::{DataToShell, Incarnation, SceneId};
use kumochi_render::fixture::{self, Asked};
use kumochi_render::limits::SINK_EVENTS;
use kumochi_render::{EventSink, HostId, Outcome, RequestId};
use kumochi_shell_core::link::Session;
use kumochi_shell_core::presenter::fixture::{RUN, Shaper, arrive, commit_frame, header, rect};
use kumochi_shell_core::presenter::owner::{self, Port};

use super::*;
use crate::drawing::tests::staged;
use crate::drawing::{Sink, route};

const A: SceneId = SceneId(1);

/// Counts its wakes.
#[derive(Default)]
struct Wakes(AtomicUsize);

impl Wake for Wakes {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// The deadlines the pump set timers for and dropped them at, and the one the test fired.
#[derive(Default)]
struct Timers {
    set: RefCell<Vec<Instant>>,
    dropped: RefCell<Vec<Instant>>,
    fired: Cell<Option<Instant>>,
}

/// One of the pump's timers: ready once the test fires its deadline, noted when dropped.
struct Timer {
    at: Instant,
    timers: Rc<Timers>,
}

impl Future for Timer {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        if self.timers.fired.get() == Some(self.at) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.timers.dropped.borrow_mut().push(self.at);
    }
}

/// The routes' far ends, the fake stage, what the pump asked, and its timers.
struct Rig {
    links: Sender<LinkEvent>,
    natives: Sender<NativeEvent>,
    sink: Rc<Sink>,
    stage: Rc<fixture::Stage>,
    /// An event the root's quit posts on the stage route, and whether the route took it.
    at_quit: Rc<RefCell<(Option<kumochi_render::Event>, Option<bool>)>>,
    cut_at_quit: Rc<Cell<Option<bool>>>,
    opened: kumochi_render::Event,
    controls: Receiver<ControlToBrain>,
    acts: Rc<RefCell<Vec<&'static str>>>,
    timers: Rc<Timers>,
}

/// A pump over a drawing shell whose host is shown, its open's receipt already on the stage
/// route, and whose preparations run inline and come back on the native route.
fn pump() -> (Rig, impl Future<Output = ()>) {
    let (mut rig, running) = unopened();
    let tick = rig.stage().tick(None);
    let opened = std::mem::replace(&mut rig.opened, tick);
    assert!(rig.sink.post(opened).is_ok());
    (rig, running)
}

/// The same with the open's receipt held in `opened`, not yet posted.
fn unopened() -> (Rig, impl Future<Output = ()>) {
    rigged(Host::Ahead, None)
}

/// A pump whose host opens only when the first visible sample asks, as in production.
fn closed() -> (Rig, impl Future<Output = ()>) {
    rigged(Host::Asked, None)
}

/// When the pump's host opens.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Host {
    /// Before the pump runs, its receipt held in `opened`.
    Ahead,
    /// When a visible sample asks for it.
    Asked,
    /// The painter's stage route is gone before the pump starts.
    Closed,
}

/// The pump, its host opened as `host` says.
fn rigged(host: Host, admitted_at: Option<Instant>) -> (Rig, impl Future<Output = ()>) {
    let (links, link_events) = async_channel::unbounded();
    let (natives, native_events) = async_channel::unbounded();
    let (sink, stage_events) = route();
    let sink = Rc::new(sink);
    let at_quit = Rc::new(RefCell::new((None, None)));
    let (quitting, late) = (Rc::clone(&sink), Rc::clone(&at_quit));
    let (painter, stage) = fixture::painter();
    let painter = if host == Host::Closed {
        let mut closed = fixture::closed();
        closed.want_tick();
        assert!(closed.closed(), "the stage refused the tick");
        closed
    } else {
        painter
    };
    let stage = Rc::new(stage);
    let stage_at_quit = Rc::downgrade(&stage);
    let cut_at_quit = Rc::new(Cell::new(None));
    let observed_cut = Rc::clone(&cut_at_quit);
    let prepared = natives.clone();
    let spawn: crate::drawing::Spawn = Box::new(move |work| {
        if admitted_at.is_some() {
            return;
        }
        let done = work(&mut Shaper);
        prepared
            .try_send(NativeEvent::Prepared(Box::new(done)))
            .expect("the native route is open");
    });
    let mut drawings = Drawings::new(staged(), painter, spawn);
    let opened = if host == Host::Ahead {
        drawings.open();
        let [(host, request)] = opens(&stage)[..] else {
            panic!("one open is sent");
        };
        stage.opened(host, request)
    } else {
        stage.tick(None)
    };
    let mut link = LinkHandle::detached();
    let controls = link.record_controls();
    let mut shell = Shell::drawing(link.clone(), drawings);
    if let Some(at) = admitted_at {
        seed_admission(&mut shell, at);
    }
    let acts = Rc::new(RefCell::new(Vec::new()));
    let timers = Rc::new(Timers::default());
    let (done, set) = (Rc::clone(&acts), Rc::clone(&timers));
    let timer = move |at| {
        set.set.borrow_mut().push(at);
        Timer {
            at,
            timers: Rc::clone(&set),
        }
    };
    let running = run(
        shell,
        link_events,
        native_events,
        Some(Stage {
            events: stage_events,
            timer,
        }),
        Report::wired(&[]),
        move |act| {
            if matches!(act, Act::Quit) {
                if let Some(stage) = stage_at_quit.upgrade() {
                    observed_cut.set(Some(
                        stage
                            .controls()
                            .iter()
                            .any(|ask| matches!(ask, Asked::Barrier { .. })),
                    ));
                }
                let mut late = late.borrow_mut();
                if let Some(event) = late.0.take() {
                    late.1 = Some(quitting.post(event).is_ok());
                }
            }
            done.borrow_mut().push(match act {
                Act::Quit => "quit",
                Act::End(..) => "end",
                _ => "other",
            });
        },
        |_| {},
    );
    let rig = Rig {
        links,
        natives,
        sink,
        stage,
        at_quit,
        cut_at_quit,
        opened,
        controls,
        acts,
        timers,
    };
    (rig, running)
}

fn seed_admission(shell: &mut Shell, at: Instant) {
    let (_, open) = connected(1);
    for event in open {
        let _opened = shell.apply(event);
    }
    shell.drive(|driver| {
        for frame in [begin(A), commit_frame(A, 0, rect("a"))] {
            let effects = arrive(driver.presenter(), frame, at);
            owner::scene_effects_at(driver, effects, at);
        }
        assert!(
            driver.armed().is_some(),
            "the unfinished admission arms a watchdog"
        );
    });
}

/// The opens the stage was asked for, other requests dropped.
fn opens(stage: &fixture::Stage) -> Vec<(HostId, RequestId)> {
    let asked = stage.controls().into_iter();
    let opens = asked.filter_map(|asked| match asked {
        Asked::Open { host, request, .. } => Some((host, request)),
        _ => None,
    });
    opens.collect()
}

fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

/// Polls until the pump waits with nothing ready, at most a few times.
fn drain<F: Future<Output = ()>>(mut future: Pin<&mut F>) {
    for _ in 0..16 {
        if poll(future.as_mut()).is_ready() {
            return;
        }
    }
}

fn connected(generation: u64) -> (Session, [LinkEvent; 2]) {
    let session = Session::detached(generation, Incarnation(generation));
    let events = [
        LinkEvent::Connected(session.clone()),
        LinkEvent::ScenesV1 {
            generation,
            scenes: Bounded::default(),
        },
    ];
    (session, events)
}

fn scene(generation: u64, frame: DataToShell, bytes: u32) -> LinkEvent {
    LinkEvent::SceneData {
        generation,
        frame: kumochi_scene::deferred::Deferred::new(frame, 0),
        bytes,
    }
}

fn begin(scene: SceneId) -> DataToShell {
    DataToShell::SceneBegin {
        scene,
        header: header(),
    }
}

impl Rig {
    fn send(&self, events: impl IntoIterator<Item = LinkEvent>) {
        for event in events {
            self.links.try_send(event).expect("unbounded");
        }
    }

    fn heard(&self) -> Vec<ControlToBrain> {
        std::iter::from_fn(|| self.controls.try_recv().ok()).collect()
    }

    fn stage(&self) -> &fixture::Stage {
        &self.stage
    }

    fn set(&self) -> Vec<Instant> {
        self.timers.set.borrow().clone()
    }

    fn dropped(&self) -> Vec<Instant> {
        self.timers.dropped.borrow().clone()
    }

    /// Fires an already-due timer without waiting on the wall clock.
    fn fire(&self, at: Instant) {
        assert!(
            at <= Instant::now(),
            "the test must seed an already-due timer"
        );
        self.timers.fired.set(Some(at));
    }
}

#[test]
fn every_frame_earns_its_bytes_once_on_its_own_connection_only() {
    let (rig, running) = pump();
    let (session, open) = connected(1);
    rig.send(open);
    rig.send([
        scene(1, begin(A), 10),
        LinkEvent::Data {
            generation: 1,
            message: DataToShell::RunEnd { run: RUN },
            bytes: 7,
        },
        LinkEvent::Data {
            generation: 2,
            message: DataToShell::RunEnd { run: RUN },
            bytes: 5,
        },
        scene(0, begin(SceneId(2)), 3),
    ]);
    drop(rig.links);
    let mut running = pin!(running);
    drain(running.as_mut());
    assert_eq!(session.granted(), 17);
}

#[test]
fn a_drawing_through_the_pump_is_shown_once_and_cut_when_the_link_leaves() {
    let (rig, running) = closed();
    let mut running = pin!(running);
    let (_session, open) = connected(1);
    rig.send(open);
    rig.send([
        scene(1, begin(A), 10),
        scene(1, commit_frame(A, 0, rect("a")), 20),
    ]);
    drain(running.as_mut());
    let [(host, request)] = opens(rig.stage())[..] else {
        panic!("the visible sample opens the host once");
    };
    assert!(rig.sink.post(rig.stage().opened(host, request)).is_ok());
    drain(running.as_mut());
    let mut answered = 0;
    while answered < 16
        && let Some(event) = rig.stage().answer(Outcome::Presented, None)
    {
        answered += 1;
        assert!(rig.sink.post(event).is_ok());
        drain(running.as_mut());
    }
    let shown = rig
        .heard()
        .into_iter()
        .filter(|control| matches!(control, ControlToBrain::StepShown { .. }))
        .count();
    let _asked = rig.stage().controls();
    rig.send([LinkEvent::State(LinkState::Reconnecting)]);
    drain(running.as_mut());
    let cut = rig.stage().controls();
    let behind = rig.stage().answer(Outcome::Presented, None).is_none();
    let (set, dropped) = (rig.set(), rig.dropped());
    assert!(answered > 0, "the step was painted");
    assert_eq!(shown, 1);
    assert!(
        matches!(cut[..], [Asked::Retire { .. }, Asked::Barrier { .. }]),
        "the empty host retires, then the cut: {cut:?}"
    );
    assert!(behind, "nothing is painted behind the cut");
    assert!(!set.is_empty(), "the step's watchdog set a timer");
    assert!(
        set.windows(2).all(|pair| pair[0] != pair[1]),
        "a timer is set again only for a new deadline: {set:?}"
    );
    assert_eq!(
        dropped,
        set[..set.len() - 1],
        "each timer replaced is dropped"
    );
}

#[test]
fn each_route_takes_one_turn_a_poll_with_the_stage_attached() {
    let (rig, running) = pump();
    let stale = || LinkEvent::Data {
        generation: 9,
        message: DataToShell::RunEnd { run: RUN },
        bytes: 1,
    };
    rig.send((0..1000).map(|_| stale()));
    for _ in 0..1000 {
        rig.natives.try_send(NativeEvent::Due).expect("unbounded");
    }
    let flood = SINK_EVENTS - 1;
    for _ in 0..flood {
        assert!(rig.sink.post(rig.stage().tick(None)).is_ok());
    }
    let mut running = pin!(running);
    let mut taken = Vec::new();
    for _ in 0..2 {
        assert_eq!(poll(running.as_mut()), Poll::Pending);
        taken.push((rig.links.len(), rig.natives.len(), rig.sink_len()));
    }
    assert_eq!(
        taken,
        [(744, 999, flood), (488, 998, flood - 1)],
        "each poll: one batch of 256 link events, one native event, one stage event"
    );
}

#[test]
fn a_link_event_cuts_the_drawing_before_the_next_event_in_its_batch() {
    let (rig, running) = pump();
    let mut running = pin!(running);
    let (_session, open) = connected(1);
    rig.send(open);
    drain(running.as_mut());
    let _prior = rig.stage().controls();
    rig.send([
        LinkEvent::State(LinkState::Reconnecting),
        LinkEvent::State(LinkState::OutputUnavailable),
    ]);
    drain(running.as_mut());
    assert_eq!(
        rig.cut_at_quit.get(),
        Some(true),
        "the root saw the cut before quit"
    );
}

#[test]
fn a_deadline_owed_when_the_pump_starts_is_armed_and_dropped_once_met() {
    let (mut rig, running) = unopened();
    let mut running = pin!(running);
    assert_eq!(poll(running.as_mut()), Poll::Pending);
    let owed = rig.set();
    let tick = rig.stage().tick(None);
    let opened = std::mem::replace(&mut rig.opened, tick);
    assert!(rig.sink.post(opened).is_ok());
    drain(running.as_mut());
    for _ in 0..16 {
        let Some(frame) = rig.stage().answer(Outcome::Presented, None) else {
            break;
        };
        assert!(rig.sink.post(frame).is_ok());
        drain(running.as_mut());
    }
    let (set, dropped) = (rig.set(), rig.dropped());
    assert_eq!(owed.len(), 1, "armed before the pump first waits: {owed:?}");
    assert_eq!(set.first(), owed.first());
    assert_eq!(dropped, set, "every timer is gone once nothing is due");
}

#[test]
fn the_watchdog_comes_through_the_pump_timer_after_the_painter_closed() {
    let at = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .expect("a past admission time");
    let (rig, running) = rigged(Host::Closed, Some(at));
    let mut running = pin!(running);
    drain(running.as_mut());
    assert_eq!(rig.heard(), [], "no failure before the pump timer fires");
    let watchdog = *rig.set().last().expect("the step's watchdog");
    rig.fire(watchdog);
    drain(running.as_mut());
    assert_eq!(rig.heard(), [ControlToBrain::SceneFailed { scene: A }]);
    assert!(rig.dropped().contains(&watchdog), "the fired timer is gone");
}

#[test]
fn the_pump_end_settles_the_queued_stage_events_and_refuses_later_ones() {
    let (rig, running) = pump();
    let mut running = pin!(running);
    assert!(rig.sink.post(rig.stage().tick(None)).is_ok());
    rig.at_quit.borrow_mut().0 = Some(rig.stage().tick(None));
    rig.links.close();
    assert_eq!(poll(running.as_mut()), Poll::Ready(()));
    assert_eq!(
        (rig.sink_len(), rig.at_quit.borrow().1),
        (0, Some(false)),
        "a post after the drain, while the pump still runs, comes back to the stage"
    );
}

#[test]
fn the_pump_with_the_stage_attached_never_wakes_itself_at_rest() {
    let (rig, running) = pump();
    let wakes = Arc::new(Wakes::default());
    let noted = Waker::from(Arc::clone(&wakes));
    let mut cx = Context::from_waker(&noted);
    let mut running = pin!(running);
    let mut quiet = || quiet(running.as_mut(), &mut cx, &wakes);
    assert!(quiet(), "the open's receipt and the frame it owed");
    let frame = rig
        .stage()
        .answer(Outcome::Presented, None)
        .expect("the owed frame");
    assert!(rig.sink.post(frame).is_ok());
    let settled = (0..4).any(|_| quiet());
    assert!(settled && quiet(), "no wake of its own at rest");
    assert_eq!((rig.acts.borrow().len(), rig.sink_len()), (0, 0));
}

/// Polls once: true when the pump waited without waking itself.
fn quiet<F: Future>(running: Pin<&mut F>, cx: &mut Context<'_>, wakes: &Wakes) -> bool {
    let before = wakes.0.load(Ordering::Relaxed);
    running.poll(cx).is_pending() && wakes.0.load(Ordering::Relaxed) == before
}

impl Rig {
    fn sink_len(&self) -> usize {
        self.sink.len()
    }
}

/// The stage the drawing owner last gave its drawings.
fn drawn_stage(shell: &Shell) -> Option<kumochi_scene::geom::Rect> {
    let Scenes::Drawn(drawings) = &shell.scenes else {
        panic!("the drawing owner");
    };
    drawings.stage()
}

#[test]
fn a_settled_dock_reaches_the_drawings_and_an_unconfirmed_one_keeps_their_stage() {
    let (painter, _stage) = fixture::painter();
    let drawings = Drawings::new(staged(), painter, Box::new(|_| {}));
    let mut shell = Shell::drawing(LinkHandle::detached(), drawings);
    let position = kumochi_shell_core::presence::geometry::Position::BottomCenter;
    let g = DockGeometry::new(position, [0, 0, 2560, 1400], 1.0, None).expect("a dock fits");
    let now = Instant::now();
    shell.native(NativeEvent::DockPlaced(Some(g)), now);
    let settled = drawn_stage(&shell);
    shell.native(NativeEvent::DockPlaced(None), now);
    // Above the bottom-centre dock, clear of Kumo's square at 1,214, inside the 32-pixel margin.
    let above = kumochi_scene::geom::Rect {
        origin: kumochi_scene::geom::Vec2::new(32.0, 32.0),
        size: kumochi_scene::geom::Vec2::new(2496.0, 1150.0),
    };
    assert_eq!((settled, drawn_stage(&shell)), (Some(above), Some(above)));
}
