//! The capture exclusion's lease as the pump drives it: the UI thread's replies are the test's,
//! and every failure is followed by valid input that must not grant or release anything.

use std::time::{Duration, Instant};

use kumochi_protocol::message::{CaptureFailure, Incarnation, LeaseGeneration};

use super::*;
use crate::platform::capture::{Op, Reply, Stand};

const HOLD: CaptureFor = CaptureFor::Gesture(GestureId(7));
const ADMITTED: Admission = Admission::Screen(TalkHeld([None; 2]));
/// The acquire's bound and the lease's lifetime, written out so a change shows here.
const BOUND: Duration = Duration::from_millis(250);
const LIFETIME: Duration = Duration::from_secs(3);
/// The slots this shell has windows in.
const COVERED: [Slot; 3] = [Slot::Dock, Slot::Proxy, Slot::Text];

type Out = (Ask, Option<Held>);

/// A shell connected on generation 1 with its dock bound and placed, and what it sends.
pub(super) fn connected(now: Instant) -> (Shell, Receiver<ControlToBrain>) {
    let mut link = LinkHandle::detached();
    let heard = link.record_controls();
    let mut shell = Shell::new(link);
    let wired = Report::wired(&[Role::Surfaces, Role::Keys, Role::Pointer]);
    let bind = shell.start(wired, now).expect("wired");
    let done = |post: &Post| NativeEvent::Receipt(post.request.answer(Outcome::Done));
    assert!(shell.native(done(&bind), now).is_none());
    let place = shell.settings(Position::Center, now).expect("asked");
    assert!(shell.native(done(&place), now).is_none());
    shell.native(NativeEvent::Display(Changed::default()), now);
    assert!(
        shell
            .apply(LinkEvent::Connected(Session::detached(1, Incarnation(1))))
            .is_some()
    );
    shell.owed.clear();
    (shell, heard)
}

/// The asks the pump owes the UI thread, in order, and the instants it must wake at; anything
/// else is dropped.
fn owed(shell: &mut Shell) -> (Vec<Out>, Vec<Instant>) {
    let (mut asks, mut wakes) = (Vec::new(), Vec::new());
    for owed in shell.owed.drain(..) {
        match owed {
            Owed::Next(Next::Exclusion(ask, held)) => asks.push((ask, held)),
            Owed::Next(Next::Wake(at)) => wakes.push(at),
            _ => {}
        }
    }
    (asks, wakes)
}

fn asks(shell: &mut Shell) -> Vec<Out> {
    owed(shell).0
}

fn ops(asks: &[Out]) -> Vec<(Op, Slot)> {
    asks.iter().map(|(ask, _)| (ask.op, ask.slot)).collect()
}

fn each(op: Op, slots: &[Slot]) -> Vec<(Op, Slot)> {
    slots.iter().map(|&slot| (op, slot)).collect()
}

fn reply(shell: &mut Shell, (ask, held): Out, reply: Reply, now: Instant) {
    let answer = NativeEvent::Exclusion(Answer { ask, held, reply });
    assert!(shell.native(answer, now).is_none());
}

/// Each snapshot answered as a UI thread with a window in every covered slot answers it, the
/// receipts' lives counted from `base`.
fn read(shell: &mut Shell, snapshots: Vec<Out>, base: u64, now: Instant) {
    for (count, out) in (1..).zip(snapshots) {
        let life = base + count;
        let held = COVERED.contains(&out.0.slot).then_some(Held { life });
        reply(shell, out, Reply::Read(held), now);
    }
}

fn land(shell: &mut Shell, outs: Vec<Out>, now: Instant) {
    for out in outs {
        reply(shell, out, Reply::Done, now);
    }
}

/// Begins `HOLD`'s lease and answers every snapshot, then hands back its excludes.
fn excluding(shell: &mut Shell, base: u64, now: Instant) -> Vec<Out> {
    assert_eq!(shell.request_capture(HOLD, ADMITTED, now), Ok(()));
    let snapshots = asks(shell);
    assert_eq!(ops(&snapshots).len(), 8, "every slot's snapshot");
    read(shell, snapshots, base, now);
    let excludes = asks(shell);
    assert_eq!(ops(&excludes), each(Op::Exclude, &COVERED));
    excludes
}

