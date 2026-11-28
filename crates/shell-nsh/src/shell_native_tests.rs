use std::future::{pending, ready};
use std::task::{Context, Waker};

use kumochi_protocol::message::Incarnation;
use kumochi_shell_core::presence::role::Role;
use kumochi_shell_core::presence::surface::{Failure, Op, Outcome, SurfaceId};

use super::*;

const WIRED: Report = Report::wired(&[Role::Surfaces]);
const DOCK: SurfaceId = SurfaceId {
    slot: Slot::Dock,
    life: 1,
};

fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

fn act_name(act: &Act) -> &'static str {
    match act {
        Act::Opened => "opened",
        Act::Reconnecting => "reconnecting",
        Act::Quit => "quit",
        Act::End(..) => "end",
    }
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
        let running = pin!(serve(
            Some(LinkHandle::detached()),
            links,
            natives,
            WIRED,
            |act| acts.push(act_name(&act)),
            |post| posts.push(post),
        ));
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
        posts.iter().map(|post| post.request.op).collect::<Vec<_>>(),
        [Op::Bind, Op::Retire],
        "the bind at start, still out, and its retire as the pump ends"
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
