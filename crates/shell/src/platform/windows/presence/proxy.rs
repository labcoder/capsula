use std::cell::{Cell, OnceCell};
use std::rc::Rc;

use async_channel::Sender;
use kumochi_shell_core::platform::keys::dispatch::{self as keyboard, EscapeHotkey};
#[cfg(test)]
use kumochi_shell_core::platform::presence::HitMask;
#[cfg(test)]
pub(super) use kumochi_shell_core::platform::presence::proxy_proc;
use kumochi_shell_core::platform::presence::{
    CleanupFailure, Messages, Proxy, TrayIcon, TrayMenu, TrayMessage, TrayPick,
};
use kumochi_shell_core::platform::screen_watch;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::{
    IDI_APPLICATION, LoadIconW, WM_CLOSE, WM_DISPLAYCHANGE, WM_LBUTTONDOWN, WM_MOUSEMOVE,
};

use super::super::keys::Keys;
#[cfg(any(test, feature = "gate-recorder"))]
use super::super::observer;
use super::super::observer::ProxyHandle;
use super::super::taskbar;
use super::capture::Affinity;
use super::window::Hover;
use super::{PresenceError, PresenceEvent, PresenceLabels, performance_counter, send};
#[cfg(any(test, feature = "gate-recorder"))]
use crate::platform::Observe;
use crate::platform::{Deliver, MaskUpdate};

/// What the proxy's window procedure reads. Only the UI thread touches it.
struct ProxyState {
    labels: PresenceLabels,
    keys: Keys,
    hover: Hover,
    /// Set once the icon is added, straight after the proxy's window exists.
    tray: OnceCell<TrayIcon>,
    position: Cell<usize>,
    retry_enabled: Cell<bool>,
    /// Set only by `--gate-observer`.
    #[cfg(any(test, feature = "gate-recorder"))]
    observe: OnceCell<Observe>,
}

impl ProxyState {
    fn menu(&self) -> TrayMenu<'_> {
        TrayMenu {
            open: None,
            settings: None,
            position_menu: &self.labels.position_menu,
            positions: &self.labels.positions,
            retry: &self.labels.retry,
            quit: &self.labels.quit,
            position: self.position.get(),
            retry_enabled: self.retry_enabled.get(),
        }
    }
}

/// The tray icon and the dock's hit-test proxy: an invisible, non-activating per-pixel-alpha
/// window that takes the pointer only over the presence's hit band, so the dock window itself
/// can stay click-through. Owned by the UI thread that created it; dropping it removes both.
#[derive(Debug)]
pub(crate) struct PresenceNative {
    /// Declared first, so the proxy's window is destroyed before the taskbar button's.
    proxy: Proxy,
    taskbar: taskbar::TaskbarButton,
    /// Raw Input and its lifecycle notifications are registered.
    keyboard: bool,
    state: *const ProxyState,
}

impl PresenceNative {
    pub(crate) fn set_taskbar_button(
        &mut self,
        choice: crate::settings::TaskbarChoice,
    ) -> Result<(), taskbar::TaskbarError> {
        self.taskbar.set(choice)
    }

    /// Adds the tray icon and creates the proxy, hidden until the first `show`, with a mask
    /// for proxies up to `mask_size` physical pixels.
    ///
    /// # Errors
    /// Fails when Windows refuses the mask, the window class, the window or the tray icon.
    pub(crate) fn new(
        labels: PresenceLabels,
        events: Sender<PresenceEvent>,
        mask_size: [i32; 2],
    ) -> Result<Self, PresenceError> {
        // SAFETY: loads a shared system icon, which is never destroyed.
        let icon = unsafe { LoadIconW(None, IDI_APPLICATION) }?;
        let state = Rc::new(ProxyState {
            labels,
            keys: Keys::default(),
            hover: Hover::new(events.clone()),
            tray: OnceCell::new(),
            position: Cell::new(1),
            retry_enabled: Cell::new(false),
            #[cfg(any(test, feature = "gate-recorder"))]
            observe: OnceCell::new(),
        });
        let proxy = Proxy::new(
            mask_size,
            Rc::clone(&state.hover.destroyed),
            messages(Rc::clone(&state)),
            CleanupFailure::log,
        )?;
        // Every field Drop cleans up starts empty, so a failure below undoes only what was done.
        let native = Self {
            proxy,
            taskbar: taskbar::TaskbarButton::new(events),
            keyboard: false,
            state: Rc::into_raw(state),
        };
        let tray = TrayIcon::add(native.proxy.hwnd(), icon, &native.state().labels.tooltip)?;
        native.state().tray.get_or_init(|| tray);
        Ok(native)
    }