fn granted(shell: &mut Shell, base: u64, now: Instant) {
    let excludes = excluding(shell, base, now);
    land(shell, excludes, now);
    assert_eq!(shell.capture.stand(), Stand::Granted);
}

fn tick(shell: &mut Shell, at: Instant) {
    assert!(shell.native(NativeEvent::Tick, at).is_none());
}

fn starting(shell: &mut Shell, base: u64, now: Instant) -> (LeaseGeneration, Changed) {
    granted(shell, base, now);
    shell
        .owed
        .drain(..)
        .find_map(|owed| match owed {
            Owed::Next(Next::Watch(WatchAsk::Start { lease, changed, .. })) => {
                Some((lease, changed))
            }
            _ => None,
        })
        .expect("only the covered lease asks the UI to start listening")
}

#[test]
fn a_watch_denial_is_final_for_screen_release_but_leaves_the_dock_placed() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    let (lease, _) = starting(&mut shell, 0, now);
    shell.native(
        NativeEvent::WatchStarted {
            lease,
            started: false,
        },
        now,
    );
    assert_eq!(shell.capture.stand(), Stand::Restoring);
    let restore = asks(&mut shell);
    assert_eq!(ops(&restore), each(Op::Restore, &COVERED));
    land(&mut shell, restore, now);
    shell.native(
        NativeEvent::WatchStarted {
            lease,
            started: true,
        },
        now,
    );
    assert!(!shell.ready_to_release(lease, now));
    assert_eq!(
        shell.request_capture(HOLD, ADMITTED, now),
        Err(Refusal::NoWatch)
    );
    assert_eq!(shell.placing.shown(), Shown::At(Position::Center));
    assert_eq!(sent(&heard).len(), 0);
}

#[test]
fn a_revoked_start_cannot_acknowledge_a_later_lease() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    let (old, old_bit) = starting(&mut shell, 0, now);
    shell.apply(done(1, HOLD));
    assert!(
        old_bit.is_set(),
        "a start still in the UI queue is cancelled"
    );
    assert!(matches!(
        shell.owed.first(),
        Some(Owed::Next(Next::Watch(WatchAsk::Stop)))
    ));
    let restore = asks(&mut shell);
    land(&mut shell, restore, now);
    let (new, _) = starting(&mut shell, 10, now);
    for started in [true, false] {
        shell.native(
            NativeEvent::WatchStarted {
                lease: old,
                started,
            },
            now,
        );
        assert!(!shell.ready_to_release(new, now));
    }
    shell.native(
        NativeEvent::WatchStarted {
            lease: new,
            started: true,
        },
        now,
    );
    shell.native(NativeEvent::ScreenWoke, now);
    assert!(
        shell.ready_to_release(new, now),
        "an old wake carries no change"
    );
    assert!(!shell.ready_to_release(old, now));
    assert!(
        !shell.ready_to_release(new, now + LIFETIME),
        "even before the tick"
    );
    shell.session.as_ref().expect("connected").close();
    assert!(
        !shell.ready_to_release(new, now),
        "even before the disconnect"
    );
    assert_eq!(sent(&heard).len(), 0);
}

#[test]
fn a_screen_or_display_change_during_start_refuses_even_before_its_wake() {
    let now = Instant::now();
    for display_change in [false, true] {
        let (mut shell, heard) = connected(now);
        let (lease, bit) = starting(&mut shell, 0, now);
        let changed = if display_change {
            shell.display.as_ref().expect("placed")
        } else {
            &bit
        };
        changed.set();
        shell.native(
            NativeEvent::WatchStarted {
                lease,
                started: true,
            },
            now,
        );
        assert!(!shell.ready_to_release(lease, now));
        assert_eq!(shell.capture.stand(), Stand::Restoring);
        assert_eq!(ops(&asks(&mut shell)), each(Op::Restore, &COVERED));
        assert_eq!(sent(&heard).len(), 0);
    }
}

