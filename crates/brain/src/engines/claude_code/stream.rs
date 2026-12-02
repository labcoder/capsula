//! Claude Code's `stream-json` stdout, framed into lines under one budget and mapped one line at a
//! time, so the launch can check `system:init` before it passes the next line on.
//!
//! Text comes only from `stream_event` deltas, which Claude Code sends only with
//! `--include-partial-messages`; without that flag a question maps to an empty answer.
//! `assistant` messages repeat the streamed text and are ignored. Text that opens a records
//! envelope ends the question before the envelope is passed on: a model that writes a drawing out
//! instead of calling `draw` never shows or speaks it.

use std::fmt;

use kumochi_protocol::message::ErrorKey;
use serde::de::{self, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use zeroize::{Zeroize, Zeroizing};

use super::super::{ClaudeStreamFailure, EngineFailure, Finish, Tokens, TurnEvent, Usage};
use super::supervisor::CHUNK;

/// The longest line taken, line feed excluded.
pub(crate) const MAX_LINE: usize = 1 << 20;
/// Every byte of stdout counts, ignored lines included.
pub(crate) const MAX_STDOUT: u64 = 16 << 20;
/// The native requests one question may make: the `--max-turns 8` every launch passes.
pub(crate) const MAX_NATIVE_TURNS: u8 = 8;

/// Where the framer stops doubling: a partial line of [`MAX_LINE`] and one [`CHUNK`] read.
const MAX_HELD: usize = MAX_LINE + CHUNK;

/// Whitespace a written-records opener may have after its fence: a line break.
const FENCE_SPACE: usize = 2;
/// Whitespace it may have after its brace: a line break and pretty-printing's indent.
const BRACE_SPACE: usize = 8;
/// The most reply text held back, in bytes: the longest opener prefix that isn't one yet, a fence
/// with `json` and its whitespace, the brace and its whitespace, and `"records` without its quote.
pub(crate) const MAX_HELD_TEXT: usize =
    "```json".len() + FENCE_SPACE + "{".len() + BRACE_SPACE + "\"records".len();

/// Splits stdout into lines, charging every byte to [`MAX_STDOUT`] before it's framed.
///
/// Its storage grows lazily, by copying into a zeroed replacement and dropping the old one, which
/// zeroes it. Compaction clears the bytes it vacates; consumed lines stay in place until the next
/// push or the drop. Parser copies of a line are not covered.
#[derive(Default)]
pub(crate) struct LineFramer {
    /// All initialized: past `end` it's zero.
    buf: Zeroizing<Vec<u8>>,
    start: usize,
    searched: usize,
    end: usize,
    charged: u64,
    #[cfg(test)]
    scanned: usize,
}

impl fmt::Debug for LineFramer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LineFramer")
            .field("unread", &(self.end - self.start))
            .field("charged", &self.charged)
            .finish_non_exhaustive()
    }
}

impl LineFramer {
    /// Takes the next bytes read from stdout.
    ///
    /// # Errors
    /// [`ClaudeStreamFailure::Budget`] once stdout passes [`MAX_STDOUT`].
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Result<(), ClaudeStreamFailure> {
        self.charged += u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if self.charged > MAX_STDOUT {
            return Err(ClaudeStreamFailure::Budget);
        }
        let unread = self.end - self.start;
        let end = unread + bytes.len();
        if end > self.buf.len() {
            let held = (self.buf.len() * 2).clamp(end, MAX_HELD.max(end));
            let mut grown = Zeroizing::new(vec![0; held]);
            grown[..unread].copy_from_slice(&self.buf[self.start..self.end]);
            grown[unread..end].copy_from_slice(bytes);
            self.buf = grown;
        } else {
            self.buf.copy_within(self.start..self.end, 0);
            self.buf[unread..end].copy_from_slice(bytes);
            self.buf[end.min(self.end)..self.end].zeroize();
        }
        self.searched -= self.start;
        self.start = 0;
        self.end = end;
        Ok(())
    }

