//! Delete everything in the pump: shell-core's `Runs` keeps the erase's status, this decides the
//! app window's page from it, and one switch keeps a confirmation from ever going out.

use std::time::Instant;

use kumochi_shell_core::key_paste::KeyPaste;
use kumochi_shell_core::link::LinkEvent;
use kumochi_shell_core::presence::wanted::{Event as SurfaceEvent, PanelReport, PeekEvent};
use kumochi_shell_core::runs::EraseStatus;
use kumochi_shell_core::settings::Field;

use super::{Act, Next, Offer, Owed, Shell};
use crate::platform::erase::{Page, Press, Screen};

/// Delete everything stays off until the native complete-erase run passes (OSC-917): while this
/// is false no build sends a confirmation, though the row and its dialog show. Activation changes
/// this and `erase_is_off_in_the_shipped_shell` together, on purpose.
pub(super) const OFFERED: bool = false;

/// Whether this shell takes a confirmation at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Consent {
    Off,
    On,
}

impl Consent {
    pub(super) const SHIPPED: Self = if OFFERED { Self::On } else { Self::Off };
}

impl Shell {
    /// Tells `Runs` what the link said of the erase, ahead of the event's own handling. A new
    /// connection, or none, ends the opening a confirmation was made under.
    pub(super) fn erase_heard(&mut self, event: &LinkEvent) {
        match event {
            LinkEvent::Connected(session) => {
                self.opening = None;
                self.runs.connected(session.generation());
            }
            LinkEvent::State(_) => {
                self.opening = None;
                self.runs.disconnected();
            }
            &LinkEvent::ProfileErase {
                generation,
                request,
                state,
                maintenance,
            } => {
                // `Runs` keeps what the answer changed; the page reads it from there.
                let _status_kept =
                    self.runs
                        .profile_erased(generation, request, state, maintenance);
            }
            _ => {}
        }
    }

    /// An accepted ordinary settings snapshot from `generation` opens the profile, and a shown
    /// Settings a new opening.
    pub(super) fn profile_opened(&mut self, generation: u64) {
        if self.prefs.view_generation() == Some(generation) {
            self.runs.profile_opened(generation);
            if self.page == Page::Settings && self.opening.is_none() {
                self.issue_opening();
            }
        }
    }

    /// A fresh opening: a confirmation made under an older one sends nothing.
    fn issue_opening(&mut self) {
        self.openings += 1;
        self.opening = Some(self.openings);
    }

    pub(super) fn erase_status(&self) -> EraseStatus {
        self.runs.erase_status(&KeyPaste::default())
    }

    /// While an erase is asked or owed, nothing else of the profile answers: no typing panel,
    /// shortcut, hold or dock move.
    pub(super) fn inert(&self) -> bool {
        matches!(
            self.erase_status(),
            EraseStatus::Requesting | EraseStatus::Maintenance(_)
        )
    }

    /// The link failed while the maintenance page shows: the page offers its Retry, and the shell
    /// waits for the user as it does for the tray's.
    pub(super) fn offer_on_page(&mut self) -> bool {
        if self.page != Page::Maintenance {
            return false;
        }
        self.offers += 1;
        self.offer = Offer::Shown(self.offers);
        self.owed.push(Owed::Act(Act::Waiting));
        true
    }

    /// Tray Settings… opens Settings, unless an erase holds the window.
    pub(super) fn open_settings(&mut self) {
        if !self.quit && self.page == Page::Hidden && !self.inert() {
            self.show(Page::Settings);
            self.issue_opening();
        }
    }

    /// A page shown after `Hidden` is a new app window.
    fn show(&mut self, page: Page) {
        if self.page == Page::Hidden && page != Page::Hidden {
            self.window += 1;
        }
        self.page = page;
    }

    pub(super) fn erase_pressed(&mut self, press: Press, now: Instant) {
        if self.quit {
            return;
        }
        let Self {
            runs,
            link,
            session,
            ..
        } = self;
        let send = |message| {
            session
                .as_ref()
                .is_some_and(|s| link.send_control(s, message))
        };
        match press {
            Press::Close { window } if window == self.window => {
                if self.page == Page::Settings {
                    self.page = Page::Hidden;
                    self.opening = None;
                }
            }
            // One send per opening, and only one this build may make; the next consent needs a
            // new opening.
            Press::Confirm {
                opening,
                remove_models,
            } => {
                if self.consent == Consent::On && self.opening == Some(opening) {
                    // A refusal is the status the row reads next, never a log line.
                    let _refused = runs.confirm_erase(remove_models, &KeyPaste::default(), send);
                    self.issue_opening();
                    // The profile is the erase's now: a typing panel shown or asked is refused, and
                    // a hovered peek is left.
                    if self.inert() {
                        if let Some(panel) = self.panel() {
                            self.surface(
                                SurfaceEvent::Panel(panel.opening, PanelReport::Refused),
                                now,
                            );
                        }
                        self.surface(SurfaceEvent::Peek(PeekEvent::HoverLeft), now);
                    }
                }
            }
            Press::TryAgain { offer } => {
                let _refused = runs.try_again(offer, send);
            }
            // Nothing shows the page, so nothing could ever answer it: the shell ends on the
            // bounded quit, and the erase stays owed for the next shell.
            Press::Unshown { window } if window == self.window => match self.page {
                Page::Maintenance => {
                    if let Some(act) = self.ask_quit() {
                        self.owed.push(Owed::Act(act));
                    }
                }
                Page::Settings => {
                    self.page = Page::Hidden;
                    self.opening = None;
                }
                Page::Hidden => {}
            },
            // About an app window the page has since left.
            Press::Close { .. } | Press::Unshown { .. } => {}
        }
    }

    /// The page the erase status asks for, and the screen handed to the root when it changed.
    pub(super) fn erase_screen(&mut self) {
        if self.quit {
            return;
        }
        let status = self.erase_status();
        self.show(match status {
            EraseStatus::Maintenance(_) => Page::Maintenance,
            _ if self.page == Page::Maintenance => Page::Hidden,
            _ => self.page,
        });
        // A closed window needs nothing until it opens.
        if self.page == Page::Hidden && self.screen.page == Page::Hidden {
            return;
        }
        let retry = match self.offer {
            Offer::Shown(id) if self.page == Page::Maintenance => Some(id),
            _ => None,
        };
        let assistant = self.prefs.value(Field::Assistant);
        let old = &self.screen;
        if old.page == self.page
            && old.status == status
            && old.link == self.linked
            && old.retry == retry
            && old.opening == self.opening
            && old.window == self.window
            && old.assistant == assistant
        {
            return;
        }
        let screen = Screen {
            page: self.page,
            status,
            link: self.linked,
            retry,
            offered: self.consent == Consent::On,
            opening: self.opening,
            window: self.window,
            assistant: assistant.to_owned(),
        };
        self.screen = screen.clone();
        self.owed.push(Owed::Next(Next::Screen(screen)));
    }
}
