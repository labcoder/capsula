//! Status-only speech for the confirmed peek. Windows uses the dock's UI Automation system alert;
//! a macOS adapter would use an accessibility announcement at medium priority.

use std::fmt;
use std::num::NonZeroU64;
use std::sync::{Arc, Weak};

use kumochi_shell_core::strings::Text;

use super::{DockGeometry, copy};

/// Only the status, never the task or connection detail. The weak witness is revoked as soon as
/// the reducer stops serving this opening, including on quit before native teardown catches up.
pub(crate) struct Announcement {
    text: String,
    opening: NonZeroU64,
    live: Weak<()>,
}

impl Announcement {
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn is_current(&self, native: Option<NonZeroU64>) -> bool {
        native == Some(self.opening) && self.live.upgrade().is_some()
    }
}

impl fmt::Debug for Announcement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Announcement")
            .field("len", &self.text.len())
            .finish_non_exhaustive()
    }
}

/// Remembers the last observed status only within a confirmed opening.
#[derive(Debug, Default)]
pub(super) enum PeekVoice {
    #[default]
    Closed,
    Open {
        opening: NonZeroU64,
        live: Arc<()>,
        last: Option<Text>,
    },
    Quit,
}

impl PeekVoice {
    pub(super) fn placed(&mut self, geometry: Option<&DockGeometry>) {
        if matches!(self, Self::Quit) {
            return;
        }
        let shown = geometry
            .filter(|g| g.peek_open())
            .and_then(|g| g.peek_opening);
        match shown {
            Some(id) if matches!(self, Self::Open { opening, .. } if *opening == id) => {}
            Some(opening) => {
                *self = Self::Open {
                    opening,
                    live: Arc::new(()),
                    last: None,
                };
            }
            None => *self = Self::Closed,
        }
    }

    pub(super) fn observe(&mut self, key: &copy::Key<'_>) -> Option<Announcement> {
        let Self::Open {
            opening,
            live,
            last,
        } = self
        else {
            return None;
        };
        let word = key.status_word();
        let previous = last.replace(word);
        (previous.is_none() || (previous != Some(word) && key.noteworthy())).then(|| Announcement {
            text: key.status(),
            opening: *opening,
            live: Arc::downgrade(live),
        })
    }

    pub(super) fn quit(&mut self) {
        *self = Self::Quit;
    }
}

#[cfg(test)]
mod tests {
    use kumochi_protocol::message::ErrorKey;
    use kumochi_shell_core::presence::geometry::{Position, peek::Visibility};
    use kumochi_shell_core::presence::kumo::Mood;

    use super::super::{KeysRole, LinkState, Offer};
    use super::*;

    fn open_voice() -> PeekVoice {
        let mut voice = PeekVoice::default();
        let mut placed = DockGeometry::new(
            Position::TopCenter,
            [0, 0, 800, 600],
            1.0,
            Some(Visibility::Open),
        )
        .expect("a visible peek");
        placed.peek_opening = NonZeroU64::new(1);
        voice.placed(Some(&placed));
        voice
    }

    #[test]
    fn different_failure_causes_that_display_the_same_status_do_not_repeat() {
        let mut voice = open_voice();
        let failure = |cause| {
            copy::Key::project(
                Mood::Failed,
                None,
                Some(cause),
                copy::Glance::default(),
                LinkState::Connected,
                KeysRole::default(),
                Offer::None,
            )
        };
        let observe = |voice: &mut PeekVoice, cause| {
            voice
                .observe(&failure(cause))
                .map(|said| said.text().to_owned())
        };
        assert_eq!(
            observe(&mut voice, ErrorKey::SignInNeeded).as_deref(),
            Some("ChatGPT is signed out."),
        );
        assert_eq!(observe(&mut voice, ErrorKey::SessionEnded), None);
    }

    #[test]
    fn a_visible_title_change_does_not_repeat_the_status() {
        let mut voice = open_voice();
        let mut shown = copy::Key::default();
        for (title, spoken, visible) in [
            ("private one", Some("Needs you"), "Needs you · private one"),
            ("private two", None, "Needs you · private two"),
        ] {
            let key = copy::Key::project(
                Mood::NeedsYou,
                Some(title),
                None,
                copy::Glance::default(),
                LinkState::Connected,
                KeysRole::default(),
                Offer::None,
            );
            assert_eq!(
                voice
                    .observe(&key)
                    .map(|said| said.text().to_owned())
                    .as_deref(),
                spoken
            );
            assert_eq!(
                key.changed(&mut shown).map(|lines| lines.first).as_deref(),
                Some(visible)
            );
        }
    }
}
