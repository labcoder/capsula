//! The local server's check, driven through the brain against real sockets on 127.0.0.1:0.

use std::time::Duration;

use kumochi_protocol::message::{
    Action, ConnectionKind, ErrorKey, ModelInfo, ModelName, ModelSlug, UserError,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::timeout;

use super::{Brain, SavedServer};
use crate::connections::local::Failure;
use crate::connections::local::endpoint::LoopbackEndpoint;
use crate::context::ConnectionTag;
use crate::coordinator::{Availability, Ready};
use crate::runtime::account::Event;
use crate::test_support::{self, Scratch};

const LLAMA: &[u8] = include_bytes!("../../../fixtures/local/llama-server-b12774-models.http");
/// How long a test waits to be sure something didn't happen.
const QUIET: Duration = Duration::from_millis(200);
/// The most a test waits, so a regression fails rather than hangs.
const BOUND: Duration = Duration::from_secs(10);

async fn bound() -> (TcpListener, LoopbackEndpoint) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("address").port();
    (
        listener,
        LoopbackEndpoint::for_tests(&format!("127.0.0.1:{port}")),
    )
}

/// A port of the test's own that accepts each connection and closes it unanswered.
async fn refusing() -> LoopbackEndpoint {
    let (listener, endpoint) = bound().await;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            drop(stream);
        }
    });
    endpoint
}

/// Answers each of `times` connections with the recorded llama-server list, then closes every
/// later one unanswered.
fn serve(listener: TcpListener, times: usize) {
    tokio::spawn(async move {
        for _ in 0..times {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut request = Vec::new();
            let mut chunk = [0; 512];
            while !request.ends_with(b"\r\n\r\n") {
                let read = stream.read(&mut chunk).await.expect("read");
                assert_ne!(read, 0, "the request ended early");
                request.extend_from_slice(&chunk[..read]);
            }
            stream.write_all(LLAMA).await.expect("write");
        }
        while let Ok((stream, _)) = listener.accept().await {
            drop(stream);
        }
    });
}

fn saved(endpoint: LoopbackEndpoint, model: &str, tag: u64) -> SavedServer {
    SavedServer {
        endpoint,
        model: ModelSlug::new(model).expect("slug"),
        tag: ConnectionTag(tag),
    }
}

fn now(brain: &Brain) -> Availability {
    brain
        .coordinator
        .availability_of(ConnectionKind::LocalChat)
        .clone()
}

fn ready(tag: u64) -> Availability {
    Availability::Ready(Ready {
        connection: ConnectionTag(tag),
        models: vec![ModelInfo {
            slug: ModelSlug::new("local-model").expect("slug"),
            display_name: ModelName::new("local-model").expect("name"),
            supported_efforts: None,
        }],
        images: Vec::new(),
        trusted_draw: false,
    })
}

fn unlisted() -> Availability {
    Availability::Unavailable(
        UserError::new(
            ErrorKey::ModelUnavailable,
            Vec::new(),
            vec![Action::OpenSettings],
        )
        .expect("one action"),
    )
}

fn unfinished() -> Availability {
    Availability::Unavailable(ErrorKey::LocalUnfinished.into())
}

/// Hands every account event to the brain until the local check's answer has been handled.
async fn settle(brain: &mut Brain) {
    timeout(BOUND, async {
        loop {
            let event = brain.account.next().await;
            let local = matches!(event, Event::LocalChecked { .. });
            brain.account_input(event, None).expect("handled");
            if local {
                return;
            }
        }
    })
    .await
    .expect("the check answered");
}

fn answer(brain: &mut Brain, generation: u64, result: Result<bool, Failure>) {
    brain
        .account_input(Event::LocalChecked { generation, result }, None)
        .expect("handled");
}

fn fence(brain: &Brain) -> crate::connections::model::fence::Fence {
    brain.local.server.as_ref().expect("a server").fence.clone()
}

