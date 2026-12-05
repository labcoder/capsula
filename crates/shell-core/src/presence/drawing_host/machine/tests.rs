#![expect(
    clippy::fn_params_excessive_bools,
    clippy::struct_excessive_bools,
    reason = "the fake and the rig carry render's receipts and the samples as the bools they are"
)]

use std::{cell::RefCell, mem, rc::Rc, time::Instant};

use kumochi_protocol::{geometry::WindowRef, message::LeaseGeneration};

use super::{DrawingHost, HostError, HostPort, Lease, Opened, State, Terms};
use crate::presence::exclusion::machine::Stand;
use crate::presenter::{Frames, Sample};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Call {
    /// The host given (0 when refused), the lease asked and whether an anchor was given.
    Open(u8, Option<u32>, bool),
    /// The host, and whether the frames counted as shown when it was retired.
    Retire(u8, bool),
    Shown(u8),
    Hidden(u8),
    Bind(u8, u32),
    Revoke(u32),
    Gone(u8),
}
use Call::{Bind, Gone, Hidden, Open, Retire, Revoke, Shown};

const OK: Result<(), HostError> = Ok(());
const LOST: Result<(), HostError> = Err(HostError::Lost);
const FAILED: Result<(), HostError> = Err(HostError::Open);

/// The renderer's admission rules (handle.rs): one host until it is proved gone, one retire at a
/// time, no open or retire once a window was left or the queues closed. A receipt counts only for
/// the request outstanding; any other is a stray, which still reaches the machine.
#[derive(Default)]
struct Fake {
    frames: Rc<RefCell<Frames>>,
    opened: u8,
    unproved: Option<u8>,
    opening: Option<u8>,
    retiring: Option<u8>,
    stuck: bool,
    closed: bool,
    /// The stage thread can't start: the first open closes the queues.
    refuse_spawn: bool,
    /// The next retire's send fails, which closes the queues.
    refuse_retire: bool,
    calls: Vec<Call>,
}

impl Fake {
    fn settle_opened(&mut self, host: u8, opened: Opened) {
        if self.opening == Some(host) {
            self.opening = None;
            if let Opened::Failed { gone } = opened {
                self.lost(host, gone);
            }
        }
    }

    fn settle_retired(&mut self, host: u8, gone: bool) {
        if self.retiring == Some(host) {
            self.retiring = None;
            self.lost(host, gone);
        }
    }

    fn lost(&mut self, host: u8, gone: bool) {
        self.stuck |= !gone;
        if gone && self.unproved == Some(host) {
            self.unproved = None;
        }
    }
}

impl HostPort for Fake {
    type Host = u8;

    fn open(
        &mut self,
        _now: Instant,
        behind: Option<WindowRef>,
        lease: Option<LeaseGeneration>,
    ) -> Option<u8> {
        self.closed |= mem::take(&mut self.refuse_spawn);
        let admitted =
            !self.closed && !self.stuck && self.unproved.is_none() && self.retiring.is_none();
        let host = if admitted { self.opened + 1 } else { 0 };
        self.calls
            .push(Open(host, lease.map(|lease| lease.0), behind.is_some()));
        if !admitted {
            return None;
        }
        self.opened = host;
        self.unproved = Some(host);
        self.opening = Some(host);
        Some(host)
    }

    fn retire(&mut self, _now: Instant, host: u8) -> bool {
        self.calls.push(Retire(host, self.frames.borrow().shown));
        self.closed |= mem::take(&mut self.refuse_retire);
        let admitted =
            !self.closed && !self.stuck && self.unproved == Some(host) && self.retiring.is_none();
        if admitted {
            self.retiring = Some(host);
        }
        admitted
    }

    fn shown(&mut self, host: u8) {
        self.calls.push(Shown(host));
    }

    fn hidden(&mut self, host: u8) {
        self.calls.push(Hidden(host));
    }

    fn bind(&mut self, host: u8, lease: LeaseGeneration) {
        self.calls.push(Bind(host, lease.0));
    }

    fn revoke(&mut self, lease: LeaseGeneration) {
        self.calls.push(Revoke(lease.0));
    }

    fn gone(&mut self, _now: Instant, host: u8) {
        self.calls.push(Gone(host));
    }
}

/// A lease in force, as the terms carry it.
#[expect(
    clippy::unnecessary_wraps,
    reason = "the terms take a lease in force as an option"
)]
fn lease(generation: u32, live: bool) -> Option<Lease> {
    Some(Lease {
        generation: LeaseGeneration(generation),
        live,
    })
}

/// The machine, the renderer's rules and the frames, with the presence owner's terms.
struct Rig {
    machine: DrawingHost<u8>,
    fake: Fake,
    terms: Terms,
}

impl Rig {
    fn new() -> Self {
        Self {
            machine: DrawingHost::default(),
            fake: Fake::default(),
            terms: Terms {
                now: Instant::now(),
                behind: None,
                lease: None,
            },
        }
    }

    /// Host 1 open and counted, with no lease.
    fn showing() -> Self {
        let mut rig = Self::new();
        assert_eq!(rig.sync(true), (OK, vec![Open(1, None, false)]));
        assert_eq!(rig.opened(1, Opened::Shown(None)), (OK, vec![Shown(1)]));
        rig
    }

    fn calls(&mut self) -> Vec<Call> {
        mem::take(&mut self.fake.calls)
    }

    fn frames(&self) -> Rc<RefCell<Frames>> {
        Rc::clone(&self.fake.frames)
    }

    fn shown(&self) -> bool {
        let shown = self.fake.frames.borrow().shown;
        assert_eq!(
            shown,
            self.machine.counted(),
            "frames.shown is true exactly while counted"
        );
        shown
    }

    fn state(&self) -> State<u8> {
        self.machine.state
    }

