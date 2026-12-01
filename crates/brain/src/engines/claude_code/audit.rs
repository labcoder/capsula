//! Whether a Claude Code launch started correctly. Before the seed, Kumochi's MCP server must be
//! `connected` by `mcp_status`, asked again while it's `pending`; after it, `system:init` must
//! list that server as `connected` and exactly the tools the launch allows. No Kumochi tool runs
//! before the start check passes. Everything else Claude Code reports may change from version to
//! version.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use kumochi_protocol::constants::MCP_SERVER_NAME;

use super::stream::{ControlResponse, InitFacts, McpServer};

/// How long Kumochi's server may take to connect once the control lines are queued: 2.1.306
/// starts connecting it at start-up and reports `pending` until it has.
pub(crate) const SERVER_WAIT: Duration = Duration::from_secs(3);
/// How long to wait before asking `mcp_status` again while the server is `pending`. At most 30
/// asks fit in [`SERVER_WAIT`]: with the first two lines, about 3 KiB, under `MAX_CONTROL`.
pub(crate) const ASK_AGAIN: Duration = Duration::from_millis(100);

const INITIALIZE_ID: &str = "k-initialize";
const MCP_STATUS_ID: &str = "k-mcp-status";

/// Whether `facts` list every server named exactly `kumochi` as `connected`, at least one, and
/// exactly `tools`, the launch's frozen `mcp__kumochi__*` set: any other tool, built-in or from
/// another server, fails it.
pub(crate) fn started(facts: &InitFacts, tools: &BTreeSet<String>) -> bool {
    kumochi_is(&facts.mcp_servers, "connected")
        && facts.tools.iter().cloned().collect::<BTreeSet<_>>() == *tools
}

/// Whether `servers` name `kumochi` at least once, and every such entry has `status`.
fn kumochi_is(servers: &[McpServer], status: &str) -> bool {
    let mut kumochi = servers
        .iter()
        .filter(|server| server.name == MCP_SERVER_NAME)
        .peekable();
    kumochi.peek().is_some() && kumochi.all(|server| server.status == status)
}

/// The two `control_request` lines a launch writes to stdin right after spawn, before anything
/// else.
pub(crate) fn control_requests() -> [&'static [u8]; 2] {
    [
        br#"{"type":"control_request","request_id":"k-initialize","request":{"subtype":"initialize"}}
"#,
        br#"{"type":"control_request","request_id":"k-mcp-status","request":{"subtype":"mcp_status"}}
"#,
    ]
}

/// Where the wait for Kumochi's server stands after one answer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Waiting {
    /// An answer is still due.
    Answer,
    /// The server is still `pending`: write this line, `mcp_status` asked again, after
    /// [`ASK_AGAIN`].
    AskAgain(Vec<u8>),
    /// Both answered and the server is `connected`: the launch may be seeded.
    Ready,
}

/// The wait before the seed for both control answers and Kumochi's server to connect, one per
/// launch. It judges nothing else an answer holds.
#[derive(Debug, Default)]
pub(crate) struct ServerWait {
    initialized: bool,
    connected: bool,
    /// How many times `mcp_status` was asked again; only the latest ask's answer counts.
    asked_again: u32,
}

impl ServerWait {
    /// Takes one control answer; `None` when the launch didn't start correctly: an error answer,
    /// an unknown or repeated id, or Kumochi's server neither `connected` nor `pending`.
    pub(crate) fn answer(&mut self, response: &ControlResponse) -> Option<Waiting> {
        if response.subtype != "success" {
            return None;
        }
        let mcp_id = match self.asked_again {
            0 => MCP_STATUS_ID.to_owned(),
            n => format!("{MCP_STATUS_ID}-{n}"),
        };
        match response.request_id.as_str() {
            INITIALIZE_ID if !self.initialized => self.initialized = true,
            id if id == mcp_id && !self.connected => {
                let servers = &response.body.mcp_servers;
                if kumochi_is(servers, "pending") {
                    self.asked_again += 1;
                    return Some(Waiting::AskAgain(
                        format!(
                            "{{\"type\":\"control_request\",\"request_id\":\"{MCP_STATUS_ID}-{}\",\"request\":{{\"subtype\":\"mcp_status\"}}}}\n",
                            self.asked_again
                        )
                        .into_bytes(),
                    ));
                }
                if !kumochi_is(servers, "connected") {
                    return None;
                }
                self.connected = true;
            }
            _ => return None,
        }
        Some(if self.initialized && self.connected {
            Waiting::Ready
        } else {
            Waiting::Answer
        })
    }
}

const PENDING: u8 = 0;
const PASSED: u8 = 1;
const FAILED: u8 = 2;

/// Whether this launch may admit a `tools/call`: C5b writes it, C4b's listener reads it, and the
/// core fails it when it revokes the launch's binding. It starts pending; failure is terminal, so
/// a pass that races a failure loses.
#[derive(Clone)]
pub(crate) struct AuditGate(Arc<Shared>);

struct Shared {
    state: AtomicU8,
    /// Woken once the gate fails, for the waits that must end on it.
    failed: tokio::sync::Notify,
}

/// A gate's state, from one read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    /// The start check hasn't passed yet.
    Pending,
    Passed,
    /// Failed or revoked, for good.
    Failed,
}

impl AuditGate {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Shared {
            state: AtomicU8::new(PENDING),
            failed: tokio::sync::Notify::new(),
        }))
    }

    /// Only after this launch's start check passed; nothing once failed.
    pub(crate) fn pass(&self) {
        self.0
            .state
            .compare_exchange(PENDING, PASSED, Ordering::AcqRel, Ordering::Acquire)
            .unwrap_or_default();
    }

    /// Failure or revocation, from any state. A tool already admitted isn't undone; a call still
    /// waiting for admission is refused, and every wait on [`Self::failed`] wakes.
    pub(crate) fn fail(&self) {
        self.0.state.store(FAILED, Ordering::Release);
        self.0.failed.notify_waiters();
    }

    pub(crate) fn standing(&self) -> Standing {
        match self.0.state.load(Ordering::Acquire) {
            PENDING => Standing::Pending,
            PASSED => Standing::Passed,
            _ => Standing::Failed,
        }
    }

    pub(crate) fn may_call(&self) -> bool {
        self.standing() == Standing::Passed
    }

    /// Resolves once the gate has failed, at once when it already has. The wait registers
    /// before it reads the state, so a failure between the two still wakes it.
    pub(crate) async fn failed(&self) {
        loop {
            let failed = self.0.failed.notified();
            tokio::pin!(failed);
            failed.as_mut().enable();
            if self.standing() == Standing::Failed {
                return;
            }
            failed.await;
        }
    }
}

impl fmt::Debug for AuditGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match self.standing() {
            Standing::Pending => "Pending",
            Standing::Passed => "Passed",
            Standing::Failed => "Failed",
        };
        f.debug_tuple("AuditGate").field(&state).finish()
    }
}

#[cfg(test)]
mod tests;
