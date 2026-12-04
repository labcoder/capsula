//! What the shell has a screen reader say, when, and how urgently. The platform says it: Windows
//! raises a UI Automation system alert from the dock's window, and a macOS adapter would post
//! `NSAccessibilityAnnouncementRequestedNotification` at medium priority.

use std::fmt;

use super::DockGeometry;

/// One line for a screen reader, at a polite level where the platform has one: macOS's medium
/// priority. On Windows it is an alert: with Narrator on Windows 11, the polite routes tested from
/// a window without focus were silent. It
/// carries the peek's localized status alone, never the task it names, and its `Debug` prints
/// its length alone.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Announcement(String);

impl Announcement {
    pub(super) fn new(status: String) -> Self {
        Self(status)
    }

    pub(crate) fn text(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Announcement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Announcement")
            .field("len", &self.0.len())
            .finish()
    }
}

/// Announces the peek's status each time the peek opens, and never while it stays open: a
/// refreshed placement or a display change isn't an opening. A quit ends it for good, so an
/// opening placed while the binding retires says nothing.
#[derive(Debug, Default)]
pub(super) enum PeekVoice {
    #[default]
    Closed,
    Open,
    Quit,
}

impl PeekVoice {
    /// The view now shows `geometry`: whether that opens the peek.
    pub(super) fn placed(&mut self, geometry: Option<&DockGeometry>) -> bool {
        if matches!(self, Self::Quit) {
            return false;
        }
        let open = geometry.is_some_and(DockGeometry::peek_open);
        let was = std::mem::replace(self, if open { Self::Open } else { Self::Closed });
        open && !matches!(was, Self::Open)
    }

    pub(super) fn quit(&mut self) {
        *self = Self::Quit;
    }
}
