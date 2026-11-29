//! The stage thread: what it holds, one turn of it, and the guard that ends it. It is portable:
//! the window, the wake and the timer come from `platform`, and every rule about time takes its
//! clock from the caller. In this part every frame is answered `Dropped`; drawing comes next
//! (docs/development/render.md).

use std::{
    sync::{Arc, mpsc::TryRecvError},
    thread,
    time::{Duration, Instant},
};

use super::{
    Control, Event, EventSink, Gpu, GpuFailure, HostEnd, HostFailure, HostId, Inbox, OpenFailure,
    Opened, Outcome, Report, RequestId, Submission, Surface, Tick,
    platform::{Signal, Timer, Window, Woke, dispatch, refresh, wait},
};
use crate::limits::{GPU_BUDGET, PICTURES};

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
    ended: bool,
}

/// Everything the stage thread owns. Fields drop in this order: the host before the device, and
/// the route and the queues last.
pub(crate) struct Stage {
    live: Option<Live>,
    gpu: Option<Gpu>,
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
#[expect(dead_code, reason = "the stage thread, not yet started")]
pub(crate) fn run(inbox: Inbox, sink: Box<dyn EventSink>, signal: Arc<Signal>) {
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
    let mut stage = Stage::new(inbox, sink, signal, timer);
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
    ) -> Self {
        Self {
            live: None,
            gpu: None,
            wanted: None,
            slept: false,
            cut_short: false,
            sink,
            inbox,
            signal,
            timer,
        }
    }

    /// Arms the timer for `due` and waits; what woke it, or none when the wait failed.
    pub(crate) fn sleep(&mut self, due: Option<Instant>, now: Instant) -> Option<Woke> {
        self.timer.arm(due, now);
        self.slept = true;
        wait(&self.signal, &mut self.timer)
    }

    /// One turn: the thread's messages, every control in the order sent, then at most one frame,
    /// then a tick that is due with no frame to ride.
    pub(crate) fn turn(&mut self, clock: &impl Fn() -> Instant) -> Turn {
        self.messages();
        while !self.cut_short {
            match self.inbox.control() {
                Ok(Control::Barrier { request, .. }) => self.barrier(request, clock),
                Ok(Control::Open { request, host }) => self.open(request, host),
                Ok(Control::Retire { request, host }) => self.retire(request, host),
                Ok(Control::Tick) => self.want(clock()),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Turn::End,
            }
        }
        if !self.cut_short
            && let Ok(submission) = self.inbox.frame()
        {
            self.drop_frame(submission, clock());
            return if self.cut_short {
                Turn::End
            } else {
                Turn::Again
            };
        }
        if !self.cut_short {
            self.tick(clock());
        }
        if self.cut_short {
            return Turn::End;
        }
        Turn::Idle(self.wanted.map(|tick| tick.at))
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

    fn open(&mut self, request: RequestId, host: HostId) {
        // The handle opens only once the last host is proved gone, so this answers what it leaves.
        let result = match self.live {
            Some(_) => Err(OpenFailure {
                kind: HostFailure::Window,
                gone: false,
            }),
            None => self.make(host),
        };
        self.post(Report::Opened {
            request,
            host,
            result,
        });
    }

    /// The window and its visual, the device if there is none, the surface at the display's
    /// size, then attach and commit. A failure destroys what was made and says whether a window
    /// is left.
    fn make(&mut self, id: HostId) -> Result<Opened, OpenFailure> {
        let window = Window::open()?;
        let opened = window.opened();
        let Ok(surface) = self.surface(&window, opened.size) else {
            return Err(self.refuse(id, window, HostFailure::Device));
        };
        if !window.visual().attach() {
            self.release(surface);
            return Err(self.refuse(id, window, HostFailure::Window));
        }
        self.live = Some(Live {
            id,
            window,
            surface: Some(surface),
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
                ended: true,
            });
        }
        OpenFailure { kind, gone }
    }

    fn surface(&mut self, window: &Window, size: [u32; 2]) -> Result<Surface, GpuFailure> {
        let gpu = match &mut self.gpu {
            Some(gpu) => gpu,
            gpu => gpu.insert(Gpu::open(GPU_BUDGET)?),
        };
        gpu.surface(window.visual(), size)
    }

    /// Gives a surface back through the device, the one way that doesn't poison. A forgotten
    /// surface needs no report: every open from then on answers `Device`. There is one device
    /// per stage, so no other device's surface reaches here.
    fn release(&mut self, surface: Surface) {
        if let Some(gpu) = &mut self.gpu {
            drop(gpu.release_surface(surface));
        }
    }

    /// A retire for a host the stage holds no window for touches nothing and answers gone.
    fn retire(&mut self, request: RequestId, host: HostId) {
        let gone = match self.live.take_if(|live| live.id == host) {
            Some(live) => self.teardown(live),
            None => true,
        };
        self.post(Report::Retired {
            request,
            host,
            gone,
        });
    }

    /// Blanks, gives the surface back, destroys the window and reads once that it is gone. A
    /// window that isn't stays held, so no other opens beside it.
    fn teardown(&mut self, mut live: Live) -> bool {
        if !live.window.visual().blank() {
            live.window.destroy();
        }
        if let Some(surface) = live.surface.take() {
            self.release(surface);
        }
        let gone = live.window.destroy();
        if !gone {
            live.ended = true;
            self.live = Some(live);
        }
        gone
    }

    /// The host ends unasked, once: blank, then `Ended`. A failed blank destroys the window; the
    /// surface waits for the retire.
    fn end(&mut self, why: HostEnd) {
        let Some(live) = self.live.as_mut().filter(|live| !live.ended) else {
            return;
        };
        live.ended = true;
        if !live.window.visual().blank() {
            live.window.destroy();
        }
        let host = live.id;
        self.post(Report::Ended { host, why });
    }

    /// Every queued frame is answered `Dropped` before the receipt, so none is drawn after it.
    /// Nothing is presented yet, so no cut picture is on screen.
    fn barrier(&mut self, request: RequestId, clock: &impl Fn() -> Instant) {
        while !self.cut_short
            && let Ok(submission) = self.inbox.frame()
        {
            self.drop_frame(submission, clock());
        }
        self.post(Report::Barrier {
            request,
            cleared: false,
        });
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
        let mut outcomes = [None; PICTURES];
        for outcome in outcomes.iter_mut().take(buf.pictures().len()) {
            *outcome = Some(Outcome::Dropped);
        }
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

#[cfg(all(test, windows))]
impl Stage {
    /// Puts in the device the stage opens hosts on, before its first open.
    pub(crate) fn lend(&mut self, gpu: Gpu) {
        self.gpu = Some(gpu);
    }

    /// The held host's window.
    pub(crate) fn window(&mut self) -> Option<&mut Window> {
        self.live.as_mut().map(|live| &mut live.window)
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