#[test]
fn a_new_display_stops_a_listening_watch_before_restoring_its_surfaces() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    let (lease, _) = starting(&mut shell, 0, now);
    shell.native(
        NativeEvent::WatchStarted {
            lease,
            started: true,
        },
        now,
    );
    assert!(shell.ready_to_release(lease, now));
    shell.native(NativeEvent::Display(Changed::default()), now);
    assert!(!shell.ready_to_release(lease, now));
    assert!(matches!(
        shell.owed.first(),
        Some(Owed::Next(Next::Watch(WatchAsk::Stop)))
    ));
    assert_eq!(ops(&asks(&mut shell)), each(Op::Restore, &COVERED));
    assert_eq!(sent(&heard).len(), 0);
}

/// What the shell sent; a `ScreenRelease` among it fails the test.
fn sent(heard: &Receiver<ControlToBrain>) -> Vec<ControlToBrain> {
    let sent: Vec<_> = std::iter::from_fn(|| heard.try_recv().ok()).collect();
    assert!(
        !sent
            .iter()
            .any(|message| matches!(message, ControlToBrain::ScreenRelease { .. })),
        "nothing is released"
    );
    sent
}

fn done(generation: u64, capture_for: CaptureFor) -> LinkEvent {
    LinkEvent::CaptureDone {
        generation,
        capture_for,
    }
}

#[test]
fn a_hold_s_end_is_refused_without_admission_and_asks_nothing() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    for effect in [
        KeyEffect::Recognized(GestureId(7)),
        KeyEffect::Ended(GestureId(7)),
    ] {
        let keys = NativeEvent::Keys { stamp: 1, effect };
        assert!(shell.native(keys, now).is_none());
    }
    assert!(shell.owed.is_empty(), "no ask and no wake");
    assert_eq!(
        shell.request_capture(HOLD, Admission::NoVoiceOwner, now),
        Err(Refusal::NoAdmission)
    );
    assert_eq!(shell.capture.stand(), Stand::Idle);
    assert_eq!(sent(&heard).len(), 0);
}

#[test]
fn an_exclude_unanswered_at_the_bound_restores_and_grants_nothing() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    assert_eq!(shell.request_capture(HOLD, ADMITTED, now), Ok(()));
    assert!(
        matches!(shell.owed.last(), Some(Owed::Next(Next::Wake(at))) if *at == now + BOUND),
        "the pump wakes at the acquire's bound"
    );
    let snapshots = asks(&mut shell);
    read(&mut shell, snapshots, 0, now);
    let mut excludes = asks(&mut shell);
    let text = excludes.pop().expect("the panel's exclude");
    land(&mut shell, excludes, now);
    let before = (now + BOUND)
        .checked_sub(Duration::from_nanos(1))
        .expect("the instant before the bound");
    tick(&mut shell, before);
    assert_eq!(shell.capture.stand(), Stand::Acquiring);
    assert_eq!(asks(&mut shell).len(), 0);
    tick(&mut shell, now + BOUND);
    assert_eq!(shell.capture.stand(), Stand::Restoring);
    let restores = asks(&mut shell);
    assert_eq!(ops(&restores), each(Op::Restore, &COVERED));
    reply(&mut shell, text, Reply::Done, now + BOUND);
    assert_eq!(shell.capture.stand(), Stand::Restoring, "too late to cover");
    land(&mut shell, restores, now + BOUND);
    assert_eq!(shell.capture.stand(), Stand::Idle);
    assert_eq!(sent(&heard).len(), 0);
}

#[test]
fn one_failed_exclude_restores_every_receipt_and_a_late_success_grants_nothing() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    let mut excludes = excluding(&mut shell, 0, now);
    let text = excludes.pop().expect("the panel's exclude");
    land(&mut shell, excludes, now);
    reply(&mut shell, text, Reply::Failed, now);
    assert_eq!(shell.capture.stand(), Stand::Restoring);
    let restores = asks(&mut shell);
    assert_eq!(ops(&restores), each(Op::Restore, &COVERED));
    reply(&mut shell, text, Reply::Done, now);
    assert_eq!(shell.capture.stand(), Stand::Restoring);
    land(&mut shell, restores, now);
    assert_eq!(shell.capture.stand(), Stand::Idle);
    assert_eq!(sent(&heard).len(), 0);
}

