//! One turn of a stage built by hand, with no thread, and the real thread behind `Renderer::new`.
//! On Windows a host is a real hidden window the stage makes and destroys, under the device lock:
//! a stage built by hand draws on the software adapter, and the real thread opens the machine's
//! default adapter, as the product does. Elsewhere every open answers `Window` with nothing left.

#[cfg(windows)]
use std::{
    ptr,
    sync::{
        atomic::{AtomicBool, AtomicUsize},
        mpsc::RecvTimeoutError,
    },
    thread,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    time::{Duration, Instant},
};

use kumochi_protocol::message::SceneId;
#[cfg(windows)]
use kumochi_scene::{display::Prim, geom::Vec2};
#[cfg(windows)]
use windows::Win32::Foundation::HWND;

use super::{FAMILY, filler};
use crate::{
    BatchLease, Cursor, Event, EventSink, Exit, FrameLease, GeometryId, HostFailure, HostId, Open,
    OpenFailure, Opened, Outcome, Refusal, RenderCache, Renderer, Report, RequestId, Shutdown,
    SubmissionId, Tick,
    handle::REFUSE_SPAWN,
    limits::PICTURES,
    stage::{Control, Signal, Stage, Submission, Timer, Turn, fresh, queues},
};
#[cfg(windows)]
use crate::{
    BuildInput, Drawn, Failure, FrameBuf, Gpu, HostEnd, Mesh, Sheet, Swap, View,
    limits::{GPU_BUDGET, MAX_IN_FLIGHT, UPLOADED},
    stage::{Raster, Step, TRACE, Woke, dispatch, probe},
};

/// None in a copy of the test binary that runs one case alone: the lock is a device of its own
/// on the same adapter, and it would keep a removed Direct3D 12 device from ever being let go.
#[cfg(windows)]
type Lock = Option<std::sync::MutexGuard<'static, crate::Gpu>>;
#[cfg(not(windows))]
type Lock = ();

/// A route that holds twelve events.
struct Route(SyncSender<Event>);

impl EventSink for Route {
    fn post(&self, event: Event) -> Result<(), Event> {
        self.0
            .try_send(event)
            .map_err(|(TrySendError::Full(event) | TrySendError::Disconnected(event))| event)
    }
}

/// A route that takes the `first` events, refuses every later one and counts the calls.
struct Accepting {
    route: SyncSender<Event>,
    first: u32,
    calls: Arc<AtomicU32>,
}

impl EventSink for Accepting {
    fn post(&self, event: Event) -> Result<(), Event> {
        if self.calls.fetch_add(1, Ordering::Relaxed) >= self.first {
            return Err(event);
        }
        Route(self.route.clone()).post(event)
    }
}

/// A route that refuses every event and counts the calls.
struct Refusing(Arc<AtomicU32>);

impl EventSink for Refusing {
    fn post(&self, event: Event) -> Result<(), Event> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Err(event)
    }
}

/// The owner's ends of the queues, the stage and its route. Fields drop in this order, so the
/// stage's guard runs before the device lock is let go.
pub(super) struct Rig {
    frames: SyncSender<Submission>,
    controls: SyncSender<Control>,
    renderer: u64,
    #[cfg(windows)]
    signal: Arc<Signal>,
    pub(super) stage: Stage,
    events: Receiver<Event>,
    _lock: Lock,
}

fn rig_with(sink: Box<dyn EventSink>, events: Receiver<Event>) -> Rig {
    rig_on(sink, events, FAMILY)
}

/// A rig whose stage shapes labels in `family`.
fn rig_on(sink: Box<dyn EventSink>, events: Receiver<Event>, family: &str) -> Rig {
    #[cfg(windows)]
    let lock = std::env::var_os(super::gpu::surface::CHILD)
        .is_none()
        .then(super::gpu::shared);
    #[cfg(not(windows))]
    let lock = ();
    let renderer = fresh();
    let (frames, controls, inbox) = queues(renderer);
    let signal = Arc::new(Signal::new().expect("an event"));
    let timer = Timer::new().expect("a timer");
    #[cfg_attr(
        not(windows),
        expect(unused_mut, reason = "only Windows lends a device")
    )]
    let mut stage = Stage::new(inbox, sink, Arc::clone(&signal), timer, family.to_owned());
    #[cfg(windows)]
    stage.lend(crate::Gpu::software(GPU_BUDGET).expect("Direct3D 12's software adapter"));
    Rig {
        frames,
        controls,
        renderer,
        #[cfg(windows)]
        signal,
        stage,
        events,
        _lock: lock,
    }
}

pub(super) fn rig() -> Rig {
    let (route, events) = sync_channel(12);
    rig_with(Box::new(Route(route)), events)
}

impl Rig {
    pub(super) fn send(&self, control: Control) {
        self.controls
            .try_send(control)
            .expect("a free control slot");
    }

    /// Queues a frame listing one picture for `host`.
    fn submit(&self, host: HostId, input: Option<BatchLease>) -> SubmissionId {
        let mut buf = FrameLease::new(self.renderer);
        let listed = buf.picture(SceneId(1), GeometryId(1), None, |list| {
            list.push(filler(0, 0, 3))
        });
        assert_eq!(listed, Ok(true));
        self.queue(host, buf, input)
    }

    /// Queues a frame for `host` listing each `(scene, view, hold)` whole.
    fn list(
        &self,
        host: HostId,
        pictures: &[(u64, &RenderCache, Option<Instant>)],
        input: Option<BatchLease>,
    ) -> SubmissionId {
        let mut buf = FrameLease::new(self.renderer);
        for &(scene, view, hold) in pictures {
            let listed = buf.picture(SceneId(scene), view.id(), hold, |list| {
                list.push(super::filler_for(view, 0))
            });
            assert_eq!(listed, Ok(true));
        }
        self.queue(host, buf, input)
    }

    fn queue(&self, host: HostId, buf: FrameLease, input: Option<BatchLease>) -> SubmissionId {
        let id = SubmissionId::next();
        let submission = Submission {
            host,
            id,
            buf,
            input,
        };
        self.frames.try_send(submission).expect("a free frame slot");
        id
    }

    /// A batch of each view from the first primitive.
    fn batch(&self, views: &[&RenderCache]) -> BatchLease {
        let mut batch = BatchLease::new(self.renderer);
        for view in views {
            assert_eq!(batch.add(view, Cursor::START), Ok(None), "the view fits");
        }
        batch
    }

    /// The host's swap chain's count of presents.
    #[cfg(windows)]
    fn presents(&mut self) -> u32 {
        self.stage.direct().1.swap_chain()[0]
    }

    /// The device's free geometry slots.
    #[cfg(windows)]
    fn free(&mut self) -> usize {
        self.stage.direct().0.free_tables()
    }

    pub(super) fn turn(&mut self) -> Turn {
        self.stage.turn(&Instant::now)
    }

    pub(super) fn reports(&self) -> Vec<Report> {
        reports(&self.events)
    }
}

/// Every event the route holds. A frame lease rides exactly a `Frame`, a batch only one and only
/// wiped.
fn reports(events: &Receiver<Event>) -> Vec<Report> {
    events
        .try_iter()
        .map(|event| {
            let (report, frame, input) = event.into_parts();
            let carries = matches!(report, Report::Frame { .. });
            assert_eq!(
                frame.is_some(),
                carries,
                "a frame lease rides a frame: {report:?}"
            );
            assert!(
                input.is_none_or(|batch| carries && batch.is_empty()),
                "a batch rides a frame, wiped: {report:?}"
            );
            report
        })
        .collect()
}

/// A one-object geometry staged as `id`: a bordered square.
fn shape(id: u64) -> RenderCache {
    super::cache(id, 1, &[super::bordered([4.0, 4.0], 0.0, 1.0)])
}

/// What each frame answered: its pictures' outcomes and the parts taken.
#[cfg(windows)]
fn answers(reports: &[Report]) -> Vec<([Option<Outcome>; PICTURES], Option<u32>)> {
    reports
        .iter()
        .filter_map(|report| match *report {
            Report::Frame {
                outcomes, taken, ..
            } => Some((outcomes, taken)),
            _ => None,
        })
        .collect()
}

/// `outcomes` by the frame's places.
#[cfg(windows)]
fn earned(outcomes: &[Outcome]) -> [Option<Outcome>; PICTURES] {
    let mut all = [None; PICTURES];
    for (place, outcome) in all.iter_mut().zip(outcomes) {
        *place = Some(*outcome);
    }
    all
}

fn dropped() -> [Option<Outcome>; PICTURES] {
    let mut outcomes = [None; PICTURES];
    outcomes[0] = Some(Outcome::Dropped);
    outcomes
}

#[test]
fn every_control_taken_gets_one_report_in_the_order_sent() {
    let mut rig = rig();
    let [barrier, open, retire] = [RequestId::next(), RequestId::next(), RequestId::next()];
    let (host, other) = (HostId::next(), HostId::next());
    rig.send(Control::Barrier {
        request: barrier,
        keep: [None; PICTURES],
        swap: None,
    });
    rig.send(Control::Open {
        open: Open::default(),
        request: open,
        host,
    });
    rig.send(Control::Retire {
        request: retire,
        host: other,
    });
    rig.send(Control::Tick);
    let start = Instant::now();
    let first = rig.stage.turn(&|| start);
    let taken = rig.reports();
    let Turn::Idle(Some(due)) = first else {
        panic!("a wanted tick is due: {first:?}");
    };
    #[cfg(not(windows))]
    assert_eq!(
        due,
        start + Duration::from_micros(16_667),
        "a sixtieth of a second on, with no refresh to read"
    );
    let at_due = (rig.stage.turn(&|| due), rig.reports());
    let after = (rig.stage.turn(&|| due), rig.reports());
    #[cfg(windows)]
    let result = Ok(rig.stage.window().expect("a live host").opened());
    #[cfg(not(windows))]
    let result = Err(OpenFailure {
        kind: HostFailure::Window,
        gone: true,
    });
    assert_eq!(
        taken,
        [
            Report::Barrier {
                request: barrier,
                cleared: false
            },
            Report::Opened {
                request: open,
                host,
                result
            },
            Report::Retired {
                request: retire,
                host: other,
                gone: true
            },
        ]
    );
    let (late, ticks) = at_due;
    let ticked = matches!(ticks[..], [Report::Tick(Tick { at, .. })] if at == due);
    assert_eq!((late, ticked), (Turn::Idle(None), true), "{ticks:?}");
    assert_eq!(after, (Turn::Idle(None), Vec::new()));
}

