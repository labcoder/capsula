use std::cell::{Cell, RefCell};
use std::future::{pending, ready};
use std::iter::{once, repeat_n};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Wake, Waker};

use kumochi_protocol::message::Incarnation;
use kumochi_shell_core::presence::role::Role;
use kumochi_shell_core::presence::surface::{Failure, Op, Outcome, SurfaceId};

use super::*;

const WIRED: Report = Report::wired(&[Role::Surfaces]);
const DOCK: SurfaceId = SurfaceId {
    slot: Slot::Dock,
    life: 1,
};

#[test]
fn the_visible_line_keeps_its_paint_and_placement_through_scale_changes() {
    let mut shell = Shell::new(LinkHandle::detached());
    let first = (1.0, [-1092, -900, 584, 656], [260., 5., 64., 6., 3.]);
    for (scale, envelope, paint) in [
        first,
        (1.25, [-1165, -900, 730, 820], [260., 4.8, 64., 6.4, 3.]),
        (1.5, [-1238, -900, 876, 900], [260., 8. / 1.5, 64., 6., 3.]),
        first,
    ] {
        let geometry = DockGeometry::new(
            Position::TopCenter,
            [-1600, -900, 1600, 900],
            scale,
            Some(Visibility::Rest),
        )
        .expect("desktop fits the dock");
        shell.native(NativeEvent::DockPlaced(Some(geometry)), Instant::now());
        let Some(Owed::Next(Next::DockPlaced(Some(published)))) = shell.owed.pop() else {
            panic!("the view receives confirmed geometry");
        };
        assert_eq!(published.envelope, envelope);
        assert_eq!(
            published
                .local_shape(published.shapes.pill())
                .map(f32::to_bits),
            paint.map(f32::to_bits)
        );
    }
}

fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

fn act_name(act: &Act) -> &'static str {
    match act {
        Act::Opened => "opened",
        Act::Reconnecting => "reconnecting",
        Act::Quit => "quit",
        Act::Restart => "restart",
        Act::End(..) => "end",
        Act::Waiting => "waiting",
        Act::Retry(_) => "retry",
    }
}

fn next_name(next: &Next) -> &'static str {
    match next {
        Next::Post(post) => match post.request.op {
            Op::Bind => "bind",
            Op::Retire => "retire",
            Op::Place(_) => "place",
            Op::Hide => "hide",
        },
        Next::Bound(verdict) => verdict.kind,
        Next::Destroyed => "destroyed",
        Next::Offer(_) => "offer",
        Next::Note(_) => "note",
        Next::Typing(_) => "typing",
        Next::Exclusion(..) => "exclusion",
        Next::Watch(_) => "watch",
        Next::Wake(_) => "wake",
        Next::DockPlaced(_) => "placed",
        Next::Present(_) => "peek",
        Next::SettleBar(_) => "settled bar",
        Next::Kumo(_) => "kumo",
        Next::PeekCopy(_) => "peek copy",
        Next::Announce(_) => "announce",
        Next::Drawable(_) => "drawable",
        Next::Screen(_) => "screen",
    }
}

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

fn reconnecting(count: usize) -> impl Iterator<Item = &'static str> {
    repeat_n("reconnecting", count)
}

#[test]
fn a_native_flood_cannot_starve_the_link_or_its_quit() {
    let (links_in, links) = async_channel::unbounded();
    let (natives_in, natives) = async_channel::unbounded();
    for event in [
        LinkEvent::Connected(Session::detached(1, Incarnation(1))),
        LinkEvent::State(LinkState::Failed),
    ] {
        links_in.try_send(event).expect("unbounded");
    }
    drop(links_in);
    for _ in 0..1000 {
        natives_in.try_send(NativeEvent::Due).expect("unbounded");
    }
    let (mut acts, mut posts) = (Vec::new(), Vec::new());
    {
        let mut running = pin!(serve(
            Some(LinkHandle::detached()),
            links,
            natives,
            WIRED,
            |act| acts.push(act_name(&act)),
            |next| posts.push(next_name(&next)),
        ));
        assert_eq!(
            poll(running.as_mut()),
            Poll::Pending,
            "a turn of each route, then the engine's other tasks"
        );
        assert_eq!(
            poll(running),
            Poll::Ready(()),
            "the link's end ends the pump, the native sender alive and its queue full"
        );
    }
    assert_eq!(acts, ["opened", "quit"]);
    assert_eq!(
        natives_in.len(),
        999,
        "one native event between the link's batch and its end"
    );
    assert_eq!(
        posts,
        ["bind", "kumo", "peek copy", "kumo", "peek copy", "retire"],
        "the bind at start, still out, Kumo's facts as the link opens and fails, and the retire \
         as the pump ends"
    );
}

