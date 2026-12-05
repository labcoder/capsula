//! The tray icon on an owner window and its menu: the icon lives from `add` until the window's
//! `WM_NCDESTROY` or `forget`, comes back after Explorer restarts, and the menu returns a pick
//! that the owner turns into its own event.

use std::cell::Cell;
use std::fmt;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETFOCUS,
    NIM_SETVERSION, NIN_SELECT, NINF_KEY, NOTIFY_ICON_MESSAGE, NOTIFYICON_VERSION_4,
    NOTIFYICONDATAW, NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CheckMenuRadioItem, CreatePopupMenu, DestroyMenu, GetCursorPos, GetSystemMetrics,
    HICON, HMENU, MENU_ITEM_FLAGS, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, PostMessageW,
    RegisterWindowMessageW, SM_SWAPBUTTON, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_APP, WM_CONTEXTMENU, WM_NCDESTROY, WM_NULL,
    WM_RBUTTONDOWN,
};
use windows::core::{HSTRING, w};

use super::super::os_code;
use super::{WindowError, focus, struct_size};

#[path = "tray_window.rs"]
mod tray_window;
use tray_window::MenuWindow;

/// The tray's callback message to the owner window.
const TRAY_MESSAGE: u32 = WM_APP + 1;
/// The only icon an owner window puts in the tray.
const TRAY_ID: u32 = 1;
/// Menu commands: positions are `1..=9`, so 0 stays "nothing picked".
const RETRY_COMMAND: usize = 10;
/// See [`RETRY_COMMAND`].
const QUIT_COMMAND: usize = 11;
const OPEN_COMMAND: usize = 12;
const SETTINGS_COMMAND: usize = 13;

/// Sends one notification-area request and says whether the shell took it.
type Notify = fn(NOTIFY_ICON_MESSAGE, &NOTIFYICONDATAW) -> bool;

/// What one menu shows, borrowed from the owner for as long as the menu is open.
#[derive(Debug)]
pub struct TrayMenu<'a> {
    /// The Open item, if this shell offers it.
    pub open: Option<&'a str>,
    /// The Settings item, if this shell offers it.
    pub settings: Option<&'a str>,
    /// The title of the submenu that holds `positions`.
    pub position_menu: &'a str,
    /// The nine dock positions, in the order [`TrayPick::Position`] indexes.
    pub positions: &'a [String; 9],
    /// The Retry item.
    pub retry: &'a str,
    /// The Quit item.
    pub quit: &'a str,
    /// The position to check, `0..9`.
    pub position: usize,
    /// Retry is greyed out, and refused, unless this is set.
    pub retry_enabled: bool,
}

/// What the user picked from the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayPick {
    Open,
    Settings,
    /// One of the nine positions, `0..9`.
    Position(usize),
    /// Retry, only while it was enabled.
    Retry,
    /// Quit.
    Quit,
}

/// What [`TrayIcon::on_message`] made of one of the owner window's messages.
#[derive(Debug)]
pub enum TrayMessage {
    /// Not the tray's: the owner handles it.
    NotTray,
    /// The tray's, with nothing to answer: leave it to default processing.
    Seen,
    /// This icon's secondary button went down; no menu has been requested yet.
    SecondaryPress,
    /// Primary activation at screen coordinates, by mouse or keyboard.
    Select([i32; 2]),
    /// Secondary activation: show the menu at these screen coordinates.
    Menu([i32; 2]),
    /// Explorer restarted and the icon was added again, or refused. Default processing follows.
    ReAdded(Result<(), WindowError>),
}

/// The owner window's tray icon. Only the window's thread touches it; the owner calls
/// [`forget`](Self::forget) before the window goes, and the drop is a backstop.
pub struct TrayIcon {
    data: NOTIFYICONDATAW,
    tip: Cell<[u16; 128]>,
    /// Explorer broadcasts this after it restarts, when every tray icon must be added again.
    taskbar_created: u32,
    /// Set from a successful `add` until `forget`.
    added: Cell<bool>,
    registration: Cell<u64>,
    menu_open: Cell<bool>,
    notify: Notify,
}

