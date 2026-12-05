//! Delete everything in the pump: shell-core's `Runs` keeps the erase's status, this decides the
//! app window's page from it, and one switch keeps a confirmation from ever going out.

use kumochi_shell_core::key_paste::KeyPaste;
use kumochi_shell_core::link::LinkEvent;
use kumochi_shell_core::runs::EraseStatus;
use kumochi_shell_core::settings::Field;

use super::{Act, Next, Offer, Owed, Shell};
use crate::platform::erase::{Page, Press, Screen};

/// Delete everything stays off until the native complete-erase run passes (OSC-917): while this
/// is false no build sends a confirmation, though the row and its dialog show. Activation changes
/// this and `erase_is_off_in_the_shipped_shell` together, on purpose.
pub(super) const OFFERED: bool = false;

/// Whether this shell takes a confirmation, and the newest opening it took one for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Consent {
    Dormant,
    Open(u64),
}

impl Consent {
    pub(super) const SHIPPED: Self = if OFFERED {
        Self::Open(0)
    } else {
        Self::Dormant
    };
}

impl Shell {
    /// Tells `Runs` what the link said of the erase, ahead of the event's own handling.
    pub(super) fn erase_heard(&mut self, event: &LinkEvent) {
        match event {
            LinkEvent::Connected(session) => self.runs.connected(session.generation()),
            LinkEvent::State(_) => self.runs.disconnected(),
            &LinkEvent::ProfileErase {
                generation,
                request,
                state,
                maintenance,
            } => drop(
                self.runs
                    .profile_erased(generation, request, state, maintenance),
            ),
            _ => {}
        }
    }

    /// An accepted ordinary settings snapshot from `generation` opens the profile.
    pub(super) fn profile_opened(&mut self, generation: u64) {
        if self.prefs.view_generation() == Some(generation) {
            self.runs.profile_opened(generation);
        }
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
            self.page = Page::Settings;
        }
    }

    pub(super) fn erase_pressed(&mut self, press: Press) {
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
            Press::Close => {
                if self.page == Page::Settings {
                    self.page = Page::Hidden;
                }
            }
            // One send per opening, and only one this build may make.
            Press::Confirm {
                opening,
                remove_models,
            } => {
                if let Consent::Open(taken) = &mut self.consent
                    && opening > *taken
                {
                    *taken = opening;
                    // A refusal is the status the row reads next, never a log line.
                    let _refused = runs.confirm_erase(remove_models, &KeyPaste::default(), send);
                }
            }
            Press::TryAgain => {
                let _refused = runs.try_again(send);
            }
        }
    }

    /// The page the erase status asks for, and the screen handed to the root when it changed.
    pub(super) fn erase_screen(&mut self) {
        if self.quit {
            return;
        }
        let status = self.erase_status();
        self.page = match status {
            EraseStatus::Maintenance(_) => Page::Maintenance,
            _ if self.page == Page::Maintenance => Page::Hidden,
            _ => self.page,
        };
        let screen = Screen {
            page: self.page,
            status,
            link: self.linked,
            retry: match self.offer {
                Offer::Shown(id) if self.page == Page::Maintenance => Some(id),
                _ => None,
            },
            offered: self.consent != Consent::Dormant,
            assistant: self.prefs.value(Field::Assistant).to_owned(),
        };
        // A closed window needs nothing until it opens.
        let shown = screen.page != Page::Hidden || self.screen.page != Page::Hidden;
        if screen != self.screen {
            self.screen = screen.clone();
            if shown {
                self.owed.push(Owed::Next(Next::Screen(screen)));
            }
        }
    }
}
