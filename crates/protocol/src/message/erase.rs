//! Delete everything: how an erase stands, and what it couldn't remove.

use serde::{Deserialize, Serialize};

/// Where a Delete everything stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EraseState {
    /// Work still owns the profile; nothing was recorded or erased.
    Busy,
    /// Nothing was erased: the erase couldn't be recorded, or this platform can't find every
    /// credential to delete. A brain that may have recorded it stops serving.
    Failed,
    /// The erase is recorded. This brain exits, and the next start erases before anything opens.
    Restarting,
    /// A start is erasing; nothing else runs until it ends.
    Erasing,
    /// The erase stopped with these left; it stays owed, and asking again retries it.
    Incomplete {
        /// What's still on this computer.
        remaining: Remaining,
    },
    /// Everything is gone and the profile is new.
    Complete {
        /// Every account with a remote sign-out confirmed it. False when one couldn't be reached,
        /// even if its local copy is gone.
        remote_confirmed: bool,
    },
}

/// What the user is told is still on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    /// Chats, tasks and drawings.
    History,
    /// Saved sign-ins, keys and tokens.
    Connections,
    /// Claude Code's sign-in folder.
    ClaudeSignIn,
    /// Settings, names and onboarding.
    Settings,
    /// Kumochi's own diagnostic logs.
    Logs,
    /// Downloaded speech models.
    Models,
    /// A file no category names, or the erase's own record.
    Other,
}

impl Category {
    /// Every category, in the order the user reads them.
    pub const ALL: [Self; 7] = [
        Self::History,
        Self::Connections,
        Self::ClaudeSignIn,
        Self::Settings,
        Self::Logs,
        Self::Models,
        Self::Other,
    ];

    const fn bit(self) -> u8 {
        match self {
            Self::History => 1,
            Self::Connections => 1 << 1,
            Self::ClaudeSignIn => 1 << 2,
            Self::Settings => 1 << 3,
            Self::Logs => 1 << 4,
            Self::Models => 1 << 5,
            Self::Other => 1 << 6,
        }
    }
}

/// The categories an erase couldn't finish. An unknown bit from another build reads as `Other`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remaining(u8);

impl Remaining {
    /// Whether `category` is still there.
    #[must_use]
    pub fn contains(self, category: Category) -> bool {
        let known = Category::ALL
            .iter()
            .fold(0, |bits, category| bits | category.bit());
        self.0 & category.bit() != 0 || (category == Category::Other && self.0 & !known != 0)
    }

    /// Nothing is left.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Records `category` as still there.
    pub fn add(&mut self, category: Category) {
        self.0 |= category.bit();
    }
}