/// A check finds the route until its answer: a listed model is Ready under the saved tag, an
/// unlisted one or an unreachable server is unavailable, with no server kept.
#[tokio::test]
async fn a_check_makes_the_saved_server_ready_only_when_it_lists_the_model() {
    let scratch = Scratch::new("local-check-ready");
    let mut brain = test_support::brain(&scratch, "");
    let (listener, endpoint) = bound().await;
    serve(listener, 2);
    brain
        .check_local_server(Some(saved(endpoint, "local-model", 5)), None)
        .expect("checking");
    assert_eq!(now(&brain), Availability::Finding);
    settle(&mut brain).await;
    assert_eq!(now(&brain), ready(5));
    assert!(fence(&brain).open());
    brain
        .check_local_server(Some(saved(endpoint, "other-model", 6)), None)
        .expect("checking");
    settle(&mut brain).await;
    assert_eq!(now(&brain), unlisted());
    assert!(brain.local.server.is_none());
    brain
        .check_local_server(Some(saved(refusing().await, "local-model", 7)), None)
        .expect("checking");
    settle(&mut brain).await;
    assert_eq!(now(&brain), unfinished());
    assert!(brain.local.server.is_none());
    brain.close().await;
}

/// An answer counts once, and only for the check still out: a stale or repeated one, success or
/// failure, changes nothing.
#[tokio::test]
async fn a_stale_or_repeated_answer_changes_nothing() {
    let scratch = Scratch::new("local-check-stale");
    let mut brain = test_support::brain(&scratch, "");
    let (listener, endpoint) = bound().await;
    serve(listener, 1);
    brain
        .check_local_server(Some(saved(refusing().await, "local-model", 4)), None)
        .expect("checking");
    let first = brain.local.generation;
    brain
        .check_local_server(Some(saved(endpoint, "local-model", 5)), None)
        .expect("checking");
    answer(&mut brain, first, Ok(true));
    assert_eq!(now(&brain), Availability::Finding);
    assert!(brain.local.server.is_none());
    settle(&mut brain).await;
    assert_eq!(now(&brain), ready(5));
    let serving = fence(&brain);
    let second = brain.local.generation;
    answer(&mut brain, first, Err(Failure::Transport));
    answer(&mut brain, second, Err(Failure::Transport));
    answer(&mut brain, second, Ok(true));
    assert_eq!(now(&brain), ready(5));
    assert!(serving.open());
    brain
        .check_local_server(Some(saved(refusing().await, "local-model", 6)), None)
        .expect("checking");
    settle(&mut brain).await;
    assert_eq!(now(&brain), unfinished());
    let settled = brain.local.generation;
    answer(&mut brain, settled, Ok(true));
    assert_eq!(now(&brain), unfinished());
    assert!(brain.local.server.is_none());
    brain.close().await;
}

/// An unchanged server keeps serving while it's checked again and stops only when the check
/// fails; another server, or its tag under another model or endpoint, retires it at once.
#[tokio::test]
async fn only_an_unchanged_server_keeps_serving_while_it_is_checked() {
    let scratch = Scratch::new("local-check-same");
    let mut brain = test_support::brain(&scratch, "");
    let (listener, endpoint) = bound().await;
    serve(listener, 2);
    brain
        .check_local_server(Some(saved(endpoint, "local-model", 5)), None)
        .expect("checking");
    settle(&mut brain).await;
    let serving = fence(&brain);
    brain
        .check_local_server(Some(saved(endpoint, "local-model", 5)), None)
        .expect("checking");
    assert_eq!(now(&brain), ready(5));
    assert!(serving.open());
    settle(&mut brain).await;
    assert_eq!(now(&brain), ready(5));
    assert!(
        serving.open(),
        "an unchanged server that's listed keeps its fence"
    );
    brain
        .check_local_server(Some(saved(endpoint, "local-model", 5)), None)
        .expect("checking");
    assert!(serving.open());
    settle(&mut brain).await;
    assert!(!serving.open(), "a failed check retires it");
    assert_eq!(now(&brain), unfinished());

    let (listener, endpoint) = bound().await;
    serve(listener, 1);
    brain
        .check_local_server(Some(saved(endpoint, "local-model", 8)), None)
        .expect("checking");
    settle(&mut brain).await;
    let serving = fence(&brain);
    brain
        .check_local_server(Some(saved(refusing().await, "local-model", 9)), None)
        .expect("checking");
    assert!(
        !serving.open(),
        "another server retires it before its answer"
    );
    assert_eq!(now(&brain), Availability::Finding);
    brain.close().await;
}