#[test]
fn stale_captures_asks_and_receipts_move_nothing() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    granted(&mut shell, 0, now);
    let other = CaptureFor::Gesture(GestureId(8));
    for event in [done(1, other), done(2, HOLD)] {
        assert!(shell.apply(event).is_none());
    }
    assert_eq!(
        shell.capture.stand(),
        Stand::Granted,
        "another capture's end"
    );
    let failed = LinkEvent::CaptureFailed {
        generation: 1,
        capture_for: HOLD,
        reason: CaptureFailure::Unavailable,
    };
    assert!(shell.apply(failed).is_none());
    let restores = asks(&mut shell);
    assert_eq!(ops(&restores), each(Op::Restore, &COVERED));
    let old_proxy = restores[1];
    land(&mut shell, restores, now);
    let mut excludes = excluding(&mut shell, 10, now);
    reply(&mut shell, old_proxy, Reply::Done, now);
    reply(&mut shell, old_proxy, Reply::Gone, now);
    let proxy = excludes.remove(1);
    land(&mut shell, excludes, now);
    assert_eq!(
        shell.capture.stand(),
        Stand::Acquiring,
        "the old lease's ask and receipt prove nothing"
    );
    reply(&mut shell, proxy, Reply::Gone, now);
    assert_eq!(
        shell.capture.stand(),
        Stand::Granted,
        "its own receipt's destruction does"
    );
    assert_eq!(sent(&heard).len(), 0);
}

#[test]
fn a_window_that_opens_under_a_lease_revokes_it_first() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    granted(&mut shell, 0, now);
    assert!(shell.native(NativeEvent::OpenTyping, now).is_none());
    assert_eq!(shell.capture.stand(), Stand::Restoring, "the panel's open");
    let restores = asks(&mut shell);
    land(&mut shell, restores, now);
    assert!(
        shell
            .native(NativeEvent::Typing(TypingEvent::Shown(1)), now)
            .is_none()
    );
    granted(&mut shell, 10, now);
    let place = pick_position(&mut shell, now);
    assert!(matches!(place.request.op, super::Op::Place(_)));
    assert_eq!(shell.capture.stand(), Stand::Restoring, "a placement");
    assert_eq!(sent(&heard).len(), 0);
}

fn pick_position(shell: &mut Shell, now: Instant) -> Post {
    let pick = NativeEvent::Picked(Pick::Position(DockPosition::TopLeft));
    shell.native(pick, now).expect("moved")
}

#[test]
fn a_closing_panels_last_pixels_stay_fenced_until_its_own_hidden_receipt() {
    let now = Instant::now();
    let (mut shell, _) = connected(now);
    shell.native(NativeEvent::OpenTyping, now);
    for event in [
        TypingEvent::Shown(1),
        TypingEvent::Activated(1),
        TypingEvent::Dismissed(1),
        TypingEvent::Hidden(0),
    ] {
        shell.native(NativeEvent::Typing(event), now);
    }
    assert_eq!(
        shell.request_capture(HOLD, ADMITTED, now),
        Err(Refusal::TypingChanging)
    );
    shell.native(NativeEvent::Typing(TypingEvent::Hidden(1)), now);
    assert_eq!(shell.request_capture(HOLD, ADMITTED, now), Ok(()));
}

/// The app window isn't one of the exclusion's slots, so a capture waits for it to close.
#[test]
fn a_shown_app_window_refuses_a_capture_until_it_closes() {
    let now = Instant::now();
    let (mut shell, _) = connected(now);
    shell.native(NativeEvent::Picked(Pick::Settings), now);
    assert_eq!(shell.page, Page::Settings);
    assert_eq!(
        shell.request_capture(HOLD, ADMITTED, now),
        Err(Refusal::Busy)
    );
    assert_eq!(ops(&asks(&mut shell)), []);
    let window = shell.window;
    shell.native(NativeEvent::Erase(Press::Close { window }), now);
    assert_eq!(shell.request_capture(HOLD, ADMITTED, now), Ok(()));
}

