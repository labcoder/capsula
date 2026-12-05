//! The renderer's drawing host, driven by its receipts: when to open, count, hide and retire it,
//! and what the capture lease must hear. The GPUI overlay keeps its own `Visibility`; both follow
//! the rules in presence.md, "The drawing host".

use std::{cell::RefCell, fmt, time::Instant};

use kumochi_protocol::{geometry::WindowRef, message::LeaseGeneration};

use crate::presence::exclusion::machine::Stand;
use crate::presenter::{Frames, Sample};

/// The capture lease in force, as the presence owner holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lease {
    pub generation: LeaseGeneration,
    /// Granted, with every bound surface covered.
    pub live: bool,
}

impl Lease {
    /// `generation`'s lease as `stand` reports it: in force while acquiring, live once granted,
    /// and none while idle, restoring or in debt.
    pub fn of(stand: Stand, generation: LeaseGeneration) -> Option<Self> {
        let live = match stand {
            Stand::Acquiring => false,
            Stand::Granted => true,
            Stand::Idle | Stand::Restoring | Stand::Debt => return None,
        };
        Some(Self { generation, live })
    }
}

/// What the presence owner holds at the moment of a call, read fresh for every call.
#[derive(Clone, Copy)]
pub struct Terms {
    pub now: Instant,
    /// The window the host sits directly behind; none puts it topmost.
    pub behind: Option<WindowRef>,
    pub lease: Option<Lease>,
}

impl Terms {
    fn live(self) -> Option<LeaseGeneration> {
        self.lease
            .filter(|lease| lease.live)
            .map(|lease| lease.generation)
    }
}

/// Whether an anchor was given, never the window's value.
impl fmt::Debug for Terms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Terms")
            .field("anchored", &self.behind.is_some())
            .field("lease", &self.lease)
            .finish_non_exhaustive()
    }
}

/// What the machine does to the renderer's host and to the capture lease.
pub trait HostPort {
    type Host: Copy + Eq;
    /// Opens the one host, shown once its receipt says so; none when the renderer refuses.
    fn open(
        &mut self,
        now: Instant,
        behind: Option<WindowRef>,
        lease: Option<LeaseGeneration>,
    ) -> Option<Self::Host>;
    /// Blanks, hides and destroys `host`; false when the renderer refuses.
    fn retire(&mut self, now: Instant, host: Self::Host) -> bool;
    /// `host`'s show counts from here.
    fn shown(&mut self, host: Self::Host);
    /// `host`'s show no longer counts.
    fn hidden(&mut self, host: Self::Host);
    /// `host` was opened under `lease`, and holds back its captures until proved gone.
    fn bind(&mut self, host: Self::Host, lease: LeaseGeneration);
    /// An open under `lease` failed, so the lease must not stand.
    fn revoke(&mut self, lease: LeaseGeneration);
    /// No window is left of `host`.
    fn gone(&mut self, now: Instant, host: Self::Host);
}

