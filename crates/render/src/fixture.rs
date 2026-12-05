//! A fake stage for other crates' tests: a real [`Painter`] whose stage thread is a [`Stage`]
//! answering on the test's own thread, so a host shell's pump can be driven without a device.

use std::time::{Duration, Instant};

use kumochi_protocol::geometry::WindowRef;

use crate::{
    Event, HostId, Opened, Outcome, Painter, Renderer, Report, RequestId, Tick,
    limits::PICTURES,
    stage::{Control, Inbox},
};

/// The kind of request the painter sent, with the ids its answer must quote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    /// Open the one host.
    Open {
        /// The host to open.
        host: HostId,
        /// The request its answer quotes.
        request: RequestId,
        /// The window it opens behind.
        behind: Option<WindowRef>,
    },
    /// Place the host behind another window.
    Restack {
        /// The host to place.
        host: HostId,
        /// The request its answer quotes.
        request: RequestId,
        /// The window it goes behind.
        behind: Option<WindowRef>,
    },
    /// Retire the host.
    Retire {
        /// The host to retire.
        host: HostId,
        /// The request its answer quotes.
        request: RequestId,
    },
    /// Drop queued frames and present the cut.
    Barrier {
        /// The request its answer quotes.
        request: RequestId,
    },
    /// One tick at the next refresh.
    Tick,
    /// An exclude or restore.
    Other,
}

/// The stage's end of one painter's queues.
#[derive(Debug)]
pub struct Stage {
    inbox: Inbox,
}

/// A painter and the fake stage that reads its queues.
#[must_use]
pub fn painter() -> (Painter, Stage) {
    let (renderer, inbox) = Renderer::linked(|| {});
    (Painter::with(renderer), Stage { inbox })
}

/// A painter whose stage is gone: its first send closes it.
#[must_use]
pub fn closed() -> Painter {
    let (renderer, inbox) = Renderer::linked(|| {});
    drop(inbox);
    Painter::with(renderer)
}

impl Stage {
    /// Every request queued, oldest first.
    #[must_use]
    pub fn controls(&self) -> Vec<Asked> {
        let asked = std::iter::from_fn(|| self.inbox.control().ok()).map(|control| match control {
            Control::Open {
                host,
                request,
                open,
            } => Asked::Open {
                host,
                request,
                behind: open.behind,
            },
            Control::Restack { host, request, to } => Asked::Restack {
                host,
                request,
                behind: to.behind,
            },
            Control::Retire { request, host } => Asked::Retire { host, request },
            Control::Barrier { request, .. } => Asked::Barrier { request },
            Control::Tick => Asked::Tick,
            Control::Exclude { .. } | Control::Restore { .. } => Asked::Other,
        });
        asked.collect()
    }

    /// `host` opened on an 8 by 8 display at scale 1.
    pub fn opened(&self, host: HostId, request: RequestId) -> Event {
        self.opened_at(host, request, 1.0)
    }

    /// `host` opened on an 8 by 8 display at `scale`.
    pub fn opened_at(&self, host: HostId, request: RequestId, scale: f32) -> Event {
        let result = Ok(Opened {
            scale,
            size: [8, 8],
            excluded: None,
        });
        let report = Report::Opened {
            request,
            host,
            result,
        };
        Event::report(&self.inbox, report)
    }

    /// The answer to the oldest queued frame, every listed picture earning `outcome` and every
    /// part of a batch that rode built, with `tick` riding along; none with no frame queued.
    ///
    /// # Panics
    /// Never: a batch holds at most [`PICTURES`] parts.
    #[must_use]
    pub fn answer(&self, outcome: Outcome, tick: Option<Tick>) -> Option<Event> {
        let frame = self.inbox.frame().ok()?;
        let mut outcomes = [None; PICTURES];
        for (place, _) in outcomes.iter_mut().zip(frame.buf.pictures()) {
            *place = Some(outcome);
        }
        let taken = frame
            .input
            .as_ref()
            .map(|batch| u32::try_from(batch.parts().count()).expect("a batch's parts fit"));
        let report = Report::Frame {
            host: frame.host,
            submission: frame.id,
            at: Instant::now(),
            outcomes,
            taken,
            tick,
        };
        Some(Event::frame(&self.inbox, report, frame.buf, frame.input))
    }

    /// The barrier `request` was taken and its cut presented.
    pub fn cleared(&self, request: RequestId) -> Event {
        let report = Report::Barrier {
            request,
            cleared: true,
        };
        Event::report(&self.inbox, report)
    }

    /// Any other report, as the stage would post it.
    pub fn report(&self, report: Report) -> Event {
        Event::report(&self.inbox, report)
    }

    /// A tick due now.
    pub fn tick(&self, interval: Option<Duration>) -> Event {
        let tick = Tick {
            at: Instant::now(),
            interval,
        };
        Event::report(&self.inbox, Report::Tick(tick))
    }
}
