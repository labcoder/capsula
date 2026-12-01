use windows::Win32::Foundation::HANDLE;

use super::Physical;
use crate::input::{Edge, Event, Key, PhysicalKey};

#[test]
fn a_slot_past_both_banks_resets_without_a_panic() {
    let device = HANDLE(std::ptr::without_provenance_mut(1));
    let key = Key::Other(PhysicalKey::new(0x1E).unwrap());
    for slot in [512, u16::MAX] {
        let mut physical = Physical::default();
        assert_eq!(
            physical.key(
                device,
                slot,
                Event::Key {
                    key,
                    edge: Edge::Down
                },
                None,
                None
            ),
            Some((Event::Reset, None, false)),
            "slot {slot} is outside both banks"
        );
    }
    let mut physical = Physical::default();
    assert_eq!(
        physical.key(
            device,
            511,
            Event::Key {
                key,
                edge: Edge::Down
            },
            None,
            None
        ),
        Some((
            Event::Key {
                key: Key::Other(PhysicalKey::new(511).unwrap()),
                edge: Edge::Down
            },
            None,
            false
        )),
        "511 is the first bank's last slot"
    );
}
