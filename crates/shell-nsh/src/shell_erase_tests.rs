//! Delete everything in the pump: the switch that keeps it off, one confirmation per opening,
//! the maintenance window that holds the profile, and the restart that ends the shell once.

use std::time::{Duration, Instant};

use async_channel::Receiver;
use kumochi_protocol::message::{
    Category, ControlToBrain, DockPosition, EraseState, Incarnation, Remaining,
};
use kumochi_shell_core::link::{LinkEvent, LinkHandle, LinkState, Session};
use kumochi_shell_core::runs::{EraseStatus, Maintenance};

use super::erase::Consent;
use super::tests::settings_at;
use super::{Act, Begun, NativeEvent, Owed, Pick, Quit, Shell};
use crate::platform::backstop::{Backstop, Limit};
use crate::platform::erase::{Page, Press};

fn recording() -> (LinkHandle, Receiver<ControlToBrain>) {
    let mut link = LinkHandle::detached();
    let controls = link.record_controls();
    (link, controls)
}

fn sent(heard: &Receiver<ControlToBrain>) -> Vec<ControlToBrain> {
    std::iter::from_fn(|| heard.try_recv().ok()).collect()
}

#[expect(clippy::fn_params_excessive_bools, reason = "the wire's one bit")]
fn erase(request: u32, remove_models: bool) -> ControlToBrain {
    ControlToBrain::EraseProfile {
        request,
        remove_models,
    }
}

fn connect(shell: &mut Shell, generation: u64) {
    shell.apply(LinkEvent::Connected(Session::detached(
        generation,
        Incarnation(1),
    )));
}

/// Connection `generation` with its ordinary settings, so the profile is open.
fn open(shell: &mut Shell, generation: u64) {
    connect(shell, generation);
    shell.apply(settings_at(generation, DockPosition::Center));
}

fn press(shell: &mut Shell, press: Press) {
    shell.native(NativeEvent::Erase(press), Instant::now());
    shell.erase_screen();
}

fn pick(shell: &mut Shell, pick: Pick) {
    shell.native(NativeEvent::Picked(pick), Instant::now());
    shell.erase_screen();
}

#[expect(clippy::fn_params_excessive_bools, reason = "the checkbox's one bit")]
fn confirm(opening: u64, remove_models: bool) -> Press {
    Press::Confirm {
        opening,
        remove_models,
    }
}

fn erased(generation: u64, request: Option<u32>, state: EraseState) -> LinkEvent {
    LinkEvent::ProfileErase {
        generation,
        request,
        state,
        maintenance: true,
    }
}

fn left(category: Category) -> Remaining {
    let mut remaining = Remaining::default();
    remaining.add(category);
    remaining
}

/// The shipped shell sends no confirmation, whatever is pressed: activation changes this test
/// on purpose, with `erase::OFFERED`.
#[test]
fn erase_is_off_in_the_shipped_shell() {
    let (link, heard) = recording();
    let mut shell = Shell::new(link);
    open(&mut shell, 1);
    pick(&mut shell, Pick::Settings);
    assert_eq!(shell.screen.page, Page::Settings);
    assert!(!shell.screen.offered, "the final button shows disabled");
    sent(&heard);
    for (opening, remove_models) in [(1, true), (2, false), (3, true)] {
        press(&mut shell, confirm(opening, remove_models));
    }
    assert_eq!(sent(&heard), []);
    assert_eq!(shell.screen.status, EraseStatus::Available);
}

/// A press is taken once for the opening that made it, and only an open profile takes it: one
/// made before the profile opened, pressed again, still sends nothing; a fresh opening does.
#[test]
fn one_confirmation_per_opening_with_its_choice() {
    let (link, heard) = recording();
    let mut shell = Shell::new(link);
    shell.consent = Consent::Open(0);
    connect(&mut shell, 1);
    press(&mut shell, confirm(1, true));
    open(&mut shell, 1);
    sent(&heard);
    press(&mut shell, confirm(1, true));
    assert_eq!(sent(&heard), [], "that opening's press was spent");
    press(&mut shell, confirm(2, true));
    assert_eq!(sent(&heard), [erase(1, true)]);
    assert_eq!(shell.screen.status, EraseStatus::Requesting);
    assert!(shell.inert(), "nothing else of the profile answers now");
    press(&mut shell, confirm(3, false));
    assert_eq!(sent(&heard), [], "one per connection");

    shell.apply(LinkEvent::State(LinkState::Reconnecting));
    open(&mut shell, 2);
    sent(&heard);
    press(&mut shell, confirm(4, false));
    assert_eq!(sent(&heard), [erase(1, false)], "the checkbox as it stood");
}

