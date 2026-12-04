//! The one gate credential-issuing network work passes (OSC-917). A request that can issue or
//! rotate a credential (a token exchange, a refresh, a device code or poll) is dispatched only
//! with a [`Permit`], and only [`Gate::permit`] makes one: none while an erase is fenced. A permit
//! is taken where its work is queued and lives until what it issued has its durable owner, so an
//! erase can't be fenced while any is out, and no new one goes out once it is.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[derive(Debug, Default)]
struct State {
    fenced: AtomicBool,
    out: AtomicUsize,
}

/// Shared by every owner of credential-issuing work and by the erase's fence.
#[derive(Clone, Debug, Default)]
pub(crate) struct Gate(Arc<State>);

/// One credential-issuing request the gate let out, queued or in flight; dropping it ends it.
#[derive(Debug)]
pub struct Permit(Arc<State>);

impl Gate {
    /// A permit for one request, or none while an erase is fenced.
    pub(crate) fn permit(&self) -> Option<Permit> {
        self.0.out.fetch_add(1, Ordering::SeqCst);
        let permit = Permit(Arc::clone(&self.0));
        (!self.0.fenced.load(Ordering::SeqCst)).then_some(permit)
    }

    /// Fences the gate for an erase: false, with nothing fenced, while a permit is out.
    pub(crate) fn fence(&self) -> bool {
        self.0.fenced.store(true, Ordering::SeqCst);
        if self.0.out.load(Ordering::SeqCst) == 0 {
            return true;
        }
        self.0.fenced.store(false, Ordering::SeqCst);
        false
    }

    /// The erase let go: permits are handed out again.
    pub(crate) fn release(&self) {
        self.0.fenced.store(false, Ordering::SeqCst);
    }

    pub(crate) fn fenced(&self) -> bool {
        self.0.fenced.load(Ordering::SeqCst)
    }
}

impl Permit {
    /// A second hold on the same work, for the request that carries it out.
    pub(crate) fn share(&self) -> Permit {
        self.0.out.fetch_add(1, Ordering::SeqCst);
        Permit(Arc::clone(&self.0))
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.out.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::Gate;

    #[test]
    fn a_permit_out_keeps_the_fence_off_and_a_fence_refuses_every_permit() {
        let gate = Gate::default();
        let permit = gate.permit().expect("unfenced");
        let sent = permit.share();
        drop(permit);
        assert!(!gate.fence(), "a request is out");
        assert!(gate.permit().is_some(), "a refused fence fences nothing");
        drop(sent);
        assert!(gate.fence());
        assert!(gate.fenced());
        assert!(gate.permit().is_none());
        assert!(gate.fence(), "a refused permit holds nothing");
        gate.release();
        assert!(gate.permit().is_some());
    }
}
