//! A start that owes an erase (OSC-917) serves nothing but the erase's status. It answers the
//! ordinary handshake, then sends `ProfileErase` until the erase is complete, accepting only
//! `Quitting` and, after an incomplete erase, `EraseProfile` as Try again. The same pipes then
//! serve the ordinary start, so a lost status, a cold launch and a slow erase all reach a shell.

use kumochi_protocol::frame::{self, HEADER_LEN, Pipe};
use kumochi_protocol::message::{
    Category, ControlToBrain, ControlToShell, EraseState, IssueSession, Remaining, ShellTuning,
};
use kumochi_protocol::tap::Direction;
use tokio::io::AsyncWriteExt as _;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::{
    HANDSHAKE_TIMEOUT, Identity, IpcError, NO_SHELL_TIMEOUT, PipeLegs, Pipes, SessionError,
    check_client, greet, read,
};
use crate::tap::Tap;

/// How a maintenance start ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Maintained {
    /// The erase finished; the ordinary start goes on with the same pipes.
    Complete,
    /// The shell quit, came from another build, or never came: the erase stays owed.
    Quit,
}

/// One erase under way, and the request it answers.
struct Running {
    erase: JoinHandle<EraseState>,
    request: Option<u32>,
}

impl Running {
    async fn finish(&mut self) -> EraseState {
        (&mut self.erase).await.unwrap_or_else(|_| {
            let mut remaining = Remaining::default();
            remaining.add(Category::Other);
            EraseState::Incomplete { remaining }
        })
    }
}

impl Pipes {
    /// Runs `erase` at once and serves its status to each shell that connects until it's
    /// complete. `reserve` reserves the issue session each Welcome carries.
    ///
    /// # Errors
    /// Fails only when a pipe can no longer accept clients.
    pub(crate) async fn maintain(
        &mut self,
        identity: &Identity,
        tap: &mut Tap,
        mut reserve: impl FnMut() -> IssueSession,
        mut erase: impl FnMut() -> JoinHandle<EraseState>,
    ) -> Result<Maintained, IpcError> {
        let mut running = Some(Running {
            erase: erase(),
            request: None,
        });
        let mut state = EraseState::Erasing;
        loop {
            tokio::select! {
                accepted = self.control.connect() => accepted?,
                finished = async { running.as_mut().expect("guarded").finish().await }, if running.is_some() => {
                    running = None;
                    state = finished;
                    if matches!(state, EraseState::Complete { .. }) {
                        return Ok(Maintained::Complete);
                    }
                    continue;
                }
                () = tokio::time::sleep(NO_SHELL_TIMEOUT), if running.is_none() => {
                    return Ok(Maintained::Quit);
                }
            }
            let served = self
                .serve_status(
                    identity,
                    tap,
                    &mut reserve,
                    &mut erase,
                    &mut running,
                    &mut state,
                )
                .await;
            self.renew()?;
            match served {
                Ok(Some(ended)) => return Ok(ended),
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, "connection refused"),
            }
        }
    }

    /// Greets one shell and serves it the status. None: the shell left and another may come.
    async fn serve_status(
        &mut self,
        identity: &Identity,
        tap: &mut Tap,
        reserve: &mut impl FnMut() -> IssueSession,
        erase: &mut impl FnMut() -> JoinHandle<EraseState>,
        running: &mut Option<Running>,
        state: &mut EraseState,
    ) -> Result<Option<Maintained>, SessionError> {
        let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        check_client(&self.control, &identity.shell_image)?;
        let mut legs = PipeLegs {
            pipes: self,
            identity,
        };
        let Some(admitted) = greet(&mut legs, tap, deadline, reserve).await? else {
            return Ok(Some(Maintained::Quit));
        };
        let tuning = ControlToShell::ShellTuning {
            session: admitted.session,
            tuning: ShellTuning::default(),
        };
        tokio::time::timeout_at(deadline, self.write(&tuning, tap))
            .await
            .map_err(|_| SessionError::Timeout)??;
        self.status(None, *state, tap).await?;
        loop {
            if let Some(erasing) = running.as_mut() {
                *state = erasing.finish().await;
                let request = erasing.request;
                *running = None;
                self.status(request, *state, tap).await?;
                if matches!(state, EraseState::Complete { .. }) {
                    return Ok(Some(Maintained::Complete));
                }
                continue;
            }
            match read::<ControlToBrain>(&mut self.control, Pipe::Control).await {
                Ok(Some(ControlToBrain::Quitting)) => return Ok(Some(Maintained::Quit)),
                Ok(Some(ControlToBrain::EraseProfile { request, .. })) => {
                    *running = Some(Running {
                        erase: erase(),
                        request: Some(request),
                    });
                    *state = EraseState::Erasing;
                    self.status(Some(request), *state, tap).await?;
                }
                // Nothing else is served while the erase is owed.
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => return Ok(None),
            }
        }
    }

    async fn status(
        &mut self,
        request: Option<u32>,
        state: EraseState,
        tap: &mut Tap,
    ) -> Result<(), SessionError> {
        self.write(&ControlToShell::ProfileErase { request, state }, tap)
            .await
    }

    async fn write(&mut self, message: &ControlToShell, tap: &mut Tap) -> Result<(), SessionError> {
        let frame = frame::encode(message, Pipe::Control)?;
        tap.record(
            Pipe::Control,
            Direction::ToShell,
            message,
            frame.len() - HEADER_LEN,
        );
        self.control.write_all(&frame).await?;
        Ok(())
    }
}