#[test]
fn a_backlog_past_the_bound_lets_the_engine_in_and_resumes_in_order() {
    let (links_in, links) = async_channel::unbounded();
    let (natives_in, natives) = async_channel::unbounded();
    for _ in 0..513 {
        links_in
            .try_send(LinkEvent::State(LinkState::Reconnecting))
            .expect("unbounded");
    }
    drop(links_in);
    // The pump's binding mints the same first ids as a fresh one.
    let bind = Binding::new(Slot::Dock)
        .bind(WIRED, Instant::now())
        .expect("wired");
    let (told, _settled) = async_channel::bounded(1);
    for event in [
        NativeEvent::Receipt(bind.answer(Outcome::Done)),
        NativeEvent::Quitting(told),
    ] {
        natives_in.try_send(event).expect("unbounded");
    }
    let woken = Arc::new(Wakes::default());
    let waker = Waker::from(Arc::clone(&woken));
    let mut cx = Context::from_waker(&waker);
    let heard = RefCell::new(Vec::new());
    let mut running = pin!(serve(
        Some(LinkHandle::detached()),
        links,
        natives,
        WIRED,
        |act| heard.borrow_mut().push(act_name(&act)),
        |next| heard.borrow_mut().push(next_name(&next)),
    ));
    let mut polled = || {
        (
            running.as_mut().poll(&mut cx),
            woken.0.load(Ordering::Relaxed),
        )
    };
    assert_eq!(
        polled(),
        (Poll::Pending, 1),
        "woken as it lets the engine in"
    );
    assert_eq!(
        heard.take(),
        once("bind")
            .chain(["reconnecting", "kumo", "peek copy"])
            .chain(reconnecting(255))
            .chain(["done"])
            .collect::<Vec<_>>()
    );
    assert_eq!(polled(), (Poll::Pending, 2));
    assert_eq!(
        heard.take(),
        reconnecting(256).chain(["retire"]).collect::<Vec<_>>()
    );
    assert_eq!(polled(), (Poll::Ready(()), 2));
    assert_eq!(
        heard.take(),
        reconnecting(1).chain(["quit"]).collect::<Vec<_>>()
    );
}

#[test]
fn a_backlog_under_the_bound_waits_without_a_wake() {
    let (links_in, links) = async_channel::unbounded();
    let (_natives_in, natives) = async_channel::unbounded();
    for _ in 0..3 {
        links_in
            .try_send(LinkEvent::State(LinkState::Reconnecting))
            .expect("unbounded");
    }
    let woken = Arc::new(Wakes::default());
    let waker = Waker::from(Arc::clone(&woken));
    let mut cx = Context::from_waker(&waker);
    let heard = RefCell::new(Vec::new());
    let mut running = pin!(serve(
        Some(LinkHandle::detached()),
        links,
        natives,
        WIRED,
        |act| heard.borrow_mut().push(act_name(&act)),
        |next| heard.borrow_mut().push(next_name(&next)),
    ));
    assert_eq!(running.as_mut().poll(&mut cx), Poll::Pending);
    assert_eq!(
        heard.take(),
        once("bind")
            .chain(["reconnecting", "kumo", "peek copy"])
            .chain(reconnecting(2))
            .collect::<Vec<_>>()
    );
    assert_eq!(woken.0.load(Ordering::Relaxed), 0, "it waits, unwoken");
    links_in
        .try_send(LinkEvent::State(LinkState::Reconnecting))
        .expect("unbounded");
    assert_eq!(woken.0.load(Ordering::Relaxed), 1, "the link's wake");
    assert_eq!(running.as_mut().poll(&mut cx), Poll::Pending);
    assert_eq!(heard.take(), ["reconnecting"]);
    assert_eq!(
        woken.0.load(Ordering::Relaxed),
        1,
        "waiting starts the count again"
    );
}