#[test]
fn a_retire_queued_behind_an_open_for_its_host_is_answered_after_it() {
    let mut rig = rig();
    let host = HostId::next();
    let [open, retire] = [RequestId::next(), RequestId::next()];
    rig.send(Control::Open {
        open: Open::default(),
        request: open,
        host,
    });
    rig.send(Control::Retire {
        request: retire,
        host,
    });
    let turn = rig.turn();
    let reports = rig.reports();
    let [
        Report::Opened {
            request: first,
            host: opened,
            result,
        },
        Report::Retired {
            request: second,
            host: retired,
            gone,
        },
    ] = reports[..]
    else {
        panic!("an open, then a retire: {reports:?}");
    };
    assert_eq!(
        (turn, first, opened, result.is_ok(), second, retired, gone),
        (
            Turn::Idle(None),
            open,
            host,
            cfg!(windows),
            retire,
            host,
            true
        )
    );
}

#[test]
fn a_barrier_answers_every_queued_frame_dropped_before_its_receipt() {
    let mut rig = rig();
    let host = HostId::next();
    let mut batch = BatchLease::new(rig.renderer);
    batch
        .begin(GeometryId(2), Cursor::START)
        .expect("a part begins");
    let ids = [
        rig.submit(host, Some(batch)),
        rig.submit(host, None),
        rig.submit(host, None),
    ];
    let barrier = RequestId::next();
    rig.send(Control::Barrier {
        request: barrier,
        keep: [None; PICTURES],
        swap: None,
    });
    let turn = rig.turn();
    let reports = rig.reports();
    let seen: Vec<_> = reports
        .iter()
        .map(|report| match *report {
            Report::Frame {
                submission,
                outcomes,
                taken,
                ..
            } => Some((submission, outcomes, taken)),
            _ => None,
        })
        .collect();
    assert_eq!(
        seen,
        [
            Some((ids[0], dropped(), Some(0))),
            Some((ids[1], dropped(), None)),
            Some((ids[2], dropped(), None)),
            None,
        ]
    );
    assert_eq!(
        (reports[3], turn),
        (
            Report::Barrier {
                request: barrier,
                cleared: false
            },
            Turn::Idle(None)
        )
    );
}

#[test]
fn a_wanted_tick_rides_the_frame_taken_at_its_due_and_is_not_sent_again() {
    let mut rig = rig();
    rig.send(Control::Tick);
    let start = Instant::now();
    let first = rig.stage.turn(&|| start);
    let Turn::Idle(Some(due)) = first else {
        panic!("a wanted tick is due: {first:?}");
    };
    let submission = rig.submit(HostId::next(), None);
    let turns = [rig.stage.turn(&|| due), rig.stage.turn(&|| due)];
    let reports = rig.reports();
    assert_eq!(turns, [Turn::Again, Turn::Idle(None)]);
    let rode = matches!(
        reports[..],
        [Report::Frame { submission: answered, tick: Some(Tick { at, .. }), .. }]
            if answered == submission && at == due
    );
    assert!(rode, "{reports:?}");
}

#[test]
fn after_a_refused_post_the_stage_acts_on_nothing_more_and_posts_nothing() {
    let calls = Arc::new(AtomicU32::new(0));
    let mut rig = rig_with(Box::new(Refusing(Arc::clone(&calls))), sync_channel(1).1);
    rig.send(Control::Barrier {
        request: RequestId::next(),
        keep: [None; PICTURES],
        swap: None,
    });
    rig.send(Control::Open {
        open: Open::default(),
        request: RequestId::next(),
        host: HostId::next(),
    });
    let turn = rig.turn();
    #[cfg(windows)]
    let held = rig.stage.window().is_some();
    #[cfg(not(windows))]
    let held = false;
    let Rig { stage, .. } = rig;
    drop(stage);
    assert_eq!(
        (turn, held, calls.load(Ordering::Relaxed)),
        (Turn::End, false, 1)
    );
}

#[test]
fn the_guard_stops_through_its_own_inbox_with_its_host_gone() {
    let mut rig = rig();
    let host = HostId::next();
    rig.send(Control::Open {
        open: Open::default(),
        request: RequestId::next(),
        host,
    });
    rig.turn();
    let opened = rig.reports().len();
    #[cfg(windows)]
    let hwnd = rig.stage.window().and_then(|window| window.handle());
    let Rig {
        stage,
        events,
        renderer,
        ..
    } = rig;
    drop(stage);
    let stopped: Vec<_> = events
        .try_iter()
        .map(|event| (event.renderer(), *event.as_report()))
        .collect();
    let named = cfg!(windows).then_some(host);
    assert_eq!(
        (opened, stopped),
        (
            1,
            vec![(
                renderer,
                Report::Stopped {
                    host: named,
                    gone: true
                }
            )]
        )
    );
    #[cfg(windows)]
    assert!(!probe::exists(hwnd.expect("a window was made")));
}

/// A stage holding one open host.
#[cfg(windows)]
pub(super) fn opened() -> (Rig, HostId, HWND) {
    let mut rig = rig();
    let (host, hwnd) = open(&mut rig);
    (rig, host, hwnd)
}

/// Opens a host on `rig`'s stage.
#[cfg(windows)]
fn open(rig: &mut Rig) -> (HostId, HWND) {
    let host = HostId::next();
    rig.send(Control::Open {
        open: Open::default(),
        request: RequestId::next(),
        host,
    });
    rig.turn();
    let reports = rig.reports();
    assert!(
        matches!(reports[..], [Report::Opened { result: Ok(_), .. }]),
        "{reports:?}"
    );
    let hwnd = rig
        .stage
        .window()
        .and_then(|window| window.handle())
        .expect("a live window");
    // The show leaves a paint for the next dispatch; take it, so a later wait sees only what the
    // test sends.
    let _seen = dispatch();
    (host, hwnd)
}

/// Makes the held window remember a display at twice the scale, so every display read differs.
#[cfg(windows)]
pub(super) fn elsewhere(rig: &mut Rig) {
    let window = rig.stage.window().expect("a live host");
    let opened = window.opened();
    window.pretend(Opened {
        scale: opened.scale * 2.0,
        size: opened.size,
        excluded: None,
    });
}

#[cfg(windows)]
#[test]
fn a_host_closed_from_outside_ends_once_and_retires_gone() {
    let (mut rig, host, hwnd) = opened();
    probe::close(hwnd);
    let turns = [rig.turn(), rig.turn()];
    let ended = rig.reports();
    let retire = RequestId::next();
    rig.send(Control::Retire {
        request: retire,
        host,
    });
    rig.turn();
    assert_eq!(
        (turns, ended, rig.reports()),
        (
            [Turn::Idle(None); 2],
            vec![Report::Ended {
                host,
                why: HostEnd::Window
            }],
            vec![Report::Retired {
                request: retire,
                host,
                gone: true
            }]
        )
    );
}

#[cfg(windows)]
#[test]
fn a_display_unlike_the_open_is_read_after_a_wait_not_every_turn_and_ends_the_host_once() {
    let (mut rig, host, _) = opened();
    elsewhere(&mut rig);
    let unslept = (rig.turn(), rig.reports());
    let mut woke = Vec::new();
    let mut ended = Vec::new();
    for _ in 0..2 {
        rig.signal.raise();
        woke.push(rig.stage.sleep(None, Instant::now()));
        rig.turn();
        ended.push(rig.reports());
    }
    let display = Report::Ended {
        host,
        why: HostEnd::Display,
    };
    assert_eq!(
        (unslept, woke, ended),
        (
            (Turn::Idle(None), Vec::new()),
            vec![Some(Woke::Signal); 2],
            vec![vec![display], Vec::new()]
        )
    );
}

#[cfg(windows)]
#[test]
fn a_display_change_the_window_notes_is_read_without_a_wait() {
    let (mut rig, host, hwnd) = opened();
    elsewhere(&mut rig);
    probe::display(hwnd);
    rig.turn();
    assert_eq!(
        rig.reports(),
        [Report::Ended {
            host,
            why: HostEnd::Display
        }]
    );
}

#[cfg(windows)]
#[test]
fn an_ended_host_is_not_ended_again_when_its_window_goes() {
    let (mut rig, host, hwnd) = opened();
    elsewhere(&mut rig);
    probe::display(hwnd);
    rig.turn();
    let ended = rig.reports();
    probe::close(hwnd);
    rig.turn();
    assert_eq!(
        (ended, rig.reports(), probe::exists(hwnd)),
        (
            vec![Report::Ended {
                host,
                why: HostEnd::Display
            }],
            Vec::new(),
            false
        )
    );
}

#[cfg(windows)]
#[test]
fn a_blank_that_fails_as_the_host_ends_destroys_the_window() {
    let (mut rig, host, hwnd) = opened();
    elsewhere(&mut rig);
    rig.stage.window().expect("a live host").unbind();
    probe::display(hwnd);
    rig.turn();
    assert_eq!(
        (rig.reports(), probe::exists(hwnd)),
        (
            vec![Report::Ended {
                host,
                why: HostEnd::Display
            }],
            false
        )
    );
}

#[cfg(windows)]
#[test]
fn a_blank_that_fails_at_a_retire_still_leaves_no_window() {
    let (mut rig, host, hwnd) = opened();
    rig.stage.window().expect("a live host").unbind();
    let retire = RequestId::next();
    rig.send(Control::Retire {
        request: retire,
        host,
    });
    trace();
    rig.turn();
    assert_eq!(
        (rig.reports(), probe::exists(hwnd), traced()),
        (
            vec![Report::Retired {
                request: retire,
                host,
                gone: true
            }],
            false,
            vec![Step::Destroy, Step::Release, Step::Destroy]
        ),
        "the window goes before the release's wait"
    );
}

