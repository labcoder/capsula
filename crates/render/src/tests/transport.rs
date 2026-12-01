//! The owner's handle against a fake stage: what it lends, what it admits, which receipts count,
//! when it closes, and that each send wakes the stage after its item is queued.

use std::{
    iter,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::TryRecvError,
    },
    time::Instant,
};

use kumochi_protocol::{geometry::WindowRef, message::SceneId};

use super::{cache, contains, filler, label};
use crate::{
    BatchLease, Cursor, Event, FrameLease, GeometryId, HostEnd, HostFailure, HostId, OpenFailure,
    Opened, Record, Refusal, Refused, Renderer, Report, RequestId, SubmissionId, Swap, Tick,
    limits::{FRAME_BUFFERS, PICTURES},
    stage::{Control, Inbox},
};

/// A handle, its stage's end, and how many times it woke the stage.
pub(super) fn linked() -> (Renderer, Inbox, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&wakes);
    let (renderer, inbox) = Renderer::linked(move || {
        counted.fetch_add(1, Ordering::Relaxed);
    });
    (renderer, inbox, wakes)
}

fn woken(wakes: &AtomicUsize) -> usize {
    wakes.load(Ordering::Relaxed)
}

const OPENED: Result<Opened, OpenFailure> = Ok(Opened {
    scale: 1.0,
    size: [8, 8],
    excluded: None,
});

/// A failed open that left no window.
const NONE_LEFT: Result<Opened, OpenFailure> = Err(OpenFailure {
    kind: HostFailure::Window,
    gone: true,
});

/// A failed open whose window could not be shown gone.
const ONE_LEFT: Result<Opened, OpenFailure> = Err(OpenFailure {
    kind: HostFailure::Window,
    gone: false,
});

fn tick() -> Tick {
    Tick {
        at: Instant::now(),
        interval: None,
    }
}

fn keeping(scene: u64) -> [Option<SceneId>; PICTURES] {
    let mut keep = [None; PICTURES];
    keep[0] = Some(SceneId(scene));
    keep
}

fn swap(successor: u64) -> Swap {
    Swap {
        successor: SceneId(successor),
        replaced: keeping(1),
        until: Instant::now(),
    }
}

fn kind(control: &Control) -> &'static str {
    match control {
        Control::Barrier { .. } => "barrier",
        Control::Open { .. } => "open",
        Control::Restack { .. } => "restack",
        Control::Retire { .. } => "retire",
        Control::Exclude { .. } => "exclude",
        Control::Restore { .. } => "restore",
        Control::Tick => "tick",
    }
}

/// The control requests queued, oldest first, taken.
pub(super) fn queued(inbox: &Inbox) -> Vec<&'static str> {
    iter::from_fn(|| inbox.control().ok())
        .map(|control| kind(&control))
        .collect()
}

/// Opens a host and settles its receipt.
pub(super) fn open(renderer: &mut Renderer, inbox: &Inbox) -> HostId {
    let (host, request) = renderer.open().expect("an open is sent");
    assert_eq!(queued(inbox), ["open"]);
    let result = OPENED;
    renderer.settle(Event::report(
        inbox,
        Report::Opened {
            request,
            host,
            result,
        },
    ));
    host
}

/// Submits an empty frame with no batch, which must be admitted.
fn submit(renderer: &mut Renderer, host: HostId) -> SubmissionId {
    let buf = renderer.buffer().expect("a buffer is home");
    renderer
        .submit(host, buf, None)
        .map_err(|refused| refused.why)
        .expect("admitted")
}

/// Submits a frame and the batch, which must be refused, and restores both: why.
fn refusal(renderer: &mut Renderer, host: HostId) -> Refusal {
    let buf = renderer.buffer().expect("a buffer is home");
    let input = renderer.input();
    let Refused { why, buf, input } = renderer.submit(host, buf, input).expect_err("refused");
    renderer.restore_buffer(buf).expect("its own buffer");
    if let Some(input) = input {
        renderer.restore_input(input).expect("its own batch");
    }
    why
}

