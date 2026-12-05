//! Delete everything in the pump: the switch that keeps it off, one confirmation per opening,
//! the maintenance window that holds the profile, and the restart that ends the shell once.

use std::time::{Duration, Instant};

use async_channel::Receiver;
use kumochi_protocol::message::{
    Category, ControlToBrain, DockPosition, EraseState, Incarnation, Remaining,
};
use kumochi_shell_core::link::{LinkEvent, LinkHandle, LinkState, Session};
use kumochi_shell_core::presence::geometry::Position;
use kumochi_shell_core::presence::geometry::peek::Visibility;
use kumochi_shell_core::presence::wanted::PeekEvent;
use kumochi_shell_core::runs::{EraseStatus, Maintenance};

use super::erase::Consent;
use super::tests::settings_at;
use super::{
    Act, Begun, DockGeometry, NativeEvent, Next, Owed, Pick, Quit, Shell, TypingAsk, TypingEvent,
};
use crate::platform::backstop::{Backstop, Ending, Limit};
use crate::platform::erase::{Page, Press, Screen};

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

/// The close button of the app window the root was last told about.
fn close(shell: &mut Shell) {
    let window = shell.screen.window;
    press(shell, Press::Close { window });
}

/// The app window the root was last told about never showed.
fn unshown(shell: &mut Shell) {
    let window = shell.screen.window;
    press(shell, Press::Unshown { window });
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

/// The Try again the maintenance page shows.
fn offer(shell: &Shell) -> u64 {
    match shell.screen.status {
        EraseStatus::Maintenance(Maintenance::Incomplete {
            retry: Some(offer), ..
        }) => offer,
        other => panic!("no Try again shows: {other:?}"),
    }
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
    for remove_models in [true, false, true] {
        let opening = shell.screen.opening.expect("Settings shows an opening");
        press(&mut shell, confirm(opening, remove_models));
    }
    assert_eq!(sent(&heard), []);
    assert_eq!(shell.screen.status, EraseStatus::Available);
}

/// The pump issues each opening and takes one press for it: a press made before the profile
/// opened is spent unsent, a repeat or a press from before a close or a reconnect sends nothing,
/// and only a press for the current opening does.
#[test]
fn one_confirmation_per_opening_with_its_choice() {
    let (link, heard) = recording();
    let mut shell = Shell::new(link);
    shell.consent = Consent::On;
    connect(&mut shell, 1);
    pick(&mut shell, Pick::Settings);
    assert_eq!(shell.screen.opening, Some(1));
    press(&mut shell, confirm(1, true));
    assert_eq!(shell.screen.opening, Some(2), "spent, though not sent");
    shell.apply(settings_at(1, DockPosition::Center));
    shell.erase_screen();
    assert_eq!(shell.screen.status, EraseStatus::Available);
    sent(&heard);
    press(&mut shell, confirm(1, true));
    assert_eq!(sent(&heard), [], "that opening's press was spent");
    close(&mut shell);
    assert_eq!(shell.screen.page, Page::Hidden);
    pick(&mut shell, Pick::Settings);
    assert_eq!(shell.screen.opening, Some(3));
    press(&mut shell, confirm(2, true));
    assert_eq!(sent(&heard), [], "a press from before the close");
    press(&mut shell, confirm(3, true));
    assert_eq!(sent(&heard), [erase(1, true)]);
    assert_eq!(shell.screen.status, EraseStatus::Requesting);
    assert!(shell.inert(), "nothing else of the profile answers now");
    press(&mut shell, confirm(4, false));
    assert_eq!(sent(&heard), [], "one per connection");

    shell.apply(LinkEvent::State(LinkState::Reconnecting));
    assert_eq!(shell.opening, None, "a lost connection ends the opening");
    open(&mut shell, 2);
    shell.erase_screen();
    sent(&heard);
    assert_eq!(shell.screen.opening, Some(6));
    press(&mut shell, confirm(5, false));
    assert_eq!(sent(&heard), [], "a press from before the reconnect");
    press(&mut shell, confirm(6, false));
    assert_eq!(sent(&heard), [erase(1, false)], "the checkbox as it stood");
}

/// An erase that may be recorded ends the shell for a fresh one: once, with no quit after it.
#[test]
fn restarting_ends_the_shell_once_and_never_quits() {
    let (link, heard) = recording();
    let mut shell = Shell::new(link);
    open(&mut shell, 1);
    sent(&heard);
    assert!(
        shell
            .apply(LinkEvent::State(LinkState::Restarting))
            .is_none()
    );
    assert!(
        shell
            .owed
            .iter()
            .any(|owed| matches!(owed, Owed::Act(Act::Restart)))
    );
    assert!(
        !shell
            .owed
            .iter()
            .any(|owed| matches!(owed, Owed::Act(Act::Quit))),
        "never a Quit"
    );
    shell.owed.clear();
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

/// The restart's own row shows before the shell ends, since nothing shows after.
#[test]
fn restarting_tells_the_window_before_it_ends() {
    let (link, _heard) = recording();
    let mut shell = Shell::new(link);
    open(&mut shell, 1);
    pick(&mut shell, Pick::Settings);
    shell.owed.clear();
    assert!(
        shell
            .apply(LinkEvent::State(LinkState::Restarting))
            .is_none()
    );
    let order: Vec<_> = shell
        .owed
        .iter()
        .filter_map(|owed| match owed {
            Owed::Next(Next::Screen(screen)) => Some(format!("screen {:?}", screen.link)),
            Owed::Act(Act::Restart) => Some("restart".to_owned()),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["screen Restarting", "restart"]);
}

/// A shell with its dock placed and showing at rest, its profile open and Settings shown.
fn placed_with_settings(now: Instant) -> (Shell, Receiver<ControlToBrain>) {
    let (mut shell, heard) = super::capture_tests::connected(now);
    shell.consent = Consent::On;
    shell.apply(settings_at(1, DockPosition::Center));
    let geometry = DockGeometry::new(
        Position::Center,
        [0, 0, 1440, 900],
        1.0,
        Some(Visibility::Rest),
    )
    .expect("desktop fits");
    shell.native(NativeEvent::DockPlaced(Some(geometry)), now);
    pick(&mut shell, Pick::Settings);
    shell.owed.clear();
    (shell, heard)
}

fn presents(shell: &Shell) -> bool {
    shell
        .owed
        .iter()
        .any(|owed| matches!(owed, Owed::Next(Next::Present(_))))
}

/// Once an erase is asked, the profile's surfaces stop answering: an open typing panel is
/// dismissed, and hovering or tapping the dock opens no peek.
#[test]
fn an_erase_request_withdraws_the_profile_s_surfaces() {
    let now = Instant::now();
    let (mut ordinary, _) = placed_with_settings(now);
    ordinary.native(NativeEvent::Pointer(PeekEvent::HoverEntered), now);
    assert!(presents(&ordinary), "the fixture's hover opens the peek");

    for shown in [true, false] {
        let (mut shell, heard) = placed_with_settings(now);
        shell.native(NativeEvent::OpenTyping, now);
        if shown {
            shell.native(NativeEvent::Typing(TypingEvent::Shown(1)), now);
            shell.native(NativeEvent::Typing(TypingEvent::Activated(1)), now);
        }
        assert!(shell.panel().is_some(), "the panel is asked or shown");
        shell.owed.clear();
        let opening = shell.screen.opening.expect("Settings shows an opening");
        press(&mut shell, confirm(opening, false));
        let erases: Vec<_> = sent(&heard)
            .into_iter()
            .filter(|message| matches!(message, ControlToBrain::EraseProfile { .. }))
            .collect();
        assert_eq!(erases, [erase(1, false)]);
        assert!(
            shell
                .owed
                .iter()
                .any(|owed| matches!(owed, Owed::Next(Next::Typing(TypingAsk::Hide { .. })))),
            "the panel is withdrawn, shown or not"
        );
        shell.native(NativeEvent::Typing(TypingEvent::Shown(1)), now);
        assert!(shell.panel().is_none(), "a late Shown brings nothing back");
    }

    let (mut shell, heard) = placed_with_settings(now);
    let opening = shell.screen.opening.expect("Settings shows an opening");
    press(&mut shell, confirm(opening, false));
    assert_eq!(
        sent(&heard)
            .into_iter()
            .filter(|message| matches!(message, ControlToBrain::EraseProfile { .. }))
            .count(),
        1
    );
    shell.owed.clear();
    shell.native(NativeEvent::Pointer(PeekEvent::HoverEntered), now);
    shell.native(NativeEvent::Pointer(PeekEvent::BarTapped), now);
    assert!(!presents(&shell), "no peek while the erase is asked");
}

/// A restart takes the one ask, and if it outstays the grace the process still ends as one.
#[test]
fn a_restart_takes_the_one_ask_without_marking_quit() {
    let (fired, ending) = std::sync::mpsc::channel();
    let backstop = Backstop::arm(
        Limit::Start(Instant::now()),
        Duration::from_millis(50),
        Duration::from_secs(600),
        move |end| fired.send(end).expect("the test is listening"),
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
    assert_eq!(
        ending.recv_timeout(Duration::from_secs(30)),
        Ok(Ending::Restart)
    );
}

/// A quit asked after the link decided a restart, before the pump heard it, ends as the restart.
#[test]
fn a_quit_after_the_link_decided_a_restart_restarts() {
    let backstop = Backstop::arm(
        Limit::Start(Instant::now()),
        Duration::from_secs(600),
        Duration::from_secs(600),
        |_| {},
    )
    .expect("the backstop starts");
    let link = LinkHandle::detached();
    link.mark_restarting();
    let owner = Quit::new(backstop, Some(link.clone()));
    assert!(matches!(owner.begin(), Some(Begun::Restart)));
    assert!(!link.is_quitting(), "no Quit is marked");
    assert!(
        owner.restart().is_none(),
        "the restart's own ask finds it taken"
    );
}

/// A maintenance page no window can show ends the shell on the bounded quit, with the erase
/// still owed; Settings that can't show just closes.
#[test]
fn a_page_no_window_shows_never_waits() {
    let (link, heard) = recording();
    let mut shell = Shell::new(link);
    open(&mut shell, 1);
    pick(&mut shell, Pick::Settings);
    unshown(&mut shell);
    assert_eq!(shell.screen.page, Page::Hidden);
    assert_eq!(shell.opening, None);
    assert!(!shell.quit);

    let mut maintenance = Shell::new(LinkHandle::detached());
    connect(&mut maintenance, 1);
    maintenance.apply(erased(1, None, EraseState::Erasing));
    maintenance.erase_screen();
    maintenance.owed.clear();
    unshown(&mut maintenance);
    assert!(
        maintenance
            .owed
            .iter()
            .any(|owed| matches!(owed, Owed::Act(Act::Quit)))
    );
    assert_eq!(
        maintenance.erase_status(),
        EraseStatus::Maintenance(Maintenance::Erasing),
        "the erase stays owed"
    );
    assert_eq!(sent(&heard), []);
}

/// A close or unshown press about an app window the page has since left changes nothing: the
/// window shown after it stays, and only its own report closes it.
#[test]
fn a_press_about_an_earlier_window_changes_nothing() {
    let mut shell = Shell::new(LinkHandle::detached());
    open(&mut shell, 1);
    pick(&mut shell, Pick::Settings);
    assert_eq!(shell.screen.window, 1);
    close(&mut shell);
    pick(&mut shell, Pick::Settings);
    assert_eq!(shell.screen.window, 2);
    let opening = shell.screen.opening;
    press(&mut shell, Press::Unshown { window: 1 });
    press(&mut shell, Press::Close { window: 1 });
    assert_eq!(shell.screen.page, Page::Settings);
    assert_eq!(shell.screen.opening, opening);
    unshown(&mut shell);
    assert_eq!(shell.screen.page, Page::Hidden);
}

/// The window's screen carries the assistant's name, so the pump's carrier prints its length.
#[test]
fn the_screen_never_prints_the_assistant_s_name() {
    let marker = "SENTINEL-NAME";
    let next = Next::Screen(Screen {
        assistant: marker.to_owned(),
        ..Screen::default()
    });
    let printed = format!("{next:?}");
    assert!(!printed.contains(marker), "as text");
    let bytes = format!("{:?}", marker.as_bytes());
    assert!(
        !printed.contains(bytes.trim_matches(['[', ']'])),
        "as a byte list"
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
    assert_eq!(
        shell.prefs.view_generation(),
        None,
        "a maintenance connection's settings place no dock"
    );
    close(&mut shell);
    pick(&mut shell, Pick::Settings);
    assert_eq!(
        shell.screen.page,
        Page::Maintenance,
        "nothing reveals Settings"
    );
    let first = offer(&shell);
    press(&mut shell, Press::TryAgain { offer: first });
    press(&mut shell, Press::TryAgain { offer: first });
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
    press(&mut shell, Press::TryAgain { offer: first });
    assert_eq!(sent(&heard), [], "a stale Try again erases nothing");
    assert_eq!(
        shell.screen.page,
        Page::Hidden,
        "the ordinary profile opened"
    );
    assert_eq!(shell.screen.status, EraseStatus::Available);
}
