//! The pictures one host shows, and the candidate composed for its next image. Fixed scratch:
//! two stage lists of five headers and 6,000 records each, no GPU and no clock, so every rule
//! here takes `now` from its caller (docs/development/render.md).
//!
//! The stage thread calls it in this order. At the top of a turn, [`Show::expire`], and the shown
//! list is presented if it answered true. At a barrier, [`Show::keep`], then the shown list is
//! presented always. For a frame, [`Show::unlist`], the shown list presented if it answered true
//! and a batch rides, the batch built, [`Show::compose`] with a fresh `now`, the candidate
//! presented with exactly its geometries, then [`Show::adopt`], or [`Show::clear`] and the host
//! ends. After any of them, each `Built` that [`Show::geometries`] no longer names is released,
//! and the timer is set from [`Show::next_expiry`] whatever the call answered: an entry that only
//! took a hold answers false.
//!
//! A hold is remembered only while its entry lives: a real presenter freezes a scene once.

use std::{fmt, time::Instant};

use kumochi_protocol::message::SceneId;

use super::{Failure, FrameBuf, GeometryId, Picture, Swap};
use crate::limits::{PICTURES, UPLOADED};

/// What a listed picture earns if the candidate it was composed into is presented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// It was in the image.
    Presented,
    /// Its geometry failed to build, so neither it nor its scene's old entry is drawn.
    Failed(Failure),
    /// It wasn't drawn: its geometry isn't built, its hold ran out, the list was full, or the frame
    /// listed its scene before.
    Dropped,
}

/// What the stage thread holds for a listed picture's geometry, as it answers one compose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Geometry {
    /// Built: the picture can be drawn with its frame's records.
    Built,
    /// Its build failed.
    Failed(Failure),
    /// Not built yet.
    Absent,
}

/// The pictures one host shows and the candidate being composed for it.
pub(crate) struct Show {
    shown: FrameBuf,
    next: FrameBuf,
}

/// Which list a candidate's entry is copied from, and its place there.
#[derive(Clone, Copy)]
enum Source {
    Frame(usize),
    Shown(usize),
}

/// An entry chosen for the candidate.
#[derive(Clone, Copy)]
struct Member {
    scene: SceneId,
    from: Source,
    hold: Option<Instant>,
}

impl Show {
    /// Bytes both lists reserve.
    pub(crate) const BYTES: usize = 2 * FrameBuf::STAGE_BYTES;

    pub(crate) fn new() -> Self {
        Self {
            shown: FrameBuf::staged(),
            next: FrameBuf::staged(),
        }
    }

    /// Holds that ran out leave. Whether anything left.
    pub(crate) fn expire(&mut self, now: Instant) -> bool {
        self.retain(now, None, |_| true)
    }

    /// An entry the frame's swap names stays until the swap's deadline, which it takes as its
    /// hold, listed or not; another stays if the frame lists its scene. Whether anything left.
    pub(crate) fn unlist(&mut self, frame: &FrameBuf, now: Instant) -> bool {
        self.retain(now, frame.swap(), |scene| lists(frame, scene))
    }

    /// A barrier: the same rule, with the keep-list in place of a frame's listing.
    pub(crate) fn keep(
        &mut self,
        keep: &[Option<SceneId>; PICTURES],
        swap: Option<Swap>,
        now: Instant,
    ) -> bool {
        self.retain(now, swap, |scene| keep.contains(&Some(scene)))
    }

    /// The earliest hold among the shown entries.
    pub(crate) fn next_expiry(&self) -> Option<Instant> {
        self.shown
            .pictures()
            .iter()
            .filter_map(|picture| picture.hold)
            .min()
    }

    /// Replaces the candidate with the image `frame` asks for at `now`, given what is built of
    /// each geometry, and says by the frame's places what each listed picture earns if it is
    /// presented. Entries go in by scene; one that doesn't fit is left out.
    pub(crate) fn compose(
        &mut self,
        frame: &FrameBuf,
        now: Instant,
        built: impl Fn(GeometryId) -> Geometry,
    ) -> [Option<Outcome>; PICTURES] {
        let successor = frame.swap().and_then(|swap| {
            let listing = frame
                .pictures()
                .iter()
                .find(|p| p.scene == swap.successor)?;
            (built(listing.geometry) == Geometry::Built).then_some(swap.successor)
        });
        let mut outcomes = self.fill(frame, now, &built, successor);
        // shortcut: this fill can place the successor beside the pictures it replaces, which only
        // raw frames whose pictures pass 1,200 records reach; close it if a presenter can.
        if let Some(scene) = successor
            && !self
                .next
                .pictures()
                .iter()
                .any(|picture| picture.scene == scene)
        {
            outcomes = self.fill(frame, now, &built, None);
        }
        outcomes
    }