/// The attach after the surface can't be made to fail: the target is bound inside
/// `Window::open`, so only the refused surface is driven here.
#[cfg(windows)]
#[test]
fn a_refused_surface_leaves_no_window_and_open_retire_open_then_succeeds() {
    let mut rig = rig();
    let records = crate::Gpu::software(GPU_BUDGET)
        .expect("Direct3D 12's software adapter")
        .charged();
    rig.stage
        .lend(crate::Gpu::software(records).expect("a device with only its records"));
    let [refused, open, retire, again] = [(); 4].map(|()| RequestId::next());
    let hosts = [HostId::next(), HostId::next(), HostId::next()];
    rig.send(Control::Open {
        open: Open::default(),
        request: refused,
        host: hosts[0],
    });
    rig.turn();
    let failed = (rig.reports(), probe::hosts(), rig.stage.window().is_none());
    assert!(
        rig.stage.device().is_none(),
        "a refused open leaves no device"
    );
    rig.stage
        .lend(crate::Gpu::software(GPU_BUDGET).expect("Direct3D 12's software adapter"));
    rig.send(Control::Open {
        open: Open::default(),
        request: open,
        host: hosts[1],
    });
    rig.send(Control::Retire {
        request: retire,
        host: hosts[1],
    });
    rig.send(Control::Open {
        open: Open::default(),
        request: again,
        host: hosts[2],
    });
    rig.turn();
    let cycle: Vec<_> = rig
        .reports()
        .into_iter()
        .map(|report| match report {
            Report::Opened {
                request,
                host,
                result,
            } => (request, host, result.is_ok()),
            Report::Retired {
                request,
                host,
                gone,
            } => (request, host, gone),
            other => panic!("only receipts: {other:?}"),
        })
        .collect();
    assert_eq!(
        failed,
        (
            vec![Report::Opened {
                request: refused,
                host: hosts[0],
                result: Err(crate::OpenFailure {
                    kind: crate::HostFailure::Device,
                    gone: true
                })
            }],
            0,
            true
        )
    );
    assert_eq!(
        (cycle, probe::hosts()),
        (
            vec![
                (open, hosts[1], true),
                (retire, hosts[1], true),
                (again, hosts[2], true)
            ],
            1
        )
    );
}

#[cfg(windows)]
#[test]
fn a_window_not_proved_gone_stays_held_refuses_a_second_and_the_guard_names_it() {
    let (made, foreign) = sync_channel(1);
    let (finish, finished) = sync_channel::<()>(1);
    let helper = thread::spawn(move || {
        let mut window = crate::stage::Window::open().expect("a host on another thread");
        let raw = window.handle().expect("a window").0.addr();
        made.send(raw).expect("the test waits for it");
        // The stage hides this window before it fails to destroy it, so its messages are taken.
        while let Err(RecvTimeoutError::Timeout) = finished.recv_timeout(Duration::from_millis(5)) {
            let _seen = dispatch();
        }
        window.destroy()
    });
    let foreign = HWND(std::ptr::without_provenance_mut(
        foreign.recv().expect("a window of another thread"),
    ));
    let (mut rig, host, hwnd) = opened();
    let own = rig.stage.window().expect("a live host").adopt(foreign);
    let [retire, second] = [RequestId::next(), RequestId::next()];
    let other = HostId::next();
    rig.send(Control::Retire {
        request: retire,
        host,
    });
    rig.send(Control::Open {
        open: Open::default(),
        request: second,
        host: other,
    });
    rig.turn();
    let answered = rig.reports();
    assert!(
        rig.stage.device().is_some(),
        "a host not proved gone keeps its device"
    );
    let Rig { stage, events, .. } = rig;
    drop(stage);
    let stopped = reports(&events);
    let own_gone = probe::destroy(hwnd);
    finish.send(()).expect("the helper waits");
    let foreign_gone = helper.join().expect("the helper ends");
    assert_eq!(
        answered,
        [
            Report::Retired {
                request: retire,
                host,
                gone: false
            },
            Report::Opened {
                request: second,
                host: other,
                result: Err(crate::OpenFailure {
                    kind: crate::HostFailure::Window,
                    gone: false
                })
            }
        ]
    );
    assert_eq!(
        (stopped, own, own_gone, foreign_gone, probe::hosts()),
        (
            vec![Report::Stopped {
                host: Some(host),
                gone: false
            }],
            Some(hwnd),
            true,
            true,
            0
        )
    );
}

#[test]
fn a_closed_control_queue_ends_the_turn_after_every_control_sent_before_it() {
    let mut rig = rig();
    let host = HostId::next();
    let [open, retire] = [RequestId::next(), RequestId::next()];
    rig.send(Control::Open {
        open: Open::default(),
        request: open,
        host,
    });
    rig.send(Control::Retire {
        request: retire,
        host,
    });
    drop(rig.controls);
    drop(rig.frames);
    let turn = rig.stage.turn(&Instant::now);
    let answered: Vec<_> = reports(&rig.events)
        .into_iter()
        .map(|report| match report {
            Report::Opened { request, .. } | Report::Retired { request, .. } => request,
            other => panic!("only receipts: {other:?}"),
        })
        .collect();
    #[cfg(windows)]
    let left = probe::hosts();
    #[cfg(not(windows))]
    let left = 0;
    assert_eq!((turn, answered, left), (Turn::End, vec![open, retire], 0));
}

#[cfg(windows)]
#[test]
fn a_display_change_sent_while_the_stage_waits_wakes_it_and_is_seen() {
    let (mut rig, host, hwnd) = opened();
    // The open's configure is read as done first, so the only wake left is the message's.
    settle(&mut rig);
    elsewhere(&mut rig);
    let raw = hwnd.0.addr();
    let sender = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        probe::display(HWND(std::ptr::without_provenance_mut(raw)));
    });
    let raiser = Arc::clone(&rig.signal);
    let backstop = thread::spawn(move || {
        thread::sleep(Duration::from_millis(500));
        raiser.raise();
    });
    let woke = rig.stage.sleep(None, Instant::now());
    rig.turn();
    sender.join().expect("the display change was taken");
    backstop.join().expect("the backstop ends");
    assert_eq!(
        (woke, rig.reports()),
        (
            Some(Woke::Messages),
            vec![Report::Ended {
                host,
                why: HostEnd::Display
            }]
        )
    );
}

/// Starts recording this thread's stage steps.
#[cfg(windows)]
pub(super) fn trace() {
    TRACE.with_borrow_mut(|trace| *trace = Some(Vec::new()));
}

/// The steps recorded since `trace`, and stops recording.
#[cfg(windows)]
pub(super) fn traced() -> Vec<Step> {
    TRACE.with_borrow_mut(|trace| trace.take().unwrap_or_default())
}

#[test]
fn a_frame_whose_answer_the_route_refuses_ends_the_turn_and_nothing_more_is_taken() {
    let (route, events) = sync_channel(9);
    let calls = Arc::new(AtomicU32::new(0));
    let sink = Accepting {
        route,
        first: 1,
        calls: Arc::clone(&calls),
    };
    let mut rig = rig_with(Box::new(sink), events);
    let host = HostId::next();
    rig.send(Control::Open {
        open: Open::default(),
        request: RequestId::next(),
        host,
    });
    let one = shape(1);
    rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
    rig.submit(host, None);
    let turns = [rig.turn(), rig.turn()];
    let reports = rig.reports();
    assert_eq!(
        (turns, calls.load(Ordering::Relaxed)),
        ([Turn::End, Turn::End], 2)
    );
    assert!(
        matches!(reports[..], [Report::Opened { .. }]),
        "{reports:?}"
    );
}

#[test]
fn a_host_less_hand_over_allocates_and_frees_nothing_once_warm() {
    let (mut renderer, inbox) = Renderer::linked(|| {});
    let (host, request) = renderer.open().expect("an open is sent");
    assert!(matches!(inbox.control(), Ok(Control::Open { .. })));
    let result = Ok(Opened {
        scale: 1.0,
        size: [8, 8],
        excluded: None,
    });
    let opened = Event::report(
        &inbox,
        Report::Opened {
            request,
            host,
            result,
        },
    );
    renderer.settle(opened).expect("the open's receipt");
    let (route, events) = sync_channel(9);
    let signal = Arc::new(Signal::new().expect("an event"));
    let timer = Timer::new().expect("a timer");
    let mut stage = Stage::new(
        inbox,
        Box::new(Route(route)),
        signal,
        timer,
        FAMILY.to_owned(),
    );
    let mut round = || {
        let buf = renderer.buffer().expect("a pooled buffer");
        renderer
            .submit(host, buf, None)
            .expect("the frame is admitted");
        assert_eq!(stage.turn(&Instant::now), Turn::Again);
        let answer = events.try_recv().expect("the frame's answer");
        renderer.settle(answer).expect("its own event");
    };
    for _ in 0..3 {
        round();
    }
    let ((), counts) = super::allocation::activity(|| {
        drop(std::hint::black_box(Box::new(0_u64)));
        for _ in 0..64 {
            round();
        }
    });
    assert_eq!(
        counts,
        [1, 1],
        "the control's one allocation and free alone over 64 rounds"
    );
}

