//! The local catalog check against real sockets on 127.0.0.1:0, the only address a test may use.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::{CATALOG_DEADLINE, MAX_CATALOG_BYTES, MAX_ID_BYTES, MAX_LISTED, listed, lists};
use crate::connections::local::Failure;
use crate::connections::local::endpoint::LoopbackEndpoint;
use crate::connections::model::budget::Budget;
use crate::connections::model::fence::Fence;

const LLAMA: &[u8] = include_bytes!("../../../../fixtures/local/llama-server-b12774-models.http");
const OLLAMA: &[u8] = include_bytes!("../../../../fixtures/local/ollama-0.40.19-models.http");
/// How long a test waits to be sure something didn't happen.
const QUIET: Duration = Duration::from_millis(200);
/// The most a test waits, so a regression fails rather than hangs.
const BOUND: Duration = Duration::from_secs(10);

async fn listener() -> (TcpListener, LoopbackEndpoint) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("address").port();
    (
        listener,
        LoopbackEndpoint::for_tests(&format!("127.0.0.1:{port}")),
    )
}

/// The request's bytes, through its blank line.
async fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 1024];
    while !bytes.ends_with(b"\r\n\r\n") {
        let read = stream.read(&mut chunk).await.expect("read");
        assert_ne!(read, 0, "the request ended early");
        bytes.extend_from_slice(&chunk[..read]);
    }
    bytes
}

/// One connection: reads the request, writes `response`, closes. Returns the request.
fn serve(listener: TcpListener, response: Vec<u8>) -> JoinHandle<Vec<u8>> {
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let request = read_request(&mut stream).await;
        stream.write_all(&response).await.expect("write");
        request
    })
}

async fn check(response: Vec<u8>) -> Result<Vec<String>, Failure> {
    let (listener, endpoint) = listener().await;
    let server = serve(listener, response);
    let ids = listed(
        endpoint,
        &Fence::default(),
        &Budget::default(),
        CATALOG_DEADLINE,
    )
    .await;
    timeout(BOUND, server)
        .await
        .expect("served")
        .expect("server");
    ids
}

/// A 200 whose body is `json`, framed by its length.
fn ok(json: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{json}",
        json.len()
    )
    .into_bytes()
}

fn entries(ids: impl IntoIterator<Item = String>) -> String {
    let data: Vec<String> = ids
        .into_iter()
        .map(|id| format!("{{\"id\":\"{id}\",\"object\":\"model\"}}"))
        .collect();
    format!("{{\"object\":\"list\",\"data\":[{}]}}", data.join(","))
}

#[tokio::test]
async fn each_recorded_server_lists_its_exact_ids_from_the_exact_request() {
    let (listener, endpoint) = listener().await;
    let port = listener.local_addr().expect("address").port();
    let server = serve(listener, LLAMA.to_vec());
    let ids = listed(
        endpoint,
        &Fence::default(),
        &Budget::default(),
        CATALOG_DEADLINE,
    )
    .await;
    assert_eq!(ids, Ok(vec!["local-model".to_owned()]));
    let request = timeout(BOUND, server)
        .await
        .expect("served")
        .expect("server");
    assert_eq!(
        String::from_utf8(request).expect("ascii"),
        format!(
            "GET /v1/models HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\n\
             Accept-Encoding: identity\r\nConnection: close\r\n\r\n"
        )
    );
    assert_eq!(
        check(OLLAMA.to_vec()).await,
        Ok(vec![
            "local-model:latest".to_owned(),
            "openbmb/minicpm5-2b:q4_K_M".to_owned()
        ])
    );
}

/// Only the exact id counts: Ollama's `:latest` spelling isn't the bare name.
#[tokio::test]
async fn a_model_is_listed_only_by_its_exact_id() {
    for (model, expected) in [
        ("local-model:latest", true),
        ("local-model", false),
        ("openbmb/minicpm5-2b", false),
    ] {
        let (listener, endpoint) = listener().await;
        let server = serve(listener, OLLAMA.to_vec());
        let found = lists(endpoint, &Fence::default(), &Budget::default(), model).await;
        assert_eq!(found, Ok(expected), "{model}");
        timeout(BOUND, server)
            .await
            .expect("served")
            .expect("server");
    }
}

#[tokio::test]
async fn a_refusal_maps_by_status_and_an_unframed_one_is_unreadable() {
    for (status, failure) in [
        (401, Failure::AuthRequired),
        (403, Failure::AuthRequired),
        (404, Failure::Refused { status: 404 }),
        (500, Failure::Refused { status: 500 }),
        (302, Failure::Protocol),
        (201, Failure::Protocol),
    ] {
        // A listing that would be read under a 200, so only the status can refuse it.
        let listing = entries(["a".to_owned()]);
        let response = format!(
            "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{listing}",
            listing.len()
        );
        assert_eq!(check(response.into_bytes()).await, Err(failure), "{status}");
    }
    assert_eq!(
        check(b"HTTP/1.1 401 Unauthorized\r\n\r\n".to_vec()).await,
        Err(Failure::Protocol)
    );
}

