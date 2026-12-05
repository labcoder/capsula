use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Shell::{
    NIM_ADD, NIM_DELETE, NIM_SETVERSION, NIN_BALLOONSHOW, NIN_SELECT, NINF_KEY,
    NOTIFY_ICON_MESSAGE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HICON, MF_GRAYED, MF_STRING, WM_APP, WM_CONTEXTMENU, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY,
};

use super::{
    Route, TRAY_ID, TRAY_MESSAGE, TrayIcon, TrayMenu, TrayMessage, TrayPick, checked, picked,
    retry_flags, route,
};
use crate::platform::presence::WindowError;

thread_local! {
    /// Every request `fake` got on this test's thread: the request, the window and the icon.
    static CALLS: RefCell<Vec<(NOTIFY_ICON_MESSAGE, HWND, u32)>> = const { RefCell::new(Vec::new()) };
    /// The one request `fake` refuses.
    static REFUSE: Cell<Option<NOTIFY_ICON_MESSAGE>> = const { Cell::new(None) };
}

/// Stands in for the notification area, so no test shows a real icon.
fn fake(message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> bool {
    CALLS.with_borrow_mut(|calls| calls.push((message, data.hWnd, data.uID)));
    REFUSE.get() != Some(message)
}

fn owner() -> HWND {
    HWND(std::ptr::without_provenance_mut(0x1234))
}

/// The requests since the last call, each checked to name the owner's own icon.
fn taken() -> Vec<NOTIFY_ICON_MESSAGE> {
    CALLS
        .take()
        .into_iter()
        .map(|(message, hwnd, id)| {
            assert_eq!((hwnd, id), (owner(), TRAY_ID), "only the owner's own icon");
            message
        })
        .collect()
}

fn add(refuse: Option<NOTIFY_ICON_MESSAGE>) -> Result<TrayIcon, WindowError> {
    REFUSE.set(refuse);
    TrayIcon::add_with(owner(), HICON::default(), "Kumochi", fake)
}

/// Labels no test reads.
static NO_LABELS: [String; 9] = [const { String::new() }; 9];

/// A menu with Retry enabled.
fn enabled() -> TrayMenu<'static> {
    TrayMenu {
        open: None,
        settings: None,
        position_menu: "",
        positions: &NO_LABELS,
        retry: "",
        quit: "",
        position: 0,
        retry_enabled: true,
    }
}

fn disabled() -> TrayMenu<'static> {
    TrayMenu {
        retry_enabled: false,
        ..enabled()
    }
}

fn send(tray: &TrayIcon, message: u32) -> TrayMessage {
    tray.on_message(message, WPARAM(0), LPARAM(0))
}

/// The version 4 callback's `lParam`: the icon in the high word, the event in the low one.
fn callback(event: u32) -> LPARAM {
    LPARAM(isize::try_from((TRAY_ID << 16) | event).expect("fits a parameter"))
}

#[test]
fn a_cancelled_menu_picks_nothing() {
    assert_eq!(
        picked(&enabled(), 0),
        None,
        "a dismissed menu, Retry enabled"
    );
    assert_eq!(
        picked(&disabled(), 0),
        None,
        "a dismissed menu, Retry disabled"
    );
}

#[test]
fn tray_menu_dismissal_keeps_the_panel_and_never_overrides_another_foreground() {
    let panel = owner();
    let other = HWND(std::ptr::without_provenance_mut(3));
    assert!(
        !super::MenuTarget::Panel(panel).borrowed(panel),
        "Escape leaves the panel, not the taskbar, with the keyboard"
    );
    assert!(
        !super::MenuTarget::Panel(panel).borrowed(other),
        "a click-away stays in the other app"
    );
    assert!(
        super::MenuTarget::Popup(panel).borrowed(panel),
        "the standalone menu hands foreground back while it still owns it"
    );
    assert!(!super::MenuTarget::Popup(panel).borrowed(other));
}

