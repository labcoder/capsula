//! What crosses to the stage thread: events and leases that print no label, the parts an event
//! gives back, and an inbox that hands back what was queued in the order it was sent.

use std::{
    sync::mpsc::{TryRecvError, TrySendError},
    thread,
    time::Instant,
};

use kumochi_protocol::{geometry::WindowRef, message::SceneId};

use super::{cache, contains, filler, label};
use crate::{
    BatchLease, Cursor, Event, EventSink, FrameLease, GeometryId, HostId, Open, Outcome, Record,
    Renderer, Report, RequestId, SubmissionId, Swap, Tick,
    limits::{FRAME_BUFFERS, PICTURES},
    stage::{Control, Inbox, Submission, fresh, queues},
};

const fn sent<T: Send>() {}

const _: () = {
    sent::<Event>();
    sent::<Submission>();
    sent::<Control>();
    sent::<Inbox>();
    sent::<Renderer>();
};

const _: Option<&dyn EventSink> = None;

fn labelled_batch(owner: u64, marker: &str) -> BatchLease {
    let mut input = BatchLease::new(owner);
    input
        .add(&cache(0, 1, &[label(marker)]), Cursor::START)
        .expect("the label fits");
    assert!(contains(input.text_storage(), marker.as_bytes()));
    input
}

/// A frame buffer whose one record carries a pose the drawing chose.
fn posed(owner: u64) -> FrameLease {
    let mut buf = FrameLease::new(owner);
    let planted = Record {
        transform: [-1_234.5, 0.0, 0.0, -678.25, 0.0, 0.0],
        ..filler(0, 0, 1)
    };
    buf.picture(SceneId(1), GeometryId(1), None, |list| list.push(planted))
        .expect("it fits");
    buf
}

/// The stage's end of queues nobody sends on, for the renderer `renderer`.
fn inbox(renderer: u64) -> Inbox {
    queues(renderer).2
}

fn kept(scene: u64) -> [Option<SceneId>; PICTURES] {
    let mut keep = [None; PICTURES];
    keep[0] = Some(SceneId(scene));
    keep
}

#[test]
fn an_event_a_submission_and_a_control_print_kinds_and_counts_and_no_label() {
    let marker = "MARKER-2d8e-lease";
    let owner = fresh();
    let host = HostId::next();
    let mut outcomes = [None; PICTURES];
    outcomes[0] = Some(Outcome::Presented);
    let report = Report::Frame {
        host,
        submission: SubmissionId::next(),
        at: Instant::now(),
        outcomes,
        taken: Some(1),
        tick: None,
    };
    let event = Event::frame(
        &inbox(owner),
        report,
        posed(owner),
        Some(labelled_batch(owner, marker)),
    );
    let submission = Submission {
        host,
        id: SubmissionId::next(),
        buf: posed(owner),
        input: Some(labelled_batch(owner, marker)),
    };
    let control = Control::Barrier {
        request: RequestId::next(),
        keep: kept(1),
        swap: None,
    };
    let text = format!("text_bytes: {}", marker.len());
    let bytes = format!("{:?}", marker.as_bytes());
    let listed = &bytes[1..bytes.len() - 1];
    let poses = [-1_234.5_f32, -678.25].map(|n| format!("{:?}", n.to_le_bytes()));
    for (printed, present) in [
        (
            format!("{event:?} {event:#?}"),
            vec![
                "Frame {",
                "Presented",
                "FrameLease",
                "pictures: 1, records: 1",
                "BatchLease",
                &text,
            ],
        ),
        (
            format!("{submission:?} {submission:#?}"),
            vec!["Submission", "pictures: 1, records: 1", "BatchLease", &text],
        ),
        (
            format!("{control:?} {control:#?}"),
            vec!["Barrier", "SceneId(1)"],
        ),
    ] {
        assert!(!printed.contains(marker), "no label as text: {printed}");
        assert!(!printed.contains(listed), "no label as bytes: {printed}");
        for pose in ["-1234.5", "-678.25"]
            .into_iter()
            .chain(poses.iter().map(String::as_str))
        {
            assert!(!printed.contains(pose), "no pose {pose} in {printed}");
        }
        for kind in present {
            assert!(printed.contains(kind), "{kind} in {printed}");
        }
    }
}

#[test]
fn every_id_is_drawn_fresh_and_a_later_submission_orders_after() {
    let [first, second] = [SubmissionId::next(), SubmissionId::next()];
    assert!(first < second, "{first:?} before {second:?}");
    assert_ne!(HostId::next(), HostId::next());
    assert_ne!(RequestId::next(), RequestId::next());
    let there = thread::spawn(|| (0..64).map(|_| fresh()).collect::<Vec<_>>())
        .join()
        .expect("the other thread mints");
    let here: Vec<u64> = (0..4).map(|_| fresh()).collect();
    assert!(
        here.iter().all(|id| !there.contains(id)),
        "{here:?} and {there:?}"
    );
}

