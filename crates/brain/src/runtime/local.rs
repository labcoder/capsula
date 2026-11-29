//! The model server on this computer the local route answers on: its endpoint, model and
//! generation tag, and the fence every engine built for it holds. An explicit check makes it
//! Ready: a bounded `/v1/models` read that must list the saved model. Nothing in a shipped build
//! starts one while [`LOCAL_CHAT`] is off (docs/development/engines.md, "The local server's
//! check").
//!
//! [`LOCAL_CHAT`]: kumochi_protocol::constants::LOCAL_CHAT

use kumochi_protocol::message::{ConnectionKind, ErrorKey, ModelInfo, ModelName, ModelSlug};
use tokio::task::JoinHandle;

use super::account::Event;
use super::{Brain, Full, Link};
use crate::connections::local::Failure;
use crate::connections::local::catalog;
use crate::connections::local::endpoint::LoopbackEndpoint;
use crate::connections::model::budget::Budget;
use crate::connections::model::fence::Fence;
use crate::context::ConnectionTag;
use crate::coordinator::{Availability, Input, Ready, model_unavailable};
use crate::engines::local::LocalEngine;
use crate::engines::{self, Engine, RunRequest};

/// One configured local server. A new endpoint or model is a new server under a fresh tag.
#[derive(Debug)]
pub(super) struct LocalServer {
    endpoint: LoopbackEndpoint,
    model: ModelSlug,
    tag: ConnectionTag,
    pub(super) fence: Fence,
}

impl LocalServer {
    fn is(&self, saved: &SavedServer) -> bool {
        self.tag == saved.tag && self.endpoint == saved.endpoint && self.model == saved.model
    }
}

/// The server its saved settings name. Whoever saves it keeps the tag for an unchanged endpoint
/// and model, across restarts too, and draws a fresh nonzero one for any change.
#[derive(Debug)]
pub(super) struct SavedServer {
    pub(super) endpoint: LoopbackEndpoint,
    pub(super) model: ModelSlug,
    pub(super) tag: ConnectionTag,
}

/// A check that hasn't answered: the server it checks, under its own fence.
#[derive(Debug)]
struct LocalCheck {
    generation: u64,
    saved: SavedServer,
    fence: Fence,
    task: JoinHandle<()>,
}

/// The local server, if one is Ready, the check that hasn't answered, if any, and the server each
/// tag was first checked for.
#[derive(Debug, Default)]
pub(super) struct Local {
    pub(super) server: Option<LocalServer>,
    check: Option<LocalCheck>,
    generation: u64,
    /// Kept through failures, conflicts and removals, so a tag never names a second server in this
    /// process; across restarts that's the saver's to keep.
    // shortcut: one entry per tag checked, never dropped; bound it if checks ever come unprompted.
    claims: Vec<(ConnectionTag, LoopbackEndpoint, ModelSlug)>,
}

impl Local {
    /// Ends the check that hasn't answered, so its answer never counts.
    pub(super) fn cancel_check(&mut self) {
        if let Some(check) = self.check.take() {
            check.fence.revoke();
            check.task.abort();
        }
    }

    /// Revokes the server, so nothing built for it connects, writes or reads again.
    fn retire(&mut self) {
        if let Some(old) = self.server.take() {
            old.fence.revoke();
        }
    }
}

impl Brain {
    /// A local run's engine: only on the server whose tag the run's route carries, so a run never
    /// reaches a server that replaced its own.
    pub(super) fn local_engine(&self, request: &RunRequest) -> Box<dyn Engine> {
        self.local_engine_on(self.coordinator.local_tag(request))
    }

    /// The engine for a local run admitted under `tag`: a real one only while the server here is
    /// still that tag's, so a run admitted before a replacement was heard never reaches the new one.
    pub(super) fn local_engine_on(&self, tag: Option<ConnectionTag>) -> Box<dyn Engine> {
        match self
            .local
            .server
            .as_ref()
            .filter(|server| Some(server.tag) == tag)
        {
            Some(server) => Box::new(LocalEngine::new(
                server.endpoint,
                server.model.clone(),
                Budget::default(),
                server.fence.clone(),
            )),
            None => Box::new(engines::Unserved::model_unavailable()),
        }
    }