#[test]
fn the_native_route_ending_only_stops_its_reads() {
    let (links_in, links) = async_channel::unbounded();
    let (_, natives) = async_channel::unbounded::<NativeEvent>();
    links_in
        .try_send(LinkEvent::Connected(Session::detached(1, Incarnation(1))))
        .expect("unbounded");
    let mut acts = Vec::new();
    {
        let mut running = pin!(serve(
            Some(LinkHandle::detached()),
            links,
            natives,
            WIRED,
            |act| acts.push(act_name(&act)),
            |_| {},
        ));
        assert_eq!(
            poll(running.as_mut()),
            Poll::Pending,
            "the link is still there"
        );
        links_in
            .try_send(LinkEvent::State(LinkState::Failed))
            .expect("unbounded");
        drop(links_in);
        assert_eq!(poll(running), Poll::Ready(()));
    }
    assert_eq!(acts, ["opened", "quit"]);
}

#[test]
fn an_unwired_role_asks_nothing_and_stays_refused() {
    let now = Instant::now();
    let mut shell = Shell::new(LinkHandle::detached());
    assert!(shell.start(Report::wired(&[Role::Dock]), now).is_none());
    assert!(
        shell.start(WIRED, now).is_none(),
        "a wired report later doesn't revive it"
    );
    let (told, settled) = async_channel::bounded(1);
    assert!(shell.native(NativeEvent::Quitting(told), now).is_none());
    assert!(
        settled.is_closed(),
        "nothing to retire, so the quit goes on"
    );
    assert!(shell.retire().is_none());
}

#[test]
fn a_quit_waits_until_its_retire_is_confirmed() {
    let now = Instant::now();
    let mut shell = Shell::new(LinkHandle::detached());
    let bind = shell.start(WIRED, now).expect("the role is wired");
    assert_eq!(
        (bind.request.surface, bind.request.op, bind.due),
        (DOCK, Op::Bind, Some(now + ANSWER))
    );
    assert!(shell.start(WIRED, now).is_none(), "one bind");
    let (told, settled) = async_channel::bounded(1);
    let retire = shell
        .native(NativeEvent::Quitting(told), now)
        .expect("the bind still out is retired behind it");
    assert_eq!(
        (retire.request.surface, retire.request.op, retire.due),
        (DOCK, Op::Retire, None)
    );
    assert!(!settled.is_closed(), "the quit waits for the retire");
    assert!(
        shell
            .native(
                NativeEvent::Receipt(retire.request.answer(Outcome::Done)),
                now
            )
            .is_none()
    );
    assert!(settled.is_closed(), "confirmed: the quit goes on");
}

#[test]
fn a_confirmed_retire_ends_the_quits_wait_and_a_late_one_never_binds() {
    let now = Instant::now();
    let mut shell = Shell::new(LinkHandle::detached());
    let bind = shell.start(WIRED, now).expect("the role is wired");
    assert!(
        shell
            .native(
                NativeEvent::Receipt(bind.request.answer(Outcome::Done)),
                now
            )
            .is_none(),
        "bound"
    );
    let (told, settled) = async_channel::bounded(1);
    let retire = shell
        .native(NativeEvent::Quitting(told), now)
        .expect("the binding retires");
    assert_eq!(retire.request.op, Op::Retire);
    assert!(!settled.is_closed());
    let late = shell.native(
        NativeEvent::Receipt(bind.request.answer(Outcome::Done)),
        now,
    );
    assert!(late.is_none());
    assert!(
        !settled.is_closed(),
        "the bind's duplicate is not the retire's answer"
    );
    assert!(
        shell
            .native(
                NativeEvent::Receipt(retire.request.answer(Outcome::Done)),
                now
            )
            .is_none()
    );
    assert!(settled.is_closed(), "settled: the quit goes on");
}

#[test]
fn a_quit_wait_ends_when_the_pump_does() {
    let now = Instant::now();
    let mut shell = Shell::new(LinkHandle::detached());
    shell.start(WIRED, now).expect("the role is wired");
    let (told, settled) = async_channel::bounded(1);
    assert!(shell.native(NativeEvent::Quitting(told), now).is_some());
    assert!(!settled.is_closed());
    drop(shell);
    assert!(settled.is_closed(), "its end is the wait's end");
}