    fn sync(&mut self, visible: bool) -> (Result<(), HostError>, Vec<Call>) {
        let sample = Sample {
            visible,
            changed: true,
        };
        let frames = self.frames();
        let done = self
            .machine
            .sync(&mut self.fake, &frames, sample, self.terms);
        (done, self.calls())
    }

    fn opened(&mut self, host: u8, opened: Opened) -> (Result<(), HostError>, Vec<Call>) {
        self.fake.settle_opened(host, opened);
        let frames = self.frames();
        let done = self
            .machine
            .opened(&mut self.fake, &frames, host, opened, self.terms);
        (done, self.calls())
    }

    fn excluded(&mut self, host: u8, generation: u32, ok: bool) -> Vec<Call> {
        let frames = self.frames();
        self.machine.excluded(
            &mut self.fake,
            &frames,
            host,
            LeaseGeneration(generation),
            ok,
            self.terms,
        );
        self.calls()
    }

    fn lease(&mut self, lease: Option<Lease>) -> Vec<Call> {
        self.terms.lease = lease;
        let frames = self.frames();
        self.machine.lease(&mut self.fake, &frames, self.terms);
        self.calls()
    }

    fn retired(&mut self, host: u8, gone: bool) -> (Result<(), HostError>, Vec<Call>) {
        self.fake.settle_retired(host, gone);
        let done = self.machine.retired(&mut self.fake, host, gone, self.terms);
        (done, self.calls())
    }

    fn ended(&mut self, host: u8) -> (Result<(), HostError>, Vec<Call>) {
        let frames = self.frames();
        let done = self
            .machine
            .ended(&mut self.fake, &frames, host, self.terms);
        (done, self.calls())
    }

    fn quit(&mut self) {
        let frames = self.frames();
        self.machine.quit(&mut self.fake, &frames, self.terms);
    }

    fn overdue(&mut self, host: u8) -> (bool, Vec<Call>) {
        let frames = self.frames();
        let done = self
            .machine
            .overdue(&mut self.fake, &frames, host, self.terms);
        (done, self.calls())
    }

    fn stopped(&mut self, host: Option<u8>, gone: bool) -> Vec<Call> {
        self.fake.closed = true;
        let frames = self.frames();
        self.machine
            .stopped(&mut self.fake, &frames, host, gone, self.terms);
        self.calls()
    }
}

#[test]
fn a_hidden_drawing_shows_the_next_in_a_fresh_host() {
    let mut rig = Rig::new();
    assert_eq!(rig.sync(false), (OK, vec![]), "nothing opens");
    assert_eq!(rig.state(), State::Closed);
    assert_eq!(rig.sync(true), (OK, vec![Open(1, None, false)]));
    assert!(!rig.shown(), "an open sent counts nothing");
    assert_eq!(rig.opened(1, Opened::Shown(None)), (OK, vec![Shown(1)]));
    assert!(rig.shown());
    assert_eq!(rig.sync(true), (OK, vec![]));
    assert_eq!(
        rig.sync(false),
        (OK, vec![Hidden(1), Retire(1, false)]),
        "blank before the retire"
    );
    assert!(!rig.shown());
    assert_eq!(rig.sync(false), (OK, vec![]), "one retire");
    assert_eq!(rig.retired(1, true), (OK, vec![Gone(1)]));
    assert_eq!(rig.state(), State::Closed);
    assert_eq!(rig.sync(true), (OK, vec![Open(2, None, false)]));
    assert_eq!(rig.opened(2, Opened::Shown(None)), (OK, vec![Shown(2)]));
    assert!(rig.shown());
}

#[test]
fn a_refused_retire_stays_hidden_without_retry_and_never_shows_again() {
    let mut rig = Rig::showing();
    rig.fake.refuse_retire = true;
    assert_eq!(rig.sync(false), (LOST, vec![Hidden(1), Retire(1, false)]));
    assert_eq!(rig.state(), State::Lost { host: Some(1) });
    assert!(!rig.shown());
    assert_eq!(rig.sync(false), (OK, vec![]), "no retry");
    assert_eq!(rig.sync(true), (LOST, vec![]), "never shows again");
    assert_eq!(rig.sync(true), (LOST, vec![]));
    assert!(!rig.shown());
}

#[test]
fn a_late_retire_shows_nothing_until_its_proof_then_a_fresh_host() {
    let mut rig = Rig::showing();
    assert_eq!(rig.sync(false), (OK, vec![Hidden(1), Retire(1, false)]));
    assert_eq!(rig.overdue(1), (true, vec![]), "a late retire refuses once");
    assert_eq!(
        rig.state(),
        State::Retiring {
            host: 1,
            asked: None,
            late: true
        }
    );
    assert_eq!(rig.overdue(1), (false, vec![]), "and only once");
    assert_eq!(rig.sync(true), (OK, vec![]), "no open before the proof");
    assert!(!rig.shown());
    assert_eq!(rig.retired(1, true), (OK, vec![Gone(1)]));
    assert_eq!(rig.sync(true), (OK, vec![Open(2, None, false)]));
    assert_eq!(rig.opened(2, Opened::Shown(None)), (OK, vec![Shown(2)]));
    assert!(rig.shown());
}

#[test]
fn a_hide_whose_window_stays_shows_nothing_after_it() {
    let mut rig = Rig::showing();
    assert_eq!(rig.sync(false), (OK, vec![Hidden(1), Retire(1, false)]));
    assert_eq!(rig.retired(1, false), (OK, vec![]), "a window is left");
    assert_eq!(rig.state(), State::Lost { host: Some(1) });
    assert_eq!(
        rig.sync(true),
        (LOST, vec![]),
        "no fresh host while the last may hold old pixels"
    );
    assert_eq!(rig.sync(true), (LOST, vec![]), "and no retry");
    assert!(!rig.shown());
}