#[test]
fn the_tray_receiver_is_not_the_menu_owner_and_unconfirmed_foreground_refuses() {
    let tray = add(None).expect("an icon");
    taken();
    let from = owner();
    let destroyed = Cell::new(false);
    tray.with_popup(&destroyed, |target, _, live| {
        let hwnd = target.hwnd();
        assert_ne!(hwnd, tray.data.hWnd, "the hit proxy does not host menus");
        for refused in [false, true] {
            assert!(
                !super::menu_foreground(hwnd, from, live, || true, || from, |received| {
                    assert_eq!(received, hwnd);
                    !refused
                }),
                "neither an explicit refusal nor a successful call without the foreground admits tracking"
            );
        }
        let front = Cell::new(from);
        assert!(super::menu_foreground(hwnd, from, live, || true, || front.get(), |received| {
            front.set(received);
            true
        }));
        Ok(super::MenuExit::Refused)
    }).unwrap();
}

#[test]
fn each_of_the_nine_positions_maps_exactly() {
    let commands = [1, 2, 3, 4, 5, 6, 7, 8, 9];
    for (position, command) in commands.into_iter().enumerate() {
        assert_eq!(
            picked(&enabled(), command),
            Some(TrayPick::Position(position)),
            "command {command}"
        );
        assert_eq!(
            picked(&disabled(), command),
            Some(TrayPick::Position(position)),
            "command {command} without Retry"
        );
        assert_eq!(
            checked(position),
            u32::try_from(command).ok(),
            "position {position}"
        );
    }
    assert_eq!(checked(9), None, "one past the ninth position");
    assert_eq!(checked(usize::MAX), None, "far past it");
    for command in [0, 10, 11, 12] {
        assert!(
            !matches!(picked(&enabled(), command), Some(TrayPick::Position(_))),
            "command {command} is no position"
        );
    }
    assert_eq!(picked(&enabled(), 12), None, "Open wasn't offered");
}

#[test]
fn a_disabled_retry_cannot_execute() {
    assert_eq!(picked(&disabled(), 10), None, "a disabled Retry");
    assert_eq!(
        picked(&enabled(), 10),
        Some(TrayPick::Retry),
        "an enabled Retry"
    );
    assert_eq!(
        picked(&disabled(), 11),
        Some(TrayPick::Quit),
        "Quit is always there"
    );
    assert_eq!(
        retry_flags(&disabled()),
        MF_STRING | MF_GRAYED,
        "greyed when disabled"
    );
    assert_eq!(retry_flags(&enabled()), MF_STRING, "plain when enabled");
}

#[test]
fn the_secondary_tray_gesture_is_identified_before_the_context_menu_arrives() {
    use windows::Win32::UI::WindowsAndMessaging::WM_RBUTTONDOWN;
    let created = WM_APP + 0x200;
    let own_press = route(TRAY_MESSAGE, callback(WM_RBUTTONDOWN), created);
    assert_eq!(
        own_press,
        Route::SecondaryPress,
        "a held right press precedes the menu request"
    );
    let other = LPARAM(isize::try_from(((TRAY_ID + 1) << 16) | WM_RBUTTONDOWN).expect("fits"));
    assert_eq!(
        route(TRAY_MESSAGE, other, created),
        Route::Seen,
        "not this icon"
    );
    assert_eq!(
        route(TRAY_MESSAGE, callback(WM_MOUSEMOVE), created),
        Route::Seen,
        "hover is not intent"
    );
    assert_eq!(
        route(TRAY_MESSAGE, callback(WM_CONTEXTMENU), created),
        Route::Menu
    );
}

#[test]
fn open_is_a_pick_only_when_the_menu_offers_it() {
    let menu = TrayMenu {
        open: Some("Open"),
        ..disabled()
    };
    assert_eq!(picked(&menu, 12), Some(TrayPick::Open));
    assert_eq!(picked(&menu, 13), None, "past the last command");
}

#[test]
fn a_partial_add_unwinds() {
    let result = add(Some(NIM_SETVERSION));
    assert!(
        matches!(result, Err(WindowError::Tray)),
        "the tray's refusal"
    );
    assert_eq!(
        taken(),
        [NIM_ADD, NIM_SETVERSION, NIM_DELETE],
        "the icon is removed once, and the drop sends nothing more"
    );
}

#[test]
fn a_refused_add_sends_nothing_more() {
    let result = add(Some(NIM_ADD));
    assert!(
        matches!(result, Err(WindowError::Tray)),
        "the tray's refusal"
    );
    assert_eq!(taken(), [NIM_ADD], "no version and no removal");
}