    /// Checks `saved` against its server, or removes the local server with `None`. A check
    /// ends the one before it. Another server, or the same tag under another endpoint or model,
    /// retires the current one at once; only an unchanged server keeps serving while it's checked.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "Settings or a server Kumochi runs starts a check")
    )]
    pub(super) fn check_local_server(
        &mut self,
        saved: Option<SavedServer>,
        link: Option<&mut Link<'_, '_>>,
    ) -> Result<(), Full> {
        self.local.cancel_check();
        self.local.generation += 1;
        let Some(saved) = saved else {
            self.local.retire();
            return self.report_local(Availability::Unavailable(ErrorKey::LocalOff.into()), link);
        };
        let unchanged = self
            .local
            .server
            .as_ref()
            .is_some_and(|server| server.is(&saved));
        let claim = self
            .local
            .claims
            .iter()
            .find(|(tag, ..)| *tag == saved.tag)
            .map(|(_, endpoint, model)| (*endpoint, model));
        let reused = claim.is_some_and(|claim| claim != (saved.endpoint, &saved.model));
        if saved.tag.0 == 0 || reused {
            self.local.retire();
            return self.report_local(Availability::Unavailable(model_unavailable()), link);
        }
        if claim.is_none() {
            self.local
                .claims
                .push((saved.tag, saved.endpoint, saved.model.clone()));
        }
        let generation = self.local.generation;
        let fence = Fence::default();
        let probe = fence.clone();
        let events = self.account.reads_tx.clone();
        let (endpoint, model) = (saved.endpoint, saved.model.as_str().to_owned());
        let task = tokio::spawn(async move {
            let result = catalog::lists(endpoint, &probe, &Budget::default(), &model).await;
            events.send(Event::LocalChecked { generation, result }).ok();
        });
        self.local.check = Some(LocalCheck {
            generation,
            saved,
            fence,
            task,
        });
        if unchanged {
            return Ok(());
        }
        self.local.retire();
        self.report_local(Availability::Finding, link)
    }

    /// A check's answer, taken once: an answer for a check that ended or was replaced changes
    /// nothing. A listed model makes the server Ready; anything else retires it.
    pub(super) fn local_checked(
        &mut self,
        generation: u64,
        result: Result<bool, Failure>,
        link: Option<&mut Link<'_, '_>>,
    ) -> Result<(), Full> {
        let Some(LocalCheck { saved, fence, .. }) = self
            .local
            .check
            .take_if(|check| check.generation == generation)
        else {
            return Ok(());
        };
        let unchanged = self
            .local
            .server
            .as_ref()
            .is_some_and(|server| server.is(&saved));
        let reason = match result {
            Ok(true) if unchanged => return Ok(()),
            Ok(true) => {
                let ready = ready(&saved);
                self.local.server = Some(LocalServer {
                    endpoint: saved.endpoint,
                    model: saved.model,
                    tag: saved.tag,
                    fence,
                });
                return self.report_local(Availability::Ready(ready), link);
            }
            Ok(false) => model_unavailable(),
            Err(failure) => failure.user_error(),
        };
        self.local.retire();
        self.report_local(Availability::Unavailable(reason), link)
    }

    /// Tells the coordinator what the local route can do now, its hold fence applied first.
    fn report_local(
        &mut self,
        now: Availability,
        link: Option<&mut Link<'_, '_>>,
    ) -> Result<(), Full> {
        let input = Input::Engines(ConnectionKind::LocalChat, now);
        self.hold_fence(&input);
        let effects = self
            .coordinator
            .handle(input)
            .expect("availability is never stale");
        self.apply(effects, link).map_err(|_| Full)
    }
}

/// The saved server's one model, under its tag.
fn ready(saved: &SavedServer) -> Ready {
    Ready {
        connection: saved.tag,
        models: vec![ModelInfo {
            slug: saved.model.clone(),
            display_name: ModelName::new(saved.model.as_str()).expect("a slug is a name"),
            supported_efforts: None,
        }],
        images: Vec::new(),
        #[cfg(any(test, debug_assertions, feature = "gate-fixture"))]
        trusted_draw: false,
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
impl Brain {
    /// Replaces the local server, or removes it with `None`, without a check: the old one's
    /// fence is revoked first, so nothing built for it connects, writes or reads again, and only
    /// then is the change reported, its hold fence applied before this returns.
    pub(super) fn set_local_server(
        &mut self,
        server: Option<(LoopbackEndpoint, ModelSlug, ConnectionTag)>,
    ) -> Result<(), Full> {
        self.local.retire();
        let Some((endpoint, model, tag)) = server else {
            return self.report_local(Availability::Unavailable(ErrorKey::LocalOff.into()), None);
        };
        let saved = SavedServer {
            endpoint,
            model,
            tag,
        };
        if !self
            .local
            .claims
            .iter()
            .any(|(claimed, ..)| *claimed == tag)
        {
            self.local.claims.push((tag, endpoint, saved.model.clone()));
        }
        let ready = ready(&saved);
        self.local.server = Some(LocalServer {
            endpoint,
            model: saved.model,
            tag,
            fence: Fence::default(),
        });
        self.report_local(Availability::Ready(ready), None)
    }
}