    /// The next complete line, without its line feed or a carriage return before it.
    ///
    /// # Errors
    /// [`ClaudeStreamFailure::LineTooLong`] for a line over [`MAX_LINE`], complete or not.
    pub(crate) fn next_line(&mut self) -> Result<Option<&[u8]>, ClaudeStreamFailure> {
        let rest = &self.buf[self.searched..self.end];
        let end = rest.iter().position(|&byte| byte == b'\n');
        #[cfg(test)]
        {
            self.scanned += end.map_or(rest.len(), |end| end + 1);
        }
        let Some(end) = end else {
            self.searched = self.end;
            if self.searched - self.start > MAX_LINE {
                return Err(ClaudeStreamFailure::LineTooLong);
            }
            return Ok(None);
        };
        let end = self.searched + end;
        if end - self.start > MAX_LINE {
            return Err(ClaudeStreamFailure::LineTooLong);
        }
        let line = &self.buf[self.start..end];
        self.start = end + 1;
        self.searched = self.start;
        Ok(Some(line.strip_suffix(b"\r").unwrap_or(line)))
    }

    /// Whether a partial line is left: at EOF, the stream was cut.
    pub(crate) fn has_partial(&self) -> bool {
        self.start < self.end
    }

    /// Everything it owns, consumed and vacated bytes included.
    #[cfg(test)]
    pub(crate) fn held(&self) -> &[u8] {
        &self.buf
    }
}

/// What one line meant. Its `Debug` is structural, as each payload's is.
#[derive(Debug, PartialEq)]
pub(crate) enum Mapped {
    /// Part of the answer.
    Event(TurnEvent),
    /// The last of the answer, then the end without usage: send the event, then `Finished(finish)`.
    Last {
        /// The answer's last part.
        event: TurnEvent,
        /// How it ended.
        finish: Finish,
    },
    /// The question ended: send `Usage` (when the result carried it), then `Finished(finish)`.
    End {
        /// The question's tokens.
        usage: Option<Usage>,
        /// How it ended.
        finish: Finish,
    },
    /// The facts Claude Code reports once the first user message arrives, for the start check.
    Init(InitFacts),
    /// The answer to one of the launch's control requests, read before the seed.
    Control(ControlResponse),
    /// Nothing to act on.
    Ignored,
}

/// The fields of `system:init` the start check reads; every other field is skipped unread. A
/// missing one reads as empty, so the start check refuses it rather than the stream.
#[derive(PartialEq, Deserialize)]
pub(crate) struct InitFacts {
    /// Every tool the model may call.
    #[serde(default)]
    pub tools: Vec<String>,
    /// MCP servers and their status.
    #[serde(default)]
    pub mcp_servers: Vec<McpServer>,
}

/// One MCP server in `system:init` or in an `mcp_status` answer.
#[derive(PartialEq, Deserialize)]
pub(crate) struct McpServer {
    /// Its name.
    #[serde(default)]
    pub name: String,
    /// `connected`, `pending`, `failed` and so on.
    #[serde(default)]
    pub status: String,
}

/// A `control_response`'s answer: its kind, its request's id, and the MCP servers an
/// `mcp_status` answer lists. Everything else, an `initialize` answer's account included, is
/// skipped unread.
#[derive(PartialEq, Deserialize)]
pub(crate) struct ControlResponse {
    /// `success` or `error`.
    pub subtype: String,
    pub request_id: String,
    #[serde(default, rename = "response")]
    pub body: ControlBody,
}

/// The part of a control answer's body the server wait reads.
#[derive(Default, PartialEq, Deserialize)]
pub(crate) struct ControlBody {
    #[serde(default, rename = "mcpServers")]
    pub mcp_servers: Vec<McpServer>,
}

#[derive(Deserialize)]
struct ControlLine {
    response: ControlResponse,
}

/// A string's length, never its content.
struct Len<'a>(&'a str);

impl fmt::Debug for Len<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "len={}", self.0.len())
    }
}

impl fmt::Debug for InitFacts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InitFacts")
            .field("tools", &self.tools.len())
            .field("mcp_servers", &self.mcp_servers)
            .finish()
    }
}

impl fmt::Debug for ControlResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ControlResponse")
            .field("subtype", &Len(&self.subtype))
            .field("request_id", &Len(&self.request_id))
            .field("mcp_servers", &self.body.mcp_servers)
            .finish()
    }
}

impl fmt::Debug for McpServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpServer")
            .field("name", &Len(&self.name))
            .field("status", &Len(&self.status))
            .finish()
    }
}

