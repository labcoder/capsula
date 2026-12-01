//! The shell's side of shell-core's keyboard dispatcher: which window owns a plain Esc, where test
//! and recorder builds note skipped re-arms, and the tests' raw-key adapters.

use std::ops::Deref;

use kumochi_shell_core::platform::keys::dispatch;
#[cfg(test)]
use windows::Win32::Foundation::HANDLE;
#[cfg(test)]
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
#[cfg(test)]
use windows::Win32::UI::Input::RAWKEYBOARD;
#[cfg(test)]
use windows::Win32::UI::WindowsAndMessaging::RI_KEY_BREAK;

use super::presence::foreground_owns_escape;
#[cfg(test)]
use crate::input::{Edge, Event, Key};
#[cfg(test)]
use crate::platform::{Deliver, EventTime};

/// Shell-core's keyboard state with the shell's hooks in place.
pub(super) struct Keys(dispatch::Keys);

impl Default for Keys {
    fn default() -> Self {
        #[cfg(any(test, feature = "gate-recorder"))]
        let note: Option<fn(&'static str)> = Some(crate::platform::rearm_note);
        #[cfg(not(any(test, feature = "gate-recorder")))]
        let note = None;
        Self(dispatch::Keys::new(foreground_owns_escape, note))
    }
}

impl Deref for Keys {
    type Target = dispatch::Keys;

    fn deref(&self) -> &dispatch::Keys {
        &self.0
    }
}

#[cfg(test)]
pub(crate) fn with_raw_modifiers(deliver: Deliver) -> Deliver {
    let keys = Keys::default();
    Box::new(move |event, mut at| {
        let raw = match event {
            Event::Key {
                key: Key::LeftControl | Key::LeftAlt,
                edge,
            } => {
                let make = if matches!(
                    event,
                    Event::Key {
                        key: Key::LeftControl,
                        ..
                    }
                ) {
                    0x1D
                } else {
                    0x38
                };
                (
                    HANDLE(std::ptr::without_provenance_mut(1)),
                    RAWKEYBOARD {
                        MakeCode: make,
                        Flags: if edge == Edge::Up {
                            u16::try_from(RI_KEY_BREAK).unwrap()
                        } else {
                            0
                        },
                        ..Default::default()
                    },
                )
            }
            Event::Reset | Event::Escape => {
                keys.reset_for_test();
                return deliver(event, at);
            }
            _ => return deliver(event, at),
        };
        let (event, _) =
            keys.input_for_test(raw, &mut at, Some(HKL(std::ptr::without_provenance_mut(1))))?;
        deliver(event, at)
    })
}

#[cfg(test)]
pub(crate) fn with_raw_keys(deliver: &Deliver) -> impl Fn(usize, u16, Edge, EventTime) + '_ {
    let keys = Keys::default();
    move |device, make, edge, mut at| {
        let raw = RAWKEYBOARD {
            MakeCode: make,
            Flags: if edge == Edge::Up {
                u16::try_from(RI_KEY_BREAK).unwrap()
            } else {
                0
            },
            ..Default::default()
        };
        if let Some((event, _)) = keys.input_for_test(
            (HANDLE(std::ptr::without_provenance_mut(device)), raw),
            &mut at,
            Some(HKL(std::ptr::without_provenance_mut(1))),
        ) {
            deliver(event, at);
        }
    }
}

#[cfg(test)]
mod tests {
    use async_channel::Receiver;
    use kumochi_shell_core::platform::screen_watch::{self, Changed};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{WM_INPUT, WM_WTSSESSION_CHANGE};

    use crate::input::{Event, PhysicalKey, TalkHeld};
    use crate::platform::PresenceEvent;

    fn raw_with_layout(
        keys: &super::Keys,
        device: usize,
        make: u16,
        flags: u32,
        queued: u64,
        layout: impl FnOnce() -> Option<super::HKL>,
    ) -> Option<(Event, Option<PhysicalKey>, super::EventTime)> {
        let mut time = super::EventTime::new(std::time::Instant::now()).with_queued_press(queued);
        keys.input_for_test(
            (
                super::HANDLE(std::ptr::without_provenance_mut(device)),
                super::RAWKEYBOARD {
                    MakeCode: make,
                    Flags: u16::try_from(flags).unwrap(),
                    ..Default::default()
                },
            ),
            &mut time,
            layout(),
        )
        .map(|(event, identity)| (event, identity, time))
    }

    #[test]
    fn a_key_that_first_sees_a_new_layout_dates_the_makes_before_it() {
        use kumochi_shell_core::platform::keyboard_ticks;

        let (lines, recorded) = async_channel::unbounded();
        crate::platform::listen_rearm(lines);
        let keys = super::Keys::default();
        let up = super::RI_KEY_BREAK;
        let press = |make, flags, queued, at| {
            raw_with_layout(&keys, 1, make, flags, queued, move || {
                Some(super::HKL(std::ptr::without_provenance_mut(at)))
            })
        };
        let before = keyboard_ticks();
        assert!(press(0x10, 0, u64::MAX, 1).unwrap().1.is_none());
        assert!(press(0x10, up, u64::MAX, 1).is_some());
        assert_eq!(press(0x10, 0, u64::MAX, 2).unwrap().0, Event::Reset);
        assert!(press(0x10, up, u64::MAX, 2).is_some());
        let queued_before = press(0x1D, 0, before, 2).unwrap();
        assert!(queued_before.1.is_none() && queued_before.2.repeated_modifier);
        assert!(press(0x1D, up, u64::MAX, 2).unwrap().1.is_some());
        let queued_after = press(0x1D, 0, keyboard_ticks() + 10_000, 2).unwrap();
        assert!(queued_after.1.is_some() && !queued_after.2.repeated_modifier);
        assert_eq!(
            press(0x38, 0, keyboard_ticks() + 10_000, 3).unwrap().0,
            Event::Reset
        );
        let held = press(0x1D, 0, keyboard_ticks() + 10_000, 3).unwrap();
        assert!(held.1.is_none() && held.2.repeated_modifier);
        assert_eq!(
            std::iter::from_fn(|| recorded.try_recv().ok()).collect::<Vec<_>>(),
            [
                "rearm skipped check=break",
                "rearm skipped check=reset",
                "rearm skipped check=break",
            ]
        );
    }

    #[test]
    fn the_proxy_s_keyboard_arm_reaches_the_watch() {
        let keys = super::Keys::default();
        let proxy = |message| keys.on_message(HWND::default(), message, WPARAM(0), LPARAM(0));
        // A watch armed through the shells' test export, with the wake GPUI's sources get.
        let watch = || {
            let (events, wakes) = async_channel::unbounded();
            let bit = Changed::default();
            let wake = super::super::screen_wake(events);
            screen_watch::arm(bit.clone(), wake, TalkHeld::default());
            (bit, wakes)
        };
        let seen = |bit: &Changed, wakes: &Receiver<PresenceEvent>| {
            (wakes.try_recv(), wakes.is_empty(), !bit.set())
        };
        let woke = (Ok(PresenceEvent::ScreenWoke), true, true);
        // A session change as the proxy receives it: a reset, which counts whatever is in front.
        let (bit, wakes) = watch();
        assert!(!proxy(WM_WTSSESSION_CHANGE));
        assert_eq!(seen(&bit, &wakes), woke);
        // A keyboard record that can't be read may have been typed anywhere.
        let (bit, wakes) = watch();
        assert!(!proxy(WM_INPUT));
        assert_eq!(seen(&bit, &wakes), woke);
        screen_watch::disarm();
    }
}
