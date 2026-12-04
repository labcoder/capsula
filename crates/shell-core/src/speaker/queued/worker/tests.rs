use super::*;
use crate::platform::speaker_cpal::tests::FakePlayback;
use crate::speaker::STALL;
use kumochi_protocol::message::SpeechPcm;

pub(in crate::speaker::queued) const RUN: RunId = RunId(17);
const OUTPUT: OutputGeneration = OutputGeneration(2);
const INSTANT: Duration = Duration::ZERO;

fn fake() -> (Worker, Input, Port, Receiver<Request>, SyncSender<Reply>) {
    let (send, requests) = mpsc::sync_channel(1);
    let (reply, replies) = mpsc::sync_channel(1);
    let (commands, pending) = mpsc::sync_channel(COMMANDS);
    let (packets, data) = mpsc::sync_channel(1);
    let busy = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let closed = Arc::new(AtomicBool::new(false));
    (
        Worker {
            engine: Engine::new(RUN, OUTPUT),
            origin: Instant::now(),
            physical: None,
            job: None,
            pending_packet: None,
            send,
            replies,
            route_closed: false,
            retired_route: None,
            virtual_route: false,
            drawing: None,
            speech: Speech::new(async_channel::bounded(1).0),
        },
        Input {
            worker: thread::current(),
            commands,
            packets,
            busy: Arc::clone(&busy),
            stop: Arc::clone(&stop),
            closed: Arc::clone(&closed),
        },
        Port {
            commands: pending,
            packets: data,
            busy,
            stop,
            closed,
        },
        requests,
        reply,
    )
}

pub(in crate::speaker::queued) struct OpenActor {
    pub input: Input,
    pub requests: Receiver<Request>,
    pub replies: SyncSender<Reply>,
    pub owner: thread::JoinHandle<()>,
    pub done: Receiver<()>,
}

pub(in crate::speaker::queued) fn open_actor(
    report: impl FnMut(ControlToBrain) -> bool + Send + 'static,
) -> OpenActor {
    let (worker, mut input, port, requests, replies) = fake();
    let (exit, done) = mpsc::sync_channel(1);
    let owner = thread::spawn(move || {
        worker.serve(&port, |_| {}, report, None::<fn(bool)>);
        exit.send(()).unwrap();
    });
    input.worker = owner.thread().clone();
    OpenActor {
        input,
        requests,
        replies,
        owner,
        done,
    }
}

fn packet(origin: u64, seq: u32, samples: usize, last: Option<u32>) -> Packet {
    Packet {
        credit: Credit { origin, bytes: 50 },
        pcm: SpeechPcm {
            run: RUN,
            output_generation: OUTPUT,
            segment: SegmentId(0),
            seq,
            last,
            samples: vec![16_384; samples],
        },
    }
}

fn stage_receipts(
    worker: &mut Worker,
    input: &Input,
    port: &Port,
    requests: &Receiver<Request>,
    replies: &SyncSender<Reply>,
    occupied: &'static AtomicBool,
) -> (FakePlayback, Arc<Control>) {
    stage_packet(
        worker,
        input,
        port,
        requests,
        replies,
        occupied,
        packet(7, 0, 480, Some(480)),
    )
}

fn stage_packet(
    worker: &mut Worker,
    input: &Input,
    port: &Port,
    requests: &Receiver<Request>,
    replies: &SyncSender<Reply>,
    occupied: &'static AtomicBool,
    pcm: Packet,
) -> (FakePlayback, Arc<Control>) {
    input.command(Command::Expect).unwrap();
    input.submit(pcm).unwrap();
    worker
        .step(port, &mut [0; 480], &mut |_| {}, INSTANT)
        .unwrap();
    let Request::Open(generation, control) = requests.try_recv().unwrap() else {
        panic!("expected a pending open");
    };
    let (transport, playback) = FakePlayback::open(Arc::clone(&control), occupied);
    assert!(
        replies
            .send(Reply::Opened(generation, Some(transport)))
            .is_ok()
    );
    worker
        .step(port, &mut [0; 480], &mut |_| {}, INSTANT)
        .unwrap();
    (playback, control)
}