/// How many buffers are home before none, and whether the batch is; all go back.
fn home(renderer: &mut Renderer) -> (usize, bool) {
    let buffers: Vec<FrameLease> = iter::from_fn(|| renderer.buffer()).collect();
    let input = renderer.input();
    let counted = (buffers.len(), input.is_some());
    for buf in buffers {
        renderer.restore_buffer(buf).expect("its own buffer");
    }
    if let Some(input) = input {
        renderer.restore_input(input).expect("its own batch");
    }
    counted
}

/// The fake stage's answer to the oldest queued frame: nothing drawn, its leases brought home.
fn answer(inbox: &Inbox) -> (Report, Event) {
    let frame = inbox.frame().expect("a frame is queued");
    let report = Report::Frame {
        host: frame.host,
        submission: frame.id,
        at: Instant::now(),
        outcomes: [None; PICTURES],
        taken: frame.input.as_ref().map(|_| 0),
        tick: None,
    };
    (report, Event::frame(inbox, report, frame.buf, frame.input))
}

fn receipt(inbox: &Inbox, request: RequestId) -> Event {
    Event::report(
        inbox,
        Report::Barrier {
            request,
            cleared: true,
        },
    )
}

/// A retire's receipt: no window is left.
fn retired(inbox: &Inbox, request: RequestId, host: HostId) -> Event {
    Event::report(
        inbox,
        Report::Retired {
            request,
            host,
            gone: true,
        },
    )
}

#[test]
fn three_buffers_and_one_batch_are_lent_and_no_more() {
    let (mut renderer, _inbox, _) = linked();
    let buffers: Vec<bool> = (0..4).map(|_| renderer.buffer().is_some()).collect();
    let inputs = [renderer.input().is_some(), renderer.input().is_some()];
    assert_eq!(
        (buffers, inputs),
        (vec![true, true, true, false], [true, false])
    );
}

#[test]
fn a_lease_from_another_renderer_is_refused_and_handed_back() {
    let (mut one, inbox, wakes) = linked();
    let (mut other, _other_inbox, _) = linked();
    let host = open(&mut one, &inbox);
    let before = woken(&wakes);
    let cases = [
        (other.buffer(), None),
        (one.buffer(), other.input()),
        (other.buffer(), one.input()),
    ];
    for (at, (buf, input)) in cases.into_iter().enumerate() {
        let buf = buf.expect("a buffer");
        let sent = (buf.owner(), input.as_ref().map(BatchLease::owner));
        let refused = one.submit(host, buf, input).expect_err("refused");
        let back = (
            refused.buf.owner(),
            refused.input.as_ref().map(BatchLease::owner),
        );
        assert_eq!((refused.why, back), (Refusal::Foreign, sent), "case {at}");
    }
    assert_eq!(
        (inbox.frame().err(), woken(&wakes)),
        (Some(TryRecvError::Empty), before)
    );
}

#[test]
fn another_renderers_lease_is_never_pooled() {
    let (mut one, inbox, _) = linked();
    let (mut other, other_inbox, _) = linked();
    let host = open(&mut one, &inbox);
    for _ in 0..FRAME_BUFFERS {
        submit(&mut one, host);
    }
    let stray = other.buffer().expect("its buffer");
    let stray = one.restore_buffer(stray).expect_err("not this renderer's");
    let batch = one.input().expect("its batch");
    let theirs = one
        .restore_input(other.input().expect("their batch"))
        .expect_err("not this renderer's");
    other.restore_input(theirs).expect("its own batch");
    one.restore_input(batch).expect("its own batch");
    let report = Report::Frame {
        host,
        submission: SubmissionId::next(),
        at: Instant::now(),
        outcomes: [None; PICTURES],
        taken: None,
        tick: None,
    };
    one.settle(Event::frame(&inbox, report, stray, None));
    let theirs = other.buffer().expect("its buffer");
    one.settle(Event::frame(&other_inbox, report, theirs, None));
    assert!(one.buffer().is_none(), "nothing foreign was pooled");
    for _ in 0..FRAME_BUFFERS {
        one.settle(answer(&inbox).1);
    }
    assert_eq!(home(&mut one), (3, true));
}

