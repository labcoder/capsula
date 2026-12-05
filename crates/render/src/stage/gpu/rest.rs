//! Whether the device is at rest: the proof a release needs before it tears down a device that
//! was lost, read from the platform's watch (docs/development/render.md).

use std::sync::atomic::Ordering;

use super::{Gpu, GpuFailure, surface};
use crate::stage::platform::Watch;

/// Where the device's queue stands with the work it was handed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rest {
    /// Work was handed since the last marker: a submission, with the present that follows it
    /// in the same call, or a configure.
    Handed,
    /// A marker is queued behind everything handed, and not yet read as reached.
    Marked,
    /// The newest marker was read as reached with the device still there, and nothing was
    /// handed since. A device just opened has been handed nothing.
    Proved,
}

impl Gpu {
    /// Notes work about to be handed to the queue, so rest has to be proved again behind it.
    pub(super) fn hand(&mut self) {
        self.rest = Rest::Handed;
    }

    /// Reads where the device stands, without polling wgpu. A removal is latched as a loss. Work
    /// handed since the last marker gets a marker queued behind it and the wake armed for it; a
    /// marker the queue or the wake refuses leaves the work handed, so the next read tries again
    /// and a loss before then counts as one with work in flight. A
    /// marker read as reached proves rest: the read tells reached from removed at once, so rest
    /// is only ever proved for a device that was still there, and a removal can't be undone, so
    /// one that comes later finds nothing in flight.
    ///
    /// # Errors
    /// [`GpuFailure::Poisoned`] once poisoned; [`GpuFailure::Lost`] when the device is lost.
    pub(crate) fn observe(&mut self) -> Result<(), GpuFailure> {
        self.usable()?;
        let Some(reached) = self.watch.reached() else {
            self.lost.store(true, Ordering::Release);
            return Err(GpuFailure::Lost);
        };
        match self.rest {
            Rest::Handed if self.watch.mark() => self.rest = Rest::Marked,
            Rest::Marked if reached => self.rest = Rest::Proved,
            _ => {}
        }
        Ok(())
    }

    /// Whether the device's rest is proved, by a read made while it was still there.
    pub(crate) fn rested(&self) -> bool {
        self.rest == Rest::Proved
    }

    /// Whether the device is at rest with no surface configured on it, and not pinned by a
    /// forgotten one: dropping it then is the teardown measured safe.
    pub(crate) fn unused(&self) -> bool {
        !surface::poisoned() && self.surfaces == 0 && self.rested()
    }

    /// Whether the device is lost while unused: dropping it frees its adapter for the next device.
    pub(crate) fn spent(&self) -> bool {
        self.unused() && self.gone()
    }

    /// The wake the stage thread's wait takes beside its own.
    pub(crate) fn watch(&self) -> &Watch {
        &self.watch
    }
}
