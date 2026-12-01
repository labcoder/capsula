//! Raw Input keyboard records: reading one, filling in a missing make code, naming the key, and the
//! exact-chord check. No state; the shell's keyboard callback keeps it.

use windows::Win32::Foundation::{HANDLE, LPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, HKL, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW, VK_CONTROL, VK_LCONTROL, VK_LMENU,
    VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTHEADER, RAWKEYBOARD, RID_INPUT, RIM_TYPEKEYBOARD,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, RI_KEY_BREAK, RI_KEY_E0, RI_KEY_E1,
};

use super::super::presence::struct_size;
use crate::input::hold::{InputReason, InputStage};
use crate::input::{Edge, Event, Key, PhysicalKey};

/// Esc's make code.
const ESCAPE_MAKE_CODE: u16 = 0x01;
/// A keyboard overrun: keys were lost, so held state can't be trusted.
const OVERRUN_MAKE_CODE: u16 = 0xFF;

/// A keyboard record and the device it came from.
pub type RawKey = (HANDLE, RAWKEYBOARD);

/// Reads the keyboard record behind a `WM_INPUT` message's `lparam`, filling in a zero make code
/// through [`normalize_keyboard`].
///
/// A non-keyboard record has no effect. An unreadable record invalidates input authority.
///
/// # Errors
/// Fails when the record can't be read or normalized.
#[expect(
    clippy::result_unit_err,
    reason = "the callback only needs to know the record was lost"
)]
pub fn read_key(lparam: LPARAM) -> Result<Option<RawKey>, ()> {
    let handle = HRAWINPUT(std::ptr::with_exposed_provenance_mut(
        lparam.0.cast_unsigned(),
    ));
    let mut raw = RAWINPUT::default();
    let mut size = struct_size::<RAWINPUT>();
    // SAFETY: `raw` is writable for `size` bytes; Windows validates the handle, so an lparam that
    // isn't a live WM_INPUT's fails the read.
    let read = unsafe {
        GetRawInputData(
            handle,
            RID_INPUT,
            Some((&raw mut raw).cast()),
            &raw mut size,
            struct_size::<RAWINPUTHEADER>(),
        )
    };
    if read == u32::MAX || read < struct_size::<RAWINPUTHEADER>() || raw.header.dwSize != read {
        tracing::warn!(stage = ?InputStage::Native, reason = ?InputReason::RawInputRead, "held speech input failed");
        return Err(());
    }
    if raw.header.dwType != RIM_TYPEKEYBOARD.0 {
        return Ok(None);
    }
    if read < struct_size::<RAWINPUTHEADER>() + struct_size::<RAWKEYBOARD>() {
        return Err(());
    }
    // SAFETY: the header says this record is a keyboard one.
    let keyboard = unsafe { raw.data.keyboard };
    let keyboard = normalize_keyboard(keyboard, |vk| {
        // SAFETY: a pure table lookup in the current layout.
        unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) }
    })?;
    Ok(Some((raw.header.hDevice, keyboard)))
}

