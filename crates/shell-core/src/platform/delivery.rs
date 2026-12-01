//! The gesture dispatch contract; only the Windows callback can attach a native layout.

use std::time::Instant;

use crate::input::{Event, TalkHeld};
#[cfg(windows)]
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;

/// Which check refused to re-arm a blocked shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The event came with no exact key-state read.
    Unread,
    /// A key other than the chord's was down, or a chord key wasn't.
    #[cfg(windows)]
    Chord,
    /// The foreground changed during the read.
    #[cfg(windows)]
    Foreground,
    /// The event's layout is no longer the foreground's.
    Layout,
}

impl Refusal {
    /// A gate run's diagnostic line for this refusal; it names no key.
    pub fn line(self) -> &'static str {
        match self {
            Self::Unread => "rearm refused check=unread",
            #[cfg(windows)]
            Self::Chord => "rearm refused check=chord",
            #[cfg(windows)]
            Self::Foreground => "rearm refused check=foreground",
            Self::Layout => "rearm refused check=layout",
        }
    }
}

#[cfg(not(windows))]
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static DETACHED_LAYOUT: std::cell::Cell<Option<fn() -> bool>> =
        const { std::cell::Cell::new(None) };
}

/// Off Windows, lets a test fixture say whether this thread has a current keyboard layout, which
/// [`EventTime::layout_current`] then reports.
#[cfg(not(windows))]
#[cfg(any(test, feature = "test-support"))]
pub fn detached_layout(current: fn() -> bool) {
    DETACHED_LAYOUT.set(Some(current));
}

/// When the native callback that carried an event began, for gesture timing.
#[derive(Clone, Copy, Debug)]
pub struct EventTime {
    /// When the native callback began.
    pub instant: Instant,
    /// The left Ctrl and left Alt still held, as a modifier release saw them.
    pub held: TalkHeld,
    /// Whether the event repeats a modifier that was already down.
    pub repeated_modifier: bool,
    /// Whether the edge gives back the talk keys' Esc hotkey, so ending waits for it.
    pub defer_terminal: bool,
    /// When a left modifier's press was queued, in keyboard ticks, when known.
    pub queued_press: Option<u64>,
    /// Which surface owns a plain Esc.
    pub speech_escape_owner: crate::escape::SpeechEscapeOwner,
    /// The exact key-state read a re-arm runs, when the event came with one.
    pub read_chord: Option<fn(Instant) -> Result<Instant, Refusal>>,
    /// The keyboard layout the event was read in.
    #[cfg(windows)]
    pub layout: Option<HKL>,
}

impl EventTime {
    /// An event whose callback began at `instant`, with nothing else known yet.
    pub fn new(instant: Instant) -> Self {
        Self {
            instant,
            held: TalkHeld::default(),
            repeated_modifier: false,
            defer_terminal: false,
            queued_press: None,
            speech_escape_owner: crate::escape::SpeechEscapeOwner::Outside,
            read_chord: None,
            #[cfg(windows)]
            layout: None,
        }
    }

    /// Whether the layout the event was read in is still the foreground's; an event read in no
    /// layout passes.
    #[cfg(windows)]
    pub fn layout_current(self) -> bool {
        self.layout
            .is_none_or(|layout| super::keys::raw::foreground_layout() == Some(layout))
    }

    /// Off Windows there's no layout to check, so this is false, unless a test fixture stands in
    /// for one.
    #[cfg(not(windows))]
    pub fn layout_current(self) -> bool {
        let _ = self;
        #[cfg(any(test, feature = "test-support"))]
        {
            DETACHED_LAYOUT.get().is_some_and(|current| current())
        }
        #[cfg(not(any(test, feature = "test-support")))]
        false
    }

    /// The time an exact key-state read re-arms at.
    ///
    /// # Errors
    /// The check that refused: no read came with the event, the read refused, or the layout moved.
    pub fn recovery_time(self) -> Result<Instant, Refusal> {
        let now = self.read_chord.ok_or(Refusal::Unread)?(self.instant)?;
        if self.layout_current() {
            Ok(now)
        } else {
            Err(Refusal::Layout)
        }
    }

    /// The event with `read` as its exact key-state read.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn with_keyboard_read(mut self, read: fn(Instant) -> Result<Instant, Refusal>) -> Self {
        self.read_chord = Some(read);
        self
    }

    /// The event with a press queued at `at` keyboard ticks.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn with_queued_press(mut self, at: u64) -> Self {
        self.queued_press = Some(at);
        self
    }
}

/// Reduces one gesture event at its callback time and returns the next deadline to arm.
pub type Deliver = Box<dyn Fn(Event, EventTime) -> Option<Instant>>;

#[cfg(all(test, windows))]
mod tests {
    use std::time::Instant;

    use super::{EventTime, HKL, Refusal};

    #[test]
    fn a_refused_rearm_names_the_check_that_refused() {
        let at = EventTime::new(Instant::now());
        assert_eq!(at.recovery_time(), Err(Refusal::Unread));
        assert_eq!(
            at.with_keyboard_read(|_| Err(Refusal::Chord))
                .recovery_time(),
            Err(Refusal::Chord)
        );
        let mut read = at.with_keyboard_read(Ok);
        assert_eq!(read.recovery_time(), Ok(at.instant));
        read.layout = Some(HKL(std::ptr::without_provenance_mut(usize::MAX)));
        assert_eq!(read.recovery_time(), Err(Refusal::Layout));
    }
}