#[test]
fn an_event_carries_the_renderer_of_the_inbox_it_was_made_through() {
    let [one, other, lender] = [fresh(), fresh(), fresh()];
    let [first, second] = [inbox(one), inbox(other)];
    let tick = Report::Tick(Tick {
        at: Instant::now(),
        interval: None,
    });
    let stamped = [
        Event::report(&first, tick),
        Event::report(&second, tick),
        Event::frame(&second, tick, FrameLease::new(lender), None),
    ];
    assert_eq!(stamped.map(|event| event.renderer()), [one, other, other]);
}

#[test]
fn an_event_gives_back_its_report_and_the_leases_it_brought() {
    let tick = Report::Tick(Tick {
        at: Instant::now(),
        interval: None,
    });
    let (report, frame, input) = Event::report(&inbox(fresh()), tick).into_parts();
    assert_eq!(
        (report, frame.is_none(), input.is_none()),
        (tick, true, true)
    );
    let [buffers, batches] = [fresh(), fresh()];
    let receipt = Report::Barrier {
        request: RequestId::next(),
        cleared: true,
    };
    let event = Event::frame(
        &inbox(buffers),
        receipt,
        FrameLease::new(buffers),
        Some(BatchLease::new(batches)),
    );
    assert_eq!(*event.as_report(), receipt);
    let (report, frame, input) = event.into_parts();
    assert_eq!(
        (
            report,
            frame.map(|lease| lease.owner()),
            input.map(|lease| lease.owner())
        ),
        (receipt, Some(buffers), Some(batches))
    );
}

#[test]
fn a_fourth_frame_is_handed_back() {
    let (frames, _controls, _inbox) = queues(fresh());
    let (owner, host) = (fresh(), HostId::next());
    let ids: Vec<SubmissionId> = (0..4).map(|_| SubmissionId::next()).collect();
    let sent: Vec<_> = (ids.iter())
        .map(|&id| {
            frames.try_send(Submission {
                host,
                id,
                buf: FrameLease::new(owner),
                input: None,
            })
        })
        .collect();
    assert!(matches!(
        sent.as_slice(),
        [Ok(()), Ok(()), Ok(()), Err(TrySendError::Full(back))] if back.id == ids[3]
    ));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "both queues at their bounds, sent and taken in order, side by side"
)]
fn an_inbox_hands_back_frames_and_control_in_the_order_sent() {
    let owner = fresh();
    let (frames, control, inbox) = queues(owner);
    let host = HostId::next();
    let ids: Vec<SubmissionId> = (0..FRAME_BUFFERS).map(|_| SubmissionId::next()).collect();
    for (at, &id) in ids.iter().enumerate() {
        let submission = Submission {
            host,
            id,
            buf: FrameLease::new(owner),
            input: (at == 0).then(|| BatchLease::new(owner)),
        };
        assert!(
            matches!(frames.try_send(submission), Ok(())),
            "frame {at} fits"
        );
    }
    let [open, restack, retire, barrier] = [(); 4].map(|()| RequestId::next());
    let to = Open {
        behind: Some(WindowRef(7)),
        lease: None,
    };
    let swap = Swap {
        successor: SceneId(2),
        replaced: kept(1),
        until: Instant::now(),
    };
    let sent = [
        Control::Open {
            open: Open::default(),
            request: open,
            host,
        },
        Control::Restack {
            request: restack,
            host,
            to,
        },
        Control::Retire {
            request: retire,
            host,
        },
        Control::Barrier {
            request: barrier,
            keep: kept(3),
            swap: Some(swap),
        },
        Control::Tick,
        Control::Tick,
        Control::Tick,
    ];
    for (at, request) in sent.into_iter().enumerate() {
        assert!(
            matches!(control.try_send(request), Ok(())),
            "control {at} fits"
        );
    }
    assert!(
        matches!(
            control.try_send(Control::Tick),
            Err(TrySendError::Full(Control::Tick))
        ),
        "an eighth control is handed back"
    );
    let taken: Vec<_> = std::iter::from_fn(|| inbox.frame().ok())
        .map(|frame| {
            let input = frame.input.map(|input| input.owner());
            (frame.host, frame.id, frame.buf.owner(), input)
        })
        .collect();
    assert_eq!(
        taken,
        [
            (host, ids[0], owner, Some(owner)),
            (host, ids[1], owner, None),
            (host, ids[2], owner, None)
        ]
    );
    assert!(matches!(
        inbox.control(),
        Ok(Control::Open { request, host: to, .. }) if request == open && to == host
    ));
    assert!(matches!(
        inbox.control(),
        Ok(Control::Restack { request, host: at, to: place })
            if request == restack && at == host && place == to
    ));
    assert!(matches!(
        inbox.control(),
        Ok(Control::Retire { request, host: to }) if request == retire && to == host
    ));
    assert!(matches!(
        inbox.control(),
        Ok(Control::Barrier { request, keep, swap: cut })
            if request == barrier && keep == kept(3) && cut == Some(swap)
    ));
    for _ in 0..3 {
        assert!(matches!(inbox.control(), Ok(Control::Tick)));
    }
    assert_eq!(
        (inbox.frame().err(), inbox.control().err()),
        (Some(TryRecvError::Empty), Some(TryRecvError::Empty))
    );
    drop((frames, control));
    assert_eq!(
        (inbox.frame().err(), inbox.control().err()),
        (
            Some(TryRecvError::Disconnected),
            Some(TryRecvError::Disconnected)
        )
    );
}