#[test]
fn an_unconfirmed_open_never_counts_and_is_retired_not_reused() {
    let mut rig = Rig::new();
    assert_eq!(rig.sync(true), (OK, vec![Open(1, None, false)]));
    assert_eq!(rig.overdue(1), (true, vec![Retire(1, false)]));
    assert_eq!(
        rig.opened(1, Opened::Shown(None)),
        (OK, vec![]),
        "an open retired before its receipt never counts"
    );
    assert!(!rig.shown());
    assert_eq!(rig.sync(true), (OK, vec![]));
    assert_eq!(rig.retired(1, true), (OK, vec![Gone(1)]));
    assert_eq!(rig.sync(true), (OK, vec![Open(2, None, false)]));
    assert_eq!(rig.opened(2, Opened::Shown(None)), (OK, vec![Shown(2)]));
    assert!(rig.shown());
}

#[test]
fn a_host_that_cannot_open_leaves_none() {
    let mut rig = Rig::new();
    assert_eq!(rig.sync(true), (OK, vec![Open(1, None, false)]));
    assert_eq!(
        rig.opened(1, Opened::Failed { gone: true }),
        (FAILED, vec![Gone(1)])
    );
    assert_eq!(rig.state(), State::Closed, "no window is left of it");
    assert_eq!(rig.sync(true), (OK, vec![Open(2, None, false)]));
    assert_eq!(rig.opened(2, Opened::Shown(None)), (OK, vec![Shown(2)]));

    let mut rig = Rig::new();
    assert_eq!(rig.sync(true), (OK, vec![Open(1, None, false)]));
    assert_eq!(
        rig.opened(1, Opened::Failed { gone: false }),
        (FAILED, vec![])
    );
    assert_eq!(
        rig.state(),
        State::Lost { host: Some(1) },
        "a window is left"
    );
    assert_eq!(rig.sync(true), (LOST, vec![]));

    let mut rig = Rig::new();
    rig.fake.refuse_spawn = true;
    assert_eq!(rig.sync(true), (LOST, vec![Open(0, None, false)]));
    assert_eq!(rig.state(), State::Lost { host: None });
    assert_eq!(rig.sync(true), (LOST, vec![]), "no second open");
    assert!(!rig.shown());
}

#[test]
fn paints_count_only_when_excluded_under_the_live_lease() {
    let mut rig = Rig::new();
    rig.terms.lease = lease(3, true);
    assert_eq!(
        rig.sync(true),
        (OK, vec![Open(1, Some(3), false), Bind(1, 3)])
    );
    assert_eq!(
        rig.opened(1, Opened::Shown(None)),
        (OK, vec![]),
        "no cover yet"
    );
    assert!(!rig.shown());
    assert_eq!(rig.excluded(1, 3, true), vec![Shown(1)]);
    assert!(rig.shown());
    assert_eq!(
        rig.lease(lease(4, true)),
        vec![Hidden(1)],
        "a newer live lease"
    );
    assert!(!rig.shown());
    assert_eq!(rig.lease(None), vec![Shown(1)], "no lease live");
    assert!(rig.shown());

    let mut rig = Rig::new();
    rig.terms.lease = lease(3, true);
    assert_eq!(
        rig.sync(true),
        (OK, vec![Open(1, Some(3), false), Bind(1, 3)])
    );
    assert_eq!(
        rig.opened(1, Opened::Shown(Some(LeaseGeneration(3)))),
        (OK, vec![Shown(1)]),
        "excluded before the show"
    );
    assert!(rig.shown());
}

#[test]
fn a_failed_open_revokes_only_the_lease_it_was_asked_under() {
    let mut rig = Rig::new();
    rig.terms.lease = lease(3, false);
    assert_eq!(
        rig.sync(true),
        (OK, vec![Open(1, Some(3), false), Bind(1, 3)])
    );
    rig.terms.lease = lease(4, true);
    assert_eq!(
        rig.opened(1, Opened::Failed { gone: true }),
        (FAILED, vec![Revoke(3), Gone(1)])
    );

    let mut rig = Rig::new();
    assert_eq!(rig.sync(true), (OK, vec![Open(1, None, false)]));
    rig.terms.lease = lease(4, true);
    assert_eq!(
        rig.opened(1, Opened::Failed { gone: true }),
        (FAILED, vec![Gone(1)]),
        "asked under none, it revokes none"
    );
}

#[test]
fn the_open_binds_the_drawing_slot_only_under_a_lease_until_proved_gone() {
    let mut rig = Rig::showing();
    assert_eq!(
        rig.sync(false),
        (OK, vec![Hidden(1), Retire(1, false)]),
        "not gone yet"
    );
    rig.terms.lease = lease(2, true);
    assert_eq!(rig.sync(true), (OK, vec![]));
    assert_eq!(rig.retired(1, true), (OK, vec![Gone(1)]));
    assert_eq!(
        rig.sync(true),
        (OK, vec![Open(2, Some(2), false), Bind(2, 2)])
    );
    assert_eq!(
        rig.opened(2, Opened::Shown(Some(LeaseGeneration(2)))),
        (OK, vec![Shown(2)])
    );
    assert_eq!(rig.sync(false), (OK, vec![Hidden(2), Retire(2, false)]));
    assert_eq!(
        rig.retired(2, false),
        (OK, vec![]),
        "a window is left: no proof"
    );
    assert_eq!(rig.state(), State::Lost { host: Some(2) });
}

#[test]
fn an_ended_host_is_retired_before_the_next_opens() {
    let mut rig = Rig::showing();
    assert_eq!(rig.ended(1), (OK, vec![Hidden(1), Retire(1, false)]));
    assert!(!rig.shown());
    assert_eq!(rig.sync(true), (OK, vec![]), "one window at a time");
    assert_eq!(rig.retired(1, true), (OK, vec![Gone(1)]));
    assert_eq!(rig.sync(true), (OK, vec![Open(2, None, false)]));
}

