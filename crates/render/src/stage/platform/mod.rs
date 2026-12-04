//! What the stage side needs from the system, one set of names on every system: a compositor
//! visual of the stage thread, the surface wgpu makes on it, whether Direct3D removed a device,
//! the watch that wakes the stage thread when a device finished its work or is gone,
//! and the stage thread's host: its wake, timer and wait, its messages, the refresh, and the
//! host window; DirectWrite's shaping for the owner side's measure; and the label raster.
//! Every unsafe block of the stage side, and the measure's, lives here.

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "the compositor, the Direct3D calls wgpu doesn't wrap, a device's marker fence, the \
              stage thread's event, timer, wait, message and window calls, and DirectWrite's \
              layout for the measure"
)]
mod windows;

#[cfg(not(windows))]
pub(crate) use self::host::{Signal, Timer, Window, dispatch, refresh, wait};
#[cfg(all(test, windows))]
pub(crate) use self::windows::{Gate, join, leave, probe, read_source, remove, swap_chain};
#[cfg(windows)]
pub(crate) use self::windows::{Raster, Shaper, Visual, Watch, removed, surface};
#[cfg(windows)]
pub(crate) use self::windows::{Signal, Timer, Window, dispatch, refresh, wait};

/// What woke the stage thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Woke {
    /// The signal was raised.
    Signal,
    /// The timer fired.
    Timer,
    /// The watched device reached a marker or was removed: there is something to read.
    #[cfg_attr(
        not(windows),
        expect(dead_code, reason = "only Windows has a device to watch")
    )]
    Device,
    /// The thread's queue has a message.
    #[cfg_attr(
        not(windows),
        expect(dead_code, reason = "only Windows' wait wakes for messages")
    )]
    Messages,
}

/// What the thread's host window noted since the last dispatch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Seen {
    /// The display's size or scale may have changed.
    pub(crate) display: bool,
    /// The window was destroyed.
    pub(crate) gone: bool,
}

/// The face a label is measured in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Weight {
    Regular,
    Bold,
}

/// Without DirectWrite there is no shaper: no value of this type is ever made, so every measure
/// is refused.
#[cfg(not(windows))]
pub(crate) enum Shaper {}

#[cfg(not(windows))]
impl Shaper {
    /// None: this system has no shaper.
    pub(crate) fn new(_: &str) -> Option<Self> {
        None
    }

    /// Never reached: no shaper exists.
    pub(crate) fn line(&self, _: Weight, _: f32) -> f32 {
        match *self {}
    }

    /// Never reached: no shaper exists.
    pub(crate) fn covers(&self, _: &[u16], _: Weight) -> bool {
        match *self {}
    }

    /// Never reached: no shaper exists.
    pub(crate) fn measure(
        &mut self,
        _: &[u16],
        _: f32,
        _: Weight,
        _: Option<f32>,
    ) -> Option<[f32; 2]> {
        match *self {}
    }
}

/// Without Direct2D there is no label raster: no value of this type is ever made, so the first
/// label of every geometry answers `Label`.
#[cfg(not(windows))]
pub(crate) enum Raster {}

#[cfg(not(windows))]
impl Raster {
    /// None: this system has no raster.
    pub(crate) fn new(_: &str) -> Option<Self> {
        None
    }

    /// Never reached: no raster exists.
    pub(crate) fn extend(
        &mut self,
        _: &mut super::Sheet,
        _: &super::BuildInput,
        _: super::Part<'_>,
    ) -> Result<(), super::Failure> {
        match *self {}
    }

    /// Never reached: no raster exists.
    pub(crate) fn wipe(&mut self) {
        match *self {}
    }

    /// Never reached: no raster exists.
    pub(crate) fn page<T>(&self, _: u16, _: impl FnOnce(&[u8], u32) -> T) -> Option<T> {
        match *self {}
    }
}

/// Without a compositor in this build there is no visual: no value of this type is ever made.
#[cfg(not(windows))]
#[derive(Debug)]
pub(crate) enum Visual {}

#[cfg(not(windows))]
impl Visual {
    /// Never reached: no visual exists.
    pub(crate) fn attach(&self) -> bool {
        match *self {}
    }

    /// Never reached: no visual exists.
    pub(crate) fn blank(&self) -> bool {
        match *self {}
    }
}

/// None: no visual exists on this system to make a surface on.
#[cfg(not(windows))]
pub(crate) fn surface(_: &wgpu::Instance, _: &Visual) -> Option<wgpu::Surface<'static>> {
    None
}

/// True: with no Direct3D on this system, nothing can show the device is still there.
#[cfg(not(windows))]
pub(crate) fn removed(_: &wgpu::Device) -> bool {
    true
}

/// Without Direct3D there is no device to watch: no value of this type is ever made, so no
/// device opens.
#[cfg(not(windows))]
pub(crate) enum Watch {}