#[test]
fn a_due_bind_fails_and_retires_behind_itself() {
    let now = Instant::now();
    let mut shell = Shell::new(LinkHandle::detached());
    let bind = shell.start(WIRED, now).expect("the role is wired");
    let due = bind.due.expect("a bind has a deadline");
    assert!(
        shell
            .native(
                NativeEvent::Due,
                due.checked_sub(Duration::from_nanos(1))
                    .expect("after the clock's start")
            )
            .is_none()
    );
    let retire = shell.native(NativeEvent::Due, due).expect("due now");
    assert_eq!((retire.request.op, retire.due), (Op::Retire, None));
    assert!(
        shell
            .native(
                NativeEvent::Receipt(bind.request.answer(Outcome::Done)),
                due
            )
            .is_none(),
        "the late success binds nothing"
    );
}

#[test]
fn an_answer_in_hand_beats_its_due_deadline() {
    let (sender, answers) = async_channel::unbounded();
    sender.try_send(7).expect("unbounded");
    let mut answer = pin!(answers.recv());
    let waited = pin!(before(answer.as_mut(), ready(())));
    assert_eq!(poll(waited), Poll::Ready(Some(Ok(7))));
}

#[test]
fn a_wait_ends_at_its_deadline_and_leaves_the_answer_to_finish() {
    let (sender, answers) = async_channel::unbounded();
    let mut answer = pin!(answers.recv());
    {
        let waited = pin!(before(answer.as_mut(), ready(())));
        assert_eq!(poll(waited), Poll::Ready(None));
    }
    sender.try_send(7).expect("unbounded");
    assert_eq!(
        poll(answer),
        Poll::Ready(Ok(7)),
        "the late answer still comes"
    );
}

#[test]
fn a_wait_ends_at_its_answers_end() {
    let (sender, answers) = async_channel::unbounded::<u8>();
    drop(sender);
    let mut answer = pin!(answers.recv());
    let waited = pin!(before(answer.as_mut(), pending()));
    assert_eq!(poll(waited), Poll::Ready(Some(Err(RecvError))));
}

#[test]
fn a_cancelled_wait_takes_nothing() {
    let (sender, answers) = async_channel::unbounded();
    let mut answer = pin!(answers.recv());
    {
        let waited = pin!(before(answer.as_mut(), pending()));
        assert_eq!(poll(waited), Poll::Pending);
    }
    sender.try_send(7).expect("unbounded");
    assert_eq!(answers.len(), 1, "dropped, it took nothing");
    assert_eq!(poll(answer), Poll::Ready(Ok(7)));
}

#[test]
fn each_answer_logs_as_its_fixed_kind() {
    assert_eq!(
        [
            Outcome::Done,
            Outcome::Failed(Failure::Refused),
            Outcome::Failed(Failure::Gone),
            Outcome::Failed(Failure::Lost),
        ]
        .map(answer_kind),
        ["done", "refused", "gone", "lost"]
    );
}

#[test]
fn a_success_handled_at_its_deadline_is_late() {
    let now = Instant::now();
    let mut shell = Shell::new(LinkHandle::detached());
    let bind = shell.start(WIRED, now).expect("the role is wired");
    let due = bind.due.expect("a bind has a deadline");
    let retire = shell
        .native(
            NativeEvent::Receipt(bind.request.answer(Outcome::Done)),
            due,
        )
        .expect("due, so it retires");
    assert_eq!(retire.request.op, Op::Retire);
    assert_eq!(
        shell.decided.take(),
        Some(Verdict {
            kind: "late",
            ms: 1000
        })
    );
    assert!(shell.native(NativeEvent::Due, due).is_none());
    assert_eq!(shell.decided, None, "once");
}

#[test]
fn a_success_after_the_quits_retire_decides_nothing() {
    let now = Instant::now();
    let mut shell = Shell::new(LinkHandle::detached());
    let bind = shell.start(WIRED, now).expect("the role is wired");
    let (told, _settled) = async_channel::bounded(1);
    assert!(shell.native(NativeEvent::Quitting(told), now).is_some());
    assert!(
        shell
            .native(
                NativeEvent::Receipt(bind.request.answer(Outcome::Done)),
                now
            )
            .is_none()
    );
    assert!(shell.native(NativeEvent::Due, now + ANSWER).is_none());
    assert_eq!(shell.decided, None);
}