#[test]
fn a_submission_refused_for_a_barrier_hands_both_leases_back() {
    let (mut renderer, inbox, _) = linked();
    let host = open(&mut renderer, &inbox);
    renderer.barrier(keeping(1), None).expect("sent");
    let (buf, input) = (renderer.buffer().expect("a buffer"), renderer.input());
    let Refused { why, buf, input } = renderer.submit(host, buf, input).expect_err("refused");
    assert_eq!(why, Refusal::Barrier);
    renderer.restore_buffer(buf).expect("its own buffer");
    renderer
        .restore_input(input.expect("the batch came back"))
        .expect("its own batch");
    assert_eq!(home(&mut renderer), (3, true));
}

#[test]
fn a_refusal_names_the_first_reason_that_applies_in_order() {
    let (mut one, inbox, _) = linked();
    let (mut other, _, _) = linked();
    open(&mut one, &inbox);
    one.barrier(keeping(1), None).expect("sent");
    let wrong = HostId::next();
    let theirs = other.buffer().expect("their buffer");
    let Refused { why, buf, .. } = one.submit(wrong, theirs, None).expect_err("refused");
    assert_eq!(why, Refusal::Foreign);
    assert_eq!(refusal(&mut one, wrong), Refusal::Barrier);
    drop(inbox);
    one.want_tick();
    let Refused { why, .. } = one.submit(wrong, buf, None).expect_err("refused");
    assert_eq!(why, Refusal::Closed);
}

#[test]
fn a_barrier_goes_out_with_every_buffer_in_flight_and_carries_its_cut() {
    let (mut renderer, inbox, _) = linked();
    let host = open(&mut renderer, &inbox);
    for _ in 0..FRAME_BUFFERS {
        submit(&mut renderer, host);
    }
    let cut = swap(5);
    let sent = renderer
        .barrier(keeping(3), Some(cut))
        .expect("sent with no buffer home");
    assert!(matches!(
        inbox.control(),
        Ok(Control::Barrier { request, keep, swap })
            if request == sent && keep == keeping(3) && swap == Some(cut)
    ));
}

#[test]
fn no_frame_is_admitted_while_a_barrier_is_out_or_waiting() {
    let (mut renderer, inbox, _) = linked();
    let host = open(&mut renderer, &inbox);
    let first = renderer.barrier(keeping(1), None).expect("sent");
    let out = refusal(&mut renderer, host);
    assert_eq!(renderer.barrier(keeping(2), None), None, "it waits");
    let waiting = refusal(&mut renderer, host);
    assert_eq!((out, waiting), (Refusal::Barrier, Refusal::Barrier));
    let second = renderer
        .settle(receipt(&inbox, first))
        .and_then(|answer| answer.sent)
        .expect("the waiting one");
    assert_eq!(refusal(&mut renderer, host), Refusal::Barrier);
    renderer.settle(receipt(&inbox, second));
    assert_eq!(inbox.frame().err(), Some(TryRecvError::Empty));
    let id = submit(&mut renderer, host);
    assert_eq!(inbox.frame().map(|frame| frame.id).ok(), Some(id));
}