#[test]
fn speech_lease_starts_at_due_nonzero_pcm_and_silence_does_not_extend_it() {
    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    let (mut worker, input, port, requests, replies) = fake();
    let origin = Instant::now()
        .checked_sub(Duration::from_millis(100))
        .unwrap();
    worker.origin = origin;
    let mut pcm = packet(7, 0, 480, Some(480));
    pcm.pcm.samples.fill(0);
    pcm.pcm.samples[48] = 16_384;
    pcm.pcm.samples[95] = -16_384;
    let (mut playback, _) = stage_packet(
        &mut worker,
        &input,
        &port,
        &requests,
        &replies,
        &OCCUPIED,
        pcm,
    );
    let ms = Duration::from_millis;
    let step = |worker: &mut Worker, now| {
        worker.step(&port, &mut [0; 480], &mut |_| {}, now).unwrap();
    };

    let mut leading = [99.0; 24];
    let ((), activity) = crate::allocation::activity(|| playback.fill(&mut leading, INSTANT));
    assert_eq!(activity, [0, 0]);
    step(&mut worker, ms(1));
    assert_eq!(leading.map(f32::to_bits), [0; 24]);
    assert_eq!(
        worker.engine.progress.heard, 24,
        "silent PCM still advances receipts"
    );
    assert_eq!(
        worker.speech.until(),
        None,
        "leading silence never takes Esc"
    );

    let mut scheduled = [0.0; 96];
    let ((), activity) = crate::allocation::activity(|| playback.fill(&mut scheduled, ms(20)));
    assert_eq!(activity, [0, 0]);
    assert_eq!(scheduled[24].to_bits(), 0.5_f32.to_bits());
    assert_eq!(scheduled[71].to_bits(), (-0.5_f32).to_bits());
    let onset = ms(21);
    let not_yet = onset.checked_sub(Duration::from_nanos(1)).unwrap();
    let last_nonzero = ms(20) + Duration::from_nanos(71 * 1_000_000_000 / 24_000);
    step(&mut worker, not_yet);
    assert_eq!(worker.speech.until(), None, "scheduled PCM is not due yet");
    assert_eq!(worker.deadline(not_yet), Some(onset));
    step(&mut worker, onset);
    let first = worker
        .speech
        .until()
        .expect("the first nonzero frame is due");
    step(&mut worker, last_nonzero);
    let last = worker
        .speech
        .until()
        .expect("the last nonzero frame is due");
    assert_eq!(first, origin + onset + ms(500));
    assert_eq!(last, origin + last_nonzero + ms(500));

    let mut trailing = [99.0; 360];
    playback.fill(&mut trailing, ms(600));
    step(&mut worker, ms(620));
    assert_eq!(trailing.map(f32::to_bits), [0; 360]);
    assert_eq!(worker.engine.progress.heard, 480);
    assert_eq!(
        worker.speech.until(),
        Some(last),
        "only the last nonzero frame sets expiry"
    );
    assert_eq!(
        worker.speech.until_at(last),
        None,
        "silence cannot keep Esc past expiry"
    );
}

fn long_callback(nonzero: &[usize], prefilled: usize, occupied: &'static AtomicBool) -> Physical {
    use crate::platform::speaker_cpal::Presented;

    let (mut transport, mut playback) = FakePlayback::open(Arc::default(), occupied);
    let source = Source {
        run: RUN,
        generation: 1,
        segment: SegmentId(0),
        at: 0,
    };
    for at in 0..prefilled {
        transport
            .submit(
                &[16_384],
                PacketKind::More,
                Source {
                    at: u64::try_from(at).unwrap(),
                    ..source
                },
            )
            .unwrap();
        playback.fill(&mut [0.0], INSTANT);
        assert_eq!(
            transport.presentation().unwrap().through,
            u64::try_from(at + 1).unwrap()
        );
    }
    let source = Source {
        at: u64::try_from(prefilled).unwrap(),
        ..source
    };
    let mut input = vec![0; 17_280];
    for &frame in nonzero {
        input[frame] = 16_384;
    }
    let (packets, tail) = input.as_chunks::<480>();
    assert_eq!(tail.len(), 0);
    let mut packets = packets.iter().enumerate().peekable();
    let mut refill = || {
        while let Some(&(index, samples)) = packets.peek() {
            match transport.submit(
                samples,
                PacketKind::More,
                Source {
                    at: source.at + u64::try_from(index * 480).unwrap(),
                    ..source
                },
            ) {
                Ok(()) => {
                    packets.next();
                }
                Err(OutputError::Full) => break,
                Err(error) => panic!("staging failed: {error}"),
            }
        }
    };
    refill();
    let mut pcm = vec![99.0; input.len()];
    let ((), activity) =
        crate::allocation::activity(|| playback.fill_with_refill(&mut pcm, INSTANT, refill));
    assert_eq!(activity, [0, 0]);
    assert!(packets.next().is_none());
    let copied = pcm
        .iter()
        .enumerate()
        .filter(|(_, sample)| sample.to_bits() != 0)
        .map(|(frame, sample)| (frame, sample.to_bits()))
        .collect::<Vec<_>>();
    assert_eq!(
        copied,
        nonzero
            .iter()
            .map(|&frame| (frame, 0.5_f32.to_bits()))
            .collect::<Vec<_>>()
    );
    let through = source.at + 17_280;
    assert_eq!(playback.handed(), through);
    assert_eq!(
        transport.presentation(),
        Some(Presented {
            source,
            first: source.at,
            through,
            at: Some(Duration::from_nanos(719_958_333)),
        })
    );
    assert_eq!(transport.presentation(), None);

    Physical {
        generation: source.generation,
        transport,
        flushed: None,
        power: Power::Playing,
        retire_deadline: None,
        watchdog: None,
        pending_sound: Vec::with_capacity(PRESENTATION_SLOTS * 2),
    }
}

#[test]
fn intermediate_nonzero_pcm_keeps_esc_during_one_long_callback() {
    static OCCUPIED: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
    let ms = Duration::from_millis;
    let ns = Duration::from_nanos;

    for (occupied, (frame, checkpoint, last, expiry)) in OCCUPIED.iter().zip([
        (16_800, ms(600), ms(700), ms(1200)),
        (12_000, ns(499_999_999), ms(500), ms(1000)),
    ]) {
        let mut route = long_callback(&[0, 11_760, frame], 0, occupied);
        let speech = Speech::new(async_channel::bounded(1).0);
        let origin = Instant::now().checked_sub(ms(720)).unwrap();

        route.observe_sound(&speech, origin, checkpoint);
        assert_eq!(
            speech.until_at(origin + checkpoint),
            Some(origin + ms(990)),
            "the due 490 ms frame keeps Esc, not the future frame"
        );
        route.observe_sound(&speech, origin, last);
        let expiry = origin + expiry;
        assert_eq!(
            speech.until_at(expiry.checked_sub(ns(1)).unwrap()),
            Some(expiry)
        );
        assert_eq!(speech.until_at(expiry), None);
    }
}