#[cfg(windows)]
#[test]
fn at_the_in_flight_limit_a_turn_takes_no_frame_and_drops_nothing_until_work_retires() {
    let (mut rig, host, _) = opened();
    let gpu = rig.stage.direct().0;
    gpu.settle();
    while gpu.in_flight() < MAX_IN_FLIGHT {
        gpu.count_unretired();
    }
    let held = rig.submit(host, None);
    let start = Instant::now();
    let idle = rig.stage.turn(&|| start);
    assert_eq!(
        (idle, rig.reports()),
        (Turn::Idle(Some(start + Duration::from_millis(1))), vec![])
    );
    let barrier = RequestId::next();
    rig.send(Control::Barrier {
        request: barrier,
        keep: [None; PICTURES],
        swap: None,
    });
    rig.turn();
    let drained = rig.reports();
    assert!(
        matches!(
            drained[..],
            [
                Report::Frame { submission, outcomes, taken: None, .. },
                Report::Barrier { request, cleared: true },
            ] if submission == held && outcomes == dropped() && request == barrier
        ),
        "{drained:?}"
    );
    let taken = rig.submit(host, None);
    let mut turns = 1;
    while rig.turn() != Turn::Again {
        assert!(
            turns < 2_000,
            "the stage's own poll retires the barrier's present"
        );
        thread::sleep(Duration::from_millis(1));
        turns += 1;
    }
    let answered = rig.reports();
    assert!(
        matches!(answered[..], [Report::Frame { submission, .. }] if submission == taken),
        "{answered:?}"
    );
    let gpu = rig.stage.direct().0;
    while gpu.in_flight() < MAX_IN_FLIGHT {
        gpu.count_unretired();
    }
    let scale = rig.stage.window().expect("a live host").opened().scale;
    let (gpu, surface, _) = rig.stage.direct();
    let view = View {
        origin: [0.0; 2],
        scale,
    };
    let real = gpu.present(surface, &FrameBuf::new(), &[], view);
    assert_eq!(
        real,
        Ok(Drawn::default()),
        "one real present after the counts, so the release can retire them"
    );
    let retire = RequestId::next();
    rig.send(Control::Retire {
        request: retire,
        host,
    });
    rig.turn();
    assert_eq!(
        (rig.reports(), Gpu::poisoned()),
        (
            vec![Report::Retired {
                request: retire,
                host,
                gone: true
            }],
            false
        ),
        "a retire at the limit is answered"
    );
}

#[cfg(windows)]
#[test]
fn a_barrier_answers_its_frames_unpresented_then_presents_the_cut_once_and_gives_it_back() {
    let (mut rig, host, _) = opened();
    let one = shape(1);
    rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
    rig.turn();
    let first = answers(&rig.reports());
    let before = (rig.presents(), rig.free());
    for _ in 0..3 {
        rig.list(host, &[(1, &one, None)], None);
    }
    let barrier = RequestId::next();
    rig.send(Control::Barrier {
        request: barrier,
        keep: [None; PICTURES],
        swap: None,
    });
    rig.turn();
    let reports = rig.reports();
    let cut = (rig.presents(), rig.free());
    rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
    rig.turn();
    let again = answers(&rig.reports());
    assert_eq!(first, [(earned(&[Outcome::Presented]), Some(1))]);
    assert_eq!(answers(&reports), [(earned(&[Outcome::Dropped]), None); 3]);
    assert_eq!(
        reports.last(),
        Some(&Report::Barrier {
            request: barrier,
            cleared: true
        })
    );
    assert_eq!(
        (before.1, cut),
        (UPLOADED - 1, (before.0 + 1, UPLOADED)),
        "one present for the cut, and its geometry given back"
    );
    assert_eq!(
        (again, rig.presents()),
        (vec![(earned(&[Outcome::Presented]), Some(1))], before.0 + 2)
    );
}

#[cfg(windows)]
#[test]
fn a_barrier_s_swap_keeps_a_picture_its_keep_omits_until_the_swap_s_deadline() {
    let (mut rig, host, _) = opened();
    let one = shape(1);
    let start = Instant::now();
    let until = start + Duration::from_secs(60);
    rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
    rig.stage.turn(&|| start);
    let shown = answers(&rig.reports());
    let presents = rig.presents();
    let mut replaced = [None; PICTURES];
    replaced[0] = Some(SceneId(1));
    let swap = Some(Swap {
        successor: SceneId(2),
        replaced,
        until,
    });
    let mut cut = |at: Instant| {
        let request = RequestId::next();
        rig.send(Control::Barrier {
            request,
            keep: [None; PICTURES],
            swap,
        });
        let turn = rig.stage.turn(&|| at);
        let cleared = rig.reports()
            == [Report::Barrier {
                request,
                cleared: true,
            }];
        (turn, cleared, rig.presents(), rig.free())
    };
    let kept = cut(start);
    let gone = cut(until);
    assert_eq!(shown, [(earned(&[Outcome::Presented]), Some(1))]);
    assert_eq!(
        kept,
        (Turn::Idle(Some(until)), true, presents + 1, UPLOADED - 1),
        "before the deadline the swap keeps it, held until the deadline"
    );
    assert_eq!(
        gone,
        (Turn::Idle(None), true, presents + 2, UPLOADED),
        "at the deadline it leaves and its geometry goes back"
    );
}

#[cfg(windows)]
#[test]
fn a_hold_is_removed_by_the_timer_and_one_that_runs_out_during_a_build_is_left_out() {
    let (mut rig, host, _) = opened();
    let (one, two) = (shape(1), shape(2));
    let start = Instant::now();
    let hold = start + Duration::from_secs(60);
    rig.list(host, &[(1, &one, Some(hold))], Some(rig.batch(&[&one])));
    let turns = [rig.stage.turn(&|| start), rig.stage.turn(&|| start)];
    let shown = answers(&rig.reports());
    let before = rig.presents();
    let expired = rig.stage.turn(&|| hold);
    assert_eq!(
        (turns, shown),
        (
            [Turn::Again, Turn::Idle(Some(hold))],
            vec![(earned(&[Outcome::Presented]), Some(1))]
        )
    );
    assert_eq!(
        (expired, rig.presents(), rig.free(), rig.reports()),
        (Turn::Idle(None), before + 1, UPLOADED, vec![])
    );

    let later = hold + Duration::from_secs(60);
    rig.list(host, &[(1, &one, Some(later))], Some(rig.batch(&[&one])));
    rig.stage.turn(&|| hold);
    let kept = answers(&rig.reports());
    let pictures = [(1, &one, Some(later)), (2, &two, None)];
    rig.list(host, &pictures, Some(rig.batch(&[&two])));
    trace();
    let uploaded = || {
        TRACE.with_borrow(|trace| {
            trace
                .as_ref()
                .is_some_and(|steps| steps.contains(&Step::Upload))
        })
    };
    rig.stage.turn(&|| if uploaded() { later } else { hold });
    traced();
    let built = answers(&rig.reports());
    assert_eq!(kept, [(earned(&[Outcome::Presented]), Some(1))]);
    assert_eq!(
        built,
        [(earned(&[Outcome::Dropped, Outcome::Presented]), Some(1))],
        "the hold ran out between the build and the compose"
    );
    assert_eq!(
        rig.stage.turn(&|| later),
        Turn::Idle(None),
        "nothing shown holds"
    );
}

#[cfg(windows)]
#[test]
fn a_frame_that_unlists_a_picture_and_carries_a_batch_presents_the_cut_before_it_uploads() {
    let (mut rig, host, _) = opened();
    let (one, two) = (shape(1), shape(2));
    rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
    rig.turn();
    rig.reports();
    let before = rig.presents();
    rig.list(host, &[(2, &two, None)], Some(rig.batch(&[&two])));
    trace();
    rig.turn();
    let steps = traced();
    assert_eq!(
        (
            steps,
            rig.presents() - before,
            answers(&rig.reports()),
            rig.free()
        ),
        (
            vec![Step::Present, Step::Upload, Step::Present],
            2,
            vec![(earned(&[Outcome::Presented]), Some(1))],
            UPLOADED - 1
        )
    );
}

#[cfg(windows)]
#[test]
fn a_removed_device_answers_nothing_presented_ends_the_host_once_and_keeps_every_open_off() {
    super::gpu::surface::in_child_at(
        concat!(
            "tests::turn::",
            "a_removed_device_answers_nothing_presented_ends_the_host_once_and_keeps_every_open_off"
        ),
        || {
            let (mut rig, host, hwnd) = opened();
            let one = shape(1);
            rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
            rig.turn();
            let shown = answers(&rig.reports());
            rig.stage.direct().0.remove();
            rig.list(host, &[(1, &one, None)], None);
            rig.turn();
            let lost = rig.reports();
            rig.list(host, &[(1, &one, None)], None);
            rig.turn();
            let later = rig.reports();
            let (retire, open, next) = (RequestId::next(), RequestId::next(), HostId::next());
            rig.send(Control::Retire {
                request: retire,
                host,
            });
            rig.send(Control::Open {
                open: Open::default(),
                request: open,
                host: next,
            });
            rig.turn();
            let reopened = rig.reports();
            let dropped = vec![(earned(&[Outcome::Dropped]), None)];
            assert_eq!(shown, [(earned(&[Outcome::Presented]), Some(1))]);
            assert_eq!((answers(&lost), lost.len()), (dropped.clone(), 2));
            assert_eq!(
                lost.last(),
                Some(&Report::Ended {
                    host,
                    why: HostEnd::Device
                })
            );
            assert_eq!((answers(&later), later.len()), (dropped, 1));
            assert_eq!(
                reopened,
                [
                    Report::Retired {
                        request: retire,
                        host,
                        gone: true
                    },
                    Report::Opened {
                        request: open,
                        host: next,
                        result: Err(OpenFailure {
                            kind: HostFailure::Device,
                            gone: true
                        })
                    }
                ]
            );
            assert!(!probe::exists(hwnd));
        },
    );
}

/// Turns and sleeps until the stage has read its device's rest as proved, ten seconds at most,
/// and a wait of 50 ms then ends on its timer: a marker reached before the stage slept leaves
/// the wake raised, and it is taken here, so the next wake is one the test causes.
#[cfg(windows)]
fn settle(rig: &mut Rig) {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let now = Instant::now();
        assert!(now < end, "the device comes to rest within ten seconds");
        let due = match rig.turn() {
            Turn::Again => continue,
            Turn::Idle(due) => due,
            Turn::End => panic!("the stage ended before its device came to rest"),
        };
        let rested = rig.stage.device().is_none_or(|gpu| gpu.rested());
        let quiet = now + Duration::from_millis(50);
        let until = if rested { quiet } else { end };
        let woke = rig
            .stage
            .sleep(Some(due.map_or(until, |due| due.min(until))), now);
        assert!(woke.is_some(), "the wait holds");
        if rested && woke == Some(Woke::Timer) && Instant::now() >= quiet {
            return;
        }
    }
}

/// Sleeps with nothing sent, a two-second backstop apart, then takes one turn. What woke it.
#[cfg(windows)]
fn unasked(rig: &mut Rig) -> Option<Woke> {
    let now = Instant::now();
    let woke = rig.stage.sleep(Some(now + Duration::from_secs(2)), now);
    rig.turn();
    woke
}

