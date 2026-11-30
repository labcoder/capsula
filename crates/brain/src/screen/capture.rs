//! The worker's capture operation: ticket checks, the platform seam and the frame's validity.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kumochi_protocol::geometry::{PhysicalPoint, PhysicalRect};

use super::context::ScreenContext;
use super::elements::{
    ElementReader, ElementTree, MaskSink, TopWindow, WalkJob, Walked, intersects,
};
use super::encode::overview_inked;
use super::frame::RawFrame;
use super::mask::MaskSet;
use super::sanitize::sanitize;
use super::wire::{CaptureId, ElementTarget, FrameMeta, Refusal, TicketWire};

/// Why a screen operation failed or requires worker retirement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// An expected refusal, such as expiry or a changed display.
    Refused(Refusal),
    /// A content-free numeric fault code.
    Fault(i32),
    /// The platform state can't safely be reused, so the worker must exit after answering.
    Retire(i32),
}

impl From<Refusal> for Failure {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

/// What the platform reports about a frame it copied into the buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Acquired {
    /// When the frame arrived, before the copy.
    pub(crate) arrived: Instant,
    /// The display's effective DPI.
    pub(crate) dpi: u32,
}

/// One display capture. Windows: Windows Graphics Capture. macOS: `ScreenCaptureKit`'s
/// `SCScreenshotManager`, with Kumochi excluded from the display's content filter.
pub(crate) trait Capturer {
    /// Fills `frame` through [`RawFrame::begin`] with one frame of the monitor nearest `point`,
    /// pointer included, and returns the monitor's physical bounds. Check `deadline` before
    /// sampling and while waiting; a wake clock that pauses during sleep cannot stand in for its
    /// stamp. `excluded` is the stamp the shell took once Kumochi's windows
    /// were kept out of capture, and `shell` is the connected shell's process. How a platform
    /// keeps Kumochi out of the frame differs:
    ///
    /// - Windows: the frame must be drawn at least one compositor redraw after `excluded`, a
    ///   performance-counter stamp. `shell` is ignored.
    /// - macOS (built, not active while the Mac worker route is closed): `excluded` must be
    ///   nonzero, and the frame comes through a content filter that excludes exactly the
    ///   application whose process is `shell`. When that process can't be identified or the
    ///   filter can't be built exactly, the capture refuses `Excluded` before any screenshot.
    ///   The screenshot is requested only after the stamp, but Apple doesn't document when a
    ///   one-shot screenshot samples, so that ordering alone doesn't prove the frame was composed
    ///   after the stamp.
    ///
    /// # Errors
    /// `Expired` for a zero exclusion stamp or, on Windows, when no frame drawn late enough
    /// arrived in time; `Excluded` on macOS as above; `DisplayChanged` when the monitor's
    /// geometry moved; a numeric fault; or `Retire` when it can't show its capture stopped.
    fn capture_display(
        &mut self,
        _point: PhysicalPoint,
        _shell: u32,
        _excluded: u64,
        _deadline: Deadline,
        _frame: &mut RawFrame,
    ) -> Result<(Acquired, PhysicalRect), Failure> {
        Err(Failure::Fault(NO_DISPLAY_CAPTURE))
    }
}

/// Generations spent by this worker. A respawn starts empty: the hold client's rising ticket
/// numbers guard across workers.
#[derive(Debug, Default)]
struct TicketBook {
    high_water: Option<u64>,
}

impl TicketBook {
    fn spend(&mut self, generation: u64) -> Result<(), Refusal> {
        match self.high_water {
            Some(spent) if generation == spent => Err(Refusal::Reused),
            Some(spent) if generation < spent => Err(Refusal::Stale),
            _ => {
                self.high_water = Some(generation);
                Ok(())
            }
        }
    }
}

/// The interval in which screen text still describes a newly arrived frame (guess).
const WALK_WINDOW: Duration = Duration::from_millis(250);

/// `E_NOTIMPL`, for a platform with no display capture yet.
const NO_DISPLAY_CAPTURE: i32 = 0x8000_4001_u32.cast_signed();
const MISSING_ELEMENT_READER: i32 = -1;
const MISSING_FRAME_META: i32 = -2;

/// What a held frame shows, which its seal checks again: the monitor's physical bounds and
/// effective DPI when it was captured.
pub(super) struct Shown {
    pub(super) bounds: PhysicalRect,
    pub(super) dpi: u32,
}