#[test]
fn a_real_long_silent_gap_releases_esc_until_the_next_nonzero_frame() {
    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    let mut route = long_callback(&[0, 16_801], 0, &OCCUPIED);
    let speech = Speech::new(async_channel::bounded(1).0);
    let ms = Duration::from_millis;
    let origin = Instant::now().checked_sub(ms(720)).unwrap();
    let onset = Duration::from_nanos(700_041_666);

    route.observe_sound(&speech, origin, ms(600));
    assert_eq!(speech.until_at(origin + ms(600)), None);
    let before_onset = onset.checked_sub(Duration::from_nanos(1)).unwrap();
    route.observe_sound(&speech, origin, before_onset);
    assert_eq!(speech.until_at(origin + ms(700)), None);
    route.observe_sound(&speech, origin, onset);
    let expiry = origin + onset + ms(500);
    assert_eq!(
        speech.until_at(expiry.checked_sub(Duration::from_nanos(1)).unwrap()),
        Some(expiry)
    );
    assert_eq!(speech.until_at(expiry), None);
}

#[test]
fn a_full_optional_ring_can_drop_long_callback_evidence_without_extending_esc() {
    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    let mut route = long_callback(&[0, 11_760, 16_800], PRESENTATION_SLOTS - 1, &OCCUPIED);
    let speech = Speech::new(async_channel::bounded(1).0);
    let ms = Duration::from_millis;
    let origin = Instant::now().checked_sub(ms(720)).unwrap();

    let ((), activity) =
        crate::allocation::activity(|| route.observe_sound(&speech, origin, ms(720)));
    assert_eq!(activity, [0, 0]);
    assert_eq!(speech.until_at(origin + ms(989)), Some(origin + ms(990)));
    assert_eq!(
        speech.until_at(origin + ms(990)),
        None,
        "dropping the 700 ms frame can miss Esc, not extend ownership"
    );
}

#[test]
fn late_worker_publication_does_not_revive_expired_speech() {
    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    let (mut worker, input, port, requests, replies) = fake();
    let (wake, woken) = async_channel::bounded(1);
    worker.speech = Speech::new(wake);
    worker.origin = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
    let (mut playback, _) =
        stage_receipts(&mut worker, &input, &port, &requests, &replies, &OCCUPIED);
    playback.fill(&mut [0.0], INSTANT);
    worker
        .step(&port, &mut [0; 480], &mut |_| {}, INSTANT)
        .unwrap();
    assert_eq!(
        worker.speech.until(),
        None,
        "the frame expired after the worker sampled time"
    );
    assert_eq!(woken.try_recv(), Err(async_channel::TryRecvError::Empty));
    assert_eq!(worker.engine.progress.heard, 1);
}

#[test]
fn lost_output_cannot_turn_a_scheduled_nonzero_frame_into_speech() {
    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    let (mut worker, input, port, requests, replies) = fake();
    let (mut playback, control) =
        stage_receipts(&mut worker, &input, &port, &requests, &replies, &OCCUPIED);
    let when = Duration::from_millis(30);
    playback.fill(&mut [0.0; 24], when);
    worker
        .step(&port, &mut [0; 480], &mut |_| {}, INSTANT)
        .unwrap();
    assert_eq!(worker.speech.until(), None, "predicted PCM cannot take Esc");
    playback.lose();
    worker
        .step(&port, &mut [0; 480], &mut |_| {}, when)
        .unwrap();
    assert!(control.stopped());
    worker
        .step(
            &port,
            &mut [0; 480],
            &mut |_| {},
            when + Duration::from_millis(2),
        )
        .unwrap();
    assert_eq!(
        worker.speech.until(),
        None,
        "the retired route cannot arm Esc"
    );
}

#[test]
fn a_full_presentation_timeline_drains_at_its_deadline_without_new_callbacks() {
    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    let (mut worker, input, port, requests, replies) = fake();
    let (mut playback, control) =
        stage_receipts(&mut worker, &input, &port, &requests, &replies, &OCCUPIED);
    for time in 20..=36 {
        playback.fill(&mut [0.0], Duration::from_millis(time));
        worker
            .step(&port, &mut [0; 480], &mut |_| {}, INSTANT)
            .unwrap();
    }
    assert_eq!(worker.engine.progress.heard, 0);
    assert!(
        !control.stopped(),
        "a full timeline doesn't invalidate the physical route"
    );
    assert_eq!(worker.deadline(INSTANT), Some(Duration::from_millis(20)));
    worker
        .step(&port, &mut [0; 480], &mut |_| {}, Duration::from_millis(20))
        .unwrap();
    assert_eq!(worker.engine.progress.heard, 1);
    assert_eq!(
        worker.deadline(Duration::from_millis(20)),
        Some(Duration::from_millis(21))
    );
    worker
        .step(&port, &mut [0; 480], &mut |_| {}, Duration::from_millis(36))
        .unwrap();
    assert_eq!(worker.engine.progress.heard, 17);
    assert_eq!(worker.engine.progress.first_gap, None);
    assert!(!control.stopped());
}