/// Opens a host, for which the stage has to open a new device, as Direct3D 12 does only once
/// nothing holds the removed one, and presents one picture: one answer, and the new swap chain's
/// one present.
#[cfg(windows)]
fn redraws(rig: &mut Rig) {
    let (next, _) = open(rig);
    let one = shape(1);
    rig.list(next, &[(1, &one, None)], Some(rig.batch(&[&one])));
    rig.turn();
    assert_eq!(
        (answers(&rig.reports()), rig.presents()),
        (vec![(earned(&[Outcome::Presented]), Some(1))], 1),
        "a new device presents to a new host"
    );
}

#[cfg(windows)]
#[test]
fn a_device_removed_at_rest_ends_the_host_unasked_and_the_next_host_draws() {
    super::gpu::surface::in_child_at(
        concat!(
            "tests::turn::",
            "a_device_removed_at_rest_ends_the_host_unasked_and_the_next_host_draws"
        ),
        || {
            let (mut rig, host, hwnd) = opened();
            let one = shape(1);
            rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
            settle(&mut rig);
            let shown = answers(&rig.reports());
            rig.stage.direct().0.remove();
            let woke = unasked(&mut rig);
            let ended = rig.reports();
            let retire = RequestId::next();
            rig.send(Control::Retire {
                request: retire,
                host,
            });
            rig.turn();
            let retired = rig.reports();
            assert_eq!(shown, [(earned(&[Outcome::Presented]), Some(1))]);
            assert_eq!(woke, Some(Woke::Device), "the removal wakes the stage");
            assert_eq!(
                ended,
                [Report::Ended {
                    host,
                    why: HostEnd::Device
                }],
                "once, with nothing sent"
            );
            assert_eq!(
                (retired, Gpu::poisoned(), probe::exists(hwnd)),
                (
                    vec![Report::Retired {
                        request: retire,
                        host,
                        gone: true
                    }],
                    false,
                    false
                ),
                "the surface is dropped, not forgotten"
            );
            redraws(&mut rig);
        },
    );
}

#[cfg(windows)]
#[test]
fn the_last_host_s_retire_drops_its_device_and_the_next_open_draws_on_a_new_one() {
    let (mut rig, host, _) = opened();
    let one = shape(1);
    rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
    settle(&mut rig);
    let shown = answers(&rig.reports());
    let retire = RequestId::next();
    rig.send(Control::Retire {
        request: retire,
        host,
    });
    rig.turn();
    assert_eq!(shown, [(earned(&[Outcome::Presented]), Some(1))]);
    assert_eq!(
        rig.reports(),
        [Report::Retired {
            request: retire,
            host,
            gone: true
        }]
    );
    assert_eq!(
        (rig.stage.device().is_none(), Gpu::poisoned()),
        (true, false),
        "a stage with no host holds no device, and nothing was forgotten"
    );
    redraws(&mut rig);
}

#[cfg(windows)]
#[test]
fn the_last_host_s_retire_gives_back_the_mesh_and_the_label_raster_and_the_next_open_remakes_them()
{
    let holds = |rig: &Rig| {
        (
            rig.stage.mesh_reserved(),
            rig.stage.label_page().1.is_some(),
        )
    };
    let presented = vec![(earned(&[Outcome::Presented]), Some(1))];
    let (mut rig, host, _) = opened();
    let labelled = super::cache(3, 1, &[super::label("a")]);
    rig.list(host, &[(3, &labelled, None)], Some(rig.batch(&[&labelled])));
    settle(&mut rig);
    let held = (Mesh::BYTES, true);
    assert_eq!(
        (answers(&rig.reports()), holds(&rig)),
        (presented.clone(), held),
        "a drawing host holds the mesh at its cap and a made raster"
    );
    let retire = RequestId::next();
    rig.send(Control::Retire {
        request: retire,
        host,
    });
    rig.turn();
    let retired = Report::Retired {
        request: retire,
        host,
        gone: true,
    };
    assert_eq!(
        (rig.reports(), holds(&rig)),
        (vec![retired], (size_of::<Mesh>(), false)),
        "a stage with no host holds neither"
    );
    let (next, _) = open(&mut rig);
    rig.list(next, &[(3, &labelled, None)], Some(rig.batch(&[&labelled])));
    settle(&mut rig);
    assert_eq!(
        (answers(&rig.reports()), holds(&rig)),
        (presented, held),
        "the next host draws its labels on a mesh reserved at its cap again"
    );
}

#[cfg(windows)]
#[test]
fn a_device_no_host_holds_goes_once_its_rest_is_proved_with_nothing_more_asked() {
    let mut rig = rig();
    let view = View {
        origin: [0.0; 2],
        scale: 1.0,
    };
    let gpu = rig.stage.device().expect("the lent device");
    let target = gpu.target(8, 8).expect("a target");
    gpu.draw(&target, &FrameBuf::new(), None, &[], view)
        .expect("a draw hands the device work");
    assert!(!gpu.rested(), "work handed, rest unproved");
    settle(&mut rig);
    assert_eq!(
        (rig.reports(), rig.stage.device().is_none(), Gpu::poisoned()),
        (Vec::new(), true, false),
        "the read that proves rest drops the device no host holds"
    );
    drop(target);
    redraws(&mut rig);
}

#[cfg(windows)]
#[test]
fn a_device_removed_with_no_host_is_dropped_at_the_read_and_the_next_host_draws() {
    super::gpu::surface::in_child_at(
        concat!(
            "tests::turn::",
            "a_device_removed_with_no_host_is_dropped_at_the_read_and_the_next_host_draws"
        ),
        || {
            // The rig lends a device before the first open, so one is held with no host.
            let mut rig = rig();
            rig.stage.device().expect("the lent device").remove();
            let woke = unasked(&mut rig);
            assert_eq!(woke, Some(Woke::Device), "the removal wakes the stage");
            assert_eq!(
                (rig.reports(), Gpu::poisoned(), rig.stage.device().is_none()),
                (Vec::new(), false, true),
                "no host to end, and the lost device is dropped"
            );
            redraws(&mut rig);
        },
    );
}

#[cfg(windows)]
#[test]
fn an_open_that_meets_a_device_removed_at_rest_first_opens_on_a_new_device() {
    super::gpu::surface::in_child_at(
        concat!(
            "tests::turn::",
            "an_open_that_meets_a_device_removed_at_rest_first_opens_on_a_new_device"
        ),
        || {
            // The rig lends a device before the first open, so one is held with no host.
            let mut rig = rig();
            rig.stage.device().expect("the lent device").remove();
            // No turn reads the removal before the open is taken.
            redraws(&mut rig);
            assert!(!Gpu::poisoned(), "nothing was forgotten");
        },
    );
}

#[cfg(windows)]
#[test]
fn a_device_removed_with_its_frame_in_flight_ends_the_host_unasked_and_stays_poisoned() {
    super::gpu::surface::in_child_at(
        concat!(
            "tests::turn::",
            "a_device_removed_with_its_frame_in_flight_ends_the_host_unasked_and_stays_poisoned"
        ),
        || {
            let (mut rig, host, hwnd) = opened();
            // The open's configure is read as done and its wake taken: the next is the removal's.
            settle(&mut rig);
            let one = shape(1);
            rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
            rig.turn();
            let shown = answers(&rig.reports());
            // Nothing has read the device since the present, so no read can show its work done.
            rig.stage.direct().0.remove();
            let woke = unasked(&mut rig);
            assert_eq!(woke, Some(Woke::Device), "the removal wakes the stage");
            let ended = rig.reports();
            let (retire, open, next) = (RequestId::next(), RequestId::next(), HostId::next());
            rig.send(Control::Retire {
                request: retire,
                host,
            });
            rig.send(Control::Open {
                open: Open::default(),
                request: open,
                host: next,
            });
            rig.turn();
            assert_eq!(shown, [(earned(&[Outcome::Presented]), Some(1))]);
            assert_eq!(
                ended,
                [Report::Ended {
                    host,
                    why: HostEnd::Device
                }],
                "once, with nothing sent"
            );
            assert_eq!(
                (rig.reports(), Gpu::poisoned(), probe::exists(hwnd)),
                (
                    vec![
                        Report::Retired {
                            request: retire,
                            host,
                            gone: true
                        },
                        Report::Opened {
                            request: open,
                            host: next,
                            result: Err(OpenFailure {
                                kind: HostFailure::Device,
                                gone: true
                            })
                        }
                    ],
                    true,
                    false
                ),
                "the surface is forgotten and every open stays off"
            );
        },
    );
}

#[cfg(windows)]
#[test]
fn two_pictures_that_change_geometry_with_four_shown_are_both_drawn_within_two_frames() {
    let (mut rig, host, _) = opened();
    let old: Vec<_> = (1..=4).map(shape).collect();
    let new = [shape(11), shape(12)];
    let listing = |first, second| {
        [
            (1, first, None),
            (2, second, None),
            (3, &old[2], None),
            (4, &old[3], None),
        ]
    };
    let all: Vec<_> = old.iter().collect();
    rig.list(host, &listing(&old[0], &old[1]), Some(rig.batch(&all)));
    rig.turn();
    rig.list(
        host,
        &listing(&new[0], &new[1]),
        Some(rig.batch(&[&new[0], &new[1]])),
    );
    rig.turn();
    rig.list(
        host,
        &listing(&new[0], &new[1]),
        Some(rig.batch(&[&new[1]])),
    );
    rig.turn();
    let (drawn, dropped) = (Outcome::Presented, Outcome::Dropped);
    assert_eq!(
        answers(&rig.reports()),
        [
            (earned(&[drawn; 4]), Some(4)),
            (earned(&[drawn, dropped, drawn, drawn]), Some(1)),
            (earned(&[drawn; 4]), Some(1)),
        ]
    );
}

/// A label of 400 characters at 1 px: about 201 by 4 pixels with its margin, so 700 fit the
/// page while their text passes one batch's.
#[cfg(windows)]
fn tiny() -> Prim {
    let mut tiny = super::label(&"x".repeat(400));
    if let Prim::Text { style, .. } = &mut tiny {
        style.size = 1.0;
    }
    tiny
}