#[tokio::test]
async fn the_body_may_reach_its_cap_and_not_one_byte_past_it() {
    let padded = |total: usize| {
        let open = "{\"data\":[{\"id\":\"a\"}],\"pad\":\"";
        let close = "\"}";
        format!(
            "{open}{}{close}",
            "x".repeat(total - open.len() - close.len())
        )
    };
    assert_eq!(
        check(ok(&padded(MAX_CATALOG_BYTES))).await,
        Ok(vec!["a".to_owned()])
    );
    assert_eq!(
        check(ok(&padded(MAX_CATALOG_BYTES + 1))).await,
        Err(Failure::Protocol)
    );
    // Valid JSON one byte over, in chunks with no length, so only the cap can refuse it.
    let over = padded(MAX_CATALOG_BYTES + 1);
    let mut chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    for chunk in over.as_bytes().chunks(64 * 1024) {
        chunked.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        chunked.extend_from_slice(chunk);
        chunked.extend_from_slice(b"\r\n");
    }
    chunked.extend_from_slice(b"0\r\n\r\n");
    assert_eq!(check(chunked).await, Err(Failure::Protocol));
}

#[tokio::test]
async fn the_list_may_hold_its_cap_of_entries_counted_before_any_is_skipped() {
    let ids = |count: usize| (0..count).map(|n| format!("m{n}"));
    assert_eq!(
        check(ok(&entries(ids(MAX_LISTED)))).await,
        Ok(ids(MAX_LISTED).collect())
    );
    assert_eq!(
        check(ok(&entries(ids(MAX_LISTED + 1)))).await,
        Err(Failure::Protocol)
    );
    let skipped = std::iter::repeat_n(String::new(), MAX_LISTED + 1);
    assert_eq!(check(ok(&entries(skipped))).await, Err(Failure::Protocol));
    let repeated = std::iter::repeat_n("same".to_owned(), MAX_LISTED + 1);
    assert_eq!(check(ok(&entries(repeated))).await, Err(Failure::Protocol));
}

#[tokio::test]
async fn ids_are_kept_once_and_an_empty_or_oversized_one_is_skipped() {
    let longest = "l".repeat(MAX_ID_BYTES);
    let over = "o".repeat(MAX_ID_BYTES + 1);
    let listing = entries(["b", "", "a", "b", over.as_str(), longest.as_str()].map(str::to_owned));
    assert_eq!(
        check(ok(&listing)).await,
        Ok(vec!["b".to_owned(), "a".to_owned(), longest])
    );
    assert_eq!(check(ok("{\"data\":[]}")).await, Ok(Vec::new()));
}

#[tokio::test]
async fn a_list_that_is_not_one_is_unreadable() {
    for json in [
        "{\"object\":\"list\"}",
        "{\"data\":[{\"id\":7}]}",
        "{\"data\":[{\"object\":\"model\"}]}",
        "{\"data\":{\"id\":\"a\"}}",
        "{\"data\":[[\"local-model\"]]}",
        "[[{\"id\":\"local-model\"}]]",
        "{\"data\":[{\"id\":\"a\",\"id\":\"b\"}]}",
        "{\"data\":[],\"data\":[{\"id\":\"a\"}]}",
        "[]",
        "",
    ] {
        assert_eq!(check(ok(json)).await, Err(Failure::Protocol), "{json}");
    }
    let closed = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"data\":[{\"id\":\"a\"".to_vec();
    assert_eq!(check(closed).await, Err(Failure::Protocol));
    let short = b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{\"data\":[]}".to_vec();
    assert_eq!(check(short).await, Err(Failure::Truncated));
}

/// A server that takes the request and never answers ends the check at its deadline.
#[tokio::test]
async fn a_silent_server_ends_the_check_at_its_deadline() {
    let (listener, endpoint) = listener().await;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        read_request(&mut stream).await;
        let mut rest = [0; 8];
        stream.read(&mut rest).await.unwrap_or(0)
    });
    let deadline = Duration::from_millis(300);
    let started = tokio::time::Instant::now();
    let ids = listed(endpoint, &Fence::default(), &Budget::default(), deadline).await;
    assert_eq!(ids, Err(Failure::Deadline));
    assert!(
        started.elapsed() < deadline + QUIET,
        "ended at the deadline"
    );
    assert_eq!(
        timeout(BOUND, server)
            .await
            .expect("closed")
            .expect("server"),
        0
    );
}

#[tokio::test]
async fn a_spent_budget_or_a_retired_server_checks_nothing() {
    for (fence, budget, failure) in [
        (Fence::default(), Budget::limited(Some(0)), Failure::Spent),
        (
            {
                let fence = Fence::default();
                fence.revoke();
                fence
            },
            Budget::default(),
            Failure::Retired,
        ),
    ] {
        let (listener, endpoint) = listener().await;
        assert_eq!(
            listed(endpoint, &fence, &budget, CATALOG_DEADLINE).await,
            Err(failure)
        );
        assert!(
            timeout(QUIET, listener.accept()).await.is_err(),
            "{failure:?}: no connection"
        );
    }
}

/// A server replaced while its list arrives is closed and heard no more.
#[tokio::test]
async fn a_server_retired_mid_list_is_closed() {
    let (listener, endpoint) = listener().await;
    let (wrote_tx, wrote) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        read_request(&mut stream).await;
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n{\"data\":[")
            .await
            .expect("write");
        wrote_tx.send(()).ok();
        let mut rest = [0; 8];
        stream.read(&mut rest).await.unwrap_or(0)
    });
    let fence = Fence::default();
    let check = tokio::spawn({
        let fence = fence.clone();
        async move { listed(endpoint, &fence, &Budget::default(), CATALOG_DEADLINE).await }
    });
    timeout(BOUND, wrote).await.expect("wrote").expect("server");
    fence.revoke();
    assert_eq!(
        timeout(BOUND, check).await.expect("ended").expect("check"),
        Err(Failure::Retired)
    );
    assert_eq!(
        timeout(BOUND, server)
            .await
            .expect("closed")
            .expect("server"),
        0
    );
}