#[test]
fn an_overdue_host_whose_retire_is_refused_is_still_refused() {
    let mut rig = Rig::showing();
    rig.fake.refuse_retire = true;
    assert_eq!(rig.overdue(1), (true, vec![Hidden(1), Retire(1, false)]));
    assert_eq!(rig.state(), State::Lost { host: Some(1) });
    assert!(!rig.shown());
    assert_eq!(rig.sync(true), (LOST, vec![]));
}

#[test]
fn an_overdue_opening_host_whose_retire_is_refused_is_lost_and_keeps_its_slot_bound() {
    let mut rig = Rig::new();
    rig.terms.lease = lease(3, false);
    assert_eq!(
        rig.sync(true),
        (OK, vec![Open(1, Some(3), false), Bind(1, 3)])
    );
    rig.fake.refuse_retire = true;
    assert_eq!(
        rig.overdue(1),
        (true, vec![Retire(1, false)]),
        "never shown, so nothing to hide"
    );
    assert_eq!(rig.state(), State::Lost { host: Some(1) });
    assert!(!rig.shown());
    assert_eq!(
        rig.opened(1, Opened::Failed { gone: false }).1,
        vec![],
        "the open's lease was dropped, so nothing revokes the bound slot"
    );
    assert_eq!(rig.sync(true), (LOST, vec![]), "lost is final");
}

#[test]
fn an_overdue_host_is_retired_once_and_refused() {
    let mut rig = Rig::showing();
    assert_eq!(rig.overdue(1), (true, vec![Hidden(1), Retire(1, false)]));
    assert!(!rig.shown());
    assert_eq!(
        rig.overdue(1),
        (true, vec![]),
        "the late retire, named once"
    );
    assert_eq!(rig.overdue(1), (false, vec![]));
}

#[test]
fn a_stopped_stage_refuses_every_later_show() {
    let mut rig = Rig::new();
    assert_eq!(rig.stopped(None, false), vec![]);
    assert_eq!(rig.state(), State::Lost { host: None });
    assert_eq!(rig.sync(true), (LOST, vec![]));

    let mut rig = Rig::new();
    assert_eq!(rig.sync(true), (OK, vec![Open(1, None, false)]));
    assert_eq!(rig.stopped(Some(1), true), vec![Gone(1)]);
    assert_eq!(rig.state(), State::Lost { host: None });
    assert_eq!(rig.sync(true), (LOST, vec![]));

    let mut rig = Rig::showing();
    assert_eq!(rig.stopped(Some(1), false), vec![Hidden(1)]);
    assert_eq!(rig.state(), State::Lost { host: Some(1) });
    assert!(!rig.shown());
    assert_eq!(rig.sync(true), (LOST, vec![]));
    assert_eq!(
        rig.stopped(Some(1), true),
        vec![Gone(1)],
        "the join proves it"
    );
    assert_eq!(rig.state(), State::Lost { host: None });

    let mut rig = Rig::showing();
    assert_eq!(rig.sync(false), (OK, vec![Hidden(1), Retire(1, false)]));
    assert_eq!(rig.stopped(Some(9), true), vec![], "another host's proof");
    assert_eq!(rig.state(), State::Lost { host: Some(1) });
}

#[test]
fn receipts_for_another_host_change_nothing() {
    let mut rig = Rig::showing();
    assert_eq!(rig.opened(9, Opened::Failed { gone: false }), (OK, vec![]));
    assert_eq!(rig.excluded(9, 3, true), vec![]);
    assert_eq!(rig.retired(9, false), (OK, vec![]));
    assert_eq!(rig.ended(9), (OK, vec![]));
    assert_eq!(rig.overdue(9), (false, vec![]));
    assert_eq!(
        rig.state(),
        State::Open {
            host: 1,
            excluded: None,
            counted: true
        }
    );
    assert!(rig.shown());
}

#[test]
fn a_refused_exclude_never_records_its_lease() {
    let mut rig = Rig::new();
    rig.terms.lease = lease(3, true);
    assert_eq!(
        rig.sync(true),
        (OK, vec![Open(1, Some(3), false), Bind(1, 3)])
    );
    assert_eq!(rig.opened(1, Opened::Shown(None)), (OK, vec![]));
    assert_eq!(rig.excluded(1, 3, false), vec![]);
    assert_eq!(rig.lease(lease(3, true)), vec![]);
    assert!(!rig.shown());
}

#[test]
fn an_older_leases_exclude_never_counts_under_a_newer_live_one() {
    let mut rig = Rig::new();
    rig.terms.lease = lease(4, true);
    assert_eq!(
        rig.sync(true),
        (OK, vec![Open(1, Some(4), false), Bind(1, 4)])
    );
    assert_eq!(rig.opened(1, Opened::Shown(None)), (OK, vec![]));
    assert_eq!(rig.excluded(1, 3, true), vec![]);
    assert!(!rig.shown());
    assert_eq!(rig.excluded(1, 4, true), vec![Shown(1)]);
    assert!(rig.shown());
}

#[test]
fn a_lease_that_begins_while_opening_counts_only_once_excluded() {
    let mut rig = Rig::new();
    assert_eq!(rig.sync(true), (OK, vec![Open(1, None, false)]));
    rig.terms.lease = lease(5, false);
    assert_eq!(
        rig.opened(1, Opened::Shown(None)),
        (OK, vec![Shown(1)]),
        "in force but not live: no lease is live"
    );
    assert_eq!(
        rig.lease(lease(5, true)),
        vec![Hidden(1)],
        "live, with no cover"
    );
    assert_eq!(rig.excluded(1, 5, true), vec![Shown(1)]);

    let mut rig = Rig::new();
    assert_eq!(rig.sync(true), (OK, vec![Open(1, None, false)]));
    rig.terms.lease = lease(5, false);
    assert_eq!(rig.opened(1, Opened::Shown(None)), (OK, vec![Shown(1)]));
    assert_eq!(
        rig.excluded(1, 5, true),
        vec![],
        "the cover routed before the grant"
    );
    assert_eq!(
        rig.lease(lease(5, true)),
        vec![],
        "so the grant doesn't flicker"
    );
    assert!(rig.shown());
}

