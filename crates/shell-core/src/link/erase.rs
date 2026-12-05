//! The one Delete everything a connection may owe an answer to.

use std::sync::atomic::{AtomicU64, Ordering};

/// The connection and request of the erase this shell sent and the brain hasn't settled, in one
/// word so no check sees one without the other: the connection in the high half, the request in
/// the low half, zero for none. Connection numbers start at 1, so a held erase is never zero.
#[derive(Debug, Default)]
pub(super) struct OwedErase(AtomicU64);

/// One erase as a word, or none when its connection number doesn't fit the high half.
fn word(generation: u64, request: u32) -> Option<u64> {
    let generation = u32::try_from(generation)
        .ok()
        .filter(|&generation| generation != 0)?;
    Some(u64::from(generation) << 32 | u64::from(request))
}

impl OwedErase {
    /// Owes `request`'s answer on connection `generation`, returning what it replaced. None, and
    /// nothing owed, while that connection already owes one: its brain answers a second one Busy
    /// whatever became of the first, so that answer must never let the first go.
    pub(super) fn owe(&self, generation: u64, request: u32) -> Option<u64> {
        let owed = word(generation, request)?;
        self.0
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |held| {
                (held >> 32 != owed >> 32).then_some(owed)
            })
            .ok()
    }

    /// Puts back what `owe` replaced when the request it owed was never queued.
    pub(super) fn unsend(&self, generation: u64, request: u32, replaced: u64) {
        if let Some(owed) = word(generation, request) {
            // Already settled or replaced: nothing of this request is left to undo.
            let _settled = self
                .0
                .compare_exchange(owed, replaced, Ordering::SeqCst, Ordering::SeqCst)
                .is_err();
        }
    }

    /// Whether connection `generation` owes the answer to `request`.
    pub(super) fn owes(&self, generation: u64, request: u32) -> bool {
        word(generation, request).is_some_and(|owed| self.0.load(Ordering::SeqCst) == owed)
    }

    /// Whether connection `generation` owes an erase's answer.
    pub(super) fn on(&self, generation: u64) -> bool {
        generation != 0 && self.0.load(Ordering::SeqCst) >> 32 == generation
    }

    /// The brain settled `request` on connection `generation`; an answer to any other request
    /// leaves the owed one in place.
    pub(super) fn settle(&self, generation: u64, request: u32) {
        if let Some(owed) = word(generation, request) {
            let _other = self
                .0
                .compare_exchange(owed, 0, Ordering::SeqCst, Ordering::SeqCst)
                .is_err();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::OwedErase;

    #[test]
    fn only_the_owed_request_on_its_own_connection_settles_it() {
        let owed = OwedErase::default();
        assert_eq!(owed.owe(3, 1), Some(0));
        assert_eq!(owed.owe(3, 2), None, "one request per connection");
        owed.settle(3, 2);
        owed.settle(4, 1);
        assert!(owed.on(3), "another request or connection leaves it owed");
        owed.settle(3, 1);
        assert!(!owed.on(3));
        assert_eq!(owed.owe(3, 2), Some(0), "once settled, another may be sent");
    }

    #[test]
    fn unsending_puts_back_only_what_its_own_request_replaced() {
        let owed = OwedErase::default();
        let replaced = owed.owe(2, 1).expect("nothing owed on connection 2");
        let held = owed.owe(5, 1).expect("connection 5 owes nothing");
        owed.unsend(5, 1, held);
        assert!(
            owed.on(2),
            "connection 5's unsent erase gives back connection 2's"
        );
        owed.unsend(2, 1, replaced);
        assert!(!owed.on(2));
        owed.unsend(2, 1, held);
        assert!(
            !owed.on(2) && !owed.on(5),
            "a settled request has nothing to undo"
        );
    }

    #[test]
    fn a_connection_past_the_high_half_or_zero_owes_nothing() {
        let owed = OwedErase::default();
        let past = u64::from(u32::MAX) + 1;
        assert_eq!(owed.owe(past, 1), None);
        assert_eq!(owed.owe(past + 1, 1), None, "never aliased to connection 1");
        assert_eq!(owed.owe(0, 1), None);
        assert!(!owed.on(past) && !owed.on(0) && !owed.on(1));
        assert_eq!(owed.owe(u64::from(u32::MAX), u32::MAX), Some(0));
        assert!(owed.on(u64::from(u32::MAX)));
    }
}