#[test]
fn a_stop_deadline_does_not_discard_the_in_flight_fade() {
    use kumochi_protocol::message::Cursor;

    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    let (mut worker, input, port, requests, replies) = fake();
    let (mut playback, control) =
        stage_receipts(&mut worker, &input, &port, &requests, &replies, &OCCUPIED);
    playback.fill(&mut [0.0], INSTANT);
    let cutoff = Duration::from_millis(2);
    let deadline = cutoff + DRAIN;
    let mut samples = [0.0; 180];
    playback.fill_during_copy(&mut samples, Duration::from_millis(1), |control| {
        assert!(input.stop());
        worker
            .step(&port, &mut [0; 480], &mut |_| {}, cutoff)
            .unwrap();
        assert_eq!(worker.deadline(cutoff), Some(deadline));
        worker
            .step(&port, &mut [0; 480], &mut |_| {}, deadline)
            .unwrap();
        assert_eq!(control.fenced_handoff(), None);
        assert_eq!(control.tail(), TailAck::Pending);
        assert!(
            requests.try_recv().is_err(),
            "the exact callback still owns its copy"
        );
        assert!(!worker.engine.final_at(deadline));
        assert_eq!(worker.speech.until(), None, "Stop cleared the speech lease");
    });
    assert!(
        samples[..60]
            .iter()
            .all(|sample| sample.to_bits() == 0.5f32.to_bits())
    );
    assert!(
        samples[60..179]
            .iter()
            .all(|sample| *sample > 0.0 && *sample < 0.5)
    );
    assert_eq!(samples[179].to_bits(), 0);
    assert_eq!(control.fenced_handoff(), Some(61));
    assert!(matches!(control.tail(), TailAck::At(_)));
    worker
        .step(&port, &mut [0; 480], &mut |_| {}, deadline)
        .unwrap();
    assert!(matches!(requests.try_recv(), Ok(Request::Retire(1))));
    assert_eq!(
        worker.speech.until(),
        None,
        "the drain after Stop never re-arms the lease"
    );
    let mut reports = Vec::new();
    assert!(
        Receipts::default().publish(&worker.engine, deadline, &mut |report| {
            reports.push(report);
            true
        })
    );
    assert_eq!(
        reports.last(),
        Some(&ControlToBrain::SpeechStopped {
            run: RUN,
            cursor: Some(Cursor {
                segment: SegmentId(0),
                sample: 1
            })
        }),
        "main's cutoff keeps the confirmed prefix and real late quiet still settles debt"
    );
}

#[test]
fn stop_is_processed_while_the_open_and_ingress_mailboxes_are_busy() {
    let (worker, mut input, port, requests, reply) = fake();
    let (credits, received) = mpsc::sync_channel(1);
    let (closed, done) = mpsc::sync_channel(1);
    let owner = thread::spawn(move || {
        worker.serve(
            &port,
            |credit| {
                credits.send(credit).unwrap();
            },
            |_| true,
            None::<fn(bool)>,
        );
        closed.send(()).unwrap();
    });
    input.worker = owner.thread().clone();
    input.command(Command::Expect).unwrap();
    let Request::Open(generation, control) = requests.recv_timeout(Duration::from_secs(2)).unwrap()
    else {
        panic!("expected a pending open");
    };

    input.command(Command::Stop).unwrap();
    input.submit(packet(7, 0, 1, Some(1))).unwrap();
    assert_eq!(
        received.recv_timeout(Duration::from_secs(2)),
        Ok(Credit {
            origin: 7,
            bytes: 50
        })
    );
    assert_eq!(control.fenced_handoff(), Some(0));
    assert!(requests.try_recv().is_err());

    drop(input);
    let detached = done.recv_timeout(Duration::from_secs(2));
    if detached.is_err() {
        reply.send(Reply::Opened(generation, None)).unwrap();
        owner.thread().unpark();
    }
    owner.join().unwrap();
    assert_eq!(detached, Ok(()));
}

#[test]
fn a_late_physical_open_is_retired_without_feeding_or_waiting_for_backend_drop() {
    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    let (mut worker, input, port, requests, reply) = fake();
    let mut pcm = [0; 480];
    let mut credits = Vec::new();
    let mut grant = |credit| credits.push(credit);

    input.command(Command::Expect).unwrap();
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();
    let Request::Open(generation, control) = requests.try_recv().unwrap() else {
        panic!("expected a pending open");
    };
    input.submit(packet(7, 0, 480, Some(480))).unwrap();
    assert!(matches!(
        input.submit(packet(9, 1, 1, Some(481))),
        Err(TrySendError::Full(_))
    ));
    input.command(Command::Stop).unwrap();
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();

    let (transport, mut playback) = FakePlayback::open(control, &OCCUPIED);
    assert!(
        reply
            .send(Reply::Opened(generation, Some(transport)))
            .is_ok()
    );
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();
    let mut out = [1.0; 16];
    playback.fill(&mut out, INSTANT);
    assert_eq!(out.map(f32::to_bits), [0; 16]);
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();
    let Request::Retire(retired) = requests.try_recv().unwrap() else {
        panic!("expected retirement")
    };
    assert_eq!(retired, generation);

    input.submit(packet(8, 0, 1, Some(1))).unwrap();
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();
    assert_eq!(worker.engine.progress.heard, 0);
    assert_eq!(worker.engine.progress.consumed, 0);
    assert_eq!(
        credits,
        [
            Credit {
                origin: 7,
                bytes: 50
            },
            Credit {
                origin: 8,
                bytes: 50
            }
        ]
    );
}