    /// Gives the proxy its owned pixels, where `spans` names a screen row's owned columns as up
    /// to [`ROW_SPANS`](crate::presence::line::machine::ROW_SPANS) `[left, right)` spans, and
    /// moves it to `window` when that changed.
    ///
    /// # Errors
    /// Fails when `window` outgrows the mask or Windows refuses the update.
    pub(crate) fn reshape(
        &mut self,
        window: [i32; 4],
        spans: impl Fn(i32) -> crate::platform::RowSpans,
    ) -> Result<MaskUpdate, PresenceError> {
        Ok(self.proxy.reshape(window, spans)?)
    }

    /// Shows the proxy topmost and checks `position` in the tray menu. Call after `reshape`.
    ///
    /// # Errors
    /// Fails when Windows refuses the change.
    pub(crate) fn show(&mut self, position: usize) -> Result<(), PresenceError> {
        self.proxy.show()?;
        self.state().position.set(position);
        Ok(())
    }

    pub(crate) fn input_proxy(&self) -> ProxyHandle {
        ProxyHandle(self.proxy.hwnd())
    }

    /// Hides the proxy, so it takes no pointer input; Raw Input and the tray keep working.
    ///
    /// # Errors
    /// Fails when Windows refuses the change.
    pub(crate) fn hide(&mut self) -> Result<(), PresenceError> {
        Ok(self.proxy.hide()?)
    }

    /// Sends every left Ctrl, left Alt and other key, from any app, to `deliver` on this
    /// thread, and arms the one-shot deadline it returns. Call once, before the brain connects.
    ///
    /// # Errors
    /// Fails when called twice or Windows refuses Raw Input or a reset watcher.
    pub(crate) fn arm_keyboard(&mut self, deliver: Deliver) -> Result<(), PresenceError> {
        keyboard::arm(self.proxy.hwnd(), &self.state().keys, deliver)?;
        self.keyboard = true;
        Ok(())
    }

    /// Holds Esc system-wide until the returned value drops.
    ///
    /// # Errors
    /// Fails when another app, or this one, already holds Esc.
    pub(crate) fn register_escape(&self) -> Result<EscapeHotkey, PresenceError> {
        #[cfg(test)]
        if self.proxy.hwnd().is_invalid() {
            return Err(PresenceError::NotWin32);
        }
        Ok(EscapeHotkey::register(
            self.proxy.hwnd(),
            &self.state().keys,
        )?)
    }

    /// Holds Esc with Ctrl and Alt down system-wide until the returned value drops.
    ///
    /// # Errors
    /// Fails when another app, or this one, already holds that chord.
    pub(crate) fn register_talk_escape(&self) -> Result<EscapeHotkey, PresenceError> {
        Ok(EscapeHotkey::register_with_talk_keys(
            self.proxy.hwnd(),
            &self.state().keys,
        )?)
    }

    pub(crate) fn escape_trusted(&self) -> bool {
        self.state().keys.escape_trusted()
    }

    /// Keeps the proxy, which shows over the dock, out of capture like the GPUI surfaces.
    ///
    /// # Errors
    /// Fails when Windows refuses the affinity.
    pub(crate) fn affinity(&self) -> Result<Affinity, PresenceError> {
        Ok(Affinity::snapshot(
            self.proxy.hwnd(),
            Rc::clone(&self.state().hover.destroyed),
        )?)
    }

    pub(crate) fn exclude(&self, prior: &Affinity) -> Result<(), PresenceError> {
        Ok(prior.exclude(self.proxy.hwnd(), &self.state().hover.destroyed)?)
    }

    pub(crate) fn restore_affinity(&self, prior: &Affinity) -> Result<(), PresenceError> {
        Ok(prior.restore(self.proxy.hwnd(), &self.state().hover.destroyed)?)
    }

    /// `--gate-observer` only: stamps frame completions, harness repaint requests and tagged
    /// clicks on the proxy and hands them to `observe`. Returns where frame ids go.
    #[cfg(any(test, feature = "gate-recorder"))]
    pub(crate) fn observe(&self, observe: Observe) -> ProxyHandle {
        if self.state().observe.set(observe).is_err() {
            tracing::warn!("the proxy is already observed");
        }
        ProxyHandle(self.proxy.hwnd())
    }

    pub(crate) fn enable_retry(&self) {
        self.state().retry_enabled.set(true);
    }

    pub(crate) fn disable_retry(&self) {
        self.state().retry_enabled.set(false);
    }

    fn state(&self) -> &ProxyState {
        // SAFETY: this owner retains the original Rc strong reference until Drop.
        unsafe { &*self.state }
    }
}