#[test]
fn a_third_barrier_replaces_the_waiting_one_and_only_it_goes_out() {
    let (mut renderer, inbox, _) = linked();
    let host = open(&mut renderer, &inbox);
    let first = renderer.barrier(keeping(1), Some(swap(2))).expect("sent");
    assert_eq!(queued(&inbox), ["barrier"]);
    assert_eq!(renderer.barrier(keeping(2), Some(swap(3))), None);
    let third = swap(4);
    assert_eq!(renderer.barrier(keeping(3), Some(third)), None);
    let sent = renderer
        .settle(receipt(&inbox, first))
        .and_then(|answer| answer.sent)
        .expect("one goes out");
    assert!(matches!(
        inbox.control(),
        Ok(Control::Barrier { request, keep, swap })
            if request == sent && keep == keeping(3) && swap == Some(third)
    ));
    assert_eq!(inbox.control().err(), Some(TryRecvError::Empty));
    assert_eq!(refusal(&mut renderer, host), Refusal::Barrier);
    renderer.settle(receipt(&inbox, sent));
    submit(&mut renderer, host);
}

#[test]
fn only_the_receipt_of_the_barrier_out_lets_the_waiting_one_go() {
    let (mut renderer, inbox, _) = linked();
    let host = open(&mut renderer, &inbox);
    let first = renderer.barrier(keeping(1), None).expect("sent");
    assert_eq!(renderer.barrier(keeping(2), None), None);
    let second = renderer
        .settle(receipt(&inbox, first))
        .and_then(|answer| answer.sent)
        .expect("B2 goes");
    assert_eq!(renderer.barrier(keeping(3), None), None, "B3 waits");
    assert_eq!(queued(&inbox), ["barrier", "barrier"]);
    for stray in [receipt(&inbox, first), receipt(&inbox, RequestId::next())] {
        assert_eq!(renderer.settle(stray).map(|answer| answer.sent), Some(None));
    }
    assert_eq!(inbox.control().err(), Some(TryRecvError::Empty));
    assert_eq!(refusal(&mut renderer, host), Refusal::Barrier);
    let third = renderer
        .settle(receipt(&inbox, second))
        .and_then(|answer| answer.sent);
    assert!(matches!(
        inbox.control(),
        Ok(Control::Barrier { request, keep, .. }) if Some(request) == third && keep == keeping(3)
    ));
}

#[test]
fn a_host_opens_only_once_the_last_is_proved_gone() {
    let (mut renderer, inbox, _) = linked();
    let (first, request) = renderer.open().expect("sent");
    assert_eq!(renderer.open(), None, "one at a time");
    let result = OPENED;
    renderer.settle(Event::report(
        &inbox,
        Report::Opened {
            request,
            host: first,
            result,
        },
    ));
    assert_eq!(renderer.open(), None, "not proved gone");
    submit(&mut renderer, first);
    let why = HostEnd::Window;
    renderer.settle(Event::report(&inbox, Report::Ended { host: first, why }));
    assert_eq!(
        (refusal(&mut renderer, first), renderer.open()),
        (Refusal::Host, None)
    );
    let retire = renderer.retire(first).expect("sent");
    assert_eq!(renderer.open(), None, "a retire is out");
    for (request, host) in [(RequestId::next(), first), (retire, HostId::next())] {
        renderer.settle(retired(&inbox, request, host));
        assert_eq!(renderer.open(), None, "another request or another host");
    }
    renderer.settle(retired(&inbox, retire, first));
    let (second, _) = renderer.open().expect("proved gone");
    assert_ne!(second, first);
    assert_eq!(refusal(&mut renderer, first), Refusal::Host);
    submit(&mut renderer, second);
}

#[test]
fn a_host_not_shown_gone_is_final() {
    let (mut renderer, inbox, _) = linked();
    let host = open(&mut renderer, &inbox);
    let request = renderer.retire(host).expect("sent");
    renderer.settle(Event::report(
        &inbox,
        Report::Retired {
            request,
            host,
            gone: false,
        },
    ));
    for late in [
        retired(&inbox, request, host),
        retired(&inbox, RequestId::next(), host),
    ] {
        renderer.settle(late);
    }
    let refused = refusal(&mut renderer, host);
    assert_eq!(
        (renderer.open(), renderer.retire(host), refused),
        (None, None, Refusal::Host)
    );
    assert!(renderer.barrier(keeping(1), None).is_some());
    renderer.want_tick();
    assert_eq!(queued(&inbox), ["retire", "barrier", "tick"]);
}