#[test]
fn dropping_input_keeps_a_worker_alive_until_its_known_quiet_deadline() {
    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    let (mut worker, input, port, requests, replies) = fake();
    let io = drawing_tests::FakeIo::attach(&mut worker, &port);
    let mut source = [0; 480];
    input.command(Command::Expect).unwrap();
    input.submit(packet(7, 0, 480, Some(480))).unwrap();
    worker
        .step(&port, &mut source, &mut |_| {}, INSTANT)
        .unwrap();
    let Request::Open(generation, control) = requests.try_recv().unwrap() else {
        panic!("expected an open");
    };
    let (transport, mut playback) = FakePlayback::open(Arc::clone(&control), &OCCUPIED);
    assert!(
        replies
            .send(Reply::Opened(generation, Some(transport)))
            .is_ok()
    );
    worker
        .step(&port, &mut source, &mut |_| {}, INSTANT)
        .unwrap();
    playback.fill(&mut [0.0; 1], INSTANT);
    let stop = Duration::from_millis(1);
    input.command(Command::Stop).unwrap();
    worker.step(&port, &mut source, &mut |_| {}, stop).unwrap();
    drop(input);

    let origin = Instant::now();
    worker.origin = origin;
    playback.fill(&mut [0.0; 128], Duration::from_millis(200));
    let TailAck::At(quiet_at) = control.tail() else {
        panic!("the fake proved quiet")
    };
    assert!(origin.elapsed() < quiet_at);
    let mut reports = Vec::new();
    worker.serve(
        &port,
        |_| {},
        |message| {
            reports.push((origin.elapsed(), message));
            true
        },
        None::<fn(bool)>,
    );
    assert_eq!(reports.len(), 2, "{reports:?}");
    assert!(matches!(reports[0].1, ControlToBrain::SpeechRetired(_)));
    assert_eq!(
        reports[1].1,
        ControlToBrain::SpeechStopped {
            run: RUN,
            cursor: Some(kumochi_protocol::message::Cursor {
                segment: SegmentId(0),
                sample: 1
            })
        }
    );
    assert!(reports[1].0 >= quiet_at);
    assert_eq!(io.exits(), [OwnerExit::Closed]);
}

#[test]
fn overflow_during_playback_retires_actual_handoff_without_promoting_pending_estimates() {
    const EARLY: Duration = Duration::from_millis(2);
    const PREDICTED: Duration = Duration::from_millis(20);
    const LOSS: Duration = Duration::from_millis(30);
    const RAMP: Duration = Duration::from_millis(31);
    static OCCUPIED: AtomicBool = AtomicBool::new(false);

    let (mut worker, input, port, requests, reply) = fake();
    let mut pcm = [0; 480];
    let mut credits = Vec::new();
    let mut grant = |credit| credits.push(credit);

    input.command(Command::Expect).unwrap();
    input.submit(packet(7, 0, 480, Some(480))).unwrap();
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();
    let Request::Open(generation, control) = requests.try_recv().unwrap() else {
        panic!("expected a pending open");
    };
    let (transport, mut playback) = FakePlayback::open(Arc::clone(&control), &OCCUPIED);
    assert!(
        reply
            .send(Reply::Opened(generation, Some(transport)))
            .is_ok()
    );
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();
    playback.fill(&mut [0.0; 24], INSTANT);
    worker.step(&port, &mut pcm, &mut grant, EARLY).unwrap();
    assert_eq!(worker.engine.progress.heard, 24);

    for _ in 0..9 {
        playback.fill(&mut [0.0; 2], PREDICTED);
        assert!(
            worker
                .physical
                .as_mut()
                .unwrap()
                .transport
                .presentation()
                .is_some()
        );
    }
    playback.force_observation_overflow();
    assert!(control.overflowed());
    worker.step(&port, &mut pcm, &mut grant, LOSS).unwrap();
    assert_eq!(worker.engine.progress.consumed, 42);
    assert_eq!(worker.engine.progress.heard, 24);
    assert_eq!(worker.engine.progress.first_gap, Some(24));

    input.command(Command::Stop).unwrap();
    worker.step(&port, &mut pcm, &mut grant, LOSS).unwrap();
    assert!(!worker.engine.final_at(LOSS));
    let mut out = [99.0; 125];
    playback.fill(&mut out, RAMP);
    assert!(out[119..].iter().all(|sample| sample.to_bits() == 0));
    worker.step(&port, &mut pcm, &mut grant, RAMP).unwrap();
    assert!(!worker.engine.final_at(RAMP));
    assert!(worker.engine.final_at(Duration::from_millis(36)));
    assert!(matches!(requests.try_recv(), Ok(Request::Retire(id)) if id == generation));
    assert_eq!(worker.engine.progress.heard, 24);
    assert_eq!(
        credits,
        [Credit {
            origin: 7,
            bytes: 50
        }]
    );
}