#[test]
fn a_failed_restore_is_debt_until_a_late_one_lands() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    granted(&mut shell, 0, now);
    assert!(shell.apply(done(1, HOLD)).is_none());
    let mut restores = asks(&mut shell);
    let dock = restores.remove(0);
    reply(&mut shell, dock, Reply::Failed, now);
    land(&mut shell, restores, now);
    assert_eq!(shell.capture.stand(), Stand::Debt);
    assert_eq!(
        shell.request_capture(HOLD, ADMITTED, now),
        Err(Refusal::Busy)
    );
    tick(&mut shell, now + LIFETIME);
    let again = asks(&mut shell);
    assert_eq!(ops(&again), each(Op::Restore, &[Slot::Dock]));
    land(&mut shell, again, now + LIFETIME);
    assert_eq!(shell.capture.stand(), Stand::Idle);
    assert_eq!(
        shell.request_capture(HOLD, ADMITTED, now + LIFETIME),
        Ok(())
    );
    assert_eq!(sent(&heard).len(), 0);
}

#[test]
fn a_lost_route_revokes_and_refuses_every_later_request() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    let mut excludes = excluding(&mut shell, 0, now);
    let proxy = excludes.remove(1);
    land(&mut shell, excludes, now);
    reply(&mut shell, proxy, Reply::Lost, now);
    assert_eq!(shell.capture.stand(), Stand::Restoring);
    let restores = asks(&mut shell);
    land(&mut shell, restores, now);
    assert_eq!(shell.capture.stand(), Stand::Idle);
    assert_eq!(
        shell.request_capture(HOLD, ADMITTED, now),
        Err(Refusal::RouteLost)
    );
    assert_eq!(asks(&mut shell).len(), 0);
    assert_eq!(sent(&heard).len(), 0);
}

#[test]
fn a_typing_open_only_asked_refuses_and_a_shown_panel_is_covered_first() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    assert!(shell.native(NativeEvent::OpenTyping, now).is_none());
    shell.owed.clear();
    assert_eq!(
        shell.request_capture(HOLD, ADMITTED, now),
        Err(Refusal::TypingChanging)
    );
    assert_eq!(asks(&mut shell).len(), 0);
    assert!(
        shell
            .native(NativeEvent::Typing(TypingEvent::Shown(1)), now)
            .is_none()
    );
    let mut excludes = excluding(&mut shell, 0, now);
    let text = excludes.pop().expect("the panel's exclude");
    land(&mut shell, excludes, now);
    assert_eq!(
        shell.capture.stand(),
        Stand::Acquiring,
        "the panel isn't covered"
    );
    reply(&mut shell, text, Reply::Done, now);
    assert_eq!(shell.capture.stand(), Stand::Granted);
    assert_eq!(sent(&heard).len(), 0);
}

#[test]
fn a_published_lease_tells_its_lapse_once_and_its_capture_s_end_tells_nothing() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    granted(&mut shell, 0, now);
    shell.capture.publish(LeaseGeneration(1));
    tick(&mut shell, now + LIFETIME);
    assert_eq!(shell.capture.stand(), Stand::Restoring);
    tick(&mut shell, now + LIFETIME);
    assert_eq!(
        sent(&heard),
        [ControlToBrain::ExclusionLapsed {
            lease: LeaseGeneration(1)
        }]
    );
    let restores = asks(&mut shell);
    land(&mut shell, restores, now + LIFETIME);
    granted(&mut shell, 10, now);
    shell.capture.publish(LeaseGeneration(2));
    assert!(shell.apply(done(1, HOLD)).is_none());
    let restores = asks(&mut shell);
    land(&mut shell, restores, now);
    assert!(sent(&heard).is_empty(), "the capture ended");
    granted(&mut shell, 20, now);
    assert!(
        shell
            .apply(LinkEvent::State(LinkState::Reconnecting))
            .is_some()
    );
    assert_eq!(shell.capture.stand(), Stand::Restoring, "a lost connection");
    assert_eq!(sent(&heard).len(), 0);
}

