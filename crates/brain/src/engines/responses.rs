//! The Responses engine: the request body, serialised from the context builder's
//! [`ModelRequest`], the mapping from one round's stream events to [`TurnEvent`]s, and the
//! engine that sends one through the transport and feeds the other. See
//! docs/development/engines.md.

mod engine;
#[cfg(test)]
mod engine_tests;
#[cfg(all(windows, any(debug_assertions, feature = "gate-draw-replay")))]
pub(crate) mod replay;
#[cfg(test)]
mod tests;

pub(crate) use engine::{Access, AccessAsk, AccessHandle, Bearer, Responses};

use std::fmt;

use kumochi_protocol::message::Effort;
use serde_json::{Map, Value, json};
use zeroize::Zeroize as _;

use super::{CallId, EngineFailure, Finish, Opaque, ToolName, TurnEvent};
use crate::connections::model::error::Failure;
use crate::connections::model::serialized_len;
use crate::connections::model::sse::{Progress, SseEvent};
use crate::context::{BODY_CEILING, BOUND, InputItem, ModelRequest, Role};

/// What one round keeps while it streams: its calls' ids and arguments and the native items it
/// passes on [guess].
const ROUND_BYTES: usize = 1024 * 1024;
/// The calls and native items one round may have [guess].
const ROUND_ITEMS: usize = 64;
/// shortcut: a guessed bound; a longer message id only leaves its round unclosed, so raise it if
/// a provider's ids outgrow it.
const MAX_TEXT_ID: usize = 256;

/// Why no body was built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum BodyError {
    /// The request names no model, because no catalog had been read.
    #[error("the request names no model")]
    NoModel,
    /// A stored native item isn't JSON.
    #[error("a stored native item isn't JSON")]
    Native,
    /// The serialised body is over the request's bound, or with its images over the ceiling.
    #[error("the request body is over its size bound")]
    TooLarge,
}

/// The Responses body for `request`: nothing is stored on the provider's side, the answer
/// streams, and reasoning comes back encrypted so it can be replayed.
pub(crate) fn body(request: &ModelRequest) -> Result<Value, BodyError> {
    let choice = request.choice.as_ref().ok_or(BodyError::NoModel)?;
    let mut input = Vec::with_capacity(request.input.len());
    for item in &request.input {
        match input_item(item) {
            Ok(item) => input.push(item),
            Err(error) => {
                wipe_items(&mut input);
                return Err(error);
            }
        }
    }
    let tools: Vec<Value> = request
        .tools
        .iter()
        .map(|tool| {
            let mut value = json!({
                "type": "function",
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.parameters,
            });
            if tool.name == "draw" {
                value["strict"] = Value::Bool(false);
            }
            value
        })
        .collect();
    // The input is moved in, not copied, since it can carry images.
    let mut body = json!({
        "model": choice.model.as_str(),
        "instructions": request.instructions,
        "input": null,
        "tools": tools,
        "reasoning": { "effort": effort(choice.effort) },
        "include": ["reasoning.encrypted_content"],
        "store": false,
        "stream": true,
    });
    body["input"] = Value::Array(input);
    // Each image is charged with its whole item and the comma before it.
    let images: usize = request
        .input
        .iter()
        .map(|item| match item {
            InputItem::Image(image) => image.item_len() + 1,
            _ => 0,
        })
        .sum();
    let size = serialized_len(&body);
    if size - images > BOUND || size > BODY_CEILING {
        wipe_images(&mut body);
        return Err(BodyError::TooLarge);
    }
    Ok(body)
}

/// Zeroes the data URL of each image in a built body, once it has been serialized.
pub(crate) fn wipe_images(body: &mut Value) {
    if let Some(input) = body.get_mut("input").and_then(Value::as_array_mut) {
        wipe_items(input);
    }
}

fn wipe_items(items: &mut [Value]) {
    for item in items {
        if let Some(Value::String(url)) = item.pointer_mut("/content/0/image_url") {
            url.zeroize();
        }
    }
}

