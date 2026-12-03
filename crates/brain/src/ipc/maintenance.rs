//! A start that owes an erase (OSC-917) serves nothing but the erase's status. It answers the
//! ordinary handshake, then sends `ProfileErase` as the erase stands, accepting only `Quitting`
//! and, once per incomplete erase, `EraseProfile` as Try again. The erase's own result decides how
//! maintenance ends: a complete one ends it whether or not a shell heard, and the brain then
//! reports it to its first ordinary connection. The same pipes go on to serve the ordinary start.

use kumochi_protocol::frame::Pipe;
use kumochi_protocol::message::{
    Category, ControlToBrain, ControlToShell, EraseState, IssueSession, Remaining, ShellTuning,
};
use tokio::io::{AsyncWrite, AsyncWriteExt as _};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout_at};

use super::{
    HANDSHAKE_TIMEOUT, Identity, IpcError, NO_SHELL_TIMEOUT, PipeLegs, Pipes, SessionError,
    check_client, framed, greet, read, send,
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

/// The owed erase: the attempt under way, if one is, and the one retry an incomplete one allows.
struct Owed {
    running: Option<(JoinHandle<EraseState>, Option<u32>)>,
    state: EraseState,
    retry: bool,
}

impl Owed {
    /// Waits for the attempt under way and takes its result; the request it answers.
    async fn finish(&mut self) -> Option<u32> {
        let (erase, request) = self.running.as_mut().expect("an attempt under way");
        self.state = erase.await.unwrap_or_else(|_| {
            let mut remaining = Remaining::default();
            remaining.add(Category::Other);
            EraseState::Incomplete { remaining }
        });
        let request = *request;
        self.running = None;
        self.retry = true;
        request
    }

    fn complete(&self) -> bool {
        matches!(self.state, EraseState::Complete { .. })
    }

    /// Answers a Try again: the incomplete erase's one retry starts, and anything else is Busy.
    fn try_again(
        &mut self,
        request: u32,
        erase: impl FnOnce() -> JoinHandle<EraseState>,
    ) -> EraseState {
        if !std::mem::take(&mut self.retry) {
            return EraseState::Busy;
        }
        self.running = Some((erase(), Some(request)));
        self.state = EraseState::Erasing;
        self.state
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
        mut reserve: impl FnMut() -> IssueSession,
        mut erase: impl FnMut() -> JoinHandle<EraseState>,
    ) -> Result<Maintained, IpcError> {
        // Nothing is recorded: a pipe tap would write to disk before the erase completes.
        let mut tap = Tap::default();
        let mut owed = Owed {
            running: Some((erase(), None)),
            state: EraseState::Erasing,
            retry: false,
        };
        loop {
            tokio::select! {
                accepted = self.control.connect() => accepted?,
                _ = owed.finish(), if owed.running.is_some() => {
                    if owed.complete() {
                        return Ok(Maintained::Complete);
                    }
                    continue;
                }
                () = tokio::time::sleep(NO_SHELL_TIMEOUT), if owed.running.is_none() => {
                    return Ok(Maintained::Quit);
                }
            }
            let served = self
                .serve_status(identity, &mut tap, &mut reserve, &mut erase, &mut owed)
                .await;
            self.renew()?;
            match served {
                Ok(Some(ended)) => return Ok(ended),
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, "connection refused"),
            }
            // The erase's result decides, whether or not its status reached the shell.
            if owed.complete() {
                return Ok(Maintained::Complete);
            }
        }
    }

    /// Greets one shell and serves it the status, hearing its frames and the erase together.
    /// None: the shell left and another may come.
    async fn serve_status(
        &mut self,
        identity: &Identity,
        tap: &mut Tap,
        reserve: &mut impl FnMut() -> IssueSession,
        erase: &mut impl FnMut() -> JoinHandle<EraseState>,
        owed: &mut Owed,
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
        timeout_at(deadline, send(&mut legs, &tuning, tap))
            .await
            .map_err(|_| SessionError::Timeout)??;
        let (mut control_in, mut control_out) = tokio::io::split(&mut self.control);
        status(&mut control_out, tap, None, owed.state).await?;
        loop {
            let read = read::<ControlToBrain>(&mut control_in, Pipe::Control);
            tokio::pin!(read);
            let frame = loop {
                tokio::select! {
                    frame = &mut read => break frame,
                    request = owed.finish(), if owed.running.is_some() => {
                        let told = status(&mut control_out, tap, request, owed.state).await;
                        if owed.complete() {
                            return Ok(Some(Maintained::Complete));
                        }
                        told?;
                    }
                }
            };
            match frame {
                Ok(Some(ControlToBrain::Quitting)) => return Ok(Some(Maintained::Quit)),
                Ok(Some(ControlToBrain::EraseProfile { request, .. })) => {
                    let state = owed.try_again(request, &mut *erase);
                    status(&mut control_out, tap, Some(request), state).await?;
                }
                // Nothing else is served while the erase is owed.
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => return Ok(None),
            }
        }
    }
}

/// Sends one status within `HANDSHAKE_TIMEOUT`; a shell that can't take it by then is gone.
async fn status(
    out: &mut (impl AsyncWrite + Unpin),
    tap: &mut Tap,
    request: Option<u32>,
    state: EraseState,
) -> Result<(), SessionError> {
    let frame = framed(&ControlToShell::ProfileErase { request, state }, tap)?;
    timeout_at(Instant::now() + HANDSHAKE_TIMEOUT, out.write_all(&frame))
        .await
        .map_err(|_| SessionError::Timeout)??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn incomplete() -> JoinHandle<EraseState> {
        tokio::spawn(async {
            let mut remaining = Remaining::default();
            remaining.add(Category::Logs);
            EraseState::Incomplete { remaining }
        })
    }

    #[tokio::test]
    async fn an_incomplete_erase_allows_one_try_again_and_none_while_one_runs() {
        let mut owed = Owed {
            running: Some((incomplete(), None)),
            state: EraseState::Erasing,
            retry: false,
        };
        assert_eq!(
            owed.try_again(1, incomplete),
            EraseState::Busy,
            "the first attempt runs"
        );
        assert_eq!(owed.finish().await, None);
        assert_eq!(owed.try_again(2, incomplete), EraseState::Erasing);
        assert_eq!(
            owed.try_again(3, incomplete),
            EraseState::Busy,
            "the retry runs"
        );
        assert_eq!(owed.finish().await, Some(2));
        assert!(matches!(owed.state, EraseState::Incomplete { .. }));
        assert_eq!(
            owed.try_again(4, incomplete),
            EraseState::Erasing,
            "another incomplete allows one more"
        );
    }
}