/// A one-object geometry of 700 tiny labels, which takes two batches.
#[cfg(windows)]
fn long(id: u64) -> RenderCache {
    super::cache(id, 1, &vec![tiny(); 700])
}

/// `long` with `content`'s 14 px label first.
#[cfg(windows)]
fn labelled_long(id: u64, content: &str) -> RenderCache {
    let mut prims = vec![super::label(content)];
    prims.resize(701, tiny());
    super::cache(id, 1, &prims)
}

/// Lists `view` alone as `scene` with a batch of its first part, and turns.
#[cfg(windows)]
fn first_part(rig: &mut Rig, host: HostId, scene: u64, view: &RenderCache) {
    let mut batch = BatchLease::new(rig.renderer);
    assert!(
        matches!(batch.add(view, Cursor::START), Ok(Some(_))),
        "it needs two batches"
    );
    rig.list(host, &[(scene, view, None)], Some(batch));
    rig.turn();
}

#[cfg(windows)]
#[test]
fn an_upload_or_a_barrier_mid_geometry_leaves_no_label_and_a_clear_page() {
    let (mut rig, host, _) = opened();
    let whole = super::cache(3, 1, &[super::label("a")]);
    rig.list(host, &[(3, &whole, None)], Some(rig.batch(&[&whole])));
    rig.turn();
    let (sheet, page) = rig.stage.label_page();
    assert!(sheet.placed().is_empty(), "the upload took the labels");
    assert!(page.expect("a page").iter().all(|byte| *byte == 0));
    first_part(&mut rig, host, 1, &labelled_long(1, "a"));
    let (sheet, page) = rig.stage.label_page();
    assert!(
        !sheet.placed().is_empty(),
        "the first part placed its labels"
    );
    assert!(
        page.expect("a page").iter().any(|byte| *byte != 0),
        "and drew it"
    );
    rig.send(Control::Barrier {
        request: RequestId::next(),
        keep: [None; PICTURES],
        swap: None,
    });
    rig.turn();
    let (sheet, page) = rig.stage.label_page();
    assert!(sheet.placed().is_empty(), "the barrier dropped the build");
    assert!(page.expect("a page").iter().all(|byte| *byte == 0));
}

#[cfg(windows)]
#[test]
fn a_build_a_frame_stops_listing_is_wiped_when_the_next_geometry_begins() {
    let (mut rig, host, _) = opened();
    let b = labelled_long(2, "b");
    first_part(&mut rig, host, 1, &labelled_long(1, "a"));
    first_part(&mut rig, host, 2, &b);
    let mut alone = Raster::new(FAMILY).expect("a raster");
    let mut input = BuildInput::new();
    input.add(&b, Cursor::START).expect("b copies");
    let mut sheet = Sheet::new();
    sheet.begin(b.id());
    let part = input.part(b.id()).expect("its part");
    assert_eq!(alone.extend(&mut sheet, &input, part), Ok(()));
    input.wipe();
    let (staged, page) = rig.stage.label_page();
    assert_eq!(staged.placed(), sheet.placed(), "only b's label");
    assert!(page == alone.read(), "the page is b's alone");
}

#[cfg(windows)]
#[test]
fn a_label_the_page_cannot_hold_fails_its_picture_and_its_restart_the_same_way() {
    let (mut rig, host, _) = opened();
    let mut big = super::label(&"x".repeat(400));
    if let Prim::Text { style, .. } = &mut big {
        style.size = 100.0;
    }
    let wide = super::cache(1, 1, &[super::label("a"), big.clone(), big]);
    for _ in 0..2 {
        rig.list(host, &[(1, &wide, None)], Some(rig.batch(&[&wide])));
        rig.turn();
        let (sheet, page) = rig.stage.label_page();
        assert!(sheet.placed().is_empty(), "the label before it isn't kept");
        assert!(page.expect("a page").iter().all(|byte| *byte == 0));
    }
    assert_eq!(
        answers(&rig.reports()),
        [(earned(&[Outcome::Failed(Failure::Label)]), Some(0)); 2]
    );
}

#[cfg(windows)]
#[test]
fn a_page_that_cannot_be_read_fails_its_picture_and_takes_no_slot_or_charge() {
    let (mut rig, host, _) = opened();
    let first = super::cache(3, 1, &[super::label("a")]);
    rig.list(host, &[(3, &first, None)], Some(rig.batch(&[&first])));
    rig.turn();
    let (gpu, _, slots) = rig.stage.direct();
    let (charged, held) = (gpu.charged(), slots.iter().flatten().count());
    assert_eq!(held, 1, "the readable page uploaded");
    rig.stage.refuse_lock();
    let next = super::cache(4, 1, &[super::label("b")]);
    rig.list(
        host,
        &[(3, &first, None), (4, &next, None)],
        Some(rig.batch(&[&next])),
    );
    rig.turn();
    let (gpu, _, slots) = rig.stage.direct();
    assert_eq!(gpu.charged(), charged, "nothing charged");
    assert_eq!(slots.iter().flatten().count(), 1, "no slot taken");
    let (sheet, page) = rig.stage.label_page();
    assert!(sheet.placed().is_empty(), "the labels are dropped");
    assert!(page.expect("a page").iter().all(|byte| *byte == 0));
    assert_eq!(
        answers(&rig.reports()),
        [
            (earned(&[Outcome::Presented]), Some(1)),
            (
                earned(&[Outcome::Presented, Outcome::Failed(Failure::Label)]),
                Some(0)
            ),
        ]
    );
}

#[cfg(windows)]
#[test]
fn a_wipe_with_no_label_drawn_makes_no_raster() {
    let (mut rig, host, _) = opened();
    let plain = shape(1);
    trace();
    rig.list(host, &[(1, &plain, None)], Some(rig.batch(&[&plain])));
    rig.turn();
    rig.send(Control::Barrier {
        request: RequestId::next(),
        keep: [None; PICTURES],
        swap: None,
    });
    rig.turn();
    assert!(!traced().contains(&Step::Raster), "no raster was tried");
    assert!(rig.stage.label_page().1.is_none(), "and none was made");
}

#[cfg(windows)]
#[test]
fn a_missing_family_fails_every_label_and_the_raster_is_tried_once() {
    let (route, events) = sync_channel(12);
    let mut rig = rig_on(Box::new(Route(route)), events, "No Such Family 7f3a");
    let (host, _) = open(&mut rig);
    let (one, two) = (
        super::cache(1, 1, &[super::label("a")]),
        super::cache(2, 1, &[super::label("b")]),
    );
    trace();
    rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
    rig.turn();
    let first = answers(&rig.reports());
    rig.send(Control::Retire {
        request: RequestId::next(),
        host,
    });
    rig.turn();
    let retired = rig.reports();
    assert!(
        matches!(retired[..], [Report::Retired { gone: true, .. }]),
        "{retired:?}"
    );
    let (next, _) = open(&mut rig);
    rig.list(next, &[(2, &two, None)], Some(rig.batch(&[&two])));
    rig.turn();
    let made = traced().into_iter().filter(|step| *step == Step::Raster);
    assert_eq!(
        made.count(),
        1,
        "a refused raster is remembered, past the last host's retire too"
    );
    assert_eq!(
        [first, answers(&rig.reports())].concat(),
        [(earned(&[Outcome::Failed(Failure::Label)]), Some(0)); 2]
    );
}

#[cfg(windows)]
#[test]
fn a_mixed_batch_builds_one_and_keeps_the_next_and_no_continuation_follows_a_barrier() {
    let (mut rig, host, _) = opened();
    let (a, b) = (long(1), long(2));
    let both = [(1, &a, None), (2, &b, None)];
    let mut batch = BatchLease::new(rig.renderer);
    let rest = batch
        .add(&a, Cursor::START)
        .expect("a copies")
        .expect("a needs two batches");
    rig.list(host, &both[..1], Some(batch));
    rig.turn();
    let mut batch = BatchLease::new(rig.renderer);
    assert_eq!(batch.add(&a, rest), Ok(None));
    let next = batch
        .add(&b, Cursor::START)
        .expect("b copies")
        .expect("b needs two batches");
    rig.list(host, &both, Some(batch));
    rig.turn();
    let mut keep = [None; PICTURES];
    keep[0] = Some(SceneId(1));
    rig.send(Control::Barrier {
        request: RequestId::next(),
        keep,
        swap: None,
    });
    rig.turn();
    let mut batch = BatchLease::new(rig.renderer);
    assert_eq!(batch.add(&b, next), Ok(None));
    rig.list(host, &both, Some(batch));
    rig.turn();
    let mut batch = BatchLease::new(rig.renderer);
    assert_eq!(
        batch.add(&b, Cursor::START),
        Ok(Some(rest)),
        "b alone stops where a did"
    );
    rig.list(host, &both, Some(batch));
    rig.turn();
    let (drawn, dropped) = (Outcome::Presented, Outcome::Dropped);
    assert_eq!(
        answers(&rig.reports()),
        [
            (earned(&[dropped]), Some(1)),
            (earned(&[drawn, dropped]), Some(2)),
            (earned(&[drawn, dropped]), Some(0)),
            (earned(&[drawn, dropped]), Some(1)),
        ],
        "a's rest builds it; b's continuation after the barrier is not taken, its restart is"
    );
}

#[cfg(windows)]
#[test]
fn a_batch_whose_first_part_fails_takes_nothing_and_its_second_builds_from_the_start_next() {
    let (mut rig, host, _) = opened();
    let nan = Prim::Fill {
        points: [
            Vec2::new(0.0, 0.0),
            Vec2::new(f32::NAN, 1.0),
            Vec2::new(1.0, 1.0),
        ]
        .into(),
        color: super::paint(),
    };
    let (bad, good) = (super::cache(1, 1, &[nan]), shape(2));
    let both = [(1, &bad, None), (2, &good, None)];
    rig.list(host, &both, Some(rig.batch(&[&bad, &good])));
    rig.turn();
    rig.list(host, &both, Some(rig.batch(&[&good])));
    rig.turn();
    assert_eq!(
        answers(&rig.reports()),
        [
            (
                earned(&[Outcome::Failed(Failure::Build), Outcome::Dropped]),
                Some(0)
            ),
            (earned(&[Outcome::Dropped, Outcome::Presented]), Some(1)),
        ]
    );
}