fn input_item(item: &InputItem) -> Result<Value, BodyError> {
    Ok(match item {
        InputItem::Message { role, text } => {
            let role = match role {
                Role::Developer => "developer",
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            json!({ "type": "message", "role": role, "content": text })
        }
        InputItem::FunctionCall {
            call,
            name,
            arguments,
        } => json!({
            "type": "function_call",
            "call_id": call.as_str(),
            "name": name,
            "arguments": arguments,
        }),
        InputItem::FunctionOutput { call, output } => json!({
            "type": "function_call_output",
            "call_id": call.as_str(),
            "output": output,
        }),
        // Parsed only to be sent back as the same JSON value; it's never read or logged.
        InputItem::Native(item) | InputItem::ScreenDraw(item) => {
            serde_json::from_slice(item.bytes()).map_err(|_| BodyError::Native)?
        }
        // Built by hand so the URL is moved in, never copied.
        InputItem::Image(image) => {
            let mut part = Map::new();
            part.insert("type".to_owned(), "input_image".into());
            part.insert(
                "image_url".to_owned(),
                Value::String(std::mem::take(&mut *image.data_url())),
            );
            part.insert("detail".to_owned(), "high".into());
            let mut item = Map::new();
            item.insert("type".to_owned(), "message".into());
            item.insert("role".to_owned(), "user".into());
            item.insert(
                "content".to_owned(),
                Value::Array(vec![Value::Object(part)]),
            );
            Value::Object(item)
        }
    })
}

pub(super) fn effort(effort: Effort) -> &'static str {
    match effort {
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High => "high",
        Effort::XHigh => "xhigh",
        Effort::Max => "max",
    }
}

/// One function call the round started.
struct Started {
    /// The provider's item id, which its argument events name.
    item: String,
    call: CallId,
    /// The name it started with, which its done item must repeat.
    name: String,
    args: String,
    ready: bool,
}

/// One round's stream events, mapped in order. A call's name arrives before its first
/// argument delta, each call is ready once, and every completed output item is passed on for
/// replay. Anything else, or a round over its budget, fails the round as `Protocol`.
#[derive(Default)]
pub(crate) struct Round {
    calls: Vec<Started>,
    items: usize,
    bytes: usize,
    events: Vec<TurnEvent>,
    broken: bool,
    /// The ids of the announced message items not yet done.
    texts: Vec<String>,
    /// Text came that no open announced item accounts for, so no close proves its end.
    loose: bool,
}

impl fmt::Debug for Round {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Round")
            .field("calls", &self.calls.len())
            .field("items", &self.items)
            .field("bytes", &self.bytes)
            .field("events", &self.events.len())
            .field("broken", &self.broken)
            .field("texts", &self.texts.len())
            .field("loose", &self.loose)
            .finish()
    }
}

/// The event broke the round's rules.
struct Broken;

impl Round {
    /// Maps one event; after the round broke, nothing more.
    pub(crate) fn event(&mut self, event: &SseEvent) {
        if !self.broken && self.map(event).is_err() {
            self.broken = true;
        }
    }

    /// The events mapped since the last call, in order.
    pub(crate) fn take(&mut self) -> Vec<TurnEvent> {
        std::mem::take(&mut self.events)
    }

    /// The round's ending once the reader read its latest bytes, or `None` while it goes on.
    /// A stream whose bytes run out has no ending here: the pump reports it as truncated.
    pub(crate) fn end(&self, read: Result<Progress, Failure>) -> Option<TurnEvent> {
        let finish = match read {
            _ if self.broken => Finish::Failed(EngineFailure::Stream(Failure::Protocol)),
            Ok(Progress::More) => return None,
            Ok(Progress::Completed) if self.calls.iter().any(|call| !call.ready) => {
                Finish::Failed(EngineFailure::Stream(Failure::Protocol))
            }
            Ok(Progress::Completed) => Finish::Completed,
            Err(failure) => Finish::Failed(EngineFailure::Stream(failure)),
        };
        Some(TurnEvent::Finished(finish))
    }