#[test]
fn a_host_not_shown_gone_stays_final_whatever_order_its_receipts_come_in() {
    let (mut renderer, inbox, _) = linked();
    let (host, request) = renderer.open().expect("sent");
    let retire = renderer
        .retire(host)
        .expect("sent before the open's receipt");
    let result = NONE_LEFT;
    renderer.settle(Event::report(
        &inbox,
        Report::Opened {
            request,
            host,
            result,
        },
    ));
    let gone = false;
    renderer.settle(Event::report(
        &inbox,
        Report::Retired {
            request: retire,
            host,
            gone,
        },
    ));
    assert_eq!((renderer.open(), renderer.retire(host)), (None, None));
    assert_eq!(queued(&inbox), ["open", "retire"]);
}

#[test]
fn a_failed_open_frees_the_host_only_when_no_window_is_left() {
    let (mut renderer, inbox, _) = linked();
    let (first, request) = renderer.open().expect("sent");
    let result = NONE_LEFT;
    renderer.settle(Event::report(
        &inbox,
        Report::Opened {
            request,
            host: first,
            result,
        },
    ));
    assert_eq!(refusal(&mut renderer, first), Refusal::Host);
    let (second, request) = renderer.open().expect("the first left no window");
    let retire = renderer
        .retire(second)
        .expect("sent before the open's receipt");
    let result = NONE_LEFT;
    renderer.settle(Event::report(
        &inbox,
        Report::Opened {
            request,
            host: second,
            result,
        },
    ));
    assert_eq!(renderer.open(), None, "the retire is still out");
    renderer.settle(retired(&inbox, retire, second));
    let (third, request) = renderer.open().expect("the retire was answered");
    let result = ONE_LEFT;
    renderer.settle(Event::report(
        &inbox,
        Report::Opened {
            request,
            host: third,
            result,
        },
    ));
    assert_eq!(queued(&inbox), ["open", "open", "retire", "open"]);
    assert_eq!((renderer.open(), renderer.retire(third)), (None, None));
}

#[test]
fn a_retire_ends_admission_at_once_and_is_sent_once() {
    let (mut renderer, inbox, _) = linked();
    let host = open(&mut renderer, &inbox);
    let request = renderer.retire(host).expect("sent");
    let refused = refusal(&mut renderer, host);
    assert_eq!(home(&mut renderer), (3, true), "the batch came back");
    let again = (renderer.retire(host), renderer.retire(HostId::next()));
    assert_eq!((refused, again), (Refusal::Host, (None, None)));
    let sent: Vec<Control> = iter::from_fn(|| inbox.control().ok()).collect();
    assert!(matches!(
        sent.as_slice(),
        [Control::Retire { request: r, host: h }] if *r == request && *h == host
    ));
}

#[test]
fn a_closed_stage_refuses_every_send_and_never_wakes() {
    let (mut renderer, inbox, wakes) = linked();
    let host = open(&mut renderer, &inbox);
    drop(inbox);
    let before = woken(&wakes);
    let refused = [refusal(&mut renderer, host), refusal(&mut renderer, host)];
    assert_eq!(refused, [Refusal::Closed; 2]);
    let sends = (
        renderer.barrier(keeping(1), None),
        renderer.open(),
        renderer.retire(host),
    );
    assert_eq!(sends, (None, None, None));
    renderer.want_tick();
    assert_eq!((home(&mut renderer), woken(&wakes)), ((3, true), before));
    let (mut renderer, inbox, _) = linked();
    let stopped = Report::Stopped {
        host: None,
        gone: true,
    };
    renderer.settle(Event::report(&inbox, stopped));
    assert_eq!(renderer.barrier(keeping(1), None), None);
    renderer.want_tick();
    assert_eq!(
        (inbox.control().err(), inbox.frame().err()),
        (
            Some(TryRecvError::Disconnected),
            Some(TryRecvError::Disconnected)
        ),
        "closed, and nothing queued after the Stopped"
    );
}

