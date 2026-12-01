use super::key_event;
use crate::input::{Edge, Event, Key};

const BREAK: u16 = 1;
const E0: u16 = 2;
const E1: u16 = 4;

#[test]
fn only_unprefixed_left_modifiers_qualify() {
    let key = |key, edge| Event::Key { key, edge };
    assert_eq!(key_event(0x1D, 0), key(Key::LeftControl, Edge::Down));
    assert_eq!(key_event(0x38, BREAK), key(Key::LeftAlt, Edge::Up));
    assert_eq!(
        key_event(0x1D, E0),
        key(
            Key::Other(crate::input::PhysicalKey::new(0x11D).unwrap()),
            Edge::Down
        )
    );
    assert_eq!(
        key_event(0x38, E0 | BREAK),
        key(
            Key::Other(crate::input::PhysicalKey::new(0x138).unwrap()),
            Edge::Up
        )
    );
    assert_eq!(
        key_event(0x1E, 0),
        key(
            Key::Other(crate::input::PhysicalKey::new(0x1E).unwrap()),
            Edge::Down
        )
    );
}

#[test]
fn pause_resets_instead_of_holding_a_key_forever() {
    assert_eq!(key_event(0x1D, E1), Event::Reset);
    assert_eq!(key_event(0x1D, E1 | BREAK), Event::Reset);
}

#[test]
fn os_read_uses_side_specific_keys_without_aliases_and_rechecks_the_pair() {
    use super::{VK_LCONTROL, VK_LMENU, exact_chord};

    let pair = [VK_LCONTROL.0, VK_LMENU.0];
    let allowed = |key| pair.contains(&key) || matches!(key, 0x01 | 0x11 | 0x12);
    assert!(
        exact_chord(allowed),
        "mouse and aggregate aliases aren't extras"
    );
    for extra in [0xA3, 0xA5, 0xA0, 0xA1, 0x1B, 0x4B] {
        assert!(!exact_chord(|key| allowed(key) || key == extra));
    }
    assert!(!exact_chord(|key| matches!(key, 0xA3 | 0xA5 | 0x11 | 0x12)));
    for released in pair {
        let mut seen = false;
        assert!(!exact_chord(|key| {
            if key == released {
                !std::mem::replace(&mut seen, true)
            } else {
                allowed(key)
            }
        }));
    }
}

#[test]
fn zero_make_code_preserves_prefix_evidence_and_never_guesses_a_modifier_side() {
    use super::{
        RAWKEYBOARD, RI_KEY_BREAK, RI_KEY_E0, RI_KEY_E1, VK_CONTROL, VK_LCONTROL, VK_LMENU,
        VK_MENU, VK_RCONTROL, VK_RMENU, normalize_keyboard,
    };

    for (generic, left, right, scan) in [
        (VK_CONTROL, VK_LCONTROL, VK_RCONTROL, 0x1D),
        (VK_MENU, VK_LMENU, VK_RMENU, 0x38),
    ] {
        let raw = |vk, flags| RAWKEYBOARD {
            VKey: vk,
            Flags: u16::try_from(flags).unwrap(),
            ..Default::default()
        };
        for flags in [0, RI_KEY_E0, RI_KEY_E1] {
            assert!(normalize_keyboard(raw(generic.0, flags), |_| u32::from(scan)).is_err());
        }
        assert!(normalize_keyboard(raw(left.0, RI_KEY_E0), |_| u32::from(scan)).is_err());
        assert!(normalize_keyboard(raw(right.0, RI_KEY_E1), |_| 0xE000 | u32::from(scan)).is_err());
        assert!(normalize_keyboard(raw(right.0, 0), |_| u32::from(scan)).is_err());
        assert!(normalize_keyboard(raw(right.0, 0), |_| 0x1E).is_err());
        for (vk, prefix, code) in [
            (left, 0, u32::from(scan)),
            (right, RI_KEY_E0, 0xE000 | u32::from(scan)),
        ] {
            let key = normalize_keyboard(raw(vk.0, prefix | RI_KEY_BREAK), |_| code).unwrap();
            assert_eq!(
                (key.MakeCode, u32::from(key.Flags)),
                (scan, prefix | RI_KEY_BREAK)
            );
        }
    }
}

#[test]
fn overruns_and_impossible_codes_reset() {
    assert_eq!(key_event(0xFF, 0), Event::Reset);
    assert_eq!(key_event(0x100, 0), Event::Reset);
}