#[test]
fn each_outcome_is_decided_once() {
    for (outcome, kind) in [
        (Outcome::Done, "done"),
        (Outcome::Failed(Failure::Refused), "refused"),
        (Outcome::Failed(Failure::Gone), "gone"),
        (Outcome::Failed(Failure::Lost), "lost"),
    ] {
        let now = Instant::now();
        let mut shell = Shell::new(LinkHandle::detached());
        let bind = shell.start(WIRED, now).expect("the role is wired");
        let answer = NativeEvent::Receipt(bind.request.answer(outcome));
        shell.native(answer, now + Duration::from_millis(7));
        assert_eq!(shell.decided.take(), Some(Verdict { kind, ms: 7 }));
        let again = NativeEvent::Receipt(bind.request.answer(outcome));
        shell.native(again, now + Duration::from_millis(8));
        shell.native(NativeEvent::Due, now + ANSWER);
        assert_eq!(shell.decided, None, "{kind} once");
    }
    let now = Instant::now();
    let mut shell = Shell::new(LinkHandle::detached());
    let bind = shell.start(WIRED, now).expect("the role is wired");
    let past = now + Duration::from_millis(1001);
    shell.native(NativeEvent::Due, past);
    assert_eq!(
        shell.decided.take(),
        Some(Verdict {
            kind: "late",
            ms: 1001
        })
    );
    shell.native(
        NativeEvent::Receipt(bind.request.answer(Outcome::Done)),
        past,
    );
    shell.native(NativeEvent::Due, past);
    assert_eq!(shell.decided, None, "late once");
}

#[test]
fn the_quits_wait_takes_the_retire_then_the_barrier() {
    let (settle, settled) = async_channel::bounded::<()>(1);
    let (pass, passed) = async_channel::bounded::<()>(1);
    let queued = Cell::new(false);
    let mut waiting = pin!(retired(
        Some(settled.recv()),
        || {
            queued.set(true);
            passed.recv()
        },
        pending()
    ));
    assert_eq!(poll(waiting.as_mut()), Poll::Pending);
    assert!(!queued.get(), "the barrier is queued behind the retire");
    drop(settle);
    assert_eq!(poll(waiting.as_mut()), Poll::Pending);
    assert!(queued.get());
    pass.try_send(()).expect("room");
    assert_eq!(poll(waiting), Poll::Ready(()));
}

#[test]
fn a_deadline_in_the_retires_wait_skips_the_barrier() {
    let (_settle, settled) = async_channel::bounded::<()>(1);
    let queued = Cell::new(false);
    let waiting = pin!(retired(
        Some(settled.recv()),
        || {
            queued.set(true);
            ready(())
        },
        ready(())
    ));
    assert_eq!(poll(waiting), Poll::Ready(()));
    assert!(!queued.get());
}

#[test]
fn a_deadline_in_the_barriers_wait_ends_it() {
    let (due, deadline) = async_channel::bounded::<()>(1);
    let (_pass, passed) = async_channel::bounded::<()>(1);
    let mut waiting = pin!(retired(Some(ready(())), || passed.recv(), async {
        deadline.recv().await.ok();
    }));
    assert_eq!(poll(waiting.as_mut()), Poll::Pending);
    due.try_send(()).expect("room");
    assert_eq!(poll(waiting), Poll::Ready(()));
}

#[test]
fn a_pump_that_ended_leaves_only_the_barrier() {
    let queued = Cell::new(false);
    let waiting = pin!(retired(
        None::<std::future::Pending<()>>,
        || {
            queued.set(true);
            ready(())
        },
        pending()
    ));
    assert_eq!(poll(waiting), Poll::Ready(()));
    assert!(queued.get());
}

#[test]
fn a_dropped_quit_wait_takes_nothing() {
    let (pass, passed) = async_channel::bounded::<u8>(1);
    {
        let waiting = pin!(retired(Some(ready(())), || passed.recv(), pending()));
        assert_eq!(poll(waiting), Poll::Pending);
    }
    pass.try_send(7).expect("room");
    assert_eq!(passed.len(), 1, "dropped, it took nothing");
}