/// An erase that may be recorded ends the shell for a fresh one: once, with no quit after it.
#[test]
fn restarting_ends_the_shell_once_and_never_quits() {
    let (link, heard) = recording();
    let mut shell = Shell::new(link);
    open(&mut shell, 1);
    sent(&heard);
    assert!(matches!(
        shell.apply(LinkEvent::State(LinkState::Restarting)),
        Some(Act::Restart)
    ));
    assert!(
        shell.closed().is_none(),
        "the channel's end asks nothing more"
    );
    assert!(shell.apply(LinkEvent::State(LinkState::Failed)).is_none());
    shell.owed.clear();
    pick(&mut shell, Pick::Quit);
    assert!(
        !shell.owed.iter().any(|owed| matches!(owed, Owed::Act(_))),
        "a later Quit asks nothing"
    );
    assert_eq!(sent(&heard), []);
}

#[test]
fn a_restart_takes_the_one_ask_without_marking_quit() {
    let backstop = Backstop::arm(
        Limit::Start(Instant::now()),
        Duration::from_secs(600),
        Duration::from_secs(600),
        || {},
    )
    .expect("the backstop starts");
    let link = LinkHandle::detached();
    let owner = Quit::new(backstop, Some(link.clone()));
    assert!(matches!(owner.restart(), Some(Begun::Restart)));
    assert!(
        owner.begin().is_none(),
        "a quit after the restart does nothing"
    );
    assert!(owner.restart().is_none());
    assert!(
        !link.is_quitting(),
        "the link that ended is never told Quit"
    );
}

/// A maintenance start holds the window and the profile: no Settings, no close, one Try again
/// per Incomplete, the link's own Retry when it fails, and the profile opens only from an
/// ordinary snapshot after the handover.
#[test]
fn maintenance_holds_the_window_until_the_new_profile_opens() {
    let (link, heard) = recording();
    let mut shell = Shell::new(link);
    connect(&mut shell, 1);
    shell.apply(erased(
        1,
        None,
        EraseState::Incomplete {
            remaining: left(Category::Connections),
        },
    ));
    shell.erase_screen();
    assert_eq!(shell.screen.page, Page::Maintenance);
    assert!(shell.inert());
    shell.apply(settings_at(1, DockPosition::Center));
    press(&mut shell, Press::Close);
    pick(&mut shell, Pick::Settings);
    assert_eq!(
        shell.screen.page,
        Page::Maintenance,
        "nothing reveals Settings"
    );
    press(&mut shell, Press::TryAgain);
    press(&mut shell, Press::TryAgain);
    assert_eq!(
        sent(&heard),
        [erase(1, false)],
        "one Try again per Incomplete"
    );
    assert_eq!(
        shell.screen.status,
        EraseStatus::Maintenance(Maintenance::Retrying)
    );

    shell.owed.clear();
    assert!(
        shell.apply(LinkEvent::State(LinkState::Failed)).is_none(),
        "no quit"
    );
    assert!(
        shell
            .owed
            .iter()
            .any(|owed| matches!(owed, Owed::Act(Act::Waiting)))
    );
    shell.erase_screen();
    let retry = shell
        .screen
        .retry
        .expect("the page offers the link's Retry");
    assert_eq!(
        shell.screen.status,
        EraseStatus::Maintenance(Maintenance::Starting)
    );
    shell.owed.clear();
    pick(&mut shell, Pick::Retry(retry));
    assert!(
        shell
            .owed
            .iter()
            .any(|owed| matches!(owed, Owed::Act(Act::Retry(_))))
    );

    connect(&mut shell, 2);
    shell.apply(erased(
        2,
        None,
        EraseState::Complete {
            remote_confirmed: false,
            others: 3,
        },
    ));
    shell.apply(LinkEvent::State(LinkState::Reconnecting));
    shell.erase_screen();
    assert_eq!(
        shell.screen.status,
        EraseStatus::Maintenance(Maintenance::Opening)
    );
    assert_eq!(shell.screen.page, Page::Maintenance);
    open(&mut shell, 3);
    press(&mut shell, Press::TryAgain);
    assert_eq!(sent(&heard), [], "a stale Try again erases nothing");
    assert_eq!(
        shell.screen.page,
        Page::Hidden,
        "the ordinary profile opened"
    );
    assert_eq!(shell.screen.status, EraseStatus::Available);
}