#[test]
fn a_forgotten_icon_is_removed_once_and_never_again() {
    let tray = add(None).expect("an icon");
    assert_eq!(taken(), [NIM_ADD, NIM_SETVERSION], "added with its version");
    tray.forget();
    assert_eq!(taken(), [NIM_DELETE], "removed");
    tray.forget();
    assert!(
        matches!(send(&tray, tray.taskbar_created), TrayMessage::Seen),
        "no re-add once forgotten"
    );
    assert!(
        matches!(send(&tray, WM_NCDESTROY), TrayMessage::Seen),
        "the window's end"
    );
    drop(tray);
    assert_eq!(taken(), [], "nothing after the first removal");

    let kept = add(None).expect("an icon");
    assert_eq!(taken(), [NIM_ADD, NIM_SETVERSION], "added with its version");
    drop(kept);
    assert_eq!(
        taken(),
        [NIM_DELETE],
        "the drop removes an icon nobody forgot"
    );
}

#[test]
fn tray_menu_registration_is_terminal_across_explorer_restart_and_forget() {
    let tray = add(None).expect("first registration");
    let first = tray.registration.get();
    assert!(tray.registered(first));
    assert!(matches!(
        send(&tray, tray.taskbar_created),
        TrayMessage::ReAdded(Ok(()))
    ));
    assert!(
        !tray.registered(first),
        "a menu pick from before the restart is stale"
    );
    let second = tray.registration.get();
    assert!(tray.registered(second));
    tray.forget();
    assert!(
        !tray.registered(second),
        "the removed icon cannot deliver a menu pick"
    );
    assert_eq!(
        taken(),
        [NIM_ADD, NIM_SETVERSION, NIM_ADD, NIM_SETVERSION, NIM_DELETE]
    );
}

#[test]
fn a_context_menu_request_without_a_live_icon_never_uses_the_packed_point() {
    let tray = add(None).expect("a test registration without an Explorer icon");
    taken();
    assert!(matches!(
        tray.on_message(TRAY_MESSAGE, WPARAM(0x0014_FFF6), callback(WM_CONTEXTMENU)),
        TrayMessage::Seen
    ));
}

#[test]
fn a_context_menu_opens_at_the_icon_even_on_a_negative_coordinate_display() {
    let tray = add(None).expect("an icon");
    taken();
    assert!(matches!(
        tray.on_message_with_icon_rect(
            TRAY_MESSAGE,
            WPARAM(0x0014_FFF6),
            callback(WM_CONTEXTMENU),
            || Some(RECT {
                left: -80,
                top: -26,
                right: -60,
                bottom: -6
            }),
        ),
        TrayMessage::Menu([-80, -6])
    ));
}

#[test]
fn the_open_tray_menu_refuses_reentry_and_drops_a_pick_after_reregistration() {
    let tray = add(None).expect("an icon");
    taken();
    let destroyed = Cell::new(false);
    let pick = tray
        .with_menu(&destroyed, |live| {
            assert!(live());
            assert_eq!(
                tray.with_menu(&destroyed, |_| panic!("the second menu entered"))
                    .unwrap(),
                None
            );
            assert!(matches!(
                send(&tray, tray.taskbar_created),
                TrayMessage::ReAdded(Ok(()))
            ));
            assert!(!live());
            Ok(Some(TrayPick::Retry))
        })
        .unwrap();
    assert_eq!(pick, None, "a pick from the old icon must not dispatch");
    assert_eq!(
        tray.with_menu(&destroyed, |_| Ok(Some(TrayPick::Quit)))
            .unwrap(),
        Some(TrayPick::Quit),
        "the new icon may open its own menu"
    );
}

