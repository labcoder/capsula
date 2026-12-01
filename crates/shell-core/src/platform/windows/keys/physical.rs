//! Per-device key state behind the gesture: which keys each keyboard holds, so one keyboard can't
//! repeat or release another's left Ctrl or left Alt.

use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};

use crate::input::{Edge, Event, Key, PhysicalKey, TalkHeld};

const CONTROL: u16 = 0x1D;
const ALT: u16 = 0x38;

#[derive(Default)]
struct Device {
    handle: Option<HANDLE>,
    down: [u64; 8],
    needs_break: [bool; 2],
}

impl Device {
    fn neutral(&self) -> bool {
        self.down == [0; 8] && self.needs_break == [false; 2]
    }

    fn held(&self, slot: u16) -> bool {
        self.down[usize::from(slot / 64)] & (1 << (slot % 64)) != 0
    }

    fn apply(&mut self, slot: u16, edge: Edge) -> bool {
        let bit = 1 << (slot % 64);
        let word = &mut self.down[usize::from(slot / 64)];
        let was_down = *word & bit != 0;
        match edge {
            Edge::Down => *word |= bit,
            Edge::Up => *word &= !bit,
        }
        was_down
    }
}

/// Key state for two keyboards at a time, and which left modifiers still owe their own break.
#[derive(Default)]
pub struct Physical {
    devices: [Device; 2],
    excess: [Excess; 2],
}

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Excess {
    #[default]
    None,
    Held(HANDLE),
    Saturated,
}

impl Excess {
    fn hold(&mut self, handle: HANDLE) {
        match *self {
            Self::None => *self = Self::Held(handle),
            Self::Held(owner) if owner != handle => *self = Self::Saturated,
            Self::Held(_) | Self::Saturated => {}
        }
    }

    fn release(&mut self, handle: HANDLE) {
        if *self == Self::Held(handle) {
            *self = Self::None;
        }
    }
}

// Shows no key state: which keys are down is typing.
impl std::fmt::Debug for Physical {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Physical(..)")
    }
}

impl Physical {
    /// Makes every held left Ctrl and left Alt owe its own break, and returns `Event::Reset`.
    pub fn reset(&mut self) -> Event {
        for device in &mut self.devices {
            for (index, slot) in [CONTROL, ALT].into_iter().enumerate() {
                device.needs_break[index] |= device.held(slot);
            }
        }
        Event::Reset
    }

    /// Like [`Self::reset`], then forgets every held key, since what's down is no longer known.
    pub fn lose(&mut self) -> Event {
        let reset = self.reset();
        for device in &mut self.devices {
            device.down = [0; 8];
        }
        reset
    }

    /// Frees a removed keyboard's bank and its claim on an extra modifier, then resets.
    pub fn device_changed(&mut self, removed: Option<HANDLE>) -> Event {
        if let Some(removed) = removed {
            for excess in &mut self.excess {
                excess.release(removed);
            }
            if let Some(device) = self.devices.iter_mut().find(|d| d.handle == Some(removed)) {
                *device = Device::default();
            }
        }
        self.reset()
    }

    /// Classifies one key edge from keyboard `handle` at `slot` (the make code, with E0 in bit 8).
    /// `None` drops it. Otherwise it returns the event to deliver, the modifier's physical key when
    /// the edge counts, and whether it repeats a held modifier. A left press queued at or before
    /// `covered_after` owes its own break first. A slot past 511, outside both banks, resets.
    pub fn key(
        &mut self,
        handle: HANDLE,
        slot: u16,
        event: Event,
        queued_press: Option<u64>,
        covered_after: Option<u64>,
    ) -> Option<(Event, Option<PhysicalKey>, bool)> {
        let reset = |this: &mut Self| Some((this.lose(), None, false));
        let Event::Key { key, edge } = event else {
            return reset(self);
        };
        if handle == INVALID_HANDLE_VALUE || slot >= 512 {
            return reset(self);
        }
        let modifier = match key {
            Key::LeftControl => Some(0),
            Key::LeftAlt => Some(1),
            _ => None,
        };
        if let (Some(index), Edge::Up) = (modifier, edge) {
            self.excess[index].release(handle);
        }
        let handle = Some(handle);
        let known = self.devices.iter().position(|d| d.handle == handle);
        let free = self
            .devices
            .iter()
            .position(|device| device.handle.is_none());
        if known.or(free).is_none() && modifier.is_none() && edge == Edge::Up {
            return None;
        }
        let Some(bank) = known
            .or(free)
            .or_else(|| self.devices.iter().position(Device::neutral))
        else {
            let reset = self.lose();
            if let (Some(index), Edge::Down, Some(owner)) = (modifier, edge, handle) {
                if let Some(device) = self.devices.iter_mut().find(|device| device.neutral()) {
                    *device = Device {
                        handle,
                        ..Device::default()
                    };
                    device.needs_break[index] = true;
                } else {
                    self.excess[index].hold(owner);
                }
            }
            return Some((reset, None, false));
        };
        let other_held = self.devices[1 - bank].held(slot);
        let device = &mut self.devices[bank];
        if device.handle != handle {
            *device = Device {
                handle,
                ..Device::default()
            };
        }
        let repeated = device.apply(slot, edge);
        if let (Some(index), Edge::Up) = (modifier, edge) {
            device.needs_break[index] = false;
        }
        if modifier.is_some() && other_held && (edge == Edge::Down || !repeated) {
            return reset(self);
        }
        if let Some(index) = modifier {
            if edge == Edge::Down
                && (self.excess[index] != Excess::None
                    || covered_after
                        .is_some_and(|boundary| queued_press.is_none_or(|at| at <= boundary)))
            {
                device.needs_break[index] = true;
            }
            if edge == Edge::Down && device.needs_break[index] {
                return Some((event, None, true));
            }
        }
        let id = identity(bank, slot);
        let key = match key {
            Key::Escape(_) => Key::Escape(id),
            Key::Other(_) => Key::Other(id),
            _ => key,
        };
        Some((
            Event::Key { key, edge },
            modifier.map(|_| id),
            modifier.is_some() && repeated && edge == Edge::Down,
        ))
    }

    /// The left Ctrl and left Alt held with no break owed, by physical key.
    pub fn held(&self) -> TalkHeld {
        let down = |slot| {
            self.devices
                .iter()
                .position(|device| {
                    device.held(slot) && !device.needs_break[usize::from(slot == ALT)]
                })
                .map(|bank| identity(bank, slot))
        };
        TalkHeld([down(CONTROL), down(ALT)])
    }
}

fn identity(bank: usize, slot: u16) -> PhysicalKey {
    let bank = u16::try_from(bank).expect("two device banks");
    PhysicalKey::new(bank * 512 + slot).expect("validated slot in one of two banks")
}

#[cfg(test)]
#[path = "physical_tests.rs"]
mod tests;