#[cfg(windows)]
#[test]
fn an_upload_past_the_budget_fails_its_picture_with_budget_and_a_later_frame_builds_it() {
    let (one, two) = (shape(1), shape(2));
    let (opened_at, bytes) = {
        let (mut rig, host, _) = opened();
        let opened_at = rig.stage.direct().0.charged();
        rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
        rig.turn();
        (opened_at, rig.stage.direct().0.charged() - opened_at)
    };
    let mut rig = rig();
    let budget = opened_at + 2 * bytes - 1;
    rig.stage
        .lend(Gpu::software(budget).expect("Direct3D 12's software adapter"));
    let (host, _) = open(&mut rig);
    rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
    rig.turn();
    let both = [(1, &one, None), (2, &two, None)];
    rig.list(host, &both, Some(rig.batch(&[&two])));
    rig.turn();
    rig.stage.direct().0.settle();
    rig.list(host, &both[1..], Some(rig.batch(&[&two])));
    rig.turn();
    let drawn = Outcome::Presented;
    assert_eq!(
        answers(&rig.reports()),
        [
            (earned(&[drawn]), Some(1)),
            (earned(&[drawn, Outcome::Failed(Failure::Budget)]), Some(0)),
            (earned(&[drawn]), Some(1)),
        ]
    );
}

#[cfg(windows)]
#[test]
fn a_frame_through_the_stage_allocates_what_a_direct_present_of_it_does() {
    let (mut rig, host, _) = opened();
    let one = shape(1);
    rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
    rig.turn();
    let (_, buf, _) = rig
        .events
        .try_recv()
        .expect("the first answer")
        .into_parts();
    let mut buf = buf.expect("its buffer");
    let scale = rig.stage.window().expect("a live host").opened().scale;
    let view = View {
        origin: [0.0; 2],
        scale,
    };
    let (mut direct, mut staged) = (Vec::with_capacity(24), Vec::with_capacity(24));
    for _ in 0..24 {
        rig.stage.direct().0.settle();
        let (presented, counts) = super::allocation::activity(|| {
            drop(std::hint::black_box(Box::new(0_u64)));
            let (gpu, surface, slots) = rig.stage.direct();
            let built = slots.iter().flatten().next().expect("the built geometry");
            gpu.present(surface, &buf, &[built], view).is_ok()
        });
        direct.push((presented, counts));
        rig.stage.direct().0.settle();
        let ((report, frame), counts) = super::allocation::activity(|| {
            rig.queue(host, buf, None);
            rig.turn();
            let (report, frame, _) = rig.events.try_recv().expect("an answer").into_parts();
            (report, frame)
        });
        buf = frame.expect("its buffer");
        let shown = earned(&[Outcome::Presented]);
        let presented = matches!(report, Report::Frame { outcomes, .. } if outcomes == shown);
        staged.push((presented, counts));
    }
    for (frame, ((_, stage), (_, present))) in staged.iter().zip(&direct).enumerate().skip(8) {
        eprintln!("A2 frame {frame}: stage {stage:?}, direct present with the control {present:?}");
    }
    assert!(
        direct[8..]
            .iter()
            .chain(&staged[8..])
            .all(|(drawn, _)| *drawn),
        "both arms drew every counted frame"
    );
    let controlled: Vec<_> = staged[8..]
        .iter()
        .map(|&(drawn, [allocations, frees])| (drawn, [allocations + 1, frees + 1]))
        .collect();
    assert_eq!(
        controlled,
        direct[8..],
        "frame by frame, once warm: drawn, then allocations and frees, the direct arm's control \
         one more of each"
    );
}

#[cfg(windows)]
#[test]
fn a_barrier_whose_present_fails_answers_not_cleared_then_ends_the_host() {
    super::gpu::surface::in_child_at(
        concat!(
            "tests::turn::",
            "a_barrier_whose_present_fails_answers_not_cleared_then_ends_the_host"
        ),
        || {
            let (mut rig, host, _) = opened();
            let one = shape(1);
            rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
            rig.turn();
            let shown = answers(&rig.reports());
            rig.stage.direct().0.remove();
            let request = RequestId::next();
            let mut keep = [None; PICTURES];
            keep[0] = Some(SceneId(1));
            rig.send(Control::Barrier {
                request,
                keep,
                swap: None,
            });
            rig.turn();
            assert_eq!(shown, [(earned(&[Outcome::Presented]), Some(1))]);
            assert_eq!(
                rig.reports(),
                [
                    Report::Barrier {
                        request,
                        cleared: false
                    },
                    Report::Ended {
                        host,
                        why: HostEnd::Device
                    }
                ],
                "the receipt claims no cut, then the host ends"
            );
        },
    );
}

#[cfg(windows)]
#[test]
fn a_cut_whose_present_fails_builds_nothing_and_ends_the_host_after_the_answer() {
    super::gpu::surface::in_child_at(
        concat!(
            "tests::turn::",
            "a_cut_whose_present_fails_builds_nothing_and_ends_the_host_after_the_answer"
        ),
        || {
            let (mut rig, host, _) = opened();
            let (one, two) = (shape(1), shape(2));
            rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
            rig.turn();
            let shown = answers(&rig.reports());
            rig.stage.direct().0.remove();
            rig.list(host, &[(2, &two, None)], Some(rig.batch(&[&two])));
            trace();
            rig.turn();
            let steps = traced();
            let reports = rig.reports();
            assert_eq!(shown, [(earned(&[Outcome::Presented]), Some(1))]);
            assert_eq!(
                steps,
                [Step::Present, Step::Hide],
                "the cut alone and no upload, then the end's hide"
            );
            assert_eq!(answers(&reports), [(earned(&[Outcome::Dropped]), Some(0))]);
            assert_eq!(
                reports.last(),
                Some(&Report::Ended {
                    host,
                    why: HostEnd::Device
                }),
                "the host ends after the answer: {reports:?}"
            );
            assert_eq!(reports.len(), 2);
        },
    );
}

/// A batch of `whole` and the first part of `long`, and where `long` stopped.
#[cfg(windows)]
fn half(rig: &Rig, whole: &RenderCache, long: &RenderCache) -> (BatchLease, Cursor) {
    let mut batch = BatchLease::new(rig.renderer);
    assert_eq!(batch.add(whole, Cursor::START), Ok(None));
    let rest = batch
        .add(long, Cursor::START)
        .expect("it copies")
        .expect("it needs another batch");
    (batch, rest)
}

/// A batch of `view` from `from` to its end.
#[cfg(windows)]
fn rest(rig: &Rig, view: &RenderCache, from: Cursor) -> BatchLease {
    let mut batch = BatchLease::new(rig.renderer);
    assert_eq!(batch.add(view, from), Ok(None));
    batch
}

#[cfg(windows)]
#[test]
fn a_host_s_end_and_a_retire_give_every_geometry_back_and_drop_the_unfinished_build() {
    let (mut rig, host, hwnd) = opened();
    let (one, tall) = (shape(1), long(2));
    let both = [(1, &one, None), (2, &tall, None)];
    let (batch, from) = half(&rig, &one, &tall);
    rig.list(host, &both, Some(batch));
    rig.turn();
    elsewhere(&mut rig);
    probe::display(hwnd);
    rig.turn();
    let ended = rig.free();
    rig.send(Control::Retire {
        request: RequestId::next(),
        host,
    });
    rig.turn();
    let first = rig.reports();
    let (second, _) = open(&mut rig);
    rig.list(second, &both[1..], Some(rest(&rig, &tall, from)));
    rig.turn();
    let (batch, from) = half(&rig, &one, &tall);
    rig.list(second, &both, Some(batch));
    rig.turn();
    rig.send(Control::Retire {
        request: RequestId::next(),
        host: second,
    });
    rig.turn();
    let then = rig.reports();
    let (third, _) = open(&mut rig);
    let retired = rig.free();
    rig.list(third, &both[1..], Some(rest(&rig, &tall, from)));
    rig.turn();
    let (drawn, dropped) = (Outcome::Presented, Outcome::Dropped);
    let half_built = (earned(&[drawn, dropped]), Some(2));
    let not_taken = (earned(&[dropped]), Some(0));
    assert_eq!(answers(&first), [half_built]);
    assert!(
        matches!(
            first[1..],
            [
                Report::Ended {
                    why: HostEnd::Display,
                    ..
                },
                Report::Retired { gone: true, .. }
            ]
        ),
        "{first:?}"
    );
    assert_eq!(
        answers(&then),
        [not_taken, half_built],
        "no continuation after the end"
    );
    assert_eq!(
        answers(&rig.reports()),
        [not_taken],
        "none after the retire"
    );
    assert_eq!((ended, retired), (UPLOADED, UPLOADED), "every slot back");
}

#[cfg(windows)]
#[test]
fn an_upload_the_device_refuses_answers_nothing_presented_and_ends_the_host_after_it() {
    let (mut rig, host, _) = opened();
    let one = shape(1);
    rig.stage.direct().0.refuse_second();
    rig.list(host, &[(1, &one, None)], Some(rig.batch(&[&one])));
    rig.turn();
    let reports = rig.reports();
    let free = rig.free();
    let retire = RequestId::next();
    rig.send(Control::Retire {
        request: retire,
        host,
    });
    rig.turn();
    assert_eq!(answers(&reports), [(earned(&[Outcome::Dropped]), Some(0))]);
    assert_eq!(
        (&reports[1..], free),
        (
            &[Report::Ended {
                host,
                why: HostEnd::Device
            }][..],
            UPLOADED
        )
    );
    assert_eq!(
        (rig.reports(), Gpu::poisoned()),
        (
            vec![Report::Retired {
                request: retire,
                host,
                gone: true
            }],
            false
        )
    );
}

