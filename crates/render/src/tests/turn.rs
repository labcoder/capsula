//! One turn of a stage built by hand, with no thread. On Windows its host is a real hidden window
//! the stage makes and destroys, on the software adapter under the device lock; elsewhere every
//! open answers `Window` with nothing left.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    time::Instant,
};
#[cfg(windows)]
use std::{thread, time::Duration};

use kumochi_protocol::message::SceneId;
#[cfg(windows)]
use windows::Win32::Foundation::HWND;

use super::filler;
#[cfg(windows)]
use crate::stage::{Woke, probe};
use crate::{
    BatchLease, Cursor, Event, EventSink, FrameLease, GeometryId, HostId, Outcome, Report,
    RequestId, SubmissionId, Tick,
    limits::PICTURES,
    stage::{Control, Signal, Stage, Submission, Timer, Turn, fresh, queues},
};
#[cfg(windows)]
use crate::{HostEnd, Opened, limits::GPU_BUDGET};
#[cfg(not(windows))]
use crate::{HostFailure, OpenFailure};

#[cfg(windows)]
type Lock = std::sync::MutexGuard<'static, crate::Gpu>;
#[cfg(not(windows))]
type Lock = ();

/// A route that holds nine events.
struct Route(SyncSender<Event>);

impl EventSink for Route {
    fn post(&self, event: Event) -> Result<(), Event> {
        self.0
            .try_send(event)
            .map_err(|(TrySendError::Full(event) | TrySendError::Disconnected(event))| event)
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
struct Rig {
    frames: SyncSender<Submission>,
    controls: SyncSender<Control>,
    renderer: u64,
    #[cfg(windows)]
    signal: Arc<Signal>,
    stage: Stage,
    events: Receiver<Event>,
    _lock: Lock,
}

fn rig_with(sink: Box<dyn EventSink>, events: Receiver<Event>) -> Rig {
    #[cfg(windows)]
    let lock = super::gpu::shared();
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
    let mut stage = Stage::new(inbox, sink, Arc::clone(&signal), timer);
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

fn rig() -> Rig {
    let (route, events) = sync_channel(9);
    rig_with(Box::new(Route(route)), events)
}

impl Rig {
    fn send(&self, control: Control) {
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

    fn turn(&mut self) -> Turn {
        self.stage.turn(&Instant::now)
    }

    fn reports(&self) -> Vec<Report> {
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
fn opened() -> (Rig, HostId, HWND) {
    let mut rig = rig();
    let host = HostId::next();
    rig.send(Control::Open {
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
    (rig, host, hwnd)
}

/// Makes the held window remember a display at twice the scale, so every display read differs.
#[cfg(windows)]
fn elsewhere(rig: &mut Rig) {
    let window = rig.stage.window().expect("a live host");
    let opened = window.opened();
    window.pretend(Opened {
        scale: opened.scale * 2.0,
        size: opened.size,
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
    rig.turn();
    assert_eq!(
        (rig.reports(), probe::exists(hwnd)),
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
        request: refused,
        host: hosts[0],
    });
    rig.turn();
    let failed = (rig.reports(), probe::hosts(), rig.stage.window().is_none());
    rig.stage
        .lend(crate::Gpu::software(GPU_BUDGET).expect("Direct3D 12's software adapter"));
    rig.send(Control::Open {
        request: open,
        host: hosts[1],
    });
    rig.send(Control::Retire {
        request: retire,
        host: hosts[1],
    });
    rig.send(Control::Open {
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
        finished.recv().expect("the test says when");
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
        request: second,
        host: other,
    });
    rig.turn();
    let answered = rig.reports();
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