#[test]
fn a_failed_open_while_retiring_stays_retiring() {
    let mut rig = Rig::new();
    rig.terms.lease = lease(3, false);
    assert_eq!(
        rig.sync(true),
        (OK, vec![Open(1, Some(3), false), Bind(1, 3)])
    );
    assert_eq!(rig.sync(false), (OK, vec![Retire(1, false)]));
    assert_eq!(
        rig.opened(1, Opened::Failed { gone: true }),
        (OK, vec![Revoke(3), Gone(1)])
    );
    assert_eq!(
        rig.state(),
        State::Retiring {
            host: 1,
            asked: None,
            late: false
        }
    );
    assert_eq!(rig.sync(true), (OK, vec![]), "the retire is still out");
    assert_eq!(rig.retired(1, true), (OK, vec![Gone(1)]));
    assert_eq!(
        rig.sync(true),
        (OK, vec![Open(2, Some(3), false), Bind(2, 3)])
    );
}

#[test]
fn a_reopen_takes_the_terms_of_that_moment() {
    let mut rig = Rig::showing();
    assert_eq!(rig.sync(false), (OK, vec![Hidden(1), Retire(1, false)]));
    rig.terms.behind = Some(WindowRef(7));
    rig.terms.lease = lease(6, true);
    assert_eq!(rig.sync(true), (OK, vec![]));
    assert_eq!(rig.retired(1, true), (OK, vec![Gone(1)]));
    assert_eq!(
        rig.sync(true),
        (OK, vec![Open(2, Some(6), true), Bind(2, 6)])
    );
}

#[test]
fn a_stray_proof_in_lost_releases_nothing() {
    let mut rig = Rig::showing();
    rig.fake.refuse_retire = true;
    assert_eq!(rig.sync(false), (LOST, vec![Hidden(1), Retire(1, false)]));
    assert_eq!(rig.retired(1, true), (OK, vec![]), "no retire was out");
    assert_eq!(rig.state(), State::Lost { host: Some(1) });
}

#[test]
fn stale_receipts_for_an_earlier_host_are_ignored_while_opening_or_retiring() {
    let mut rig = Rig::showing();
    assert_eq!(rig.sync(false), (OK, vec![Hidden(1), Retire(1, false)]));
    assert_eq!(rig.retired(1, true), (OK, vec![Gone(1)]));
    assert_eq!(rig.sync(true), (OK, vec![Open(2, None, false)]));
    let opening = State::Opening {
        host: 2,
        asked: None,
    };
    let stale = |rig: &mut Rig| {
        assert_eq!(rig.opened(1, Opened::Failed { gone: false }), (OK, vec![]));
        assert_eq!(rig.excluded(1, 3, true), vec![]);
        assert_eq!(rig.ended(1), (OK, vec![]));
        assert_eq!(rig.retired(1, false), (OK, vec![]));
        assert_eq!(rig.overdue(1), (false, vec![]));
    };
    stale(&mut rig);
    assert_eq!(rig.state(), opening);
    assert_eq!(rig.sync(false), (OK, vec![Retire(2, false)]));
    stale(&mut rig);
    assert_eq!(
        rig.state(),
        State::Retiring {
            host: 2,
            asked: None,
            late: false
        }
    );
}

#[test]
fn a_second_end_before_a_paint_counts_is_the_last_retire_and_refuses_every_later_scene() {
    let mut rig = Rig::showing();
    assert_eq!(rig.ended(1), (OK, vec![Hidden(1), Retire(1, false)]));
    assert_eq!(rig.retired(1, true), (OK, vec![Gone(1)]));
    assert_eq!(rig.sync(true), (OK, vec![Open(2, None, false)]));
    assert_eq!(rig.opened(2, Opened::Shown(None)), (OK, vec![Shown(2)]));
    assert_eq!(
        rig.ended(2),
        (LOST, vec![Hidden(2), Retire(2, false)]),
        "the second end before a counted paint"
    );
    assert_eq!(
        rig.sync(true),
        (LOST, vec![]),
        "refused before the proof, with no second retire"
    );
    assert_eq!(rig.retired(2, true), (OK, vec![Gone(2)]));
    assert_eq!(rig.state(), State::Lost { host: None });
    assert_eq!(
        rig.sync(true),
        (LOST, vec![]),
        "a fresh scene after the proof"
    );
}

#[test]
fn a_counted_paint_between_two_ends_reopens_after_each() {
    let mut rig = Rig::showing();
    assert_eq!(rig.ended(1), (OK, vec![Hidden(1), Retire(1, false)]));
    assert_eq!(rig.retired(1, true), (OK, vec![Gone(1)]));
    assert_eq!(rig.sync(true), (OK, vec![Open(2, None, false)]));
    assert_eq!(rig.opened(2, Opened::Shown(None)), (OK, vec![Shown(2)]));
    rig.machine.painted();
    assert_eq!(rig.ended(2), (OK, vec![Hidden(2), Retire(2, false)]));
    assert_eq!(rig.retired(2, true), (OK, vec![Gone(2)]));
    assert_eq!(rig.sync(true), (OK, vec![Open(3, None, false)]));
}

#[test]
fn an_end_repeated_or_for_another_host_spends_nothing() {
    let mut rig = Rig::showing();
    assert_eq!(rig.ended(1), (OK, vec![Hidden(1), Retire(1, false)]));
    assert_eq!(rig.ended(1), (OK, vec![]), "the same end again");
    assert_eq!(rig.ended(7), (OK, vec![]), "another host's end");
    assert_eq!(
        rig.sync(true),
        (OK, vec![]),
        "still a reopen after the proof, not the last retire"
    );
    assert_eq!(rig.retired(1, true), (OK, vec![Gone(1)]));
    assert_eq!(rig.sync(true), (OK, vec![Open(2, None, false)]));
}

