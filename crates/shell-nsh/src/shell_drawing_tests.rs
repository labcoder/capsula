//! The pump with the drawing owner in place of the refuser: its three routes, its one timer and
//! what each event owes the drawing, over a fake stage.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Wake, Waker};

use kumochi_protocol::message::{DataToShell, Incarnation, SceneId};
use kumochi_render::fixture::{self, Asked};
use kumochi_render::limits::SINK_EVENTS;
use kumochi_render::{EventSink, Outcome};
use kumochi_shell_core::link::Session;
use kumochi_shell_core::presenter::fixture::{RUN, Shaper, commit_frame, header, rect};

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

/// The routes' far ends, the fake stage, what the pump asked, and the deadlines it set timers for.
struct Rig {
    links: Sender<LinkEvent>,
    natives: Sender<NativeEvent>,
    sink: Sink,
    stage: fixture::Stage,
    controls: Receiver<ControlToBrain>,
    acts: Rc<RefCell<Vec<&'static str>>>,
    timers: Rc<RefCell<Vec<Instant>>>,
}

/// A pump over a drawing shell whose host is shown, its open's receipt already on the stage
/// route, and whose preparations run inline and come back on the native route.
fn pump() -> (Rig, impl Future<Output = ()>) {
    let (links, link_events) = async_channel::unbounded();
    let (natives, native_events) = async_channel::unbounded();
    let (sink, stage_events) = route();
    let (painter, stage) = fixture::painter();
    let prepared = natives.clone();
    let spawn: crate::drawing::Spawn = Box::new(move |work| {
        let done = work(&mut Shaper);
        prepared
            .try_send(NativeEvent::Prepared(Box::new(done)))
            .expect("the native route is open");
    });
    let mut drawings = Drawings::new(staged(), painter, spawn);
    let (host, request) = drawings.show();
    assert_eq!(stage.controls(), [Asked::Open { host, request }]);
    assert!(sink.post(stage.opened(host, request)).is_ok());
    let mut link = LinkHandle::detached();
    let controls = link.record_controls();
    let shell = Shell::drawing(link.clone(), drawings);
    let acts = Rc::new(RefCell::new(Vec::new()));
    let timers = Rc::new(RefCell::new(Vec::new()));
    let (done, set) = (Rc::clone(&acts), Rc::clone(&timers));
    let timer = move |at| {
        set.borrow_mut().push(at);
        std::future::pending()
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
        controls,
        acts,
        timers,
    };
    (rig, running)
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
    let (rig, running) = pump();
    let mut running = pin!(running);
    let (_session, open) = connected(1);
    rig.send(open);
    rig.send([
        scene(1, begin(A), 10),
        scene(1, commit_frame(A, 0, rect("a")), 20),
    ]);
    drain(running.as_mut());
    let mut answered = 0;
    while answered < 16
        && let Some(event) = rig.stage.answer(Outcome::Presented, None)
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
    let _asked = rig.stage.controls();
    rig.send([LinkEvent::State(LinkState::Reconnecting)]);
    drain(running.as_mut());
    let cut = rig.stage.controls();
    let behind = rig.stage.answer(Outcome::Presented, None).is_none();
    let timers = rig.timers.borrow().clone();
    assert!(answered >= 1, "the step was painted");
    assert_eq!(shown, 1);
    assert!(matches!(cut[..], [Asked::Barrier { .. }]), "{cut:?}");
    assert!(behind, "nothing is painted behind the cut");
    assert!(!timers.is_empty(), "the step's watchdog set a timer");
    assert!(
        timers.windows(2).all(|pair| pair[0] != pair[1]),
        "a timer is set again only for a new deadline: {timers:?}"
    );
}

#[test]
fn each_route_takes_one_turn_a_poll_with_the_stage_attached() {
    let (rig, running) = pump();
    for _ in 0..1000 {
        rig.natives.try_send(NativeEvent::Due).expect("unbounded");
    }
    let flood = SINK_EVENTS - 1;
    for _ in 0..flood {
        assert!(rig.sink.post(rig.stage.tick(None)).is_ok());
    }
    let mut running = pin!(running);
    assert_eq!(poll(running.as_mut()), Poll::Pending);
    assert_eq!(
        (rig.natives.len(), rig.sink_len()),
        (998, flood),
        "the open's receipt, then a native event, the stage's next and another native event"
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
        .stage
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
