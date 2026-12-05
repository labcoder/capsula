//! The stage thread: what it holds, one turn of it, and the guard that ends it. It is portable:
//! the window, the wake and the timer come from `platform`, and every rule about time takes its
//! clock from the caller (docs/development/render.md).

use std::{
    sync::{Arc, mpsc::TryRecvError},
    thread,
    time::{Duration, Instant},
};

use kumochi_protocol::message::{LeaseGeneration, SceneId};

use super::{
    BuildInput, Built, Control, Cursor, Event, EventSink, Failure, FrameBuf, GeometryId, Gpu,
    GpuFailure, HostEnd, HostFailure, HostId, Inbox, Mesh, Open, OpenFailure, Opened, Outcome,
    Page, Part, Raster, Report, RequestId, Shape, Sheet, Show, Stack, Submission, Surface, Swap,
    Tick, View, extent,
    platform::{Signal, Timer, Window, Woke, dispatch, refresh, wait},
    show::Geometry,
};
use crate::limits::{GPU_BUDGET, MAX_IN_FLIGHT, PICTURES, UPLOADED};

/// What a turn leaves for the loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Turn {
    /// A frame was taken: look again before waiting.
    Again,
    /// Nothing is left to take: wait until the instant, or the signal.
    Idle(Option<Instant>),
    /// The owner is gone or the route failed: leave.
    End,
}

/// The one host the stage holds, until its window is proved gone.
struct Live {
    id: HostId,
    window: Window,
    surface: Option<Surface>,
    cover: Option<Cover>,
    ended: bool,
}

/// The lease a window is kept out of capture under, and the affinity the cover replaced. It has
/// no `Debug`: the affinity is the window's.
#[derive(Clone, Copy)]
struct Cover {
    lease: LeaseGeneration,
    prior: u32,
}

/// What a batch's build left: the parts taken, the geometry whose part failed, and whether the
/// device failed under an upload.
struct Took {
    taken: u32,
    failed: Option<(GeometryId, Failure)>,
    lost: bool,
}

/// A step the stage takes on the device or the window, as a test reads it back.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Present,
    Upload,
    Raster,
    Cover,
    Show,
    Hide,
    Release,
    Destroy,
}

/// A test's change to the window, and the step it is made at.
#[cfg(test)]
type Hook = (Step, fn(&Window));