/// Maps lines to turn events for one question.
#[derive(Debug, Default)]
pub(crate) struct StreamMapper {
    native_turns: u8,
    first: Option<Tokens>,
    ended: bool,
    policy_broken: bool,
    pictured: bool,
    unknown: u32,
    held: HeldText,
    paragraph: Paragraph,
}

/// Where the reply text stands, so text in a later block starts a new paragraph.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Paragraph {
    /// No reply text was passed on yet.
    #[default]
    None,
    /// Reply text was passed on in the current block.
    Open,
    /// A content block ended after reply text.
    Ended,
}

/// Reply text that could still open a records envelope, never more than [`MAX_HELD_TEXT`].
#[derive(Default)]
struct HeldText {
    text: String,
    /// Whether the launch offers tools, so records written as text end the question.
    armed: bool,
}

impl fmt::Debug for HeldText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HeldText")
            .field("len", &self.text.len())
            .field("armed", &self.armed)
            .finish()
    }
}

/// What a text delta let through.
enum Sorted {
    /// Text to pass on now; the rest stays held.
    Text(String),
    /// The text before a written-records opener; the opener and everything after it are dropped.
    Written(String),
}

impl HeldText {
    fn push(&mut self, delta: String) -> Sorted {
        let opener = |byte: &u8| matches!(byte, b'`' | b'{');
        if self.text.is_empty() {
            if !self.armed || !delta.as_bytes().iter().any(opener) {
                return Sorted::Text(delta);
            }
            self.text = delta;
        } else {
            self.text.push_str(&delta);
        }
        let bytes = self.text.as_bytes();
        let found = (0..bytes.len())
            .filter(|&at| opener(&bytes[at]))
            .find_map(|at| match opens(&bytes[at..]) {
                Opens::No => None,
                opens => Some((at, opens)),
            });
        match found {
            Some((at, Opens::Yes)) => {
                self.text.truncate(at);
                Sorted::Written(std::mem::take(&mut self.text))
            }
            Some((at, _)) => {
                let held = self.text.split_off(at);
                debug_assert!(held.len() <= MAX_HELD_TEXT, "only an opener prefix is held");
                Sorted::Text(std::mem::replace(&mut self.text, held))
            }
            None => Sorted::Text(std::mem::take(&mut self.text)),
        }
    }
}

enum Opens {
    Yes,
    /// `rest` ended while it could still become an opener.
    Maybe,
    No,
}

/// Whether `rest` starts with a records envelope written as text: `{"records"`, after an optional
/// fence of three backticks with or without `json`, with a little whitespace between the parts.
fn opens(rest: &[u8]) -> Opens {
    let mut at = 0;
    let literal = |at: &mut usize, word: &[u8]| {
        let left = &rest[*at..];
        if left.len() < word.len() {
            return Err(if word.starts_with(left) {
                Opens::Maybe
            } else {
                Opens::No
            });
        }
        if !left.starts_with(word) {
            return Err(Opens::No);
        }
        *at += word.len();
        Ok(())
    };
    let space = |at: &mut usize, most: usize| {
        let run = rest[*at..]
            .iter()
            .take(most + 1)
            .take_while(|byte| byte.is_ascii_whitespace())
            .count();
        *at += run;
        if run > most {
            Err(Opens::No)
        } else if *at == rest.len() {
            Err(Opens::Maybe)
        } else {
            Ok(())
        }
    };
    let mut read = || {
        if rest[0] == b'`' {
            literal(&mut at, b"```")?;
            let left = &rest[at..];
            if left.starts_with(b"json") {
                at += 4;
            } else if !left.is_empty() && b"json".starts_with(left) {
                return Err(Opens::Maybe);
            }
            space(&mut at, FENCE_SPACE)?;
        }
        literal(&mut at, b"{")?;
        space(&mut at, BRACE_SPACE)?;
        literal(&mut at, b"\"records\"")
    };
    match read() {
        Ok(()) => Opens::Yes,
        Err(opens) => opens,
    }
}

/// How a question ends when the model wrote records out instead of calling `draw`.
fn written_out() -> Finish {
    Finish::Failed(EngineFailure::Claude(ErrorKey::ClaudeCodeDrawAsText.into()))
}