/// What a wake found: the next two control requests and the frames queue.
type Seen = (
    Result<&'static str, TryRecvError>,
    Result<&'static str, TryRecvError>,
    Option<TryRecvError>,
);

#[test]
fn a_dropped_renderer_closes_its_queues_before_its_last_wake() {
    let slot: Arc<Mutex<Option<Inbox>>> = Arc::new(Mutex::new(None));
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
    let reading = Arc::new(AtomicBool::new(true));
    let wake = {
        let (slot, seen, reading) = (Arc::clone(&slot), Arc::clone(&seen), Arc::clone(&reading));
        move || {
            let inbox = slot.lock().expect("the inbox");
            if let Some(inbox) = inbox.as_ref().filter(|_| reading.load(Ordering::Relaxed)) {
                let next = || inbox.control().map(|control| kind(&control));
                let found = (next(), next(), inbox.frame().err());
                seen.lock().expect("the log").push(found);
            }
        }
    };
    let (mut renderer, inbox) = Renderer::linked(wake);
    *slot.lock().expect("the inbox") = Some(inbox);
    renderer.want_tick();
    reading.store(false, Ordering::Relaxed);
    renderer.barrier(keeping(1), None).expect("sent");
    reading.store(true, Ordering::Relaxed);
    drop(renderer);
    let empty = TryRecvError::Empty;
    let gone = TryRecvError::Disconnected;
    assert_eq!(
        *seen.lock().expect("the log"),
        [
            (Ok("tick"), Err(empty), Some(empty)),
            (Ok("barrier"), Err(gone), Some(gone))
        ]
    );
}

#[test]
fn each_admitted_send_wakes_the_stage_once_after_its_item_is_queued() {
    let slot: Arc<Mutex<Option<Inbox>>> = Arc::new(Mutex::new(None));
    let seen: Arc<Mutex<Vec<Option<&'static str>>>> = Arc::new(Mutex::new(Vec::new()));
    let wake = {
        let (slot, seen) = (Arc::clone(&slot), Arc::clone(&seen));
        move || {
            let inbox = slot.lock().expect("the inbox");
            let inbox = inbox.as_ref().expect("linked");
            let found = (inbox.control().map(|control| kind(&control)))
                .or_else(|_| inbox.frame().map(|_| "frame"))
                .ok();
            seen.lock().expect("the log").push(found);
        }
    };
    let (mut renderer, inbox) = Renderer::linked(wake);
    *slot.lock().expect("the inbox") = Some(inbox);
    let stamp = |report| {
        Event::report(
            slot.lock().expect("the inbox").as_ref().expect("linked"),
            report,
        )
    };
    let (host, request) = renderer.open().expect("sent");
    assert_eq!(renderer.open(), None);
    let result = OPENED;
    renderer.settle(stamp(Report::Opened {
        request,
        host,
        result,
    }));
    submit(&mut renderer, host);
    let first = renderer.barrier(keeping(1), None).expect("sent");
    assert_eq!(refusal(&mut renderer, host), Refusal::Barrier);
    renderer.want_tick();
    assert_eq!(renderer.barrier(keeping(2), None), None);
    let cleared = true;
    renderer.settle(stamp(Report::Barrier {
        request: first,
        cleared,
    }));
    renderer.retire(host).expect("sent");
    let log = seen.lock().expect("the log").clone();
    assert_eq!(
        log,
        ["open", "frame", "barrier", "tick", "barrier", "retire"].map(Some)
    );
}