/// Names a record whose make code is zero from its virtual key, keeping the E0 or E1 prefix it
/// showed. It never guesses: a generic Ctrl, Alt or Shift, a key the layout doesn't map, a scan
/// prefix other than E0 or E1, a prefix that disagrees with the one the record showed, or a side
/// the scan code contradicts is refused. A record with a make code passes unchanged.
///
/// # Errors
/// Fails on any of those refusals.
#[expect(
    clippy::result_unit_err,
    reason = "a refused record is lost input, with no detail to keep"
)]
pub fn normalize_keyboard(
    mut keyboard: RAWKEYBOARD,
    map: impl FnOnce(u16) -> u32,
) -> Result<RAWKEYBOARD, ()> {
    if keyboard.MakeCode != 0 {
        return Ok(keyboard);
    }
    let vk = keyboard.VKey;
    if [VK_CONTROL.0, VK_MENU.0, VK_SHIFT.0].contains(&vk) {
        return Err(());
    }
    let scan = map(vk);
    let prefix = match scan >> 8 {
        0 => 0,
        0xE0 => RI_KEY_E0,
        0xE1 => RI_KEY_E1,
        _ => return Err(()),
    };
    let flags = u32::from(keyboard.Flags);
    let observed = flags & (RI_KEY_E0 | RI_KEY_E1);
    if observed != 0 && observed != prefix {
        return Err(());
    }
    let make = u16::try_from(scan & 0xFF).map_err(|_| ())?;
    let sides = [
        (VK_LCONTROL, 0x1D, 0),
        (VK_RCONTROL, 0x1D, RI_KEY_E0),
        (VK_LMENU, 0x38, 0),
        (VK_RMENU, 0x38, RI_KEY_E0),
        (VK_LSHIFT, 0x2A, 0),
        (VK_RSHIFT, 0x36, 0),
        (VK_LWIN, 0x5B, RI_KEY_E0),
        (VK_RWIN, 0x5C, RI_KEY_E0),
    ];
    if make == 0
        || sides
            .into_iter()
            .any(|(side, code, flags)| (vk == side.0) != (make == code && prefix == flags))
    {
        return Err(());
    }
    keyboard.MakeCode = make;
    keyboard.Flags = u16::try_from(flags | prefix).map_err(|_| ())?;
    Ok(keyboard)
}

/// True when left Ctrl and left Alt are down, as `down` reads them, and no other key is. The pair is
/// read once before the sweep of every other key and again after it. Mouse buttons, the aggregate
/// Ctrl and Alt codes and the gamepad range don't count.
pub fn exact_chord(mut down: impl FnMut(u16) -> bool) -> bool {
    let left = [VK_LCONTROL.0, VK_LMENU.0];
    if !left.into_iter().all(&mut down) {
        return false;
    }
    for key in std::iter::once(0x03).chain(0x08..=0xFE) {
        if !left.contains(&key)
            && key != VK_CONTROL.0
            && key != VK_MENU.0
            && !(0xC3..=0xDA).contains(&key)
            && down(key)
        {
            return false;
        }
    }
    left.into_iter().all(down)
}

/// Names a key by make code and E0 prefix. Only unprefixed 0x1D and 0x38 are the left keys,
/// so `AltGr`'s E0 0x38 and right Ctrl's E0 0x1D are other keys and cancel. E1 (Pause) has no
/// reliable key-up, so it resets rather than leaving a key held forever.
///
/// # Panics
/// Never: a make code past 0xFF resets before it's named, so it fits a physical slot.
pub fn key_event(make_code: u16, flags: u16) -> Event {
    let flags = u32::from(flags);
    if make_code == OVERRUN_MAKE_CODE || make_code > 0xFF || flags & RI_KEY_E1 != 0 {
        return Event::Reset;
    }
    let e0 = flags & RI_KEY_E0 != 0;
    let edge = if flags & RI_KEY_BREAK == 0 {
        Edge::Down
    } else {
        Edge::Up
    };
    let key = match (make_code, e0) {
        (0x1D, false) => Key::LeftControl,
        (0x38, false) => Key::LeftAlt,
        _ => {
            let id = PhysicalKey::new(make_code | u16::from(e0) << 8)
                .expect("validated make code and E0 fit a physical slot");
            if make_code == ESCAPE_MAKE_CODE && !e0 {
                Key::Escape(id)
            } else {
                Key::Other(id)
            }
        }
    };
    Event::Key { key, edge }
}

/// The keyboard layout of the foreground window's thread, or `None` with no foreground window or
/// layout.
pub fn foreground_layout() -> Option<HKL> {
    // SAFETY: a read-only query of the current foreground.
    let window = unsafe { GetForegroundWindow() };
    // SAFETY: no output pointer; an invalid window returns zero.
    let thread = unsafe { GetWindowThreadProcessId(window, None) };
    if thread == 0 {
        return None;
    }
    // SAFETY: looks up a layout by thread ID without writing to either process.
    let layout = unsafe { GetKeyboardLayout(thread) };
    (!layout.is_invalid()).then_some(layout)
}

#[cfg(test)]
#[path = "raw_tests.rs"]
mod tests;