#[cfg(not(windows))]
impl Watch {
    /// None: this system has no watch.
    pub(crate) fn new(_: &wgpu::Device) -> Option<Self> {
        None
    }

    /// Never reached: no watch exists.
    pub(crate) fn mark(&mut self) -> bool {
        match *self {}
    }

    /// Never reached: no watch exists.
    pub(crate) fn reached(&self) -> Option<bool> {
        match *self {}
    }
}

/// Off Windows the signal, the timer and the wait are std's, so the stage thread's loop is the
/// same code, and every open answers `Window` with nothing left.
#[cfg(not(windows))]
mod host {
    use std::{
        sync::{Condvar, Mutex, PoisonError},
        time::{Duration, Instant},
    };

    use kumochi_protocol::geometry::WindowRef;

    use super::{Seen, Visual, Watch, Woke};
    use crate::stage::{HostFailure, OpenFailure, Opened, Stack};

    /// The stage thread's wake: a raised flag and the condition it is waited on with.
    pub(crate) struct Signal {
        raised: Mutex<bool>,
        ready: Condvar,
    }

    impl Signal {
        #[expect(
            clippy::unnecessary_wraps,
            reason = "Windows' signature, where the system can refuse"
        )]
        /// A new flag, lowered.
        pub(crate) fn new() -> Option<Self> {
            Some(Self {
                raised: Mutex::new(false),
                ready: Condvar::new(),
            })
        }

        /// Raises the flag and wakes the wait.
        pub(crate) fn raise(&self) {
            *self.raised.lock().unwrap_or_else(PoisonError::into_inner) = true;
            self.ready.notify_one();
        }
    }

    /// The one due the wait sleeps until.
    pub(crate) struct Timer {
        due: Option<Instant>,
    }

    impl Timer {
        #[expect(
            clippy::unnecessary_wraps,
            reason = "Windows' signature, where the system can refuse"
        )]
        /// A timer with nothing due.
        pub(crate) fn new() -> Option<Self> {
            Some(Self { due: None })
        }

        /// Keeps `due` for the wait, or none.
        pub(crate) fn arm(&mut self, due: Option<Instant>, _: Instant) {
            self.due = due;
        }
    }

    /// Sleeps until the signal is raised or the due passes; a timer wake forgets the due. No
    /// watch exists to wake it.
    pub(crate) fn wait(signal: &Signal, timer: &mut Timer, _: Option<&Watch>) -> Option<Woke> {
        let mut raised = signal.raised.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if std::mem::take(&mut *raised) {
                return Some(Woke::Signal);
            }
            let Some(due) = timer.due else {
                raised = signal
                    .ready
                    .wait(raised)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            let left = due.saturating_duration_since(Instant::now());
            if left.is_zero() {
                timer.due = None;
                return Some(Woke::Timer);
            }
            raised = signal
                .ready
                .wait_timeout(raised, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Nothing: no window exists to note anything.
    pub(crate) fn dispatch() -> Seen {
        Seen::default()
    }

    /// None: there is no compositor to read.
    pub(crate) fn refresh(_: Instant) -> Option<(Instant, Duration)> {
        None
    }

    /// No value of this type is ever made.
    pub(crate) enum Window {}

    impl Window {
        /// Always `Window`, with nothing left.
        pub(crate) fn open() -> Result<Self, OpenFailure> {
            Err(OpenFailure {
                kind: HostFailure::Window,
                gone: true,
            })
        }

        /// Never reached: no window exists.
        pub(crate) fn visual(&self) -> &Visual {
            match *self {}
        }

        /// Never reached: no window exists.
        pub(crate) fn opened(&self) -> Opened {
            match *self {}
        }

        /// Never reached: no window exists.
        pub(crate) fn moved(&self) -> bool {
            match *self {}
        }

        /// Never reached: no window exists.
        pub(crate) fn place(&self, _: Option<WindowRef>) -> Stack {
            match *self {}
        }

        /// Never reached: no window exists.
        pub(crate) fn stack(&self, _: Option<WindowRef>) -> Stack {
            match *self {}
        }

        /// Never reached: no window exists.
        pub(crate) fn show(&self) -> bool {
            match *self {}
        }

        /// Never reached: no window exists.
        pub(crate) fn hide(&self) -> bool {
            match *self {}
        }

        /// Never reached: no window exists.
        pub(crate) fn exclude(&self) -> Result<u32, Option<u32>> {
            match *self {}
        }

        /// Never reached: no window exists.
        pub(crate) fn restore(&self, _: u32) -> bool {
            match *self {}
        }

        /// Never reached: no window exists.
        pub(crate) fn destroy(&mut self) -> bool {
            match *self {}
        }
    }
}
