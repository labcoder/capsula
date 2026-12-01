//! Where a gate run's re-arm diagnostics go; only test and gate-recorder builds have them.

thread_local! {
    static REARM: std::cell::RefCell<Option<async_channel::Sender<&'static str>>> =
        const { std::cell::RefCell::new(None) };
}

/// Where a gate run's re-arm lines go from this thread.
pub(crate) fn listen_rearm(lines: async_channel::Sender<&'static str>) {
    REARM.with_borrow_mut(|sender| *sender = Some(lines));
}

/// Queues one fixed re-arm line for a gate run; it names no key.
pub(crate) fn rearm_note(line: &'static str) {
    REARM.with_borrow(|sender| {
        if sender
            .as_ref()
            .is_some_and(|sender| sender.try_send(line).is_err())
        {
            tracing::debug!("can't queue a rearm diagnostic");
        }
    });
}