impl std::fmt::Debug for Shown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shown")
            .field("dpi", &self.dpi)
            .finish_non_exhaustive()
    }
}

struct Held {
    capture: CaptureId,
    expires: Instant,
    walk_by: Instant,
    foreground: Option<TopWindow>,
    spent: bool,
    shown: Option<Shown>,
    /// The pointer's path to paint on the image, in physical pixels.
    ink: Vec<PhysicalPoint>,
}

/// The earlier of the local ticket limit and the stamped grant. Only the local bound wakes waits.
#[derive(Clone, Copy)]
pub(crate) struct Deadline {
    pub(crate) until: Instant,
    stamp: u64,
    left_until: fn(u64) -> Option<Duration>,
}

impl Deadline {
    pub(crate) fn new(until: Instant, stamp: u64, left_until: fn(u64) -> Option<Duration>) -> Self {
        Self {
            until,
            stamp,
            left_until,
        }
    }

    pub(crate) fn tighten(self, now: Instant) -> Option<Self> {
        if now >= self.until {
            return None;
        }
        // Read the stamp's clock after the wake clock, so the local bound never extends the grant.
        let left = (self.left_until)(self.stamp)?;
        if left.is_zero() {
            return None;
        }
        Some(Self {
            until: now + left.min(self.until.duration_since(now)),
            ..self
        })
    }
}

/// The capture state one worker owns on its serve thread.
pub(super) struct Screen {
    book: TicketBook,
    pub(super) frame: RawFrame,
    held: Option<Held>,
    masks: MaskSink,
    pub(super) reader: Option<Result<Box<dyn ElementReader>, i32>>,
    /// The bounds and DPI of the monitor at a display's bounds now: the platform's read, a fake
    /// in tests.
    pub(super) display_at: fn(PhysicalRect) -> Option<(PhysicalRect, u32)>,
    /// How long until a ticket's deadline stamp: the platform's counter, a fake in tests.
    pub(super) left_until: fn(u64) -> Option<Duration>,
}

impl Default for Screen {
    fn default() -> Self {
        Self {
            book: TicketBook::default(),
            frame: RawFrame::default(),
            held: None,
            masks: Arc::new(Mutex::new(MaskSet::new(CaptureId(0)))),
            reader: None,
            display_at: crate::platform::display_at,
            left_until: crate::platform::qpc_left,
        }
    }
}

impl Screen {
    pub(super) fn admit(
        &mut self,
        ticket: &TicketWire,
        received: Instant,
        now: &dyn Fn() -> Instant,
    ) -> Result<Deadline, Failure> {
        self.frame.invalidate();
        self.held = None;
        self.masks = Arc::new(Mutex::new(MaskSet::new(ticket.capture())));
        self.book.spend(ticket.generation())?;
        let deadline = Deadline::new(
            received + Duration::from_millis(ticket.ttl_ms().into()),
            ticket.deadline_qpc(),
            self.left_until,
        );
        deadline
            .tighten(now())
            .filter(|deadline| now() < deadline.until)
            .ok_or_else(|| Refusal::Expired.into())
    }

    /// Commits the frame of the display at `surface`, with the window a foreground walk may use;
    /// a display capture passes none.
    pub(super) fn acquired(
        &mut self,
        ticket: &TicketWire,
        surface: PhysicalRect,
        received: Instant,
        deadline: Deadline,
        now: Instant,
        result: (Acquired, Option<TopWindow>),
    ) -> Result<FrameMeta, Failure> {
        let (acquired, foreground) = result;
        let Some(deadline) = deadline
            .tighten(now)
            .filter(|cap| acquired.arrived < cap.until)
        else {
            self.frame.invalidate();
            return Err(Refusal::Expired.into());
        };
        let meta = FrameMeta {
            capture: ticket.capture(),
            display: surface,
            dpi: acquired.dpi,
            acquired_after_ms: u32::try_from(
                acquired
                    .arrived
                    .saturating_duration_since(received)
                    .as_millis(),
            )
            .unwrap_or(u32::MAX),
        };
        self.frame.commit(meta)?;
        self.held = Some(Held {
            capture: meta.capture,
            expires: deadline.until,
            walk_by: acquired.arrived + WALK_WINDOW,
            foreground,
            spent: false,
            shown: None,
            ink: Vec::new(),
        });
        Ok(meta)
    }