#[test]
fn a_failed_terminal_wake_retires_with_an_unknown_tail_without_retrying_power() {
    const IDLE: Duration = Duration::from_millis(1_500);
    static OCCUPIED: AtomicBool = AtomicBool::new(false);

    let (mut worker, input, port, requests, reply) = fake();
    let mut pcm = [0; 480];
    let mut grant = |_| panic!("there is no ingress to credit");
    input.command(Command::Expect).unwrap();
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();
    let Request::Open(generation, control) = requests.try_recv().unwrap() else {
        panic!("expected a pending open");
    };
    let (transport, _playback) = FakePlayback::open(control, &OCCUPIED);
    assert!(
        reply
            .send(Reply::Opened(generation, Some(transport)))
            .is_ok()
    );
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();

    worker.step(&port, &mut pcm, &mut grant, IDLE).unwrap();
    assert!(
        matches!(requests.try_recv(), Ok(Request::Power(id, Power::Paused)) if id == generation)
    );
    assert!(reply.send(Reply::Powered(generation, true)).is_ok());
    worker.step(&port, &mut pcm, &mut grant, IDLE).unwrap();
    input.command(Command::Stop).unwrap();
    worker.step(&port, &mut pcm, &mut grant, IDLE).unwrap();
    assert!(
        matches!(requests.try_recv(), Ok(Request::Power(id, Power::Playing)) if id == generation)
    );
    assert!(reply.send(Reply::Powered(generation, false)).is_ok());
    worker.step(&port, &mut pcm, &mut grant, IDLE).unwrap();

    assert!(matches!(requests.try_recv(), Ok(Request::Retire(id)) if id == generation));
    assert!(!worker.engine.final_at(IDLE));
}

#[test]
fn stop_fences_once_even_when_the_command_mailbox_is_full() {
    let (mut worker, input, port, requests, _reply) = fake();
    let mut pcm = [0; 480];
    let mut credits = Vec::new();
    let mut grant = |credit| credits.push(credit);

    for _ in 0..COMMANDS {
        input.command(Command::Expect).unwrap();
    }
    assert!(matches!(
        input.command(Command::Expect),
        Err(TrySendError::Full(_))
    ));
    input.submit(packet(7, 0, 480, Some(480))).unwrap();
    assert!(input.command(Command::Stop).is_ok());
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();
    assert!(worker.engine.queue.stopped);
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();
    assert_eq!(worker.engine.progress.consumed, 0);
    assert_eq!(
        credits,
        [Credit {
            origin: 7,
            bytes: 50
        }]
    );
    assert!(requests.try_recv().is_err());
}

#[test]
fn a_hung_resume_moves_to_virtual_and_releases_held_credit() {
    const IDLE: Duration = Duration::from_millis(1_500);
    static OCCUPIED: AtomicBool = AtomicBool::new(false);

    let (mut worker, input, port, requests, reply) = fake();
    let mut pcm = [0; 480];
    let mut credits = Vec::new();
    let mut grant = |credit| credits.push(credit);

    input.command(Command::Expect).unwrap();
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();
    let Request::Open(generation, control) = requests.try_recv().unwrap() else {
        panic!("expected a pending open");
    };
    let (transport, mut playback) = FakePlayback::open(Arc::clone(&control), &OCCUPIED);
    assert!(
        reply
            .send(Reply::Opened(generation, Some(transport)))
            .is_ok()
    );
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();
    worker.step(&port, &mut pcm, &mut grant, IDLE).unwrap();
    assert!(
        matches!(requests.try_recv(), Ok(Request::Power(id, Power::Paused)) if id == generation)
    );
    assert!(reply.send(Reply::Powered(generation, true)).is_ok());
    worker.step(&port, &mut pcm, &mut grant, IDLE).unwrap();

    let samples = 2_400;
    let frames = u32::try_from(super::super::CAPACITY / samples).unwrap();
    for seq in 0..frames {
        assert_eq!(
            worker.engine.offer(packet(1, seq, samples, None), IDLE),
            Ok(Admission::Return(Credit {
                origin: 1,
                bytes: 50
            }))
        );
    }
    input.submit(packet(7, frames, 1, None)).unwrap();
    worker.step(&port, &mut pcm, &mut grant, IDLE).unwrap();
    assert!(
        matches!(requests.try_recv(), Ok(Request::Power(id, Power::Playing)) if id == generation)
    );
    assert!(worker.engine.queue.held.is_some());

    let expired = IDLE + STALL;
    assert_eq!(worker.deadline(IDLE), Some(expired));
    let before = expired.checked_sub(Duration::from_millis(1)).unwrap();
    playback.fill(&mut [], before);
    worker.step(&port, &mut pcm, &mut grant, before).unwrap();
    assert_eq!(worker.deadline(before), Some(expired));
    assert_eq!(control.fenced_handoff(), None);
    worker.step(&port, &mut pcm, &mut grant, expired).unwrap();
    assert_eq!(control.fenced_handoff(), Some(0));
    let later = expired + Duration::from_millis(1);
    worker.step(&port, &mut pcm, &mut grant, later).unwrap();
    assert_eq!(worker.engine.progress.consumed, 24);
    assert_eq!(worker.engine.progress.heard, 0);
    assert!(worker.engine.queue.held.is_none());
    assert!(requests.try_recv().is_err());

    let mut out = [99.0; 4];
    assert!(reply.send(Reply::Powered(generation, true)).is_ok());
    worker.step(&port, &mut pcm, &mut grant, later).unwrap();
    playback.fill(&mut out, later);
    assert_eq!(out.map(f32::to_bits), [0; 4]);
    assert_eq!(
        credits,
        [Credit {
            origin: 7,
            bytes: 50
        }]
    );
}