#[test]
fn the_pump_wakes_once_at_the_bound_then_at_the_deadline_and_again_after_an_early_tick() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    assert_eq!(shell.request_capture(HOLD, ADMITTED, now), Ok(()));
    let (snapshots, wakes) = owed(&mut shell);
    assert_eq!(wakes, [now + BOUND]);
    read(&mut shell, snapshots, 0, now);
    let (excludes, wakes) = owed(&mut shell);
    assert!(wakes.is_empty(), "each instant once");
    land(&mut shell, excludes, now);
    assert_eq!(owed(&mut shell), (vec![], vec![now + LIFETIME]));
    let early = (now + LIFETIME)
        .checked_sub(Duration::from_nanos(1))
        .expect("the instant before the deadline");
    tick(&mut shell, early);
    assert_eq!(shell.capture.stand(), Stand::Granted);
    assert_eq!(
        owed(&mut shell),
        (vec![], vec![now + LIFETIME]),
        "an early tick is woken again"
    );
    let other = CaptureFor::Gesture(GestureId(8));
    assert!(shell.apply(done(1, other)).is_none());
    assert_eq!(owed(&mut shell), (vec![], vec![]), "and only once");
    tick(&mut shell, now + LIFETIME);
    assert_eq!(shell.capture.stand(), Stand::Restoring);
    let (restores, wakes) = owed(&mut shell);
    assert_eq!(ops(&restores), each(Op::Restore, &COVERED));
    assert_eq!(wakes.len(), 0);
    assert_eq!(sent(&heard).len(), 0);
}

#[test]
fn a_quit_revokes_an_acquire_or_a_grant_and_refuses_every_later_request() {
    let now = Instant::now();
    for grant in [false, true] {
        let (mut shell, heard) = connected(now);
        let excludes = excluding(&mut shell, 0, now);
        if grant {
            land(&mut shell, excludes, now);
        }
        let (told, _wait) = async_channel::bounded(1);
        assert!(
            shell.native(NativeEvent::Quitting(told), now).is_some(),
            "the retire"
        );
        assert_eq!(shell.capture.stand(), Stand::Restoring);
        assert_eq!(ops(&asks(&mut shell)), each(Op::Restore, &COVERED));
        assert_eq!(
            shell.request_capture(HOLD, ADMITTED, now),
            Err(Refusal::Quitting)
        );
        assert_eq!(sent(&heard).len(), 0);
    }
}

#[test]
fn a_failed_snapshot_or_a_shown_panel_s_missing_window_grants_nothing() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    assert!(shell.native(NativeEvent::OpenTyping, now).is_none());
    let shown = NativeEvent::Typing(TypingEvent::Shown(1));
    assert!(shell.native(shown, now).is_none());
    for (slot, failure) in [(Slot::Dock, Reply::Failed), (Slot::Text, Reply::Read(None))] {
        assert_eq!(shell.request_capture(HOLD, ADMITTED, now), Ok(()));
        let mut snapshots = asks(&mut shell);
        let at = snapshots
            .iter()
            .position(|(ask, _)| ask.slot == slot)
            .expect("its snapshot");
        reply(&mut shell, snapshots.remove(at), failure, now);
        assert_eq!(shell.capture.stand(), Stand::Idle);
        read(&mut shell, snapshots, 0, now);
        assert!(asks(&mut shell).is_empty(), "no exclude");
        assert_eq!(shell.capture.stand(), Stand::Idle);
    }
    assert_eq!(sent(&heard).len(), 0);
}

#[test]
fn a_lost_answer_to_a_stale_ask_revokes_a_granted_lease_once() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    let excludes = excluding(&mut shell, 0, now);
    let dock = excludes[0];
    land(&mut shell, excludes, now);
    reply(&mut shell, dock, Reply::Lost, now);
    assert_eq!(shell.capture.stand(), Stand::Restoring);
    let mut restores = asks(&mut shell);
    assert_eq!(ops(&restores), each(Op::Restore, &COVERED));
    reply(&mut shell, restores.remove(0), Reply::Lost, now);
    land(&mut shell, restores, now);
    assert_eq!(shell.capture.stand(), Stand::Debt);
    assert!(
        asks(&mut shell).is_empty(),
        "a lost restore isn't asked again"
    );
    assert_eq!(sent(&heard).len(), 0);
}

#[test]
fn a_lapse_the_link_won_t_take_ends_the_connection() {
    let now = Instant::now();
    let (mut shell, heard) = connected(now);
    granted(&mut shell, 0, now);
    shell.capture.publish(LeaseGeneration(1));
    shell.session.as_ref().expect("connected").close();
    tick(&mut shell, now + LIFETIME);
    assert!(shell.session.is_none(), "its connection ends");
    assert!(
        shell
            .owed
            .iter()
            .any(|owed| matches!(owed, Owed::Act(Act::End(..))))
    );
    assert_eq!(sent(&heard).len(), 0);
}