impl TrayIcon {
    /// Adds the icon to `hwnd` with `tooltip`, cut to what Windows shows, and opts into
    /// version 4 callbacks, which report keyboard use too.
    ///
    /// # Errors
    /// Fails when the shell refuses the icon or its version; a refused version removes the icon.
    pub fn add(hwnd: HWND, icon: HICON, tooltip: &str) -> Result<Self, WindowError> {
        Self::add_with(hwnd, icon, tooltip, shell_notify)
    }

    /// The icon on `hwnd` with `notify` answering for the notification area, for the shells'
    /// tests: no icon shows.
    ///
    /// # Errors
    /// Fails when `notify` refuses the icon or its version.
    #[cfg(any(test, feature = "test-support"))]
    pub fn add_for_test(
        hwnd: HWND,
        notify: fn(NOTIFY_ICON_MESSAGE, &NOTIFYICONDATAW) -> bool,
    ) -> Result<Self, WindowError> {
        Self::add_with(hwnd, HICON::default(), "", notify)
    }

    fn add_with(
        hwnd: HWND,
        icon: HICON,
        tooltip: &str,
        notify: Notify,
    ) -> Result<Self, WindowError> {
        let mut data = NOTIFYICONDATAW {
            cbSize: struct_size::<NOTIFYICONDATAW>(),
            hWnd: hwnd,
            uID: TRAY_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: TRAY_MESSAGE,
            hIcon: icon,
            ..Default::default()
        };
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        // SAFETY: plain call with a NUL-terminated literal; 0 only means no re-add.
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let tray = Self {
            data,
            tip: Cell::new(tip(tooltip)),
            taskbar_created,
            added: Cell::new(false),
            registration: Cell::new(0),
            menu_open: Cell::new(false),
            notify,
        };
        tray.register()?;
        tray.added.set(true);
        Ok(tray)
    }

    /// Decodes the icon's callback, re-adds it on Explorer's restart and forgets it on
    /// `WM_NCDESTROY` while the handle still names the window.
    pub fn on_message(&self, message: u32, wparam: WPARAM, lparam: LPARAM) -> TrayMessage {
        self.on_message_with_icon_rect(message, wparam, lparam, || self.icon_rect())
    }

    fn on_message_with_icon_rect(
        &self,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        icon_rect: impl FnOnce() -> Option<RECT>,
    ) -> TrayMessage {
        match route(message, lparam, self.taskbar_created) {
            Route::NotTray => TrayMessage::NotTray,
            Route::Destroyed => {
                self.forget();
                TrayMessage::Seen
            }
            Route::ReAdd if self.added.get() => {
                self.registration
                    .set(self.registration.get().wrapping_add(1));
                TrayMessage::ReAdded(self.register())
            }
            Route::SecondaryPress if self.added.get() => TrayMessage::SecondaryPress,
            Route::Select if self.added.get() => TrayMessage::Select(signed_words(wparam.0)),
            Route::Menu if self.added.get() => icon_rect().map_or(TrayMessage::Seen, |rect| {
                TrayMessage::Menu([rect.left, rect.bottom])
            }),
            Route::Seen | Route::ReAdd | Route::Select | Route::Menu | Route::SecondaryPress => {
                TrayMessage::Seen
            }
        }
    }

    /// Shows the menu at `point`. Its nested loop can set the window's destruction witness.
    ///
    /// # Errors
    /// Fails when Windows refuses to create or populate the menu.
    pub fn menu(
        &self,
        labels: &TrayMenu<'_>,
        point: [i32; 2],
        destroyed: &Cell<bool>,
    ) -> Result<Option<TrayPick>, WindowError> {
        self.with_popup(destroyed, |target, from, live| {
            pick(target, labels, point, from, self.data.hWnd, live, || true)
        })
    }

    fn with_popup(
        &self,
        destroyed: &Cell<bool>,
        show: impl FnOnce(MenuTarget, HWND, &dyn Fn() -> bool) -> windows::core::Result<MenuExit>,
    ) -> Result<Option<TrayPick>, WindowError> {
        self.with_menu(destroyed, |registered| {
            let from = focus::foreground();
            let previous = focus::remember(from);
            let owner = MenuWindow::new()?;
            owner.show()?;
            let target = MenuTarget::Popup(owner.hwnd());
            let live = || registered() && owner.live();
            let answer = show(target, from, &live);
            if owner.live() && target.borrowed(focus::foreground()) {
                if live() && matches!(answer, Ok(MenuExit::Tracked(None))) {
                    (self.notify)(NIM_SETFOCUS, &self.data);
                }
                if let Some(previous) = previous {
                    focus::restore_visible(owner.hwnd(), previous);
                }
            }
            answer.map(MenuExit::selection)
        })
    }