#[test]
fn an_opening_host_ended_with_its_retire_refused_is_lost_and_drops_its_lease() {
    let mut rig = Rig::new();
    rig.terms.lease = lease(3, true);
    assert_eq!(
        rig.sync(true),
        (OK, vec![Open(1, Some(3), false), Bind(1, 3)])
    );
    rig.fake.refuse_retire = true;
    assert_eq!(rig.ended(1), (LOST, vec![Retire(1, false)]));
    assert_eq!(rig.state(), State::Lost { host: Some(1) });
    assert_eq!(
        rig.opened(1, Opened::Failed { gone: false }),
        (OK, vec![]),
        "a later failed open revokes nothing"
    );
}

#[test]
fn quit_opens_nothing_again_from_any_state() {
    let mut rig = Rig::new();
    rig.quit();
    assert_eq!(
        (rig.state(), rig.calls()),
        (State::Lost { host: None }, vec![])
    );
    assert_eq!(rig.sync(true), (LOST, vec![]));

    let mut rig = Rig::new();
    assert_eq!(rig.sync(true), (OK, vec![Open(1, None, false)]));
    rig.quit();
    assert_eq!(rig.calls(), [Retire(1, false)], "an opening host");
    assert_eq!(rig.sync(true), (LOST, vec![]));

    let mut rig = Rig::showing();
    rig.quit();
    assert_eq!(rig.calls(), [Hidden(1), Retire(1, false)], "an open host");
    assert!(rig.machine.awaiting());
    assert_eq!(rig.retired(1, true), (OK, vec![Gone(1)]));
    assert_eq!(
        (rig.state(), rig.machine.awaiting()),
        (State::Lost { host: None }, false)
    );

    let mut rig = Rig::showing();
    assert_eq!(rig.sync(false), (OK, vec![Hidden(1), Retire(1, false)]));
    rig.quit();
    assert_eq!(rig.calls(), [], "a retire already out is not sent again");
    assert_eq!(rig.overdue(1), (true, vec![]));
    assert_eq!(rig.retired(1, true), (OK, vec![Gone(1)]));
    assert_eq!(
        rig.state(),
        State::Lost { host: None },
        "and it was the last"
    );
}

#[test]
fn lease_of_maps_each_stand() {
    let generation = LeaseGeneration(3);
    assert_eq!(Lease::of(Stand::Acquiring, generation), lease(3, false));
    assert_eq!(Lease::of(Stand::Granted, generation), lease(3, true));
    for stand in [Stand::Idle, Stand::Restoring, Stand::Debt] {
        assert_eq!(Lease::of(stand, generation), None, "{stand:?}");
    }
}

#[test]
fn a_failed_open_that_leaves_a_window_while_retiring_still_takes_the_retires_proof() {
    let mut rig = Rig::new();
    rig.terms.lease = lease(3, false);
    assert_eq!(
        rig.sync(true),
        (OK, vec![Open(1, Some(3), false), Bind(1, 3)])
    );
    assert_eq!(rig.sync(false), (OK, vec![Retire(1, false)]));
    assert_eq!(rig.sync(true), (OK, vec![]));
    assert_eq!(
        rig.opened(1, Opened::Failed { gone: false }),
        (OK, vec![Revoke(3)]),
        "the retire behind it decides"
    );
    assert_eq!(rig.retired(1, true), (OK, vec![Gone(1)]), "proved gone");
    assert_eq!(
        rig.sync(true),
        (LOST, vec![Open(0, Some(3), false)]),
        "then the stuck renderer refuses the next open"
    );
    assert_eq!(rig.state(), State::Lost { host: None });
}

#[derive(Clone, Copy, Debug)]
enum Input {
    Sync(bool),
    Opened(Opened),
    Excluded(u32, bool),
    Lease,
    Retired(bool),
    Ended,
    Overdue,
    Stopped(Option<u8>, bool),
}

/// One cell: the state and `want`, the lease in force, the input, then the next state, the
/// calls and what the call answered (`overdue`'s answer as the bool).
type Cell = (
    State<u8>,
    bool,
    Option<Lease>,
    Input,
    State<u8>,
    &'static [Call],
    (Result<(), HostError>, bool),
);

/// The next state, the calls, and the answer with `overdue`'s as the bool.
type Outcome = (State<u8>, Vec<Call>, (Result<(), HostError>, bool));