#[test]
fn a_bound_windows_destruction_ends_the_quits_wait_at_once_and_nothing_after_counts() {
    let now = Instant::now();
    let mut shell = Shell::new(LinkHandle::detached());
    let bind = shell.start(WIRED, now).expect("the role is wired");
    let done = NativeEvent::Receipt(bind.request.answer(Outcome::Done));
    assert!(shell.native(done, now).is_none(), "bound");
    assert_eq!(
        shell.decided.take(),
        Some(Verdict {
            kind: "done",
            ms: 0
        })
    );
    let (told, settled) = async_channel::bounded(1);
    let retire = shell
        .native(NativeEvent::Quitting(told), now)
        .expect("the binding retires");
    assert!(!settled.is_closed(), "the quit waits for the retire");
    assert!(
        shell.native(NativeEvent::Destroyed(DOCK), now).is_none(),
        "nothing to ask"
    );
    assert!(settled.is_closed(), "settled: the quit goes on at once");
    assert!(std::mem::take(&mut shell.ended), "its log line");
    let answered = NativeEvent::Receipt(retire.request.answer(Outcome::Done));
    assert!(
        shell.native(answered, now).is_none(),
        "the retire's answer after is nothing"
    );
    assert!(shell.native(NativeEvent::Destroyed(DOCK), now).is_none());
    assert!(!shell.ended, "a duplicate logs nothing");
    assert_eq!(shell.decided, None);
    assert!(shell.retire().is_none(), "nothing is owed as the pump ends");
}

#[test]
fn a_destruction_before_the_binds_answer_decides_it_as_gone_once() {
    let now = Instant::now();
    let mut shell = Shell::new(LinkHandle::detached());
    let bind = shell.start(WIRED, now).expect("the role is wired");
    let at = now + Duration::from_millis(5);
    assert!(
        shell.native(NativeEvent::Destroyed(DOCK), at).is_none(),
        "nothing to retire"
    );
    assert_eq!(
        shell.decided.take(),
        Some(Verdict {
            kind: "gone",
            ms: 5
        })
    );
    assert!(!shell.ended, "the bind's own line says it");
    let late = NativeEvent::Receipt(bind.request.answer(Outcome::Done));
    assert!(shell.native(late, at).is_none());
    assert!(shell.native(NativeEvent::Due, now + ANSWER).is_none());
    assert_eq!(shell.decided, None, "once");
    let (told, settled) = async_channel::bounded(1);
    assert!(shell.native(NativeEvent::Quitting(told), at).is_none());
    assert!(settled.is_closed(), "nothing is owed, so the quit goes on");

    let mut shell = Shell::new(LinkHandle::detached());
    shell.start(WIRED, now).expect("the role is wired");
    assert!(
        shell
            .native(NativeEvent::Destroyed(DOCK), now + ANSWER)
            .is_none(),
        "at its deadline, still out and its Due unheard: no retire goes out"
    );
    assert_eq!(
        shell.decided.take(),
        Some(Verdict {
            kind: "late",
            ms: 1000
        })
    );
    assert!(!shell.ended, "the bind's own line says it");
    let (told, settled) = async_channel::bounded(1);
    assert!(
        shell
            .native(NativeEvent::Quitting(told), now + ANSWER)
            .is_none()
    );
    assert!(settled.is_closed(), "nothing is owed, so the quit goes on");
}

#[test]
fn the_pump_logs_a_bound_windows_destruction_once() {
    let (_links_in, links) = async_channel::unbounded();
    let (natives_in, natives) = async_channel::unbounded();
    let bind = Binding::new(Slot::Dock)
        .bind(WIRED, Instant::now())
        .expect("wired");
    for event in [
        NativeEvent::Receipt(bind.answer(Outcome::Done)),
        NativeEvent::Destroyed(DOCK),
        NativeEvent::Destroyed(DOCK),
    ] {
        natives_in.try_send(event).expect("unbounded");
    }
    let mut posts = Vec::new();
    {
        let mut running = pin!(serve(
            Some(LinkHandle::detached()),
            links,
            natives,
            WIRED,
            |_| {},
            |next| posts.push(next_name(&next)),
        ));
        assert_eq!(poll(running.as_mut()), Poll::Pending);
        assert_eq!(poll(running), Poll::Pending, "the link is still there");
    }
    assert_eq!(posts, ["bind", "done", "peek copy", "destroyed"]);
    assert!(
        natives_in.is_empty(),
        "the duplicate was heard and changed nothing"
    );
}