impl StreamMapper {
    pub(super) fn refuse_picture_echo(&mut self) {
        self.pictured = true;
    }

    /// Ends the question when the reply writes records out instead of calling `draw`; armed only
    /// for launches that offer tools, so a tool-free job may quote records.
    pub(crate) fn refuse_written_records(&mut self) {
        self.held.armed = true;
    }

    /// Maps one complete line.
    ///
    /// # Errors
    /// [`ClaudeStreamFailure::NotJson`] for a line that isn't JSON, and
    /// [`ClaudeStreamFailure::Mistyped`] for a known type with the wrong shape.
    pub(crate) fn line(&mut self, line: &[u8]) -> Result<Mapped, ClaudeStreamFailure> {
        if self.ended || line.is_empty() {
            return Ok(Mapped::Ignored);
        }
        // Checked whole, since serde skips the strings of fields it ignores without checking them.
        let line = std::str::from_utf8(line).map_err(|_| ClaudeStreamFailure::NotJson)?;
        let head: Head<'_> = parse(line)?;
        Ok(match head.kind {
            "stream_event" => self.stream_event(parse::<Wrapped>(line)?.event),
            "result" => self.result(parse(line)?),
            "system" if head.subtype == Some("init") => Mapped::Init(parse(line)?),
            "control_response" => Mapped::Control(parse::<ControlLine>(line)?.response),
            "user" if self.pictured => {
                if parse::<UserLine>(line)?.message.content.image {
                    self.ended = true;
                    return Err(ClaudeStreamFailure::PictureEcho);
                }
                Mapped::Ignored
            }
            "system" | "assistant" | "user" => Mapped::Ignored,
            _ => {
                self.unknown = self.unknown.saturating_add(1);
                Mapped::Ignored
            }
        })
    }

    /// At EOF: `Finished(Truncated)` unless a result already ended the question.
    pub(crate) fn finish(&mut self) -> Option<TurnEvent> {
        (!std::mem::replace(&mut self.ended, true))
            .then_some(TurnEvent::Finished(Finish::Truncated))
    }

    /// Whether a 9th native request appeared, which means the version's turn cap didn't hold.
    pub(crate) const fn policy_broken(&self) -> bool {
        self.policy_broken
    }

    /// Lines of a type this mapper doesn't know.
    pub(crate) const fn unknown(&self) -> u32 {
        self.unknown
    }

    fn stream_event(&mut self, event: StreamEvent) -> Mapped {
        match event {
            StreamEvent::MessageStart { message } => {
                self.native_turns += 1;
                if self.native_turns > MAX_NATIVE_TURNS {
                    self.policy_broken = true;
                    self.ended = true;
                    return Mapped::End {
                        usage: None,
                        finish: Finish::Failed(EngineFailure::TurnCap),
                    };
                }
                if self.native_turns == 1 {
                    self.first = Some(message.usage.tokens());
                }
                Mapped::Ignored
            }
            StreamEvent::MessageDelta { usage } => {
                if let (1, Some(first), Some(usage)) = (self.native_turns, &mut self.first, usage) {
                    first.output = usage.output_tokens;
                }
                Mapped::Ignored
            }
            StreamEvent::ContentBlockDelta {
                delta: Delta::Text { text },
            } => match self.held.push(text) {
                Sorted::Text(text) if text.is_empty() => Mapped::Ignored,
                Sorted::Text(text) => Mapped::Event(TurnEvent::TextDelta(self.passed(text))),
                Sorted::Written(before) => {
                    self.ended = true;
                    let finish = written_out();
                    if before.is_empty() {
                        Mapped::End {
                            usage: None,
                            finish,
                        }
                    } else {
                        Mapped::Last {
                            event: TurnEvent::TextDelta(self.passed(before)),
                            finish,
                        }
                    }
                }
            },
            // A text block that ended on a held prefix never opened an envelope.
            StreamEvent::ContentBlockStop if !self.held.text.is_empty() => {
                let text = std::mem::take(&mut self.held.text);
                let text = self.passed(text);
                self.paragraph = Paragraph::Ended;
                Mapped::Event(TurnEvent::TextDelta(text))
            }
            StreamEvent::ContentBlockStop => {
                if self.paragraph == Paragraph::Open {
                    self.paragraph = Paragraph::Ended;
                }
                Mapped::Ignored
            }
            StreamEvent::ContentBlockDelta {
                delta: Delta::Other,
            }
            | StreamEvent::Other => Mapped::Ignored,
        }
    }