/// Runs `input` for `host` from `state`, with the renderer's admission as that state implies:
/// the next state, the calls, and the answer.
fn run(state: State<u8>, want: bool, lease: Option<Lease>, input: Input, host: u8) -> Outcome {
    let mut rig = Rig::new();
    rig.terms.lease = lease;
    rig.machine = DrawingHost {
        state,
        want,
        ..DrawingHost::default()
    };
    let fake = &mut rig.fake;
    match state {
        State::Closed => {}
        State::Opening { host, .. } => {
            (fake.opened, fake.unproved, fake.opening) = (host, Some(host), Some(host));
        }
        State::Open { host, counted, .. } => {
            (fake.opened, fake.unproved) = (host, Some(host));
            fake.frames.borrow_mut().shown = counted;
        }
        State::Retiring { host, .. } => {
            (fake.opened, fake.unproved) = (host, Some(host));
            (fake.opening, fake.retiring) = (Some(host), Some(host));
        }
        State::Lost { host: Some(host) } => {
            (fake.opened, fake.unproved, fake.stuck) = (host, Some(host), true);
        }
        State::Lost { host: None } => fake.closed = true,
    }
    let (answer, calls) = match input {
        Input::Sync(visible) => {
            let (done, calls) = rig.sync(visible);
            ((done, false), calls)
        }
        Input::Opened(opened) => {
            let (done, calls) = rig.opened(host, opened);
            ((done, false), calls)
        }
        Input::Excluded(generation, ok) => ((OK, false), rig.excluded(host, generation, ok)),
        Input::Lease => ((OK, false), rig.lease(lease)),
        Input::Retired(gone) => {
            let (done, calls) = rig.retired(host, gone);
            ((done, false), calls)
        }
        Input::Ended => {
            let (done, calls) = rig.ended(host);
            ((done, false), calls)
        }
        Input::Overdue => {
            let (overdue, calls) = rig.overdue(host);
            ((OK, overdue), calls)
        }
        Input::Stopped(named, gone) => ((OK, false), rig.stopped(named, gone)),
    };
    rig.shown();
    (rig.state(), calls, answer)
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table row per cell")]
fn every_variant_meets_the_table() {
    use Input::{Ended, Excluded, Overdue, Retired, Stopped, Sync};
    use State::{Closed, Lost};
    let opening = |asked: Option<u32>| State::Opening {
        host: 1,
        asked: asked.map(LeaseGeneration),
    };
    let open = |excluded: Option<u32>, counted| State::Open {
        host: 1,
        excluded: excluded.map(LeaseGeneration),
        counted,
    };
    let retiring = |asked: Option<u32>, late| State::Retiring {
        host: 1,
        asked: asked.map(LeaseGeneration),
        late,
    };
    let shown = |excluded: Option<u32>| Input::Opened(Opened::Shown(excluded.map(LeaseGeneration)));
    let failed = |gone| Input::Opened(Opened::Failed { gone });
    let live = lease(3, true);
    let ok = (OK, false);
    let no = ok;
    #[rustfmt::skip]
    let cells: Vec<Cell> = vec![
        (Closed, false, None, Sync(true), opening(None), &[Open(1, None, false)], ok),
        (Closed, false, live, Sync(true), opening(Some(3)), &[Open(1, Some(3), false), Bind(1, 3)], ok),
        (Closed, false, None, Sync(false), Closed, &[], ok),
        (Closed, false, None, shown(None), Closed, &[], ok),
        (Closed, false, None, failed(true), Closed, &[], ok),
        (Closed, false, None, Excluded(3, true), Closed, &[], ok),
        (Closed, false, live, Input::Lease, Closed, &[], ok),
        (Closed, true, None, Retired(true), Closed, &[], ok),
        (Closed, true, None, Ended, Closed, &[], ok),
        (Closed, true, None, Overdue, Closed, &[], no),
        (Closed, true, None, Stopped(None, false), Lost { host: None }, &[], ok),
        (Closed, true, None, Stopped(Some(9), true), Lost { host: None }, &[], ok),
        (opening(None), true, None, Sync(true), opening(None), &[], ok),
        (opening(None), true, None, Sync(false), retiring(None, false), &[Retire(1, false)], ok),
        (opening(None), true, None, shown(None), open(None, true), &[Shown(1)], ok),
        (opening(None), true, None, failed(true), Closed, &[Gone(1)], (FAILED, false)),
        (opening(None), true, None, failed(false), Lost { host: Some(1) }, &[], (FAILED, false)),
        (opening(None), true, None, Excluded(3, true), opening(None), &[], ok),
        (opening(None), true, live, Input::Lease, opening(None), &[], ok),
        (opening(None), true, None, Retired(true), opening(None), &[], ok),
        (opening(None), true, None, Ended, retiring(None, false), &[Retire(1, false)], ok),
        (opening(None), true, None, Overdue, retiring(None, false), &[Retire(1, false)], (OK, true)),
        (opening(None), true, None, Stopped(Some(1), true), Lost { host: None }, &[Gone(1)], ok),
        (opening(None), true, None, Stopped(Some(1), false), Lost { host: Some(1) }, &[], ok),
        (opening(None), true, None, Stopped(None, true), Lost { host: Some(1) }, &[], ok),
        (opening(Some(3)), true, live, shown(Some(3)), open(Some(3), true), &[Shown(1)], ok),
        (opening(Some(3)), true, live, shown(None), open(None, false), &[], ok),
        (opening(Some(3)), true, live, failed(true), Closed, &[Revoke(3), Gone(1)], (FAILED, false)),
        (opening(Some(3)), true, live, failed(false), Lost { host: Some(1) }, &[Revoke(3)], (FAILED, false)),
        (opening(Some(3)), false, live, Sync(false), retiring(Some(3), false), &[Retire(1, false)], ok),
        (opening(Some(3)), true, live, Ended, retiring(Some(3), false), &[Retire(1, false)], ok),
        (opening(Some(3)), true, live, Overdue, retiring(Some(3), false), &[Retire(1, false)], (OK, true)),
        (opening(Some(3)), true, live, Excluded(3, true), opening(Some(3)), &[], ok),
        (opening(Some(3)), true, live, Stopped(Some(1), true), Lost { host: None }, &[Gone(1)], ok),
        (open(None, true), true, None, Sync(true), open(None, true), &[], ok),
        (open(None, true), true, None, Sync(false), retiring(None, false), &[Hidden(1), Retire(1, false)], ok),
        (open(None, true), true, None, shown(None), open(None, true), &[], ok),
        (open(None, true), true, None, failed(true), open(None, true), &[], ok),
        (open(None, true), true, None, Excluded(3, false), open(None, true), &[], ok),
        (open(None, true), true, None, Excluded(3, true), open(Some(3), true), &[], ok),
        (open(None, true), true, live, Input::Lease, open(None, false), &[Hidden(1)], ok),
        (open(None, true), true, None, Retired(true), open(None, true), &[], ok),
        (open(None, true), true, None, Ended, retiring(None, false), &[Hidden(1), Retire(1, false)], ok),
        (open(None, true), true, None, Overdue, retiring(None, false), &[Hidden(1), Retire(1, false)], (OK, true)),
        (open(None, true), true, None, Stopped(Some(1), true), Lost { host: None }, &[Hidden(1), Gone(1)], ok),
        (open(None, true), true, None, Stopped(Some(9), true), Lost { host: Some(1) }, &[Hidden(1)], ok),
        (open(None, false), true, live, Sync(true), open(None, false), &[], ok),
        (open(None, false), false, live, Sync(false), retiring(None, false), &[Retire(1, false)], ok),
        (open(None, false), true, live, Excluded(3, true), open(Some(3), true), &[Shown(1)], ok),
        (open(None, false), true, live, Excluded(2, true), open(Some(2), false), &[], ok),
        (open(None, false), true, live, Excluded(3, false), open(None, false), &[], ok),
        (open(None, false), true, None, Input::Lease, open(None, true), &[Shown(1)], ok),
        (open(None, false), true, lease(3, false), Input::Lease, open(None, true), &[Shown(1)], ok),
        (open(None, false), true, live, Stopped(Some(1), false), Lost { host: Some(1) }, &[], ok),
        (open(Some(3), true), true, live, Input::Lease, open(Some(3), true), &[], ok),
        (open(Some(3), true), true, lease(4, true), Input::Lease, open(Some(3), false), &[Hidden(1)], ok),
        (retiring(Some(3), false), true, None, Sync(true), retiring(Some(3), false), &[], ok),
        (retiring(Some(3), false), true, None, shown(None), retiring(Some(3), false), &[], ok),
        (retiring(Some(3), false), true, None, failed(true), retiring(None, false), &[Revoke(3), Gone(1)], ok),
        (retiring(Some(3), false), true, None, failed(false), retiring(None, false), &[Revoke(3)], ok),
        (retiring(Some(3), true), true, None, failed(false), retiring(None, true), &[Revoke(3)], ok),
        (retiring(Some(3), false), true, None, Excluded(3, true), retiring(Some(3), false), &[], ok),
        (retiring(Some(3), false), true, live, Input::Lease, retiring(Some(3), false), &[], ok),
        (retiring(None, false), false, None, Retired(true), Closed, &[Gone(1)], ok),
        (retiring(None, false), true, None, Retired(true), Closed, &[Gone(1)], ok),
        (retiring(None, false), true, None, Retired(false), Lost { host: Some(1) }, &[], (LOST, false)),
        (retiring(None, false), false, None, Retired(false), Lost { host: Some(1) }, &[], ok),
        (retiring(None, false), true, None, Ended, retiring(None, false), &[], ok),
        (retiring(Some(3), false), true, None, Overdue, retiring(Some(3), true), &[], (OK, true)),
        (retiring(None, true), true, None, Overdue, retiring(None, true), &[], no),
        (retiring(None, true), false, None, Retired(true), Closed, &[Gone(1)], ok),
        (retiring(None, false), true, None, Stopped(Some(1), true), Lost { host: None }, &[Gone(1)], ok),
        (retiring(None, false), true, None, Stopped(Some(1), false), Lost { host: Some(1) }, &[], ok),
        (retiring(None, false), true, None, failed(true), retiring(None, false), &[Gone(1)], ok),
        (retiring(Some(3), false), true, None, Retired(false), Lost { host: Some(1) }, &[], (LOST, false)),
        (Lost { host: Some(1) }, true, None, Sync(true), Lost { host: Some(1) }, &[], (LOST, false)),
        (Lost { host: Some(1) }, true, None, Sync(false), Lost { host: Some(1) }, &[], ok),
        (Lost { host: Some(1) }, true, None, shown(None), Lost { host: Some(1) }, &[], ok),
        (Lost { host: Some(1) }, true, None, failed(true), Lost { host: Some(1) }, &[], ok),
        (Lost { host: Some(1) }, true, None, failed(false), Lost { host: Some(1) }, &[], ok),
        (Lost { host: Some(1) }, true, None, Excluded(3, true), Lost { host: Some(1) }, &[], ok),
        (Lost { host: Some(1) }, true, None, Input::Lease, Lost { host: Some(1) }, &[], ok),
        (Lost { host: Some(1) }, true, None, Retired(true), Lost { host: Some(1) }, &[], ok),
        (Lost { host: Some(1) }, true, None, Ended, Lost { host: Some(1) }, &[], ok),
        (Lost { host: Some(1) }, true, None, Overdue, Lost { host: Some(1) }, &[], no),
        (Lost { host: Some(1) }, true, None, Stopped(Some(1), true), Lost { host: None }, &[Gone(1)], ok),
        (Lost { host: Some(1) }, true, None, Stopped(Some(1), false), Lost { host: Some(1) }, &[], ok),
        (Lost { host: None }, true, None, Sync(true), Lost { host: None }, &[], (LOST, false)),
        (Lost { host: None }, true, None, Sync(false), Lost { host: None }, &[], ok),
        (Lost { host: None }, true, None, shown(None), Lost { host: None }, &[], ok),
        (Lost { host: None }, true, None, failed(true), Lost { host: None }, &[], ok),
        (Lost { host: None }, true, None, Excluded(3, true), Lost { host: None }, &[], ok),
        (Lost { host: None }, true, live, Input::Lease, Lost { host: None }, &[], ok),
        (Lost { host: None }, true, None, Retired(true), Lost { host: None }, &[], ok),
        (Lost { host: None }, true, None, Ended, Lost { host: None }, &[], ok),
        (Lost { host: None }, true, None, Overdue, Lost { host: None }, &[], no),
        (Lost { host: None }, true, None, Stopped(None, false), Lost { host: None }, &[], ok),
    ];
    for (state, want, lease, input, next, calls, answer) in cells {
        let cell = format!("{state:?} want {want} {lease:?} {input:?}");
        assert_eq!(
            run(state, want, lease, input, 1),
            (next, calls.to_vec(), answer),
            "{cell}"
        );
        let named = !matches!(input, Sync(_) | Input::Lease | Stopped(..));
        if named {
            assert_eq!(
                run(state, want, lease, input, 9),
                (state, vec![], (OK, false)),
                "{cell} for another host"
            );
        }
    }
}