    /// Keeps what the frame shows for the seal's check, and the path the seal paints.
    pub(super) fn pin(&mut self, shown: Shown, ink: Vec<PhysicalPoint>) {
        if let Some(held) = &mut self.held {
            held.shown = Some(shown);
            held.ink = ink;
        }
    }

    pub(super) fn clear(&mut self) {
        self.held = None;
        self.frame.release();
        self.masks = Arc::new(Mutex::new(MaskSet::new(CaptureId(0))));
    }

    /// Hands out the held frame's one image as captured, with no mask and its path painted,
    /// encoded under `cap` JPEG bytes, and releases the frame whatever the outcome. It seals only
    /// while the captured display still has the same bounds and DPI.
    pub(super) fn seal(
        &mut self,
        capture: CaptureId,
        cap: usize,
    ) -> Result<ScreenContext, Failure> {
        let sealed = self.sealed(capture, cap);
        self.clear();
        sealed
    }

    fn sealed(&mut self, capture: CaptureId, cap: usize) -> Result<ScreenContext, Failure> {
        let display_at = self.display_at;
        let held = self
            .held
            .as_mut()
            .filter(|held| held.capture == capture)
            .ok_or(Refusal::Stale)?;
        if !held
            .shown
            .as_ref()
            .is_some_and(|shown| display_at(shown.bounds) == Some((shown.bounds, shown.dpi)))
        {
            return Err(Refusal::DisplayChanged.into());
        }
        let ink = std::mem::take(&mut held.ink);
        let clean = sanitize(&mut self.frame, &MaskSet::new(capture))?;
        let (encoded, inked) = overview_inked(&clean, cap, &ink)?;
        Ok(ScreenContext::new(encoded).with_ink(inked))
    }

    pub(super) fn walk_job(
        &mut self,
        capture: CaptureId,
        target: ElementTarget,
        now: &dyn Fn() -> Instant,
    ) -> Result<Result<WalkJob, Walked>, Failure> {
        let Some(held) = &mut self.held else {
            return Err(Refusal::Stale.into());
        };
        if held.capture != capture {
            return Err(Refusal::Stale.into());
        }
        if std::mem::replace(&mut held.spent, true) {
            return Err(Refusal::Reused.into());
        }
        if let ElementTarget::Window { window, pid } = target
            && (window.0 == 0 || pid == 0)
        {
            return Err(Refusal::Invalid.into());
        }
        let start = now();
        let expires = held.expires.min(held.walk_by);
        if start >= expires {
            return Err(Refusal::Expired.into());
        }
        match self
            .reader
            .as_mut()
            .ok_or(Failure::Fault(MISSING_ELEMENT_READER))?
        {
            Ok(_) => {}
            Err(code) => {
                if !super::elements::finish_unavailable(
                    &self.masks,
                    super::elements::Unavailable::Busy,
                ) {
                    return Err(Failure::Retire(*code));
                }
                return Err(Failure::Fault(*code));
            }
        }
        let display = self
            .frame
            .meta()
            .ok_or(Failure::Fault(MISSING_FRAME_META))?
            .display;
        let target = match target {
            ElementTarget::Foreground => held
                .foreground
                .as_ref()
                .filter(|top| intersects(top.rect, display))
                .map(|top| ElementTarget::Window {
                    window: top.window,
                    pid: top.pid,
                }),
            window @ ElementTarget::Window { .. } => Some(window),
        };
        let Some(target) = target else {
            let mut tree =
                ElementTree::unavailable(capture, super::elements::Unavailable::NoWindow);
            let retire = !super::elements::finish_unavailable(
                &self.masks,
                super::elements::Unavailable::NoWindow,
            );
            if retire {
                tree = ElementTree::unavailable(capture, super::elements::Unavailable::Busy);
            }
            return Ok(Err(Walked { tree, retire }));
        };
        let job = WalkJob {
            target,
            capture,
            display,
            until: (start + Duration::from_millis(120)).min(expires),
            masks: Arc::clone(&self.masks),
        };
        Ok(Ok(job))
    }

    #[cfg(test)]
    pub(super) fn frame(&self) -> &RawFrame {
        &self.frame
    }
}

#[cfg(test)]
#[path = "capture/tests.rs"]
mod tests;