#[test]
fn malformed_input_reports_disconnected_instead_of_staying_full() {
    let (worker, mut input, port, _requests, _reply) = fake();
    let owner = thread::spawn(move || {
        worker.serve(
            &port,
            |_| {
                panic!("malformed ingress does not earn credit");
            },
            |_| true,
            None::<fn(bool)>,
        );
    });
    input.worker = owner.thread().clone();
    input.submit(packet(7, 1, 20, Some(20))).unwrap();
    owner.join().unwrap();
    assert!(matches!(
        input.submit(packet(8, 0, 1, Some(1))),
        Err(TrySendError::Disconnected(_))
    ));
}

#[test]
fn xrun_refills_an_ended_tail_without_new_ingress_or_credit() {
    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    let (mut worker, input, port, requests, reply) = fake();
    let mut pcm = [0; 480];
    let mut grant = |_| panic!("already admitted PCM must not emit new ingress credit");

    input.command(Command::Expect).unwrap();
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();
    let Request::Open(generation, control) = requests.try_recv().unwrap() else {
        panic!("expected a pending open");
    };
    for seq in 0..3 {
        let last = (seq == 2).then_some(4_800);
        assert_eq!(
            worker.engine.offer(packet(1, seq, 1_600, last), INSTANT),
            Ok(Admission::Return(Credit {
                origin: 1,
                bytes: 50
            }))
        );
    }
    let (transport, mut playback) = FakePlayback::open(control, &OCCUPIED);
    assert!(
        reply
            .send(Reply::Opened(generation, Some(transport)))
            .is_ok()
    );
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();
    assert_eq!(worker.engine.offered, 3_840);
    playback.xrun();
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();

    for block in 0..10 {
        let start = Duration::from_millis(block * 21);
        let mut out = [0.0; 480];
        playback.fill(&mut out, start);
        assert_eq!(
            out.iter()
                .filter(|sample| sample.to_bits() == 0.5f32.to_bits())
                .count(),
            480,
            "all frames of block {block} must play"
        );
        worker
            .step(
                &port,
                &mut pcm,
                &mut grant,
                start + Duration::from_millis(21),
            )
            .unwrap();
    }
    assert_eq!(worker.engine.offered, 4_800);
    assert_eq!(worker.engine.progress.heard, 4_800);
    assert_eq!(worker.engine.progress.consumed, 4_800);
    assert_eq!(worker.engine.queue.completed, 1);
}

#[test]
fn a_live_callback_refreshes_the_deadline_until_callbacks_cease() {
    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    let (mut worker, input, port, requests, reply) = fake();
    let mut pcm = [0; 480];
    let mut grant = |credit| {
        assert_eq!(
            credit,
            Credit {
                origin: 7,
                bytes: 50
            }
        );
    };
    input.command(Command::Expect).unwrap();
    input.submit(packet(7, 0, 480, Some(480))).unwrap();
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();
    let Request::Open(generation, control) = requests.try_recv().unwrap() else {
        panic!("expected a pending open");
    };
    let (transport, mut playback) = FakePlayback::open(Arc::clone(&control), &OCCUPIED);
    assert!(
        reply
            .send(Reply::Opened(generation, Some(transport)))
            .is_ok()
    );
    worker.step(&port, &mut pcm, &mut grant, INSTANT).unwrap();
    assert_eq!(worker.deadline(INSTANT), Some(STALL));
    playback.fill(
        &mut [0.0; 0],
        STALL.checked_sub(Duration::from_millis(1)).unwrap(),
    );
    worker.step(&port, &mut pcm, &mut grant, STALL).unwrap();
    assert_eq!(control.fenced_handoff(), None);
    assert_eq!(worker.deadline(STALL), Some(STALL * 2));

    worker.step(&port, &mut pcm, &mut grant, STALL * 2).unwrap();
    assert_eq!(control.fenced_handoff(), Some(0));
    worker
        .step(
            &port,
            &mut pcm,
            &mut grant,
            STALL * 2 + Duration::from_millis(20),
        )
        .unwrap();
    assert_eq!(worker.engine.progress.heard, 0);
    assert_eq!(worker.engine.progress.consumed, 480);
}

fn staged_for_drop(occupied: &'static AtomicBool) -> (Worker, FakePlayback, Arc<Control>) {
    let (mut worker, input, port, requests, reply) = fake();
    let mut pcm = [0; 480];
    let mut credits = Vec::new();
    input.command(Command::Expect).unwrap();
    input.submit(packet(7, 0, 480, Some(480))).unwrap();
    worker
        .step(&port, &mut pcm, &mut |credit| credits.push(credit), INSTANT)
        .unwrap();
    let Request::Open(generation, control) = requests.try_recv().unwrap() else {
        panic!("expected an open");
    };
    let (transport, playback) = FakePlayback::open(Arc::clone(&control), occupied);
    assert!(
        reply
            .send(Reply::Opened(generation, Some(transport)))
            .is_ok()
    );
    worker
        .step(&port, &mut pcm, &mut |credit| credits.push(credit), INSTANT)
        .unwrap();
    assert_eq!(
        credits,
        [Credit {
            origin: 7,
            bytes: 50
        }]
    );
    assert_eq!(worker.engine.offered, 480);
    (worker, playback, control)
}

