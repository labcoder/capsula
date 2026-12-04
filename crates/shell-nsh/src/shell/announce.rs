//! What the shell has a screen reader say, when, and how urgently. The platform says it: Windows
//! raises a UI Automation system alert from the dock's window, and a macOS adapter would post
//! `NSAccessibilityAnnouncementRequestedNotification` at medium priority.

use std::fmt;

use super::DockGeometry;

/// One line for a screen reader, at a polite level where the platform has one: macOS's medium
/// priority. Windows reads nothing polite from a window without focus, so there it is an alert. It
/// carries only the status the peek shows, so its `Debug` prints its length alone.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Announcement(String);

impl Announcement {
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

/// Announces the peek's status line each time the peek opens, and never while it stays open:
/// a refreshed placement or a display change isn't an opening.
#[derive(Debug, Default)]
pub(super) struct PeekVoice {
    open: bool,
}

impl PeekVoice {
    /// The view now shows `geometry`: the announcement of `status` when that opens the peek.
    pub(super) fn placed(
        &mut self,
        geometry: Option<&DockGeometry>,
        status: impl FnOnce() -> String,
    ) -> Option<Announcement> {
        let was = std::mem::replace(
            &mut self.open,
            geometry.is_some_and(DockGeometry::peek_open),
        );
        (self.open && !was).then(|| Announcement(status()))
    }
}