    /// Shows the requested menu on the live panel instead of borrowing foreground for a popup.
    /// The panel keeps focus on Escape; dismissal never restores over a newly selected app.
    /// `from` is the foreground the caller admitted and `destroyed` tracks this panel's lifetime.
    /// Rechecks `admitted` before taking foreground, and discards a pick from a retired icon.
    ///
    /// # Errors
    /// Fails when Windows refuses to create or populate the menu.
    pub fn panel_menu(
        &self,
        labels: &TrayMenu<'_>,
        point: [i32; 2],
        panel: HWND,
        from: HWND,
        destroyed: &Cell<bool>,
        admitted: impl FnOnce() -> bool,
    ) -> Result<Option<TrayPick>, WindowError> {
        self.with_menu(destroyed, |live| {
            pick(
                MenuTarget::Panel(panel),
                labels,
                point,
                from,
                panel,
                live,
                admitted,
            )
            .map(MenuExit::selection)
        })
    }

    fn with_menu(
        &self,
        destroyed: &Cell<bool>,
        show: impl FnOnce(&dyn Fn() -> bool) -> windows::core::Result<Option<TrayPick>>,
    ) -> Result<Option<TrayPick>, WindowError> {
        if !self.added.get() || destroyed.get() || self.menu_open.replace(true) {
            return Ok(None);
        }
        let _turn = MenuTurn(&self.menu_open);
        let registration = self.registration.get();
        let live = || self.registered(registration) && !destroyed.get();
        Ok(show(&live)?.filter(|_| live()))
    }

    fn registered(&self, registration: u64) -> bool {
        self.added.get() && self.registration.get() == registration
    }

    /// Whether the secondary mouse button is physically held over this registered icon.
    pub fn secondary_held(&self) -> bool {
        if !self.added.get() {
            return false;
        }
        // SAFETY: reads only the system's swapped-button setting.
        let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
        let key = if swapped { VK_LBUTTON } else { VK_RBUTTON };
        // SAFETY: a read of this one physical mouse button; no input is sent.
        if unsafe { GetAsyncKeyState(i32::from(key.0)) } >= 0 {
            return false;
        }
        let Some(rect) = self.icon_rect() else {
            return false;
        };
        let mut at = POINT::default();
        // SAFETY: at is writable for the duration of the call.
        unsafe { GetCursorPos(&raw mut at) }.is_ok()
            && (rect.left..rect.right).contains(&at.x)
            && (rect.top..rect.bottom).contains(&at.y)
    }

    fn icon_rect(&self) -> Option<RECT> {
        let id = NOTIFYICONIDENTIFIER {
            cbSize: struct_size::<NOTIFYICONIDENTIFIER>(),
            hWnd: self.data.hWnd,
            uID: self.data.uID,
            ..Default::default()
        };
        // SAFETY: id contains the registered icon's owner and number and lives for this call.
        unsafe { Shell_NotifyIconGetRect(&raw const id) }.ok()
    }

    /// Removes the icon once; from then on the icon is inert, and neither a re-add nor the drop
    /// touches the handle again.
    pub fn forget(&self) {
        if self.added.replace(false) && !(self.notify)(NIM_DELETE, &self.data) {
            tracing::debug!("the tray icon was already gone");
        }
    }

    /// Update the text on the installed icon and on its next Explorer re-add.
    ///
    /// # Errors
    /// Returns an error if the icon is gone or Explorer refused the update.
    pub fn set_tooltip(&self, text: &str) -> Result<(), WindowError> {
        let mut data = self.data;
        data.szTip = tip(text);
        self.tip.set(data.szTip);
        data.uFlags = NIF_TIP | NIF_SHOWTIP;
        if self.added.get() && (self.notify)(NIM_MODIFY, &data) {
            Ok(())
        } else {
            Err(WindowError::Tray)
        }
    }

