//! A start that owes an erase (OSC-917) and whose first attempt left something serves nothing but
//! the erase's status. It answers the ordinary handshake, then sends `ProfileErase` as the erase
//! stands, accepting only `Quitting` and `EraseProfile` as Try again, once per incomplete erase
//! and only on a connection that was sent it. A connection hears the answer to its own request; any
//! other is told the state as it stands. The erase's own result decides how maintenance ends: a
//! complete one ends it whether or not a shell heard, and the brain then reports it to its first
//! ordinary connection. The same pipes go on to serve the ordinary start.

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
    /// The erase finished with this `Complete`; the ordinary start goes on with the same pipes.
    Complete(EraseState),
    /// The shell quit, came from another build, or never came: the erase stays owed.
    Quit,
}

/// An erase attempt's result; one that panicked or was cancelled left something.
pub(crate) async fn attempt(
    erase: impl Future<Output = Result<EraseState, tokio::task::JoinError>>,
) -> EraseState {
    erase.await.unwrap_or_else(|_| {
        let mut remaining = Remaining::default();
        remaining.add(Category::Other);
        EraseState::Incomplete { remaining }
    })
}

/// The owed erase: its state, the retry under way with the connection and request that asked for
/// it, and how many attempts finished, so a Try again names the Incomplete it answers.
struct Owed {
    running: Option<(JoinHandle<EraseState>, u64, u32)>,
    state: EraseState,
    finished: u64,
}

impl Owed {
    /// Waits for the retry under way and takes its result: the request it answers, when
    /// `connection` asked for it.
    async fn finish(&mut self, connection: u64) -> Option<u32> {
        let (erase, asked_on, request) = self.running.as_mut().expect("a retry under way");
        let answers = (*asked_on == connection).then_some(*request);
        self.state = attempt(erase).await;
        self.running = None;
        self.finished += 1;
        answers
    }

    fn complete(&self) -> bool {
        matches!(self.state, EraseState::Complete { .. })
    }

    /// What `connection` is told the state is: the Incomplete it may answer with Try again.
    fn told(&self) -> Option<u64> {
        matches!(self.state, EraseState::Incomplete { .. }).then_some(self.finished)
    }

    /// Answers a Try again on `connection`, which was `told` an Incomplete: only the current one,
    /// with no retry under way, starts its retry; anything else is Busy.
    fn try_again(
        &mut self,
        connection: u64,
        request: u32,
        told: Option<u64>,
        erase: impl FnOnce() -> JoinHandle<EraseState>,
    ) -> EraseState {
        if self.running.is_some() || told.is_none() || told != self.told() {
            return EraseState::Busy;
        }
        self.running = Some((erase(), connection, request));
        self.state = EraseState::Erasing;
        self.state
    }
}

impl Pipes {
    /// Serves the status of an erase whose first attempt left `incomplete` to each shell that
    /// connects, running `erase` for a Try again, until it's complete. `reserve` reserves the
    /// issue session each Welcome carries.
    ///
    /// # Errors
    /// Fails only when a pipe can no longer accept clients.
    pub(crate) async fn maintain(
        &mut self,
        identity: &Identity,
        mut reserve: impl FnMut() -> IssueSession,
        incomplete: EraseState,
        mut erase: impl FnMut() -> JoinHandle<EraseState>,
    ) -> Result<Maintained, IpcError> {
        // Nothing is recorded: a pipe tap would write to disk before the erase completes.
        let mut tap = Tap::default();
        let mut owed = Owed {
            running: None,
            state: incomplete,
            finished: 0,
        };
        let mut connection = 0;
        loop {
            tokio::select! {
                accepted = self.control.connect() => accepted?,
                _ = owed.finish(0), if owed.running.is_some() => {
                    if owed.complete() {
                        return Ok(Maintained::Complete(owed.state));
                    }
                    continue;
                }
                () = tokio::time::sleep(NO_SHELL_TIMEOUT), if owed.running.is_none() => {
                    return Ok(Maintained::Quit);
                }
            }
            connection += 1;
            let served = self
                .serve_status(
                    identity,
                    &mut tap,
                    &mut reserve,
                    &mut erase,
                    &mut owed,
                    connection,
                )
                .await;
            self.renew()?;
            match served {
                Ok(Some(ended)) => return Ok(ended),
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, "connection refused"),
            }
            // The erase's result decides, whether or not its status reached the shell.
            if owed.complete() {
                return Ok(Maintained::Complete(owed.state));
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
        connection: u64,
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
        let mut told = owed.told();
        loop {
            let read = read::<ControlToBrain>(&mut control_in, Pipe::Control);
            tokio::pin!(read);
            let frame = loop {
                tokio::select! {
                    frame = &mut read => break frame,
                    request = owed.finish(connection), if owed.running.is_some() => {
                        let sent = status(&mut control_out, tap, request, owed.state).await;
                        if owed.complete() {
                            return Ok(Some(Maintained::Complete(owed.state)));
                        }
                        sent?;
                        told = owed.told();
                    }
                }
            };
            match frame {
                Ok(Some(ControlToBrain::Quitting)) => return Ok(Some(Maintained::Quit)),
                Ok(Some(ControlToBrain::EraseProfile { request, .. })) => {
                    let state = owed.try_again(connection, request, told, &mut *erase);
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
    async fn try_again_answers_only_the_incomplete_its_connection_was_sent() {
        let first = attempt(incomplete()).await;
        let mut owed = Owed {
            running: None,
            state: first,
            finished: 0,
        };
        assert_eq!(
            owed.try_again(1, 1, None, incomplete),
            EraseState::Busy,
            "a connection never sent the Incomplete"
        );
        let told = owed.told();
        assert_eq!(owed.try_again(1, 2, told, incomplete), EraseState::Erasing);
        assert_eq!(
            owed.try_again(1, 3, told, incomplete),
            EraseState::Busy,
            "the retry runs"
        );
        assert_eq!(
            owed.finish(2).await,
            None,
            "a reconnected shell is told the result without the request it didn't make"
        );
        assert!(matches!(owed.state, EraseState::Incomplete { .. }));
        assert_eq!(
            owed.try_again(2, 4, told, incomplete),
            EraseState::Busy,
            "an Incomplete it wasn't sent"
        );
        let told = owed.told();
        assert_eq!(owed.try_again(2, 5, told, incomplete), EraseState::Erasing);
        assert_eq!(owed.finish(2).await, Some(5), "its own request is answered");
    }
}
