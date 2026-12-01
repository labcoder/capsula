use super::{NEXT_ESCAPE, next_id};

#[test]
fn escape_ids_rise_and_stop_at_the_application_ceiling() {
    NEXT_ESCAPE.set(0);
    assert_eq!(
        (next_id(), next_id()),
        (Some(1), Some(2)),
        "ids start at 1 and never repeat"
    );
    NEXT_ESCAPE.set(0xBFFE);
    assert_eq!(next_id(), Some(0xBFFF), "0xBFFF is the last application id");
    assert_eq!(next_id(), None, "nothing past the ceiling");
    assert_eq!(next_id(), None, "a refusal stays refused");
}