    fn register(&self) -> Result<(), WindowError> {
        let data = NOTIFYICONDATAW {
            szTip: self.tip.get(),
            ..self.data
        };
        if !(self.notify)(NIM_ADD, &data) {
            return Err(WindowError::Tray);
        }
        if !(self.notify)(NIM_SETVERSION, &self.data) {
            if !(self.notify)(NIM_DELETE, &self.data) {
                tracing::warn!("can't remove the partially initialized tray icon");
            }
            return Err(WindowError::Tray);
        }
        Ok(())
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.forget();
    }
}

/// The window and whether the icon is still added; the tooltip is the owner's text.
impl fmt::Debug for TrayIcon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrayIcon")
            .field("hwnd", &self.data.hWnd)
            .field("added", &self.added.get())
            .finish_non_exhaustive()
    }
}

fn tip(text: &str) -> [u16; 128] {
    let mut tip = [0; 128];
    for (slot, unit) in tip[..127].iter_mut().zip(text.encode_utf16()) {
        *slot = unit;
    }
    tip
}

fn shell_notify(message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> bool {
    // SAFETY: `data` is valid for the call and names this process's own icon.
    unsafe { Shell_NotifyIconW(message, data) }.as_bool()
}

/// Which of the tray's jobs a message is.
#[derive(Debug, PartialEq, Eq)]
enum Route {
    NotTray,
    Seen,
    SecondaryPress,
    Select,
    Menu,
    ReAdd,
    Destroyed,
}

fn route(message: u32, lparam: LPARAM, taskbar_created: u32) -> Route {
    let event = u32::try_from(lparam.0 & 0xFFFF).unwrap_or(0);
    match message {
        TRAY_MESSAGE
            if (lparam.0 >> 16) & 0xFFFF != isize::try_from(TRAY_ID).expect("icon ID fits") =>
        {
            Route::Seen
        }
        TRAY_MESSAGE if event == WM_RBUTTONDOWN => Route::SecondaryPress,
        TRAY_MESSAGE if [NIN_SELECT, NIN_SELECT | NINF_KEY].contains(&event) => Route::Select,
        TRAY_MESSAGE if event == WM_CONTEXTMENU => Route::Menu,
        TRAY_MESSAGE => Route::Seen,
        WM_NCDESTROY => Route::Destroyed,
        _ if message == taskbar_created && message != 0 => Route::ReAdd,
        _ => Route::NotTray,
    }
}

/// The signed low and high words Win32 packs into one parameter.
pub fn signed_words(value: usize) -> [i32; 2] {
    let word = |shift: u32| {
        u16::try_from((value >> shift) & 0xFFFF)
            .unwrap_or(0)
            .cast_signed()
    };
    [i32::from(word(0)), i32::from(word(16))]
}

/// Owns a popup menu and destroys it, with any submenu attached to it.
#[derive(Debug)]
struct Menu(HMENU);

impl Menu {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: plain call; the guard owns the result.
        Ok(Self(unsafe { CreatePopupMenu() }?))
    }

    fn append(&self, flags: MENU_ITEM_FLAGS, id: usize, label: &str) -> windows::core::Result<()> {
        // SAFETY: the menu is live and the label outlives the call.
        unsafe { AppendMenuW(self.0, flags, id, &HSTRING::from(label)) }
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: the menu is live and owned only by this guard.
        if let Err(error) = unsafe { DestroyMenu(self.0) } {
            tracing::debug!(code = %os_code(&error), "can't destroy a menu");
        }
    }
}

struct MenuTurn<'a>(&'a Cell<bool>);

impl Drop for MenuTurn<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

enum MenuExit {
    Refused,
    Tracked(Option<TrayPick>),
}

impl MenuExit {
    fn selection(self) -> Option<TrayPick> {
        match self {
            Self::Refused => None,
            Self::Tracked(pick) => pick,
        }
    }
}

#[derive(Clone, Copy)]
enum MenuTarget {
    Panel(HWND),
    Popup(HWND),
}

impl MenuTarget {
    fn hwnd(self) -> HWND {
        match self {
            Self::Panel(window) | Self::Popup(window) => window,
        }
    }

    fn borrowed(self, current: HWND) -> bool {
        matches!(self, Self::Popup(window) if current == window)
    }
}