    /// Reply text passed on. Text in a later block, such as the reply after a tool call, starts
    /// a new paragraph instead of joining the sentence before it.
    fn passed(&mut self, text: String) -> String {
        let ended = std::mem::replace(&mut self.paragraph, Paragraph::Open) == Paragraph::Ended;
        if ended && !text.starts_with(char::is_whitespace) {
            format!("\n\n{text}")
        } else {
            text
        }
    }

    fn result(&mut self, result: ResultLine) -> Mapped {
        self.ended = true;
        let finish = match result.subtype.as_str() {
            // The cap working, not broken: the policy stays as it is.
            "error_max_turns" => Finish::Failed(EngineFailure::TurnCap),
            "success" if !result.is_error => Finish::Completed,
            _ => {
                tracing::warn!("claude code ended with an error result");
                Finish::Failed(EngineFailure::Provider)
            }
        };
        Mapped::End {
            usage: result.usage.map(|whole| Usage {
                whole: whole.tokens(),
                first_request: self.first,
            }),
            finish,
        }
    }
}

fn parse<'a, T: Deserialize<'a>>(line: &'a str) -> Result<T, ClaudeStreamFailure> {
    serde_json::from_str(line).map_err(|error| match error.classify() {
        serde_json::error::Category::Data => ClaudeStreamFailure::Mistyped,
        _ => ClaudeStreamFailure::NotJson,
    })
}

#[derive(Deserialize)]
struct Head<'a> {
    #[serde(rename = "type", borrow)]
    kind: &'a str,
    #[serde(default, borrow)]
    subtype: Option<&'a str>,
}

#[derive(Deserialize)]
struct UserLine {
    message: UserMessage,
}

#[derive(Deserialize)]
struct UserMessage {
    content: Blocks,
}

/// The type error for a string where a list belongs. It names only the kind: `deserialize_seq`
/// would copy the whole string into the error.
fn no_string<E: de::Error>(expected: &dyn de::Expected) -> E {
    E::invalid_type(de::Unexpected::Other("string"), expected)
}

/// Whether a user message's blocks hold an image, with every block read as a [`UserBlock`] first.
struct Blocks {
    image: bool,
}

impl<'de> Deserialize<'de> for Blocks {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(BlocksVisitor)
    }
}

struct BlocksVisitor;

impl<'de> Visitor<'de> for BlocksVisitor {
    type Value = Blocks;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a list of content blocks")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Blocks, A::Error> {
        let mut image = false;
        while let Some(block) = seq.next_element::<UserBlock<'de>>()? {
            image |= block.kind == "image";
        }
        Ok(Blocks { image })
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<Blocks, E> {
        Err(no_string(&self))
    }
}

#[derive(Deserialize)]
struct UserBlock<'a> {
    #[serde(rename = "type", borrow)]
    kind: &'a str,
}

#[derive(Deserialize)]
struct Wrapped {
    event: StreamEvent,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum StreamEvent {
    MessageStart {
        message: StartMessage,
    },
    MessageDelta {
        usage: Option<DeltaUsage>,
    },
    ContentBlockDelta {
        delta: Delta,
    },
    ContentBlockStop,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct StartMessage {
    usage: WireTokens,
}

#[derive(Deserialize)]
struct DeltaUsage {
    output_tokens: u32,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Delta {
    #[serde(rename = "text_delta")]
    Text { text: String },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct ResultLine {
    subtype: String,
    #[serde(default)]
    is_error: bool,
    usage: Option<WireTokens>,
}

#[derive(Deserialize)]
struct WireTokens {
    #[serde(default, rename = "input_tokens")]
    input: u32,
    #[serde(default, rename = "output_tokens")]
    output: u32,
    #[serde(default, rename = "cache_read_input_tokens")]
    cache_read: u32,
    #[serde(default, rename = "cache_creation_input_tokens")]
    cache_write: u32,
}

impl WireTokens {
    const fn tokens(&self) -> Tokens {
        Tokens {
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
        }
    }
}

#[cfg(test)]
mod tests;