/// What an open's receipt says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opened {
    /// Shown, kept out of capture under the lease named, if any.
    Shown(Option<LeaseGeneration>),
    /// Not shown; `gone` when no window is left of it.
    Failed { gone: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    #[error("the drawing host failed to open")]
    Open,
    #[error("the drawing host is lost")]
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State<H> {
    /// No host, and none owed proof: the next visible sample opens one.
    Closed,
    /// Its open is out, under the lease `asked`, if any.
    Opening {
        host: H,
        asked: Option<LeaseGeneration>,
    },
    /// Shown by its receipt; it counts only while `counted`.
    Open {
        host: H,
        excluded: Option<LeaseGeneration>,
        counted: bool,
    },
    /// Its retire is out. `asked` stays while its open may still fail; `late` once overdue.
    Retiring {
        host: H,
        asked: Option<LeaseGeneration>,
        late: bool,
    },
    /// The renderer opens no host again; `host` is one not proved gone.
    Lost { host: Option<H> },
}

/// The drawing host's lifecycle. Paints count only while it is open and, when a lease is live,
/// kept out of capture under that lease.
#[derive(Debug)]
pub struct DrawingHost<H> {
    state: State<H>,
    /// The last sample had something to paint.
    want: bool,
    /// An unasked end reopened the host, and no paint has counted since.
    reopened: bool,
    /// No host opens again: a retire still out ends in `Lost`, and a visible sample is refused.
    last: bool,
}

impl<H> Default for DrawingHost<H> {
    fn default() -> Self {
        Self {
            state: State::Closed,
            want: false,
            reopened: false,
            last: false,
        }
    }
}

impl<H: Copy + Eq> DrawingHost<H> {
    /// Whether paints count.
    pub fn counted(&self) -> bool {
        matches!(self.state, State::Open { counted: true, .. })
    }

    /// The host a window may be left of: one opening, open, retiring or lost unproved.
    pub fn tracked(&self) -> Option<H> {
        match self.state {
            State::Closed => None,
            State::Opening { host, .. }
            | State::Open { host, .. }
            | State::Retiring { host, .. } => Some(host),
            State::Lost { host } => host,
        }
    }

    /// Whether a retire is out, waiting for its receipt.
    pub fn awaiting(&self) -> bool {
        matches!(self.state, State::Retiring { .. })
    }

    /// A paint counted on the open host: a later unasked end may reopen it again.
    pub fn painted(&mut self) {
        self.reopened = false;
    }

    /// Opens a host while `sample` has something to paint and retires it otherwise. A host still
    /// retiring opens nothing until its proof, and one retiring for the last time refuses.
    pub fn sync<P: HostPort<Host = H>>(
        &mut self,
        p: &mut P,
        frames: &RefCell<Frames>,
        sample: Sample,
        t: Terms,
    ) -> Result<(), HostError> {
        self.want = sample.visible;
        match self.state {
            State::Closed if sample.visible => self.open(p, t),
            State::Opening { host, asked } if !sample.visible => {
                self.retire(p, frames, host, asked, t);
                self.refused()
            }
            State::Open { host, .. } if !sample.visible => {
                self.retire(p, frames, host, None, t);
                self.refused()
            }
            State::Lost { .. } if sample.visible => Err(HostError::Lost),
            State::Retiring { .. } if sample.visible && self.last => Err(HostError::Lost),
            _ => Ok(()),
        }
    }

    /// The open's receipt. A failure revokes the lease it was asked under; a failure that left a
    /// window is final unless a retire is out, whose receipt then decides.
    pub fn opened<P: HostPort<Host = H>>(
        &mut self,
        p: &mut P,
        frames: &RefCell<Frames>,
        host: H,
        opened: Opened,
        t: Terms,
    ) -> Result<(), HostError> {
        match (self.state, opened) {
            (State::Opening { host: open, .. }, Opened::Shown(excluded)) if open == host => {
                self.state = State::Open {
                    host,
                    excluded,
                    counted: false,
                };
                self.recount(p, frames, t);
                Ok(())
            }
            (State::Opening { host: open, asked }, Opened::Failed { gone }) if open == host => {
                Self::failed(p, host, asked, gone, t);
                self.state = if gone {
                    State::Closed
                } else {
                    State::Lost { host: Some(host) }
                };
                Err(HostError::Open)
            }
            (
                State::Retiring {
                    host: open,
                    asked,
                    late,
                },
                Opened::Failed { gone },
            ) if open == host => {
                Self::failed(p, host, asked, gone, t);
                self.state = State::Retiring {
                    host,
                    asked: None,
                    late,
                };
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// An exclude's receipt: the host is kept out of capture under `lease` when `ok`.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "whether the host reads as excluded, as render's receipt reports it"
    )]
    pub fn excluded<P: HostPort<Host = H>>(
        &mut self,
        p: &mut P,
        frames: &RefCell<Frames>,
        host: H,
        lease: LeaseGeneration,
        ok: bool,
        t: Terms,
    ) {
        if let State::Open {
            host: open,
            excluded,
            ..
        } = &mut self.state
            && *open == host
            && ok
        {
            *excluded = Some(lease);
            self.recount(p, frames, t);
        }
    }

    /// The lease changed: whether paints count is decided again.
    pub fn lease<P: HostPort<Host = H>>(&mut self, p: &mut P, frames: &RefCell<Frames>, t: Terms) {
        self.recount(p, frames, t);
    }

    /// The retire's receipt. Proved gone, the host is released, and the next sync opens a fresh one
    /// with the terms of that moment unless this was the last retire; not proved gone, no host
    /// opens again.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "whether no window is left, as render's receipt reports it"
    )]
    pub fn retired<P: HostPort<Host = H>>(
        &mut self,
        p: &mut P,
        host: H,
        gone: bool,
        t: Terms,
    ) -> Result<(), HostError> {
        if !matches!(self.state, State::Retiring { host: retiring, .. } if retiring == host) {
            return Ok(());
        }
        if !gone {
            self.state = State::Lost { host: Some(host) };
            return if self.want {
                Err(HostError::Lost)
            } else {
                Ok(())
            };
        }
        p.gone(t.now, host);
        self.state = if self.last {
            State::Lost { host: None }
        } else {
            State::Closed
        };
        Ok(())
    }

    /// The host ended unasked: it is retired. The first end since a paint counted reopens after
    /// its proof; a second before one counts makes that retire the last and refuses.
    pub fn ended<P: HostPort<Host = H>>(
        &mut self,
        p: &mut P,
        frames: &RefCell<Frames>,
        host: H,
        t: Terms,
    ) -> Result<(), HostError> {
        let asked = match self.state {
            State::Opening { host: open, asked } if open == host => asked,
            State::Open { host: open, .. } if open == host => None,
            _ => return Ok(()),
        };
        self.last |= std::mem::replace(&mut self.reopened, true);
        self.retire(p, frames, host, asked, t);
        if self.last {
            Err(HostError::Lost)
        } else {
            self.refused()
        }
    }

    /// The shell quits: an opening or open host is blanked and retired for the last time, a retire
    /// already out becomes the last, and nothing opens again.
    pub fn quit<P: HostPort<Host = H>>(&mut self, p: &mut P, frames: &RefCell<Frames>, t: Terms) {
        self.last = true;
        match self.state {
            State::Closed => self.state = State::Lost { host: None },
            State::Opening { host, asked } => self.retire(p, frames, host, asked, t),
            State::Open { host, .. } => self.retire(p, frames, host, None, t),
            State::Retiring { .. } | State::Lost { .. } => {}
        }
    }

    /// `host` is past a deadline: true when its drawings must be refused. An open or shown host is
    /// retired; a late retire is named once and still waits for its receipt.
    pub fn overdue<P: HostPort<Host = H>>(
        &mut self,
        p: &mut P,
        frames: &RefCell<Frames>,
        host: H,
        t: Terms,
    ) -> bool {
        match self.state {
            State::Opening { host: open, asked } if open == host => {
                self.retire(p, frames, host, asked, t);
                true
            }
            State::Open { host: open, .. } if open == host => {
                self.retire(p, frames, host, None, t);
                true
            }
            State::Retiring {
                host: open,
                asked,
                late: false,
            } if open == host => {
                self.state = State::Retiring {
                    host,
                    asked,
                    late: true,
                };
                true
            }
            _ => false,
        }
    }

    /// The renderer is closed for good, with `host`'s window gone if `gone`. The shell also calls
    /// it with none when the painter closes without a `Stopped`.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "whether the window is gone, as render's receipt reports it"
    )]
    pub fn stopped<P: HostPort<Host = H>>(
        &mut self,
        p: &mut P,
        frames: &RefCell<Frames>,
        host: Option<H>,
        gone: bool,
        t: Terms,
    ) {
        let tracked = match self.state {
            State::Closed => None,
            State::Opening { host, .. }
            | State::Open { host, .. }
            | State::Retiring { host, .. } => Some(host),
            State::Lost { host } => host,
        };
        if let State::Open {
            host,
            counted: true,
            ..
        } = self.state
        {
            frames.borrow_mut().hide();
            p.hidden(host);
        }
        let proved = gone && host == tracked;
        if let Some(host) = tracked.filter(|_| proved) {
            p.gone(t.now, host);
        }
        self.state = State::Lost {
            host: tracked.filter(|_| !proved),
        };
    }

    fn open<P: HostPort<Host = H>>(&mut self, p: &mut P, t: Terms) -> Result<(), HostError> {
        let asked = t.lease.map(|lease| lease.generation);
        let Some(host) = p.open(t.now, t.behind, asked) else {
            self.state = State::Lost { host: None };
            return Err(HostError::Lost);
        };
        if let Some(lease) = asked {
            p.bind(host, lease);
        }
        self.state = State::Opening { host, asked };
        Ok(())
    }

    /// Blanks the frames before the retire, as a hide always does; a refused retire is final.
    fn retire<P: HostPort<Host = H>>(
        &mut self,
        p: &mut P,
        frames: &RefCell<Frames>,
        host: H,
        asked: Option<LeaseGeneration>,
        t: Terms,
    ) {
        let counted = self.counted();
        frames.borrow_mut().hide();
        if counted {
            p.hidden(host);
        }
        self.state = if p.retire(t.now, host) {
            State::Retiring {
                host,
                asked,
                late: false,
            }
        } else {
            State::Lost { host: Some(host) }
        };
    }

    /// A retire just sent was refused when it left the host lost.
    fn refused(&self) -> Result<(), HostError> {
        match self.state {
            State::Lost { .. } => Err(HostError::Lost),
            _ => Ok(()),
        }
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "whether no window is left, as the open's receipt reports it"
    )]
    fn failed<P: HostPort<Host = H>>(
        p: &mut P,
        host: H,
        asked: Option<LeaseGeneration>,
        gone: bool,
        t: Terms,
    ) {
        if let Some(lease) = asked {
            p.revoke(lease);
        }
        if gone {
            p.gone(t.now, host);
        }
    }

    /// Counts the open host only with no lease live or under the live one's cover.
    fn recount<P: HostPort<Host = H>>(&mut self, p: &mut P, frames: &RefCell<Frames>, t: Terms) {
        let State::Open {
            host,
            excluded,
            counted,
        } = &mut self.state
        else {
            return;
        };
        let live = t.live();
        let counts = live.is_none() || *excluded == live;
        if counts == *counted {
            return;
        }
        *counted = counts;
        if counts {
            frames.borrow_mut().shown = true;
            p.shown(*host);
        } else {
            frames.borrow_mut().hide();
            p.hidden(*host);
        }
    }
}

#[cfg(test)]
mod tests;