    fn map(&mut self, event: &SseEvent) -> Result<(), Broken> {
        let value = event.value();
        match event.kind() {
            "response.output_text.delta" => {
                let delta = text(&value["delta"])?;
                if !value["item_id"]
                    .as_str()
                    .is_some_and(|id| self.texts.iter().any(|open| open == id))
                {
                    self.loose = true;
                }
                self.events.push(TurnEvent::TextDelta(delta.to_owned()));
            }
            "response.output_item.added" if value["item"]["type"] == "function_call" => {
                self.started(&value["item"])?;
            }
            "response.output_item.added" if value["item"]["type"] == "message" => {
                match value["item"]["id"].as_str() {
                    Some(id)
                        if id.len() <= MAX_TEXT_ID
                            && self.texts.len() < ROUND_ITEMS
                            && !self.texts.iter().any(|open| open == id) =>
                    {
                        self.texts.push(id.to_owned());
                    }
                    _ => self.loose = true,
                }
            }
            "response.function_call_arguments.delta" => {
                let delta = text(&value["delta"])?;
                let at = self.open(&value["item_id"])?;
                self.charge(0, delta.len())?;
                let call = &mut self.calls[at];
                call.args.push_str(delta);
                let call = call.call.clone();
                self.events.push(TurnEvent::ToolArgsDelta {
                    call,
                    delta: delta.to_owned(),
                });
            }
            "response.function_call_arguments.done" => {
                let args = text(&value["arguments"])?;
                let at = self.open(&value["item_id"])?;
                if self.calls[at].args != args {
                    return Err(Broken);
                }
            }
            "response.output_item.done" => self.done(value)?,
            _ => {}
        }
        Ok(())
    }

    fn started(&mut self, item: &Value) -> Result<(), Broken> {
        let id = text(&item["id"])?;
        let call = CallId::new(text(&item["call_id"])?).map_err(|_| Broken)?;
        if self
            .calls
            .iter()
            .any(|known| known.item == id || known.call == call)
        {
            return Err(Broken);
        }
        let name = text(&item["name"])?;
        self.charge(1, id.len() + call.as_str().len() + name.len())?;
        self.events.push(TurnEvent::ToolCallStarted {
            call: call.clone(),
            name: ToolName::from_wire(name),
        });
        self.calls.push(Started {
            item: id.to_owned(),
            call,
            name: name.to_owned(),
            args: String::new(),
            ready: false,
        });
        Ok(())
    }

    /// A completed item: checked whole, kept and charged before either of its events is queued,
    /// so a refused item never makes its call ready.
    fn done(&mut self, value: &Value) -> Result<(), Broken> {
        let index = value["output_index"]
            .as_u64()
            .and_then(|index| u32::try_from(index).ok())
            .ok_or(Broken)?;
        let item = &value["item"];
        let kind = item
            .as_object()
            .and_then(|item| item.get("type"))
            .and_then(Value::as_str)
            .ok_or(Broken)?;
        let ready = if kind == "function_call" {
            let at = self.open(&item["id"])?;
            let call = &self.calls[at];
            if call.call.as_str() != text(&item["call_id"])?
                || call.name != text(&item["name"])?
                || call.args != text(&item["arguments"])?
            {
                return Err(Broken);
            }
            Some(at)
        } else {
            None
        };
        let closed = match (kind == "message").then(|| item["id"].as_str()) {
            Some(Some(id)) => self.texts.iter().position(|open| open == id),
            Some(None) => {
                self.loose = true;
                None
            }
            None => None,
        };
        let bytes = serde_json::to_vec(item).map_err(|_| Broken)?;
        let size = bytes.len();
        let item = Opaque::new(bytes).map_err(|_| Broken)?;
        self.charge(1, size)?;
        if let Some(at) = closed {
            self.texts.swap_remove(at);
            if self.texts.is_empty() && !self.loose {
                self.events.push(TurnEvent::TextClosed);
            }
        }
        if let Some(at) = ready {
            let call = &mut self.calls[at];
            call.ready = true;
            let ready = TurnEvent::ToolCallReady {
                call: call.call.clone(),
                args: call.args.clone(),
            };
            self.events.push(ready);
        }
        self.events.push(TurnEvent::OutputItem { index, item });
        Ok(())
    }

    /// Where the started call `item_id` names is, while it isn't ready.
    fn open(&self, item_id: &Value) -> Result<usize, Broken> {
        let id = text(item_id)?;
        self.calls
            .iter()
            .position(|call| call.item == id && !call.ready)
            .ok_or(Broken)
    }

    /// Charges the round's budget before it keeps anything more.
    fn charge(&mut self, items: usize, bytes: usize) -> Result<(), Broken> {
        if self.items + items > ROUND_ITEMS || self.bytes + bytes > ROUND_BYTES {
            return Err(Broken);
        }
        self.items += items;
        self.bytes += bytes;
        Ok(())
    }
}

fn text(value: &Value) -> Result<&str, Broken> {
    value.as_str().ok_or(Broken)
}