#[cfg(windows)]
#[test]
fn a_long_geometry_whose_last_upload_passes_the_budget_builds_again_only_from_its_start() {
    let (one, tall) = (shape(1), long(2));
    let both = [(1, &one, None), (2, &tall, None)];
    let (opened_at, held, needed) = {
        let (mut rig, host, _) = opened();
        let opened_at = rig.stage.direct().0.charged();
        let (batch, from) = half(&rig, &one, &tall);
        rig.list(host, &both, Some(batch));
        rig.turn();
        let held = rig.stage.direct().0.charged() - opened_at;
        rig.list(host, &both, Some(rest(&rig, &tall, from)));
        rig.turn();
        (
            opened_at,
            held,
            rig.stage.direct().0.charged() - opened_at - held,
        )
    };
    let mut rig = rig();
    let budget = opened_at + held + needed - 1;
    rig.stage
        .lend(Gpu::software(budget).expect("Direct3D 12's software adapter"));
    let (host, _) = open(&mut rig);
    let (batch, from) = half(&rig, &one, &tall);
    rig.list(host, &both, Some(batch));
    rig.turn();
    rig.list(host, &both, Some(rest(&rig, &tall, from)));
    rig.turn();
    rig.stage.direct().0.settle();
    rig.list(host, &both[1..], Some(rest(&rig, &tall, from)));
    rig.turn();
    let mut batch = BatchLease::new(rig.renderer);
    let again = batch
        .add(&tall, Cursor::START)
        .expect("it copies")
        .expect("two batches");
    rig.list(host, &both[1..], Some(batch));
    rig.turn();
    rig.list(host, &both[1..], Some(rest(&rig, &tall, again)));
    rig.turn();
    let (drawn, dropped) = (Outcome::Presented, Outcome::Dropped);
    assert_eq!(
        answers(&rig.reports()),
        [
            (earned(&[drawn, dropped]), Some(2)),
            (earned(&[drawn, Outcome::Failed(Failure::Budget)]), Some(0)),
            (earned(&[dropped]), Some(0)),
            (earned(&[dropped]), Some(1)),
            (earned(&[drawn]), Some(1)),
        ],
        "the last part again takes nothing; a restart builds it"
    );
}

/// How the thread ended, waited for at most ten seconds, so a thread that never ends fails.
fn joined(exit: Shutdown) -> Exit {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !exit.is_finished() {
        assert!(
            Instant::now() < deadline,
            "the stage thread ends within ten seconds"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    exit.wait()
}

/// A route that, on the stage's thread, notes the host window it holds and whether the last one
/// it saw still exists at each post.
#[cfg(windows)]
struct Watching {
    route: SyncSender<Event>,
    window: Arc<AtomicUsize>,
    alive: Arc<AtomicBool>,
}

#[cfg(windows)]
impl EventSink for Watching {
    fn post(&self, event: Event) -> Result<(), Event> {
        if let Some(hwnd) = probe::host() {
            self.window
                .store(hwnd.0.expose_provenance(), Ordering::Relaxed);
        }
        let hwnd = HWND(ptr::with_exposed_provenance_mut(
            self.window.load(Ordering::Relaxed),
        ));
        let alive = !hwnd.is_invalid() && probe::exists(hwnd);
        self.alive.store(alive, Ordering::Relaxed);
        Route(self.route.clone()).post(event)
    }
}

/// What a watching route saw.
#[cfg(windows)]
struct Watched {
    events: Receiver<Event>,
    window: Arc<AtomicUsize>,
    alive: Arc<AtomicBool>,
}

#[cfg(windows)]
impl Watched {
    fn new() -> (Box<dyn EventSink>, Self) {
        let (route, events) = sync_channel(9);
        let (window, alive) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let sink = Watching {
            route,
            window: Arc::clone(&window),
            alive: Arc::clone(&alive),
        };
        let watched = Self {
            events,
            window,
            alive,
        };
        (Box::new(sink), watched)
    }

    fn next(&self) -> Report {
        let event = self.events.recv_timeout(Duration::from_secs(10));
        event.expect("an event within ten seconds").into_parts().0
    }

    /// Every event until the route closes, which it does once the thread is gone.
    fn rest(&self) -> Vec<Report> {
        let mut reports = Vec::new();
        loop {
            match self.events.recv_timeout(Duration::from_secs(10)) {
                Ok(event) => reports.push(event.into_parts().0),
                Err(RecvTimeoutError::Disconnected) => return reports,
                Err(RecvTimeoutError::Timeout) => panic!("the route stays open: {reports:?}"),
            }
        }
    }

    /// The host window the route saw, and whether it existed at the last post.
    fn host(&self) -> (HWND, bool) {
        let at = self.window.load(Ordering::Relaxed);
        (
            HWND(ptr::with_exposed_provenance_mut(at)),
            self.alive.load(Ordering::Relaxed),
        )
    }
}

#[cfg(windows)]
#[test]
fn three_frames_submitted_while_the_thread_waits_are_each_answered_once() {
    let _lock = super::gpu::shared();
    let (sink, watched) = Watched::new();
    let mut renderer = Renderer::new(sink, FAMILY);
    let (host, _) = renderer.open().expect("the first open starts the thread");
    let opened = watched.next();
    let sent: Vec<_> = (0..3)
        .map(|_| {
            let buf = renderer.buffer().expect("a buffer at home");
            renderer.submit(host, buf, None).ok()
        })
        .collect();
    let answered: Vec<_> = (0..3)
        .map(|_| match watched.next() {
            Report::Frame { submission, .. } => Some(submission),
            _ => None,
        })
        .collect();
    let more = watched.events.recv_timeout(Duration::from_millis(200));
    let exit = joined(renderer.shutdown());
    assert!(
        matches!(opened, Report::Opened { result: Ok(_), .. }),
        "{opened:?}"
    );
    assert_eq!(answered, sent, "each frame answered once, in order");
    assert!(more.is_err(), "nothing more is answered");
    assert_eq!(exit, Exit::Ended);
}

#[cfg(windows)]
#[test]
fn a_shut_down_renderer_s_thread_destroys_its_host_says_so_and_a_second_opens_after_its_wait() {
    let _lock = super::gpu::shared();
    let (sink, watched) = Watched::new();
    let mut renderer = Renderer::new(sink, FAMILY);
    let (host, _) = renderer.open().expect("the first open starts the thread");
    let opened = watched.next();
    let exit = joined(renderer.shutdown());
    let rest = watched.rest();
    let (hwnd, alive) = watched.host();
    let (sink, again) = Watched::new();
    let mut second = Renderer::new(sink, FAMILY);
    let reopened = second.open().map(|_| again.next());
    let second_exit = joined(second.shutdown());
    assert!(
        matches!(opened, Report::Opened { result: Ok(_), .. }),
        "{opened:?}"
    );
    assert_eq!(
        (exit, rest),
        (
            Exit::Ended,
            vec![Report::Stopped {
                host: Some(host),
                gone: true
            }]
        ),
        "the guard's report is the last, then the route closes"
    );
    assert_eq!(
        (hwnd.is_invalid(), alive, probe::exists(hwnd)),
        (false, false, false),
        "the window was made, and gone when the guard posted"
    );
    assert!(
        matches!(reopened, Some(Report::Opened { result: Ok(_), .. })),
        "{reopened:?}"
    );
    assert_eq!(second_exit, Exit::Ended);
}

#[cfg(windows)]
#[test]
fn an_open_queued_before_the_renderer_goes_makes_its_window_and_the_guard_destroys_it() {
    let _lock = super::gpu::shared();
    let (sink, watched) = Watched::new();
    let mut renderer = Renderer::new(sink, FAMILY);
    let (host, _) = renderer.open().expect("the first open starts the thread");
    let exit = joined(renderer.shutdown());
    let reports = watched.rest();
    let (hwnd, alive) = watched.host();
    assert_eq!(exit, Exit::Ended);
    assert!(
        matches!(
            reports[..],
            [
                Report::Opened { host: opened, result: Ok(_), .. },
                Report::Stopped { host: Some(stopped), gone: true },
            ] if opened == host && stopped == host
        ),
        "{reports:?}"
    );
    assert_eq!((hwnd.is_invalid(), alive), (false, false));
}

#[test]
fn a_start_that_fails_closes_the_renderer_and_refuses_every_frame() {
    let (route, _events) = sync_channel(9);
    let mut renderer = Renderer::new(Box::new(Route(route)), FAMILY);
    let before = renderer.closed();
    REFUSE_SPAWN.set(true);
    let opened = renderer.open();
    REFUSE_SPAWN.set(false);
    let buf = renderer.buffer().expect("a buffer at home");
    let refused = renderer
        .submit(HostId::next(), buf, None)
        .map_err(|refused| refused.why);
    assert_eq!(
        (before, opened, renderer.closed(), refused.err()),
        (false, None, true, Some(Refusal::Closed))
    );
    assert_eq!(
        joined(renderer.shutdown()),
        Exit::Ended,
        "no thread to wait for"
    );
}

#[cfg(windows)]
#[test]
fn a_panic_through_the_clock_destroys_the_window_says_so_and_the_wait_answers_panicked() {
    super::gpu::surface::in_child_at(
        concat!(
            "tests::turn::",
            "a_panic_through_the_clock_destroys_the_window_says_so_and_the_wait_answers_panicked"
        ),
        || {
            let (sink, watched) = Watched::new();
            let host = HostId::next();
            let thread = thread::spawn(move || {
                let mut rig = rig_with(sink, sync_channel(1).1);
                rig.send(Control::Open {
                    open: Open::default(),
                    request: RequestId::next(),
                    host,
                });
                rig.turn();
                rig.send(Control::Tick);
                rig.stage.turn(&|| -> Instant { panic!("the clock fails") });
            });
            let exit = joined(Shutdown { exit: Some(thread) });
            let reports = watched.rest();
            let (hwnd, alive) = watched.host();
            assert_eq!(exit, Exit::Panicked);
            assert!(
                matches!(
                    reports[..],
                    [
                        Report::Opened { result: Ok(_), .. },
                        Report::Stopped { host: Some(stopped), gone: true },
                    ] if stopped == host
                ),
                "{reports:?}"
            );
            assert_eq!(
                (hwnd.is_invalid(), alive),
                (false, false),
                "the window was gone when the guard posted"
            );
        },
    );
}