#[cfg(test)]
impl PresenceNative {
    pub(crate) fn refuse_talk_escape_for_test(&self) {
        self.state().keys.refuse_talk_escape.set(true);
    }

    /// The owner's state with no window, tray icon, keyboard hook, hotkey or taskbar button:
    /// optionally a 1x1 memory DC for the mask. Nothing that needs the proxy window may be
    /// called on it.
    ///
    /// # Errors
    /// Fails when Windows refuses the mask's memory DC.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "one fixture choice controls whether to allocate a native mask"
    )]
    pub(crate) fn detached(
        labels: PresenceLabels,
        events: Sender<PresenceEvent>,
        with_mask: bool,
    ) -> Result<Self, PresenceError> {
        let mask = with_mask.then(|| HitMask::new([1, 1])).transpose()?;
        let state = Rc::new(ProxyState {
            labels,
            keys: Keys::default(),
            hover: Hover::new(events.clone()),
            tray: OnceCell::new(),
            position: Cell::new(1),
            retry_enabled: Cell::new(false),
            #[cfg(any(test, feature = "gate-recorder"))]
            observe: OnceCell::new(),
        });
        Ok(Self {
            proxy: Proxy::detached(
                mask,
                Rc::clone(&state.hover.destroyed),
                messages(Rc::clone(&state)),
            ),
            taskbar: taskbar::TaskbarButton::new(events),
            keyboard: false,
            state: Rc::into_raw(state),
        })
    }
}

impl Drop for PresenceNative {
    fn drop(&mut self) {
        if self.keyboard {
            keyboard::disarm(self.proxy.hwnd(), &self.state().keys);
        }
        if let Some(tray) = self.state().tray.get() {
            tray.forget();
        }
        // Fields drop after this body, `proxy` first, and its callback keeps the state until the
        // proxy's window is gone.
        // SAFETY: consumes this owner's original Rc::into_raw reference; the callback holds its own.
        drop(unsafe { Rc::from_raw(self.state) });
    }
}

/// Answers the proxy's messages that are the GPUI shell's: the keys, the observer, Esc, presses,
/// close, the tray, the pointer and display changes.
fn messages(state: Rc<ProxyState>) -> Messages {
    let answer = move |hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM| {
        let click_qpc = (cfg!(any(test, feature = "gate-recorder")) && message == WM_LBUTTONDOWN)
            .then(performance_counter);
        if state.keys.on_message(hwnd, message, wparam, lparam) {
            return Some(LRESULT(0));
        }
        #[cfg(any(test, feature = "gate-recorder"))]
        if observer::on_message(state.observe.get(), message, wparam, click_qpc) {
            return Some(LRESULT(0));
        }
        if state.keys.plain_escape(message, wparam) {
            send(&state.hover.events, PresenceEvent::Escape);
            return Some(LRESULT(0));
        }
        if let Some(tray) = state.tray.get() {
            match tray.on_message(message, wparam, lparam) {
                TrayMessage::NotTray => {}
                TrayMessage::Seen | TrayMessage::SecondaryPress => return None,
                TrayMessage::Select(point) | TrayMessage::Menu(point) => {
                    match tray.menu(&state.menu(), point, &state.hover.destroyed) {
                        Ok(Some(TrayPick::Position(index))) => {
                            send(&state.hover.events, PresenceEvent::Position(index));
                        }
                        Ok(Some(TrayPick::Retry)) => {
                            send(&state.hover.events, PresenceEvent::Retry);
                        }
                        Ok(Some(TrayPick::Quit)) => send(&state.hover.events, PresenceEvent::Quit),
                        Ok(None | Some(TrayPick::Open | TrayPick::Settings)) => {}
                        Err(error) => tracing::warn!(?error, "the tray menu failed"),
                    }
                    return Some(LRESULT(0));
                }
                TrayMessage::ReAdded(result) => {
                    if let Err(error) = result {
                        tracing::warn!(?error, "can't add the tray icon back");
                    }
                    return None;
                }
            }
        }
        match message {
            WM_LBUTTONDOWN => {
                let qpc = click_qpc.unwrap_or(0);
                send(&state.hover.events, PresenceEvent::DockPressed { qpc });
                return Some(LRESULT(0));
            }
            WM_CLOSE => {
                send(&state.hover.events, PresenceEvent::Quit);
                return Some(LRESULT(0));
            }
            WM_MOUSEMOVE | WM_MOUSELEAVE => {
                state.hover.on_pointer(hwnd, message);
            }
            WM_DISPLAYCHANGE => screen_watch::changed(),
            _ => {}
        }
        None
    };
    Box::new(answer)
}
