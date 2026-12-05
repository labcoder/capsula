//! Status-only speech for the confirmed peek. Windows uses the dock's UI Automation system alert;
//! a macOS adapter would use an accessibility announcement at medium priority.

use std::fmt;
use std::num::NonZeroU64;
use std::sync::{Arc, Weak};

use kumochi_protocol::message::RunId;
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
    #[cfg(all(test, windows))]
    pub(crate) fn fixture(opening: NonZeroU64, live: &Arc<()>) -> Self {
        Self {
            text: "Ready".to_owned(),
            opening,
            live: Arc::downgrade(live),
        }
    }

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

#[derive(Clone, Copy)]
pub(super) enum StatusEvent {
    Completion(u64, RunId),
    Failure(u64, RunId),
    LinkFailure(Text),
    ShortcutFailed,
}

#[derive(Debug, Default)]
pub(super) struct Spoken {
    opening: bool,
    completion: Option<(u64, RunId)>,
    failure: Option<(u64, RunId)>,
    link_failure: Option<Text>,
    shortcut_failed: bool,
}

impl Spoken {
    fn hears(&mut self, event: Option<StatusEvent>) -> bool {
        let previous = self.link_failure.take();
        let fresh = match event {
            Some(StatusEvent::Completion(generation, run)) => {
                self.completion.replace((generation, run)) != Some((generation, run))
            }
            Some(StatusEvent::Failure(generation, run)) => {
                self.failure.replace((generation, run)) != Some((generation, run))
            }
            Some(StatusEvent::LinkFailure(word)) => {
                self.link_failure = Some(word);
                previous != self.link_failure
            }
            Some(StatusEvent::ShortcutFailed) => {
                !std::mem::replace(&mut self.shortcut_failed, true)
            }
            None => false,
        };
        !std::mem::replace(&mut self.opening, true) || fresh
    }
}

/// Remembers which events have spoken only within a confirmed opening.
#[derive(Debug, Default)]
pub(super) enum PeekVoice {
    #[default]
    Closed,
    Open {
        opening: NonZeroU64,
        live: Arc<()>,
        spoken: Spoken,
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
                    spoken: Spoken::default(),
                };
            }
            None => *self = Self::Closed,
        }
    }

    pub(super) fn observe(
        &mut self,
        key: &copy::Key<'_>,
        event: Option<StatusEvent>,
    ) -> Option<Announcement> {
        let Self::Open {
            opening,
            live,
            spoken,
        } = self
        else {
            return None;
        };
        spoken.hears(event).then(|| Announcement {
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
                .observe(&failure(cause), Some(StatusEvent::Failure(1, RunId(4))))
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
                    .observe(&key, None)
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

    #[test]
    fn a_completion_hop_ending_does_not_repeat_the_standing_notice() {
        let mut voice = open_voice();
        let staged = |mood, title| {
            copy::Key::project(
                mood,
                Some(title),
                None,
                copy::Glance::default(),
                LinkState::Connected,
                KeysRole::default(),
                Offer::None,
            )
        };
        for (mood, title, event, expected) in [
            (Mood::NeedsYou, "standing task", None, Some("Needs you")),
            (
                Mood::Done,
                "completed task",
                Some(StatusEvent::Completion(1, RunId(4))),
                Some("Done"),
            ),
            (
                Mood::Done,
                "edited title",
                Some(StatusEvent::Completion(1, RunId(4))),
                None,
            ),
            (
                Mood::Done,
                "other task",
                Some(StatusEvent::Completion(1, RunId(5))),
                Some("Done"),
            ),
            (Mood::NeedsYou, "standing task", None, None),
        ] {
            assert_eq!(
                voice
                    .observe(&staged(mood, title), event)
                    .map(|said| said.text().to_owned())
                    .as_deref(),
                expected
            );
        }
    }
}