#[test]
fn a_replaced_renderers_late_events_change_nothing_on_its_successor() {
    let (mut old, old_inbox, _) = linked();
    let old_host = open(&mut old, &old_inbox);
    let old_submission = submit(&mut old, old_host);
    let old_retire = old.retire(old_host).expect("sent");
    drop(old);
    let (mut new, inbox, _) = linked();
    let host = open(&mut new, &inbox);
    new.want_tick();
    let submission = submit(&mut new, host);
    assert!(host != old_host && submission > old_submission);
    let late = [
        Report::Stopped {
            host: None,
            gone: true,
        },
        Report::Tick(tick()),
        Report::Ended {
            host,
            why: HostEnd::Device,
        },
        Report::Retired {
            request: old_retire,
            host: old_host,
            gone: true,
        },
    ];
    for report in late {
        assert_eq!(new.settle(Event::report(&old_inbox, report)), None);
    }
    new.want_tick();
    submit(&mut new, host);
    let request = new.retire(host).expect("sent");
    assert_eq!(new.settle(retired(&old_inbox, request, host)), None);
    assert_eq!(new.open(), None, "a stranger's receipt proves nothing");
    assert_eq!(queued(&inbox), ["tick", "retire"]);
}

#[test]
fn a_frame_and_its_batch_come_back_cleared_and_wiped() {
    let marker = "MARKER-6b1f-handle";
    let (mut renderer, inbox, _) = linked();
    let host = open(&mut renderer, &inbox);
    let cut = swap(2);
    let fill = |renderer: &mut Renderer| {
        let mut buf = renderer.buffer().expect("a buffer");
        for scene in [1, 2] {
            buf.picture(SceneId(scene), GeometryId(scene), None, |list| {
                list.push(filler(0, 0, 1))
            })
            .expect("it fits");
        }
        buf.set_swap(Some(cut));
        let mut input = renderer.input().expect("the batch");
        input
            .add(&cache(0, 1, &[label(marker)]), Cursor::START)
            .expect("the label fits");
        (buf, input)
    };
    let emptied = |renderer: &mut Renderer| {
        let (buf, input) = (
            renderer.buffer().expect("a buffer"),
            renderer.input().expect("it"),
        );
        let wiped = input.text_storage().iter().all(|byte| *byte == 0);
        let found = (buf.pictures().len(), buf.swap(), wiped);
        renderer.restore_buffer(buf).expect("its own buffer");
        renderer.restore_input(input).expect("its own batch");
        found
    };
    let (buf, input) = fill(&mut renderer);
    renderer
        .submit(host, buf, Some(input))
        .map_err(|refused| refused.why)
        .expect("admitted");
    let frame = inbox.frame().expect("queued");
    let text = frame
        .input
        .as_ref()
        .map(|input| contains(input.text_storage(), marker.as_bytes()));
    assert_eq!(
        (frame.buf.pictures().len(), frame.buf.swap(), text),
        (2, Some(cut), Some(true))
    );
    let report = Report::Frame {
        host,
        submission: frame.id,
        at: Instant::now(),
        outcomes: [None; PICTURES],
        taken: Some(1),
        tick: None,
    };
    renderer.settle(Event::frame(&inbox, report, frame.buf, frame.input));
    assert_eq!(emptied(&mut renderer), (0, None, true), "settled");
    let (buf, input) = fill(&mut renderer);
    renderer.restore_buffer(buf).expect("its own buffer");
    renderer.restore_input(input).expect("its own batch");
    assert_eq!(emptied(&mut renderer), (0, None, true), "restored");
}

#[test]
fn one_tick_is_outstanding_until_a_report_carries_it() {
    let (mut renderer, inbox, _) = linked();
    renderer.want_tick();
    renderer.want_tick();
    assert_eq!(queued(&inbox), ["tick"]);
    renderer.settle(Event::report(&inbox, Report::Tick(tick())));
    renderer.want_tick();
    assert_eq!(queued(&inbox), ["tick"]);
    let riding = Report::Frame {
        host: HostId::next(),
        submission: SubmissionId::next(),
        at: Instant::now(),
        outcomes: [None; PICTURES],
        taken: None,
        tick: Some(tick()),
    };
    renderer.settle(Event::report(&inbox, riding));
    renderer.want_tick();
    assert_eq!(queued(&inbox), ["tick"]);
}

