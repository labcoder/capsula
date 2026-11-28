//! The local server's model list: one bounded `GET /v1/models` to the loopback endpoint, read
//! only to learn whether the saved model is listed. No credential is sent, and no id, byte or
//! status text is logged or kept past the check. See docs/development/engines.md, "The local
//! server's check".

use std::fmt;
use std::future::poll_fn;
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use tokio::time::{Instant, sleep_until, timeout_at};

use super::endpoint::LoopbackEndpoint;
use super::{CONNECT_DEADLINE, Failure, refused};
use crate::config::tuning::ModelTuning;
use crate::connections::model::budget::Budget;
use crate::connections::model::conn::{ModelConn, Upload};
use crate::connections::model::fence::{Fence, Fenced};
use crate::connections::model::wire::Body;

/// From the start of the check to the list's last byte [guess].
pub(crate) const CATALOG_DEADLINE: Duration = Duration::from_secs(5);
/// The most body bytes the list may take.
pub(crate) const MAX_CATALOG_BYTES: usize = 1 << 20;
/// The most entries the list may hold, counted before any is skipped.
pub(crate) const MAX_LISTED: usize = 64;
/// The longest id that is kept; a longer or empty one is skipped.
pub(crate) const MAX_ID_BYTES: usize = 256;

/// Whether the server at `endpoint` lists `model` by its exact id, within one absolute
/// [`CATALOG_DEADLINE`] and while `fence` stays open.
///
/// # Errors
/// Why the list wasn't read; see [`Failure`]. A revoked fence ends it as [`Failure::Retired`].
pub(crate) async fn lists(
    endpoint: LoopbackEndpoint,
    fence: &Fence,
    budget: &Budget,
    model: &str,
) -> Result<bool, Failure> {
    let ids = listed(endpoint, fence, budget, CATALOG_DEADLINE).await?;
    Ok(ids.iter().any(|id| id == model))
}

/// The ids the server lists, in its order, each once.
async fn listed(
    endpoint: LoopbackEndpoint,
    fence: &Fence,
    budget: &Budget,
    deadline: Duration,
) -> Result<Vec<String>, Failure> {
    let by = Instant::now() + deadline;
    let read = fence.while_open(async {
        if !budget.reserve() {
            return Err(Failure::Spent);
        }
        read(endpoint, fence, by).await
    });
    // The deadline is polled first, so nothing ready after it passes can still count.
    let ended = tokio::select! {
        biased;
        () = sleep_until(by) => return Err(Failure::Deadline),
        ended = read => ended,
    };
    // A list, or its failure, parsed as the deadline passed is still too late.
    if Instant::now() >= by {
        return Err(Failure::Deadline);
    }
    ended.unwrap_or(Err(Failure::Retired))
}

async fn read(
    endpoint: LoopbackEndpoint,
    fence: &Fence,
    by: Instant,
) -> Result<Vec<String>, Failure> {
    let request = format!(
        "GET /v1/models HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\n\
         Accept-Encoding: identity\r\nConnection: close\r\n\r\n",
        endpoint.authority()
    );
    let idle = ModelTuning::default().idle;
    let connect_by = (Instant::now() + CONNECT_DEADLINE).min(by);
    let mut opening = pin!(endpoint.connect());
    let connect = poll_fn(|cx| {
        fence
            .with(|| opening.as_mut().poll(cx))
            .unwrap_or(Poll::Ready(Err(Failure::Retired)))
    });
    let io = timeout_at(connect_by, connect)
        .await
        .map_err(|_| Failure::Transport)??;
    if Instant::now() >= by {
        return Err(Failure::Deadline);
    }
    let mut conn = ModelConn::new(Fenced(io, fence.clone()));
    // Each write is admitted only before the deadline; one refused by it ends the check by it.
    let uploaded = conn
        .upload(request.as_bytes(), || (Instant::now() < by).then_some(()))
        .await;
    let head = match uploaded {
        Err(_) if Instant::now() >= by => return Err(Failure::Deadline),
        Err(failure) => return Err(failure.into()),
        Ok(Upload::Flushed) => conn.head(idle).await?,
        Ok(Upload::Refused(head)) => head,
    };
    if head.status != 200 {
        return Err(refused(head.status));
    }
    let mut body = Body::new(head.framing);
    let mut bytes = Vec::new();
    while let Some(length) = conn.next(&mut body, idle).await? {
        if length > MAX_CATALOG_BYTES - bytes.len() {
            return Err(Failure::Protocol);
        }
        bytes.extend_from_slice(&conn.buf[..length]);
        conn.buf.drain(..length);
    }
    let listing: Listing = serde_json::from_slice(&bytes).map_err(|_| Failure::Protocol)?;
    Ok(listing.data.0)
}

/// `{ "data": [ { "id": … }, … ] }`, objects at both levels; every other member is ignored, and
/// a repeated `data` or `id` is refused.
struct Listing {
    data: Ids,
}

struct Ids(Vec<String>);

struct Entry {
    id: String,
}

impl<'de> Deserialize<'de> for Listing {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let data = deserializer.deserialize_map(Member::<Ids>::new("data"))?;
        Ok(Self { data })
    }
}

impl<'de> Deserialize<'de> for Entry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let id = deserializer.deserialize_map(Member::<String>::new("id"))?;
        Ok(Self { id })
    }
}

/// An object's one required member `name`, read as `T`; a positional array is refused.
struct Member<T> {
    name: &'static str,
    value: std::marker::PhantomData<T>,
}

impl<T> Member<T> {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            value: std::marker::PhantomData,
        }
    }
}

impl<'de, T: Deserialize<'de>> Visitor<'de> for Member<T> {
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "an object with `{}`", self.name)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<T, A::Error> {
        let mut found = None;
        while let Some(key) = map.next_key::<String>()? {
            if key != self.name {
                map.next_value::<IgnoredAny>()?;
            } else if found.replace(map.next_value()?).is_some() {
                return Err(de::Error::duplicate_field(self.name));
            }
        }
        found.ok_or_else(|| de::Error::missing_field(self.name))
    }
}

impl<'de> Deserialize<'de> for Ids {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_seq(Bounded)
    }
}

/// Counts every entry against [`MAX_LISTED`] as it's read, before any is skipped or repeated.
struct Bounded;

impl<'de> Visitor<'de> for Bounded {
    type Value = Ids;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "at most {MAX_LISTED} models")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Ids, A::Error> {
        let mut ids: Vec<String> = Vec::new();
        let mut entries = 0;
        while let Some(entry) = seq.next_element::<Entry>()? {
            entries += 1;
            if entries > MAX_LISTED {
                return Err(de::Error::invalid_length(entries, &self));
            }
            if (1..=MAX_ID_BYTES).contains(&entry.id.len()) && !ids.contains(&entry.id) {
                ids.push(entry.id);
            }
        }
        Ok(Ids(ids))
    }
}

#[cfg(test)]
mod tests;