fn pick(
    target: MenuTarget,
    labels: &TrayMenu<'_>,
    [x, y]: [i32; 2],
    from: HWND,
    nudge: HWND,
    live: impl Fn() -> bool,
    admitted: impl FnOnce() -> bool,
) -> windows::core::Result<MenuExit> {
    let menu = Menu::new()?;
    let positions = Menu::new()?;
    for (index, label) in labels.positions.iter().enumerate() {
        positions.append(MF_STRING, index + 1, label)?;
    }
    if let Some(selected) = checked(labels.position) {
        // SAFETY: the submenu owns command IDs 1 through 9, and flag 0 selects by command ID.
        unsafe { CheckMenuRadioItem(positions.0, 1, 9, selected, 0) }?;
    }
    if labels.retry_enabled {
        menu.append(MF_STRING, RETRY_COMMAND, labels.retry)?;
    }
    if let Some(open) = labels.open {
        menu.append(MF_STRING, OPEN_COMMAND, open)?;
    }
    if let Some(settings) = labels.settings {
        menu.append(MF_STRING, SETTINGS_COMMAND, settings)?;
    }
    menu.append(
        MF_POPUP,
        positions.0.0.expose_provenance(),
        labels.position_menu,
    )?;
    // The parent menu destroys the submenu from here on.
    std::mem::forget(positions);
    menu.append(MF_SEPARATOR, 0, "")?;
    if !labels.retry_enabled {
        menu.append(retry_flags(labels), RETRY_COMMAND, labels.retry)?;
    }
    menu.append(MF_STRING, QUIT_COMMAND, labels.quit)?;

    let hwnd = target.hwnd();
    if !menu_foreground(hwnd, from, &live, admitted, focus::foreground, |window| {
        // SAFETY: the caller supplies this thread's live menu target.
        unsafe { SetForegroundWindow(window) }.as_bool()
    }) {
        return Ok(MenuExit::Refused);
    }
    let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
    // SAFETY: the menu and `hwnd` are live; it returns the picked command, 0 for none.
    let command = unsafe { TrackPopupMenuEx(menu.0, flags.0, x, y, hwnd, None) }.0;
    let pick = picked(labels, usize::try_from(command).unwrap_or(0));
    if !live() {
        return Ok(MenuExit::Refused);
    }
    // Lets the menu close cleanly on the next click, as Win32 tray menus need.
    // SAFETY: `nudge` is a live window of this thread; WM_NULL does nothing.
    if let Err(error) = unsafe { PostMessageW(Some(nudge), WM_NULL, WPARAM(0), LPARAM(0)) } {
        tracing::debug!(code = %os_code(&error), "can't nudge the tray menu closed");
    }
    Ok(MenuExit::Tracked(pick))
}

fn menu_foreground(
    owner: HWND,
    from: HWND,
    live: impl Fn() -> bool,
    admitted: impl FnOnce() -> bool,
    foreground: impl Fn() -> HWND,
    activate: impl FnOnce(HWND) -> bool,
) -> bool {
    live()
        && foreground() == from
        && admitted()
        && (from == owner || activate(owner))
        && live()
        && foreground() == owner
}

/// The command a menu returned, as a pick; a Retry while it's disabled picks nothing.
fn picked(menu: &TrayMenu<'_>, command: usize) -> Option<TrayPick> {
    match command {
        OPEN_COMMAND if menu.open.is_some() => Some(TrayPick::Open),
        SETTINGS_COMMAND if menu.settings.is_some() => Some(TrayPick::Settings),
        position @ 1..=9 => Some(TrayPick::Position(position - 1)),
        RETRY_COMMAND if menu.retry_enabled => Some(TrayPick::Retry),
        QUIT_COMMAND => Some(TrayPick::Quit),
        _ => None,
    }
}

/// The command to check for `position`, if it's one of the nine.
fn checked(position: usize) -> Option<u32> {
    u32::try_from(position)
        .ok()
        .filter(|&position| position < 9)
        .map(|position| position + 1)
}

fn retry_flags(menu: &TrayMenu<'_>) -> MENU_ITEM_FLAGS {
    if menu.retry_enabled {
        MF_STRING
    } else {
        MF_STRING | MF_GRAYED
    }
}

#[cfg(test)]
#[path = "tray_tests.rs"]
mod tests;