#[test]
fn a_hold_requested_after_staging_cannot_uncommit_a_line() {
    use super::gate::DropOutcome;

    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    let id = SegmentId(0);
    let (mut worker, mut playback, control) = staged_for_drop(&OCCUPIED);
    worker.engine.pause(1, INSTANT);
    worker.inhibit();
    worker.engine.hold(Some(id), INSTANT);
    assert_eq!(worker.drop_unsubmitted(id, INSTANT), DropOutcome::Kept);
    assert_eq!(control.fenced_handoff(), None);

    let later = Duration::from_secs(4);
    let mut out = [99.0; 8];
    playback.fill(&mut out, later);
    assert_eq!(out.map(f32::to_bits), [0; 8]);
    worker.engine.resume(1, later);
    worker.inhibit();
    playback.fill(&mut out, later);
    assert_eq!(out.map(f32::to_bits), [0.5f32.to_bits(); 8]);
}

#[test]
fn a_drop_after_handoff_keeps_playing_without_waiting_for_its_report() {
    use super::gate::DropOutcome;

    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    let (mut worker, mut playback, control) = staged_for_drop(&OCCUPIED);
    let mut out = [99.0; 8];
    playback.fill(&mut out, INSTANT);
    assert_eq!(out.map(f32::to_bits), [0.5f32.to_bits(); 8]);
    assert_eq!(worker.engine.progress.consumed, 0);
    assert_eq!(
        worker.drop_unsubmitted(SegmentId(0), INSTANT),
        DropOutcome::Kept
    );
    assert_eq!(control.fenced_handoff(), None);
    assert!(!worker.engine.queue.discarded(SegmentId(0)));
    playback.fill(&mut out, INSTANT);
    assert_eq!(out.map(f32::to_bits), [0.5f32.to_bits(); 8]);
}

#[test]
fn a_hold_before_staging_keeps_a_successor_droppable_while_its_predecessor_plays() {
    use super::gate::DropOutcome;

    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    let id = SegmentId(1);
    let (mut worker, mut playback, control) = staged_for_drop(&OCCUPIED);
    worker.engine.hold(Some(id), INSTANT);
    let mut successor = packet(8, 0, 480, Some(480));
    successor.pcm.segment = id;
    worker.engine.offer(successor, INSTANT).unwrap();
    let mut out = [99.0; 8];
    playback.fill(&mut out, INSTANT);
    assert_eq!(out.map(f32::to_bits), [0.5f32.to_bits(); 8]);

    worker.feed(&mut [0; 480], INSTANT);
    assert_eq!(worker.engine.offered, 480);
    assert_eq!(worker.drop_unsubmitted(id, INSTANT), DropOutcome::Discarded);
    assert_eq!(control.fenced_handoff(), None);

    let mut remainder = [99.0; 480];
    playback.fill(&mut remainder, Duration::from_millis(1));
    assert_eq!(
        remainder.map(f32::to_bits),
        std::array::from_fn(|i| if i < 472 { 0.5f32.to_bits() } else { 0 })
    );
    let now = Duration::from_millis(25);
    worker.observations(now);
    assert_eq!(worker.engine.tick(now), Ok(None));
    assert_eq!(worker.engine.progress.consumed, 960);
    assert_eq!(worker.engine.progress.heard, 480);
    assert_eq!(worker.engine.progress.first_gap, Some(480));
}

fn assert_staging_survives_route_loss(occupied: &'static AtomicBool, copied: usize) {
    use super::gate::DropOutcome;

    let id = SegmentId(0);
    let (mut worker, mut playback, control) = staged_for_drop(occupied);
    playback.fill(&mut [0.0; 8][..copied], INSTANT);
    worker.recover(INSTANT);
    let expected_handoff = u64::try_from(copied).unwrap();
    assert_eq!(control.fenced_handoff(), Some(expected_handoff));
    worker.drive(super::super::super::DRAIN);
    assert!(worker.physical.is_none());
    assert_eq!(worker.engine.offered, expected_handoff);

    assert_eq!(
        worker.drop_unsubmitted(id, super::super::super::DRAIN),
        DropOutcome::Kept
    );
    assert_eq!(worker.engine.queue.samples.len(), 480 - copied);
    assert_eq!(worker.engine.progress.heard, 0);
}

#[test]
fn staging_survives_route_loss_before_any_copy() {
    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    assert_staging_survives_route_loss(&OCCUPIED, 0);
}

#[test]
fn staging_survives_route_loss_after_a_partial_copy() {
    static OCCUPIED: AtomicBool = AtomicBool::new(false);
    assert_staging_survives_route_loss(&OCCUPIED, 8);
}

#[test]
fn virtual_consumption_never_commits_a_segment() {
    use super::gate::DropOutcome;

    let (mut worker, _input, _port, _requests, _reply) = fake();
    worker
        .engine
        .offer(packet(7, 0, 480, Some(480)), INSTANT)
        .unwrap();
    let now = Duration::from_millis(10);
    assert_eq!(worker.engine.tick(now), Ok(None));
    assert_eq!(worker.engine.progress.consumed, 240);
    assert_eq!(
        worker.drop_unsubmitted(SegmentId(0), now),
        DropOutcome::Discarded
    );
    assert_eq!(worker.engine.progress.consumed, 480);
    assert_eq!(worker.engine.progress.heard, 0);
}

#[path = "drawing_tests.rs"]
mod drawing_tests;