#[cfg(test)]
thread_local! {
    /// The steps this thread's stage took, recorded only once a test sets it.
    pub(crate) static TRACE: std::cell::RefCell<Option<Vec<Step>>> =
        const { std::cell::RefCell::new(None) };
    /// A test's one change to the window: after its show, or just before its cover or hide.
    pub(crate) static HOOK: std::cell::Cell<Option<Hook>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn step(step: Step) {
    TRACE.with_borrow_mut(|trace| {
        if let Some(trace) = trace {
            trace.push(step);
        }
    });
}

/// The label raster: made on the first label, and once refused never made again.
enum Labels {
    Unmade,
    Ready(Box<Raster>),
    Refused,
}

/// Everything the stage thread owns. Fields drop in this order: the host and the geometries
/// before the device, and the route and the queues last.
pub(crate) struct Stage {
    live: Option<Live>,
    slots: [Option<Built>; UPLOADED],
    gpu: Option<Gpu>,
    /// How the stage opens its device: the system's choice, or the software adapter for a stage
    /// a test lent that adapter's device.
    open: fn(u64) -> Result<Gpu, GpuFailure>,
    show: Show,
    mesh: Mesh,
    sheet: Sheet,
    raster: Labels,
    /// The family labels are shaped in, the measure's.
    family: String,
    wanted: Option<Tick>,
    slept: bool,
    cut_short: bool,
    sink: Box<dyn EventSink>,
    inbox: Inbox,
    signal: Arc<Signal>,
    timer: Timer,
}

/// The thread's body: turns until the owner is gone, the route fails or the wait does. Dropping
/// the stage runs the guard.
pub(crate) fn run(inbox: Inbox, sink: Box<dyn EventSink>, signal: Arc<Signal>, family: String) {
    let Some(timer) = Timer::new() else {
        // With no timer nothing could be due on time, so the thread stops with nothing made; a
        // route that refuses this last event has nothing left to be told.
        let stopped = Report::Stopped {
            host: None,
            gone: true,
        };
        drop(sink.post(Event::report(&inbox, stopped)));
        return;
    };
    let mut stage = Stage::new(inbox, sink, signal, timer, family);
    loop {
        match stage.turn(&Instant::now) {
            Turn::Again => {}
            Turn::Idle(due) => {
                if stage.sleep(due, Instant::now()).is_none() {
                    break;
                }
            }
            Turn::End => break,
        }
    }
}

impl Stage {
    pub(crate) fn new(
        inbox: Inbox,
        sink: Box<dyn EventSink>,
        signal: Arc<Signal>,
        timer: Timer,
        family: String,
    ) -> Self {
        Self {
            live: None,
            slots: [const { None }; UPLOADED],
            gpu: None,
            open: Gpu::open,
            show: Show::new(),
            mesh: Mesh::new(),
            sheet: Sheet::new(),
            raster: Labels::Unmade,
            family,
            wanted: None,
            slept: false,
            cut_short: false,
            sink,
            inbox,
            signal,
            timer,
        }
    }

    /// Arms the timer for `due` and waits, on the device's watch too while one is held; what
    /// woke it, or none when the wait failed.
    pub(crate) fn sleep(&mut self, due: Option<Instant>, now: Instant) -> Option<Woke> {
        self.timer.arm(due, now);
        self.slept = true;
        wait(
            &self.signal,
            &mut self.timer,
            self.gpu.as_ref().map(Gpu::watch),
        )
    }

    /// One turn: the thread's messages, every control in the order sent, the holds that ran out,
    /// then at most one frame while the device has room for it, then a tick that is due with no
    /// frame to ride, then one read of the device before the wait.
    pub(crate) fn turn(&mut self, clock: &impl Fn() -> Instant) -> Turn {
        self.messages();
        while !self.cut_short {
            match self.inbox.control() {
                Ok(Control::Barrier {
                    request,
                    keep,
                    swap,
                }) => self.barrier(request, &keep, swap, clock),
                Ok(Control::Open {
                    request,
                    host,
                    open,
                }) => self.open(request, host, open),
                Ok(Control::Restack { request, host, to }) => self.restack(request, host, to),
                Ok(Control::Exclude {
                    request,
                    host,
                    lease,
                }) => self.exclude(request, host, lease),
                Ok(Control::Restore {
                    request,
                    host,
                    lease,
                }) => self.restore(request, host, lease),
                Ok(Control::Retire { request, host }) => self.retire(request, host),
                Ok(Control::Tick) => self.want(clock()),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Turn::End,
            }
        }
        if !self.cut_short && self.show.expire(clock()) && self.redraw() == Some(false) {
            self.end(HostEnd::Device);
        }
        #[cfg(test)]
        let flying = self.gpu.as_ref().map_or(0, Gpu::in_flight);
        let full = !self.cut_short && self.full();
        #[cfg(test)]
        count::turned(flying, u64::from(full));
        if !self.cut_short
            && !full
            && let Ok(submission) = self.inbox.frame()
        {
            self.frame(submission, clock);
            return if self.cut_short {
                Turn::End
            } else {
                Turn::Again
            };
        }
        if !self.cut_short {
            self.tick(clock());
            self.observe();
        }
        if self.cut_short {
            return Turn::End;
        }
        let retry = full.then(|| clock() + Duration::from_millis(1));
        let due = [
            self.wanted.map(|tick| tick.at),
            self.show.next_expiry(),
            retry,
        ];
        Turn::Idle(due.into_iter().flatten().min())
    }

    /// Whether the device still has [`MAX_IN_FLIGHT`] submissions unretired after one poll, so
    /// the turn takes no frame and drops nothing. A poll that finds the device lost ends the host.
    fn full(&mut self) -> bool {
        let Some(gpu) = self
            .gpu
            .as_mut()
            .filter(|gpu| gpu.in_flight() >= MAX_IN_FLIGHT)
        else {
            return false;
        };
        let polled = gpu.poll();
        let full = gpu.in_flight() >= MAX_IN_FLIGHT;
        if polled.is_err() {
            self.end(HostEnd::Device);
            return false;
        }
        full
    }

    /// Reads the device as the turn goes idle, after any frame's answer: the read that proves
    /// its rest, or finds it lost with nothing sent. A loss ends the host. Rest proved only now,
    /// as after an open whose refused configure had handed work, reaps a device no host holds.
    fn observe(&mut self) {
        let Some(gpu) = self.gpu.as_mut() else {
            return;
        };
        let unproved = !gpu.rested();
        let read = gpu.observe();
        let proved = unproved && gpu.rested();
        if read.is_err() {
            self.end(HostEnd::Device);
            self.shed();
        } else if proved {
            self.reap();
        }
    }

    /// Drops a device lost at rest with no surface left on it, so the next open makes a new one.
    /// Every geometry is back by then: a host's end and a retire give them up first.
    fn shed(&mut self) {
        if self.gpu.as_ref().is_some_and(Gpu::spent) {
            self.gpu = None;
        }
    }

    /// Dispatches this thread's messages, with a host or without. A host whose window went, or
    /// whose display no longer reads as it opened, ends here. The display is read only on a
    /// change the window noted, or once after a wait, as a backstop.
    fn messages(&mut self) {
        let seen = dispatch();
        let slept = std::mem::take(&mut self.slept);
        let Some(live) = &self.live else {
            return;
        };
        if seen.gone {
            self.end(HostEnd::Window);
        } else if !live.ended && (seen.display || slept) && live.window.moved() {
            self.end(HostEnd::Display);
        }
    }

    /// Hands a report with no lease to the route.
    fn post(&mut self, report: Report) {
        let event = Event::report(&self.inbox, report);
        self.deliver(event);
    }

    /// Hands an event to the route. A route that refuses one is never tried again, and the stage
    /// stops acting.
    fn deliver(&mut self, event: Event) {
        if !self.cut_short && self.sink.post(event).is_err() {
            self.cut_short = true;
        }
    }

    fn open(&mut self, request: RequestId, host: HostId, open: Open) {
        // The handle opens only once the last host is proved gone, so this answers what it leaves.
        let result = match self.live {
            Some(_) => Err(OpenFailure {
                kind: HostFailure::Window,
                gone: false,
            }),
            None => self.make(host, open),
        };
        self.reap();
        self.post(Report::Opened {
            request,
            host,
            result,
        });
    }

    /// The window and its visual, the device if there is none, the surface at the display's
    /// size, then `ready`. A failure destroys what was made and says whether a window is left;
    /// nothing was drawn to it.
    fn make(&mut self, id: HostId, open: Open) -> Result<Opened, OpenFailure> {
        self.mesh.reserve();
        let window = Window::open()?;
        let mut opened = window.opened();
        let Ok(surface) = self.surface(&window, opened.size) else {
            return Err(self.refuse(id, window, HostFailure::Device));
        };
        let cover = match ready(&window, open) {
            Ok(cover) => cover,
            Err(kind) => {
                #[cfg(test)]
                step(Step::Destroy);
                let failure = self.refuse(id, window, kind);
                #[cfg(test)]
                step(Step::Release);
                self.release(surface);
                return Err(failure);
            }
        };
        opened.excluded = cover.map(|cover| cover.lease);
        self.live = Some(Live {
            id,
            window,
            surface: Some(surface),
            cover,
            ended: false,
        });
        Ok(opened)
    }

    /// Destroys the window of a failed open and reads it once. A window that isn't gone stays
    /// held, ended, so a retire and the guard act on it and no other opens beside it.
    fn refuse(&mut self, id: HostId, mut window: Window, kind: HostFailure) -> OpenFailure {
        let gone = window.destroy();
        if !gone {
            self.live = Some(Live {
                id,
                window,
                surface: None,
                cover: None,
                ended: true,
            });
        }
        OpenFailure { kind, gone }
    }

    /// A surface on the kept device, or on a new one. A kept device lost at rest is dropped
    /// first, while its proof still stands: a configure would hand it work, fail and leave it
    /// kept for good.
    fn surface(&mut self, window: &Window, size: [u32; 2]) -> Result<Surface, GpuFailure> {
        self.shed();
        let gpu = match &mut self.gpu {
            Some(gpu) => gpu,
            gpu => gpu.insert((self.open)(GPU_BUDGET)?),
        };
        gpu.surface(window.visual(), size)
    }

    /// Gives a surface back through the device, the one way that doesn't poison, then drops a
    /// device that was lost at rest. A forgotten surface needs no report: every open from then
    /// on answers `Device`. There is one device per stage, so no other device's surface
    /// reaches here.
    fn release(&mut self, surface: Surface) {
        if let Some(gpu) = &mut self.gpu {
            drop(gpu.release_surface(surface));
        }
        self.shed();
    }

    /// Once an open or a retire has settled what holds a host, drops a device no host holds:
    /// lost at rest, or healthy at rest with no surface or geometry on it, so a stage with no
    /// host holds no device and the next open makes a new one. A device pinned by a forgotten
    /// surface, or one whose rest isn't proved, stays. The mesh's reservations and a made label
    /// raster go too, whatever the device does; the next open makes them again, and a refused
    /// raster stays refused.
    fn reap(&mut self) {
        let unheld = self.live.is_none() && self.slots.iter().all(Option::is_none);
        self.gpu
            .take_if(|gpu| gpu.spent() || (unheld && gpu.unused()));
        if unheld {
            self.mesh.release();
            if let Labels::Ready(_) = self.raster {
                self.raster = Labels::Unmade;
            }
        }
    }

    /// Places the held host again; any other host, or an ended one, reads `Wrong` untouched.
    fn restack(&mut self, request: RequestId, host: HostId, to: Open) {
        let stack = match &self.live {
            Some(live) if live.id == host && !live.ended => live.window.place(to.behind),
            _ => Stack::Wrong,
        };
        self.post(Report::Restacked {
            request,
            host,
            stack,
        });
    }

    /// Keeps the held host out of capture under `lease`, keeping the affinity it replaced. Covered
    /// already under that lease is a yes that keeps the first prior; under another lease, or for
    /// a host that isn't held or has ended, a no that touches nothing. A cover the window may
    /// hold with its prior not put back is a no that keeps the prior, so a restore can.
    fn exclude(&mut self, request: RequestId, host: HostId, lease: LeaseGeneration) {
        let ok = match &mut self.live {
            Some(live) if live.id == host && !live.ended => {
                if let Some(cover) = live.cover {
                    cover.lease == lease
                } else {
                    let (prior, ok) = match exclude(&live.window) {
                        Ok(prior) => (Some(prior), true),
                        Err(unsure) => (unsure, false),
                    };
                    live.cover = prior.map(|prior| Cover { lease, prior });
                    ok
                }
            }
            _ => false,
        };
        self.post(Report::Excluded {
            request,
            host,
            lease,
            ok,
        });
    }

    /// Puts back the affinity the held host's cover under `lease` replaced. With no cover under
    /// that lease, nothing of it is on the window, so it answers yes and touches nothing: an older
    /// lease's late restore never uncovers a newer one. A restore that doesn't read back keeps the
    /// cover, so it can be asked again.
    fn restore(&mut self, request: RequestId, host: HostId, lease: LeaseGeneration) {
        let ok = match &mut self.live {
            Some(live) if live.id == host => match live.cover {
                Some(cover) if cover.lease == lease => {
                    let restored = live.window.restore(cover.prior);
                    if restored {
                        live.cover = None;
                    }
                    restored
                }
                _ => true,
            },
            _ => true,
        };
        self.post(Report::Restored {
            request,
            host,
            lease,
            ok,
        });
    }

    /// A retire for a host the stage holds no window for touches nothing and answers gone.
    fn retire(&mut self, request: RequestId, host: HostId) {
        let gone = match self.live.take_if(|live| live.id == host) {
            Some(live) => self.teardown(live),
            None => true,
        };
        self.reap();
        self.post(Report::Retired {
            request,
            host,
            gone,
        });
    }

    /// Blanks, hides, gives the geometries and the surface back, destroys the window and reads
    /// once that it is gone. A failed blank or hide destroys the window before the release, the
    /// strongest blank there is, so nothing stays on screen through the release's wait. A window
    /// that isn't gone stays held, so no other opens beside it.
    fn teardown(&mut self, mut live: Live) -> bool {
        if !live.window.visual().blank() || !hide(&live.window) {
            #[cfg(test)]
            step(Step::Destroy);
            live.window.destroy();
        }
        self.give_up();
        if let Some(surface) = live.surface.take() {
            #[cfg(test)]
            step(Step::Release);
            self.release(surface);
        }
        #[cfg(test)]
        step(Step::Destroy);
        let gone = live.window.destroy();
        if !gone {
            live.ended = true;
            self.live = Some(live);
        }
        gone
    }

    /// The host ends unasked, once: blank, hide, give up its geometries and lists, then `Ended`. A
    /// failed blank or hide destroys the window; the surface waits for the retire.
    fn end(&mut self, why: HostEnd) {
        let Some(live) = self.live.as_mut().filter(|live| !live.ended) else {
            return;
        };
        live.ended = true;
        if !live.window.visual().blank() || !hide(&live.window) {
            #[cfg(test)]
            step(Step::Destroy);
            live.window.destroy();
        }
        let host = live.id;
        self.give_up();
        self.post(Report::Ended { host, why });
    }

    /// Every geometry goes back to the device, both lists empty and the unfinished mesh and
    /// label sheet are dropped.
    fn give_up(&mut self) {
        self.show.clear();
        self.cancel_build();
        self.release_unneeded();
    }

    /// Drops the unfinished build, the mesh's and its labels together, so neither keeps a part
    /// the other dropped: at a host's end, at a barrier and when a part fails.
    fn cancel_build(&mut self) {
        self.mesh.cancel();
        self.sheet.cancel();
        self.wipe_labels();
    }

    /// Forgets every placement and clears the page if a label may be on it. A raster not made
    /// yet is left unmade.
    fn wipe_labels(&mut self) {
        self.sheet.wipe();
        if let Labels::Ready(raster) = &mut self.raster {
            raster.wipe();
        }
    }

    /// Places and draws the labels of `part`, which the mesh has just taken, making the raster
    /// at the first label. Without a raster every label answers `Label`.
    fn labels(&mut self, batch: &BuildInput, part: Part<'_>) -> Result<(), Failure> {
        let texts = part
            .objects
            .iter()
            .filter_map(|object| batch.shapes(object))
            .flatten()
            .any(|shape| matches!(shape, Shape::Text { .. }));
        if texts && matches!(self.raster, Labels::Unmade) {
            #[cfg(test)]
            step(Step::Raster);
            self.raster = Raster::new(&self.family)
                .map_or(Labels::Refused, |raster| Labels::Ready(Box::new(raster)));
        }
        match &mut self.raster {
            Labels::Ready(raster) => raster.extend(&mut self.sheet, batch, part),
            _ => self
                .sheet
                .extend(batch, part, |_, _, _| Err(Failure::Label)),
        }
    }

    /// Every queued frame is answered `Dropped` before the receipt, so none is drawn after it.
    /// Then the unfinished mesh and label sheet are dropped, the keep-list and the swap cut the
    /// shown list, and the cut is presented. With no host to draw to nothing is presented, so
    /// `cleared` is false.
    fn barrier(
        &mut self,
        request: RequestId,
        keep: &[Option<SceneId>; PICTURES],
        swap: Option<Swap>,
        clock: &impl Fn() -> Instant,
    ) {
        while !self.cut_short
            && let Ok(submission) = self.inbox.frame()
        {
            self.drop_frame(submission, clock());
        }
        self.cancel_build();
        self.show.keep(keep, swap, clock());
        let shown = self.redraw();
        self.post(Report::Barrier {
            request,
            cleared: shown == Some(true),
        });
        if shown == Some(false) {
            self.end(HostEnd::Device);
        }
    }

    /// The host frames can be drawn to: live, not ended, with a surface on a device.
    fn drawing(&self) -> Option<HostId> {
        self.live
            .as_ref()
            .filter(|live| !live.ended && live.surface.is_some() && self.gpu.is_some())
            .map(|live| live.id)
    }

    /// Presents the shown list to the host when it can be drawn to, then gives back the
    /// geometries no list names. Whether Direct3D took it; none with no host to draw to.
    fn redraw(&mut self) -> Option<bool> {
        let shown = self.drawing().map(|_| self.present(Show::shown));
        self.release_unneeded();
        shown
    }

    /// Presents the list `pick` chooses with exactly the geometries it draws from. Whether
    /// Direct3D took it.
    fn present(&mut self, pick: fn(&Show) -> &FrameBuf) -> bool {
        #[cfg(test)]
        step(Step::Present);
        let Self {
            live,
            slots,
            gpu,
            show,
            ..
        } = self;
        let (Some(live), Some(gpu)) = (live.as_ref(), gpu.as_mut()) else {
            return false;
        };
        let Some(surface) = &live.surface else {
            return false;
        };
        let list = pick(show);
        let view = View {
            origin: [0.0; 2],
            scale: live.window.opened().scale,
        };
        let mut named = slots.iter().flatten().filter(|built| {
            list.pictures()
                .iter()
                .any(|picture| picture.geometry == built.geometry())
        });
        // shortcut: wgpu allocates inside every present (A2 counts 74 allocations and 43 frees a
        // frame on wgpu 29.0.4), so a frame isn't allocation-free; recount A2 on each wgpu upgrade.
        let Some(first) = named.next() else {
            return gpu.present(surface, list, &[], view).is_ok();
        };
        let mut lent = [first; UPLOADED];
        let mut used = 1;
        for (place, built) in lent[1..].iter_mut().zip(named) {
            *place = built;
            used += 1;
        }
        gpu.present(surface, list, &lent[..used], view).is_ok()
    }

    /// Gives back each geometry neither list draws from.
    fn release_unneeded(&mut self) {
        let Self {
            slots, gpu, show, ..
        } = self;
        for slot in slots {
            let unneeded =
                slot.take_if(|built| !show.geometries().any(|id| id == built.geometry()));
            if let (Some(built), Some(gpu)) = (unneeded, gpu.as_mut()) {
                // Only another device's geometry comes back, and every one here is this device's.
                drop(gpu.release_built(built));
            }
        }
    }

    /// One frame for the host it can be drawn to: unlist, present the cut first when a batch
    /// rides, build, compose, present the candidate, adopt it, give back what no list names and
    /// answer. A failed present or upload leaves nothing `Presented` and ends the host after the
    /// answer. A frame for any other host is dropped.
    fn frame(&mut self, submission: Submission, clock: &impl Fn() -> Instant) {
        if self.drawing() != Some(submission.host) {
            return self.drop_frame(submission, clock());
        }
        let Submission {
            host,
            id,
            buf,
            mut input,
        } = submission;
        let mut drawn =
            !(self.show.unlist(&buf, clock()) && input.is_some()) || self.redraw() == Some(true);
        let mut failed = None;
        let mut taken = None;
        if let Some(batch) = input.as_mut() {
            let took = if drawn {
                self.build(batch)
            } else {
                Took {
                    taken: 0,
                    failed: None,
                    lost: false,
                }
            };
            batch.wipe();
            drawn &= !took.lost;
            failed = took.failed;
            taken = Some(took.taken);
        }
        let mut outcomes = dropped(&buf);
        if drawn {
            let Self { show, slots, .. } = &mut *self;
            outcomes = show.compose(&buf, clock(), |geometry| {
                if slots
                    .iter()
                    .flatten()
                    .any(|built| built.geometry() == geometry)
                {
                    return Geometry::Built;
                }
                match failed {
                    Some((id, failure)) if id == geometry => Geometry::Failed(failure),
                    _ => Geometry::Absent,
                }
            });
            drawn = self.present(Show::candidate);
        }
        if drawn {
            self.show.adopt();
        } else {
            for outcome in outcomes.iter_mut().flatten() {
                if *outcome == Outcome::Presented {
                    *outcome = Outcome::Dropped;
                }
            }
        }
        self.release_unneeded();
        let at = clock();
        let tick = self.due(at);
        let report = Report::Frame {
            host,
            submission: id,
            at,
            outcomes,
            taken,
            tick,
        };
        let event = Event::frame(&self.inbox, report, buf, input);
        self.deliver(event);
        if !drawn {
            self.end(HostEnd::Device);
        }
    }

    /// Builds `batch`'s parts in order and stops at the first it can't take: one that doesn't
    /// continue what the mesh holds, one with no slot free, or one that fails, which cancels its
    /// build. A part of a geometry already built is taken and skipped.
    fn build(&mut self, batch: &BuildInput) -> Took {
        let mut took = Took {
            taken: 0,
            failed: None,
            lost: false,
        };
        for (id, part) in batch.parts() {
            if self
                .slots
                .iter()
                .flatten()
                .any(|built| built.geometry() == id)
            {
                took.taken += 1;
                continue;
            }
            let Some(free) = self.slots.iter().position(Option::is_none) else {
                break;
            };
            if part.from == Cursor::START {
                self.wipe_labels();
                self.mesh.begin(id);
                self.sheet.begin(id);
            }
            let extended = self
                .mesh
                .extend(batch)
                .and_then(|()| self.labels(batch, part))
                .and_then(|()| match part.to {
                    Some(_) => Ok(()),
                    None => self.mesh.finish().map(|()| self.sheet.finish()),
                });
            if let Err(failure) = extended {
                if failure != Failure::Order {
                    self.cancel_build();
                    took.failed = Some((id, failure));
                }
                break;
            }
            if part.to.is_none() {
                #[cfg(test)]
                step(Step::Upload);
                let placed = self.sheet.placed();
                let uploaded = self.gpu.as_mut().map(|gpu| match &self.raster {
                    Labels::Ready(raster) if !placed.is_empty() => raster
                        .page(extent(placed)[1], |pixels, stride| {
                            let page = Page {
                                placed,
                                pixels,
                                stride,
                            };
                            gpu.upload(&self.mesh, Some(page))
                        })
                        .ok_or(Failure::Label),
                    _ => Ok(gpu.upload(&self.mesh, None)),
                });
                self.wipe_labels();
                match uploaded {
                    Some(Ok(Ok(built))) => self.slots[free] = Some(built),
                    Some(Ok(Err(GpuFailure::Budget))) => {
                        took.failed = Some((id, Failure::Budget));
                        break;
                    }
                    Some(Err(failure)) => {
                        took.failed = Some((id, failure));
                        break;
                    }
                    _ => {
                        took.lost = true;
                        break;
                    }
                }
            }
            took.taken += 1;
        }
        took
    }

    /// Answers a frame the stage doesn't draw: each listed picture `Dropped`, the batch wiped with
    /// none of it taken, and both buffers home on the one report that carries leases.
    fn drop_frame(&mut self, submission: Submission, at: Instant) {
        let Submission {
            host,
            id,
            buf,
            mut input,
        } = submission;
        let outcomes = dropped(&buf);
        let taken = input.as_mut().map(|batch| {
            batch.wipe();
            0
        });
        let tick = self.due(at);
        let report = Report::Frame {
            host,
            submission: id,
            at,
            outcomes,
            taken,
            tick,
        };
        let event = Event::frame(&self.inbox, report, buf, input);
        self.deliver(event);
    }

    /// Wants a tick at the compositor's next refresh, or a sixtieth of a second on when its clock
    /// can't be read.
    fn want(&mut self, now: Instant) {
        self.wanted = Some(match refresh(now) {
            Some((at, period)) => Tick {
                at,
                interval: Some(period),
            },
            None => Tick {
                at: now + Duration::from_micros(16_667),
                interval: None,
            },
        });
    }

    /// The wanted tick, taken if it is due at `at`.
    fn due(&mut self, at: Instant) -> Option<Tick> {
        self.wanted.take_if(|tick| tick.at <= at)
    }

    /// A due tick with no frame to ride on.
    fn tick(&mut self, at: Instant) {
        if let Some(tick) = self.due(at) {
            self.post(Report::Tick(tick));
        }
    }
}

/// Every picture `buf` lists answers `Dropped`.
fn dropped(buf: &FrameBuf) -> [Option<Outcome>; PICTURES] {
    let mut outcomes = [None; PICTURES];
    for outcome in outcomes.iter_mut().take(buf.pictures().len()) {
        *outcome = Some(Outcome::Dropped);
    }
    outcomes
}

#[cfg(all(test, windows))]
impl Stage {
    /// Puts in the device the stage opens hosts on, before its first open. A stage lent the
    /// software adapter's device opens that adapter again once this device is dropped.
    pub(crate) fn lend(&mut self, gpu: Gpu) {
        if gpu.on_cpu() {
            self.open = Gpu::software;
        }
        self.gpu = Some(gpu);
    }

    /// The label sheet, and the page once the raster is made.
    pub(crate) fn label_page(&self) -> (&Sheet, Option<Vec<u8>>) {
        let page = match &self.raster {
            Labels::Ready(raster) => raster.read(),
            _ => None,
        };
        (&self.sheet, page)
    }

    /// Makes every later lock of the made raster's page answer a refusal.
    pub(crate) fn refuse_lock(&mut self) {
        if let Labels::Ready(raster) = &mut self.raster {
            raster.refuse_lock();
        }
    }

    /// The bytes the mesh reserves.
    pub(crate) fn mesh_reserved(&self) -> usize {
        self.mesh.reserved()
    }

    /// The device, while the stage keeps one.
    pub(crate) fn device(&mut self) -> Option<&mut Gpu> {
        self.gpu.as_mut()
    }

    /// The held host's window.
    pub(crate) fn window(&mut self) -> Option<&mut Window> {
        self.live.as_mut().map(|live| &mut live.window)
    }

    /// The device, the host's surface and the geometry slots, for a test to present directly.
    pub(crate) fn direct(&mut self) -> (&mut Gpu, &Surface, &[Option<Built>; UPLOADED]) {
        let live = self.live.as_ref().expect("a live host");
        (
            self.gpu.as_mut().expect("a device"),
            live.surface.as_ref().expect("a surface"),
            &self.slots,
        )
    }
}

/// Shows the window, as a test reads the step back.
fn show(window: &Window) -> bool {
    #[cfg(test)]
    step(Step::Show);
    window.show()
}

/// Covers the window, as a test reads the step back.
fn exclude(window: &Window) -> Result<u32, Option<u32>> {
    #[cfg(test)]
    step(Step::Cover);
    #[cfg(test)]
    hook(Step::Cover, window);
    window.exclude()
}

/// Attaches and commits, places, covers under the lease when one is given, shows and reads the
/// place back, in that order: the first step that can't be confirmed fails the open, so a host is
/// never shown before it is covered.
fn ready(window: &Window, open: Open) -> Result<Option<Cover>, HostFailure> {
    if !window.visual().attach() {
        return Err(HostFailure::Window);
    }
    if window.place(open.behind) == Stack::Wrong {
        return Err(HostFailure::Stack);
    }
    let cover = match open.lease {
        Some(lease) => Some(Cover {
            lease,
            prior: exclude(window).map_err(|_| HostFailure::Exclusion)?,
        }),
        None => None,
    };
    if !show(window) {
        return Err(HostFailure::Window);
    }
    #[cfg(test)]
    hook(Step::Show, window);
    // A show may move a window in the order, so the place is read again after it.
    if window.stack(open.behind) == Stack::Wrong {
        return Err(HostFailure::Stack);
    }
    Ok(cover)
}

/// Hides the window, as a test reads the step back.
fn hide(window: &Window) -> bool {
    #[cfg(test)]
    step(Step::Hide);
    #[cfg(test)]
    hook(Step::Hide, window);
    window.hide()
}

/// Makes the test's change if it was set for this step.
#[cfg(test)]
fn hook(at: Step, window: &Window) {
    if let Some((on, change)) = HOOK.get()
        && on == at
    {
        HOOK.set(None);
        change(window);
    }
}

/// The guard, for every way the thread ends: it retires the host as a retire does, then posts
/// `Stopped` through the stage's own inbox unless the route is what failed. An unwind destroys
/// the window only, since a panic may have left the device in doubt.
impl Drop for Stage {
    fn drop(&mut self) {
        let (host, gone) = match self.live.take() {
            None => (None, true),
            Some(live) if !thread::panicking() => (Some(live.id), self.teardown(live)),
            Some(mut live) => (Some(live.id), live.window.destroy()),
        };
        self.post(Report::Stopped { host, gone });
    }
}

/// What every stage in a test process did, for the measurement to read.
#[cfg(test)]
pub(crate) mod count {
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Turns that reached the frame take.
    pub(crate) static TURNS: AtomicU64 = AtomicU64::new(0);
    /// The most submissions a turn found unretired.
    pub(crate) static MOST: AtomicU64 = AtomicU64::new(0);
    /// Turns that found the device at the in-flight limit.
    pub(crate) static FULL: AtomicU64 = AtomicU64::new(0);

    pub(super) fn turned(in_flight: u64, full: u64) {
        TURNS.fetch_add(1, Ordering::Relaxed);
        MOST.fetch_max(in_flight, Ordering::Relaxed);
        FULL.fetch_add(full, Ordering::Relaxed);
    }
}