/// The zero tag, or a tag reused under another endpoint or model, is refused before any probe,
/// and the server that held the tag is retired.
#[tokio::test]
async fn a_zero_or_reused_tag_is_refused_without_a_probe() {
    let scratch = Scratch::new("local-check-reused");
    let mut brain = test_support::brain(&scratch, "");
    let endpoint = refusing().await;
    let (other, other_endpoint) = bound().await;
    let model = ModelSlug::new("local-model").expect("slug");
    for saved in [
        saved(other_endpoint, "local-model", 5),
        saved(endpoint, "other-model", 5),
        saved(other_endpoint, "local-model", 0),
    ] {
        brain
            .set_local_server(Some((endpoint, model.clone(), ConnectionTag(5))))
            .expect("serving");
        let serving = fence(&brain);
        brain
            .check_local_server(Some(saved), None)
            .expect("refused");
        assert_eq!(now(&brain), unlisted());
        assert!(brain.local.check.is_none(), "no probe");
        assert!(!serving.open(), "the tag's server is retired");
        assert!(brain.local.server.is_none());
    }
    for _ in 0..2 {
        brain
            .check_local_server(Some(saved(other_endpoint, "local-model", 5)), None)
            .expect("refused");
        assert_eq!(now(&brain), unlisted(), "a retry stays refused");
        assert!(brain.local.check.is_none(), "no probe");
    }
    assert!(
        timeout(QUIET, other.accept()).await.is_err(),
        "nothing connected"
    );
    brain
        .check_local_server(Some(saved(other_endpoint, "local-model", 6)), None)
        .expect("checking");
    assert_eq!(now(&brain), Availability::Finding, "a fresh tag is checked");
    timeout(BOUND, other.accept())
        .await
        .expect("the fresh tag's probe connects")
        .expect("accept");
    brain.close().await;
}

/// Removing the server, or closing or quitting the brain, ends a check that hasn't answered: its
/// connection closes and its answer, if any, counts for nothing.
#[tokio::test]
async fn removal_and_shutdown_end_a_check_that_has_not_answered() {
    for (remove, quit) in [(true, false), (false, false), (false, true)] {
        let scratch = Scratch::new("local-check-removed");
        let mut brain = test_support::brain(&scratch, "");
        let (listener, endpoint) = bound().await;
        let (accepted_tx, accepted) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            accepted_tx.send(()).ok();
            let mut rest = [0; 512];
            loop {
                match stream.read(&mut rest).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
            }
        });
        brain
            .check_local_server(Some(saved(endpoint, "local-model", 5)), None)
            .expect("checking");
        let generation = brain.local.generation;
        timeout(BOUND, accepted)
            .await
            .expect("connected")
            .expect("server");
        if remove {
            brain.check_local_server(None, None).expect("removed");
            assert_eq!(
                now(&brain),
                Availability::Unavailable(ErrorKey::LocalOff.into())
            );
            answer(&mut brain, generation, Ok(true));
            assert_eq!(
                now(&brain),
                Availability::Unavailable(ErrorKey::LocalOff.into())
            );
            assert!(brain.local.server.is_none());
        }
        if quit {
            brain.quit(tokio::time::Instant::now() + BOUND).await;
        } else {
            brain.close().await;
        }
        // Well inside the probe's own 5 s deadline, so only an ended check closes it in time.
        timeout(Duration::from_secs(2), server)
            .await
            .expect("closed")
            .expect("server");
    }
}