    /// Composes the candidate, taking `arrived` as the successor drawn in it.
    fn fill(
        &mut self,
        frame: &FrameBuf,
        now: Instant,
        built: &impl Fn(GeometryId) -> Geometry,
        arrived: Option<SceneId>,
    ) -> [Option<Outcome>; PICTURES] {
        let Self { shown, next } = self;
        let mut outcomes = [None; PICTURES];
        let mut members = [None; PICTURES + UPLOADED];
        let mut count = 0;
        let mut add = |member: Member| {
            if let Some(slot) = members.get_mut(count) {
                *slot = Some(member);
                count += 1;
            }
        };
        let listed = frame.pictures();
        let failed = frame.swap().is_some_and(|swap| {
            listed
                .iter()
                .find(|p| p.scene == swap.successor)
                .is_some_and(|p| matches!(built(p.geometry), Geometry::Failed(_)))
        });
        for (place, listing) in listed.iter().enumerate() {
            let Some(outcome) = outcomes.get_mut(place) else {
                continue;
            };
            let old = shown
                .pictures()
                .iter()
                .position(|p| p.scene == listing.scene);
            let hold = old
                .and_then(|at| shown.pictures()[at].hold)
                .or(listing.hold);
            let first = !listed[..place].iter().any(|p| p.scene == listing.scene);
            *outcome = Some(Outcome::Dropped);
            if !first || ran_out(hold, now) {
                continue;
            }
            let from = match built(listing.geometry) {
                Geometry::Built => Source::Frame(place),
                Geometry::Failed(failure) => {
                    *outcome = Some(Outcome::Failed(failure));
                    continue;
                }
                Geometry::Absent => match old {
                    Some(at) => Source::Shown(at),
                    None => continue,
                },
            };
            add(Member {
                scene: listing.scene,
                from,
                hold,
            });
        }
        for (at, entry) in shown.pictures().iter().enumerate() {
            if lists(frame, entry.scene) || arrived.is_some() || failed {
                continue;
            }
            if let Some(kept) = swapped(entry, frame.swap(), now) {
                add(Member {
                    scene: entry.scene,
                    from: Source::Shown(at),
                    hold: kept.hold,
                });
            }
        }
        members[..count].sort_unstable_by_key(|member| member.map(|m| m.scene));
        next.clear();
        for member in members.iter().flatten() {
            let (from, picture) = match member.from {
                Source::Frame(at) => (frame, frame.pictures()[at]),
                Source::Shown(at) => (&*shown, shown.pictures()[at]),
            };
            let placed = next.carry(from, &picture, member.hold).is_ok();
            if let Source::Frame(place) = member.from
                && placed
                && let Some(outcome) = outcomes.get_mut(place)
            {
                *outcome = Some(Outcome::Presented);
            }
        }
        outcomes
    }

    /// What [`Show::compose`] asks to be drawn.
    pub(crate) fn candidate(&self) -> &FrameBuf {
        &self.next
    }

    /// The candidate was presented: it becomes the shown list, and the candidate is emptied.
    pub(crate) fn adopt(&mut self) {
        std::mem::swap(&mut self.shown, &mut self.next);
        self.next.clear();
    }

    /// What a redraw draws.
    pub(crate) fn shown(&self) -> &FrameBuf {
        &self.shown
    }

    /// Geometries an entry of either list draws from; one in both is named twice.
    pub(crate) fn geometries(&self) -> impl Iterator<Item = GeometryId> + '_ {
        self.shown
            .pictures()
            .iter()
            .chain(self.next.pictures())
            .map(|picture| picture.geometry)
    }

    /// Empties both lists: the host ended or was retired.
    pub(crate) fn clear(&mut self) {
        self.shown.clear();
        self.next.clear();
    }

    /// The one rule that removes shown entries: one `swap` names stays under the swap's deadline,
    /// `named` or not, another under its own hold if `named`, and never once its hold has run out.
    fn retain(
        &mut self,
        now: Instant,
        swap: Option<Swap>,
        named: impl Fn(SceneId) -> bool,
    ) -> bool {
        self.shown.retain(|entry| {
            if swap.is_some_and(|swap| swap.replaced.contains(&Some(entry.scene))) {
                return swapped(entry, swap, now);
            }
            (named(entry.scene) && !ran_out(entry.hold, now)).then_some(*entry)
        })
    }
}

/// An entry as `swap` keeps it, under its own hold or the swap's deadline, or none when it
/// leaves.
fn swapped(entry: &Picture, swap: Option<Swap>, now: Instant) -> Option<Picture> {
    let swap = swap.filter(|swap| swap.replaced.contains(&Some(entry.scene)))?;
    let mut kept = *entry;
    kept.hold = entry.hold.or(Some(swap.until));
    (!ran_out(Some(swap.until), now) && !ran_out(kept.hold, now)).then_some(kept)
}

fn lists(frame: &FrameBuf, scene: SceneId) -> bool {
    frame
        .pictures()
        .iter()
        .any(|picture| picture.scene == scene)
}

/// Whether `hold` has run out at `now`: the one comparison of instants here.
fn ran_out(hold: Option<Instant>, now: Instant) -> bool {
    hold.is_some_and(|until| now >= until)
}

/// Counts only: the lists' records carry the drawing's poses.
impl fmt::Debug for Show {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Show")
            .field("shown", &self.shown)
            .field("candidate", &self.next)
            .finish()
    }
}

#[cfg(test)]
impl Show {
    /// Both lists' addresses and capacities.
    pub(crate) fn reservation(&self) -> [[usize; 4]; 2] {
        [self.shown.reservation(), self.next.reservation()]
    }

    /// The bytes both lists really reserve.
    pub(crate) fn reserved(&self) -> usize {
        self.shown.reserved() + self.next.reserved()
    }
}