#[test]
fn every_lease_comes_home_whatever_order_the_answers_come_in() {
    let (mut renderer, inbox, _) = linked();
    let host = open(&mut renderer, &inbox);
    let (buf, input) = (renderer.buffer().expect("a buffer"), renderer.input());
    renderer
        .submit(host, buf, input)
        .map_err(|refused| refused.why)
        .expect("admitted");
    submit(&mut renderer, host);
    submit(&mut renderer, host);
    let barrier = renderer.barrier(keeping(1), None).expect("sent");
    let retire = renderer.retire(host).expect("sent");
    let [first, second, third] = [answer(&inbox), answer(&inbox), answer(&inbox)];
    let cleared = Report::Barrier {
        request: barrier,
        cleared: true,
    };
    let gone = Report::Retired {
        request: retire,
        host,
        gone: true,
    };
    let order = [
        (gone, Event::report(&inbox, gone)),
        third,
        (cleared, Event::report(&inbox, cleared)),
        first,
        second,
    ];
    for (posted, event) in order {
        assert_eq!(
            renderer.settle(event).map(|answer| answer.report),
            Some(posted)
        );
    }
    assert_eq!(home(&mut renderer), (3, true));
}

#[test]
fn the_queues_hold_three_frames_and_one_of_each_control() {
    let (mut renderer, inbox, wakes) = linked();
    let (host, _) = renderer.open().expect("sent");
    let ids: Vec<SubmissionId> = (0..FRAME_BUFFERS)
        .map(|_| submit(&mut renderer, host))
        .collect();
    renderer.restack(host, WindowRef(1)).expect("sent");
    renderer.retire(host).expect("sent");
    renderer.barrier(keeping(1), None).expect("sent");
    renderer.want_tick();
    let frames: Vec<SubmissionId> = iter::from_fn(|| inbox.frame().ok())
        .map(|frame| frame.id)
        .collect();
    assert_eq!(
        (frames, queued(&inbox), woken(&wakes)),
        (ids, vec!["open", "restack", "retire", "barrier", "tick"], 8)
    );
}

#[test]
fn a_refusal_and_a_renderer_print_kinds_and_counts_and_no_label() {
    let marker = "MARKER-93c4-refused";
    let (mut renderer, _inbox, _) = linked();
    let mut buf = renderer.buffer().expect("a buffer");
    let planted = Record {
        transform: [-1_234.5, 0.0, 0.0, -678.25, 0.0, 0.0],
        ..filler(0, 0, 1)
    };
    buf.picture(SceneId(1), GeometryId(1), None, |list| list.push(planted))
        .expect("it fits");
    let mut input = renderer.input().expect("the batch");
    input
        .add(&cache(0, 1, &[label(marker)]), Cursor::START)
        .expect("the label fits");
    let refused = renderer
        .submit(HostId::next(), buf, Some(input))
        .expect_err("no host");
    let text = format!("text_bytes: {}", marker.len());
    let bytes = format!("{:?}", marker.as_bytes());
    let poses = [-1_234.5_f32, -678.25].map(|n| format!("{:?}", n.to_le_bytes()));
    let absent = [
        marker,
        &bytes[1..bytes.len() - 1],
        "-1234.5",
        "-678.25",
        &poses[0],
        &poses[1],
    ];
    for (printed, present) in [
        (
            format!("{refused:?} {refused:#?}"),
            vec!["Refused", "Host", "pictures: 1, records: 1", &text],
        ),
        (
            format!("{renderer:?} {renderer:#?}"),
            vec![
                "Renderer",
                "frames_home: 2",
                "input_home: false",
                "closed: false",
            ],
        ),
    ] {
        for marker in absent {
            assert!(!printed.contains(marker), "no {marker} in {printed}");
        }
        for kind in present {
            assert!(printed.contains(kind), "{kind} in {printed}");
        }
    }
}