#[test]
fn the_icon_routes_only_its_own_messages() {
    let created = WM_APP + 0x200;
    let tray = add(None).expect("an icon");
    assert_eq!(taken(), [NIM_ADD, NIM_SETVERSION], "added with its version");
    let action = |event| tray.on_message(TRAY_MESSAGE, WPARAM(0x0014_FFF6), callback(event));
    for event in [NIN_SELECT, NIN_SELECT | NINF_KEY] {
        assert!(
            matches!(action(event), TrayMessage::Select([-10, 20])),
            "event {event:#x} activates the icon"
        );
    }
    assert!(
        matches!(action(WM_CONTEXTMENU), TrayMessage::Seen),
        "the secondary action needs a live icon rectangle to open the menu"
    );
    for event in [NIN_BALLOONSHOW, WM_MOUSEMOVE, WM_LBUTTONUP] {
        assert_eq!(
            route(TRAY_MESSAGE, callback(event), created),
            Route::Seen,
            "event {event:#x} opens nothing"
        );
    }
    assert_eq!(
        route(created, LPARAM(0), created),
        Route::ReAdd,
        "Explorer's restart"
    );
    assert_eq!(
        route(0, LPARAM(0), 0),
        Route::NotTray,
        "an unregistered restart message"
    );
    assert_eq!(
        route(WM_NCDESTROY, LPARAM(0), created),
        Route::Destroyed,
        "the window's end"
    );
    assert_eq!(
        route(WM_APP + 2, LPARAM(0), created),
        Route::NotTray,
        "the owner's"
    );

    assert!(
        matches!(send(&tray, WM_APP + 2), TrayMessage::NotTray),
        "the owner's message"
    );
    assert!(
        matches!(send(&tray, WM_NCDESTROY), TrayMessage::Seen),
        "the window's end"
    );
    assert_eq!(taken(), [NIM_DELETE], "forgotten while the window exists");
    assert!(matches!(action(NIN_SELECT), TrayMessage::Seen));
    drop(tray);
    assert_eq!(taken(), [], "and never removed again");
}

#[test]
fn explorer_restart_adds_the_icon_back_once() {
    let tray = add(None).expect("an icon");
    assert_ne!(tray.taskbar_created, 0, "Windows registered TaskbarCreated");
    assert_eq!(taken(), [NIM_ADD, NIM_SETVERSION], "added with its version");
    assert!(
        matches!(
            send(&tray, tray.taskbar_created),
            TrayMessage::ReAdded(Ok(()))
        ),
        "added back"
    );
    assert_eq!(
        taken(),
        [NIM_ADD, NIM_SETVERSION],
        "added back with its version"
    );
    REFUSE.set(Some(NIM_ADD));
    assert!(
        matches!(
            send(&tray, tray.taskbar_created),
            TrayMessage::ReAdded(Err(WindowError::Tray))
        ),
        "a refused re-add is reported"
    );
    assert_eq!(taken(), [NIM_ADD], "and adds nothing else");
    REFUSE.set(None);
    tray.forget();
    assert_eq!(taken(), [NIM_DELETE], "the icon still counted as added");
    assert!(
        matches!(send(&tray, tray.taskbar_created), TrayMessage::Seen),
        "no re-add once forgotten"
    );
    drop(tray);
    assert_eq!(taken(), [], "nothing after the removal");
}

#[test]
fn explorer_restores_the_last_status_word_not_the_initial_tooltip() {
    use windows::Win32::UI::Shell::NIM_MODIFY;

    fn notify(message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> bool {
        if message == NIM_MODIFY || message == NIM_ADD {
            let tip = data.szTip;
            let end = tip.iter().position(|&u| u == 0).expect("terminated");
            TIPS.with_borrow_mut(|tips| tips.push(String::from_utf16(&tip[..end]).expect("text")));
        }
        true
    }
    thread_local! { static TIPS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) }; }
    let tray = TrayIcon::add_with(owner(), HICON::default(), "Ready", notify).expect("installed");
    tray.set_tooltip("Needs you").expect("updated");
    assert!(matches!(
        send(&tray, tray.taskbar_created),
        TrayMessage::ReAdded(Ok(()))
    ));
    assert_eq!(TIPS.take(), ["Ready", "Needs you", "Needs you"]);
}

#[test]
fn the_tray_kind_formats_as_fixed_text() {
    let error = WindowError::Tray;
    assert_eq!(
        format!("{error} {error:?}"),
        "the tray refused the icon Tray",
        "fixed text and the kind"
    );
}

#[test]
fn a_tray_icons_debug_never_shows_its_tooltip() {
    const SENTINEL: &str = "kumochi-tooltip-sentinel";
    REFUSE.set(None);
    let tray = TrayIcon::add_with(owner(), HICON::default(), SENTINEL, fake).expect("an icon");
    let shown = format!("{tray:?}");
    assert!(shown.starts_with("TrayIcon {"), "the icon's own Debug");
    assert!(!shown.contains(SENTINEL), "the tooltip reached Debug");
    let bytes = format!("{:?}", SENTINEL.as_bytes());
    assert!(
        !shown.contains(bytes.trim_start_matches('[').trim_end_matches(']')),
        "nor its bytes or UTF-16 units"
    );
}
