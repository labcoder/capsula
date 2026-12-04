//! Builds one request from one read transaction.

use std::collections::{BTreeMap, BTreeSet};

use kumochi_protocol::constants::DISPLAY_NAME;
use kumochi_protocol::message::{ConnectionKind, EventId, RunId, ThreadId, ThreadKind};
use serde_json::{Value, json};

use super::bound::{fixed_bytes, item_bytes};
use super::{
    Body, BuildError, Built, ConnectionTag, HistoryRef, InputItem, Item, ModelRequest, Origin,
    PictureRecipient, REMOVED, Role, RunSnapshot, Supplied, UNAVAILABLE, note_item, summary_item,
    tools,
};
use crate::connections::facts::{self, Replay};
use crate::dispatch::ToolOutput;
use crate::engines::anthropic::encode::{KeyHistory, ToolUse};
use crate::engines::{CallId, Opaque};
use crate::store::StoreError;
use crate::store::context::Snapshot;

const INSTRUCTIONS: &str = include_str!("../../prompts/instructions.md");
const REPAIR_NOTES: &str = include_str!("../../prompts/repair-notes.md");
const KUMO_ROLE: &str = include_str!("../../prompts/kumo.md");
const TASK_ROLE: &str = include_str!("../../prompts/task.md");

/// The round being built.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Turn<'a> {
    pub(crate) thread: ThreadId,
    pub(crate) run: RunId,
    /// The user's local time, already formatted.
    pub(crate) local_time: &'a str,
    /// The selected model on this exact route, only if its catalog says it takes pictures.
    pub(crate) picture: Option<&'a PictureRecipient>,
    pub(crate) key_results: &'a [(CallId, ToolOutput)],
}

/// Builds the next round of `turn` within `bound` bytes, then ends `snapshot`, so the request
/// and its sources come from one transaction that's over before the request is returned.
///
/// # Errors
/// [`BuildError`] says why nothing may be sent.
pub(crate) fn build(
    snapshot: Snapshot<'_>,
    run: &RunSnapshot,
    turn: Turn<'_>,
    supplied: Supplied,
    bound: usize,
) -> Result<Built, BuildError> {
    let built = assemble(&snapshot, run, turn, supplied, bound)?;
    snapshot.end()?;
    Ok(built)
}

fn assemble(
    snapshot: &Snapshot<'_>,
    run: &RunSnapshot,
    turn: Turn<'_>,
    supplied: Supplied,
    bound: usize,
) -> Result<Built, BuildError> {
    let thread = snapshot
        .source(turn.thread)?
        .filter(|thread| thread.live)
        .ok_or(BuildError::Deleting)?;
    let owns = match run.origin {
        Origin::Kumo => thread.kind == ThreadKind::Main,
        Origin::Task(task) => task == turn.thread && thread.kind == ThreadKind::Thread,
    };
    if !owns {
        return Err(BuildError::Origin);
    }
    let summary = supplied.summary;
    let after = summary.as_ref().map(|summary| summary.last);
    let mut items: Vec<Item> = snapshot.conversation(turn.thread, after, bound)?;
    items.extend(
        supplied
            .items
            .into_iter()
            .filter(|item| after.is_none_or(|after| item.id > after)),
    );
    items.sort_by_key(|item| item.id);
    let runs = runs(snapshot, items, turn.run)?;
    let (current, older) = runs.split_last().ok_or(BuildError::NoTurn)?;

    let tools = tools(run.origin);
    let instructions = turn_instructions(run, &tools);
    let mut sources = BTreeSet::from([turn.thread]);
    let summary = summary.map(|summary| summary_item(summary.first, summary.last, &summary.text));
    let mut current = render(
        snapshot,
        run,
        current,
        Some(turn.local_time),
        turn.picture,
        turn.key_results,
        &mut sources,
    )?;
    append_drawings(&mut current, &supplied.drawings, turn.picture);
    let unsummarized =
        fixed_bytes(&instructions, &tools) + current.iter().map(item_bytes).sum::<usize>();
    let mut total = unsummarized + summary.iter().map(item_bytes).sum::<usize>();
    if total > bound {
        let room = summary
            .is_some()
            .then(|| bound.checked_sub(unsummarized))
            .flatten();
        return Err(BuildError::TooLarge { room });
    }
    // A deletion note follows the last run that began before it, never splitting one, and is
    // dropped with that run; notes older than every run stay only while no run left the window.
    let tuning = snapshot.tuning();
    let mut notes = snapshot.notes(turn.thread, after, tuning.notes)?;
    let whole = older.len() < tuning.raw_runs;
    let mut segments = older.iter().rev().take(tuning.raw_runs - 1);
    let mut kept = Vec::new();
    loop {
        let segment = segments.next();
        if segment.is_none() && !whole {
            break;
        }
        let mut reached = BTreeSet::new();
        let mut rendered = if let Some(segment) = segment {
            render(
                snapshot,
                run,
                segment,
                None,
                turn.picture,
                &[],
                &mut reached,
            )?
        } else {
            Vec::new()
        };
        let start = segment.map_or(EventId(0), |segment| segment[0].id);
        let at = notes.partition_point(|note| note.id <= start);
        rendered.extend(notes.drain(at..).map(|note| note_item(&note)));
        let bytes = rendered.iter().map(item_bytes).sum::<usize>();
        if total + bytes > bound {
            break;
        }
        total += bytes;
        sources.append(&mut reached);
        kept.push(rendered);
        if segment.is_none() {
            break;
        }
    }
    let input = summary
        .into_iter()
        .chain(kept.into_iter().rev().flatten())
        .chain(current)
        .collect();
    Ok(Built {
        request: ModelRequest {
            choice: run.choice.clone(),
            instructions,
            input,
            tools,
        },
        sources: sources.into_iter().collect(),
    })
}

fn append_drawings(
    input: &mut [InputItem],
    drawings: &crate::drawing::Digest,
    picture: Option<&PictureRecipient>,
) {
    if let Some(text) = input.iter_mut().find_map(|item| match item {
        InputItem::Message {
            role: Role::User,
            text,
        } => Some(text),
        _ => None,
    }) {
        text.push_str("\nDrawings on screen: ");
        text.push_str(
            picture
                .and_then(|recipient| drawings.line_for(recipient))
                .unwrap_or_else(|| drawings.off_screen()),
        );
    }
}

/// How many items grouping handles between checks of its read's control.
const CHECK_EVERY: usize = 256;

/// Groups ordered items into whole runs, the current one last. Each call is followed by its
/// result within its run, and no item repeats. One pass does it all, checking `snapshot`'s read
/// control every [`CHECK_EVERY`] items and once more before it succeeds, so a cancel or the
/// deadline stops it however long the history is.
pub(super) fn runs(
    snapshot: &Snapshot<'_>,
    items: Vec<Item>,
    current: RunId,
) -> Result<Vec<Vec<Item>>, BuildError> {
    let mut runs: Vec<Vec<Item>> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut open: Option<CallId> = None;
    let mut previous = None;
    for (at, item) in items.into_iter().enumerate() {
        if at % CHECK_EVERY == 0 {
            snapshot.check()?;
        }
        if previous.replace(item.id) == Some(item.id) {
            return Err(BuildError::InvalidCut);
        }
        if runs.last().is_none_or(|run| run[0].run != item.run) {
            if open.is_some() || !seen.insert(item.run) {
                return Err(BuildError::InvalidCut);
            }
            runs.push(Vec::new());
        }
        match &item.body {
            Body::Call { call, .. } if open.is_none() => open = Some(call.clone()),
            Body::History { call, .. } if open.as_ref() == Some(call) => open = None,
            Body::Call { .. } | Body::History { .. } => return Err(BuildError::InvalidCut),
            Body::User(_)
            | Body::Assistant(_)
            | Body::Note(_)
            | Body::Narration { .. }
            | Body::Native { .. }
            | Body::Result { .. }
            | Body::Recall { .. } => {}
        }
        runs.last_mut().expect("a run was opened above").push(item);
    }
    if open.is_some() {
        return Err(BuildError::InvalidCut);
    }
    let Some(last) = runs.last() else {
        return Err(BuildError::NoTurn);
    };
    if last[0].run != current {
        return Err(if seen.contains(&current) {
            BuildError::InvalidCut
        } else {
            BuildError::NoTurn
        });
    }
    if !last.iter().any(|item| matches!(item.body, Body::User(_))) {
        return Err(BuildError::NoTurn);
    }
    snapshot.check()?;
    Ok(runs)
}

/// One run's input items. Its history results are re-read, adding each task they show text
/// from to `sources`; `local_time` is added to the current run's turn.
///
/// A run whose stored rounds all came from this run's route, its kind and tag, and pair up (see
/// [`replayable`]) replays them natively, each round's items then its results, and of its text
/// only what came after its last round, which a `ChatGPT` round's items carry (D13-M1).
/// Local narration follows its matching native draw call's position, even if the call is
/// withheld; unmatched lines stay in the text.
/// Any other run replays as text only, so no call or result travels without its pair.
pub(super) fn render(
    snapshot: &Snapshot<'_>,
    run: &RunSnapshot,
    items: &[Item],
    local_time: Option<&str>,
    picture: Option<&PictureRecipient>,
    key_results: &[(CallId, ToolOutput)],
    sources: &mut BTreeSet<ThreadId>,
) -> Result<Vec<InputItem>, StoreError> {
    // Native items replay only on a kind whose facts say so; any other route gets text.
    let kind = run
        .choice
        .as_ref()
        .map_or(ConnectionKind::ChatGpt, |choice| choice.connection);
    let replay = facts::of(kind).replay;
    let native = replay != Replay::Text && replayable(kind, run.connection, items);
    let key_route = native && replay == Replay::Calls;
    if !key_results.is_empty() && !key_route {
        return Err(StoreError::RoundRecord);
    }
    let mut key = KeyReplay::new(picture, items, key_results)?;
    let (after_rounds, narration) = if native && replay == Replay::Carried {
        carried_reply(items)
    } else {
        (None, BTreeMap::new())
    };
    let mut input: Vec<InputItem> = Vec::with_capacity(items.len());
    let mut assistant = ReplayText {
        native,
        note_at: None,
    };
    let mut withheld = BTreeSet::new();
    for (at, item) in items.iter().enumerate() {
        if key_route
            && let Some(item) = key.render(snapshot, run.origin, &item.body, at, sources)?
        {
            input.push(item);
            continue;
        }
        match &item.body {
            Body::Assistant(_) | Body::Note(_) if after_rounds.is_some_and(|last| at < last) => {}
            Body::Narration { call, .. } if narration.contains_key(call.as_str()) => {}
            Body::User(text) => input.push(InputItem::Message {
                role: Role::User,
                text: match local_time {
                    Some(time) => format!("{text}\n\nLocal time: {time}"),
                    None => text.clone(),
                },
            }),
            Body::Assistant(text) | Body::Narration { text, .. } | Body::Note(text) => {
                assistant.append(&mut input, text, &item.body);
            }
            Body::Call {
                call,
                name,
                arguments,
            } => input.push(InputItem::FunctionCall {
                call: call.clone(),
                name: name.clone(),
                arguments: arguments.clone(),
            }),
            Body::History { call, refs } => {
                let quoted = refs
                    .iter()
                    .map(|reference| quote(snapshot, run.origin, *reference, sources))
                    .collect::<Result<Vec<_>, _>>()?;
                input.push(InputItem::FunctionOutput {
                    call: call.clone(),
                    output: json!({ "quoted_history": quoted }).to_string(),
                });
            }
            Body::Native {
                screen_draw, item, ..
            } if native => {
                let omit = *screen_draw && picture.is_none();
                if !omit {
                    input.push(if *screen_draw {
                        InputItem::ScreenDraw(item.clone())
                    } else {
                        InputItem::Native(item.clone())
                    });
                }
                if (omit || !narration.is_empty())
                    && let Some(call) = called(item)
                {
                    if let Some(text) = narration.get(call.as_str()) {
                        input.push(InputItem::Message {
                            role: Role::Assistant,
                            text: text.clone(),
                        });
                    }
                    if omit {
                        withheld.insert(call);
                    }
                }
            }
            Body::Result { call, output } if native && !withheld.contains(call.as_str()) => {
                input.push(InputItem::FunctionOutput {
                    call: call.clone(),
                    output: output.clone(),
                });
            }
            Body::Recall { call, selection } if native && !withheld.contains(call.as_str()) => {
                input.push(InputItem::FunctionOutput {
                    call: call.clone(),
                    output: snapshot.render_recall(run.origin, selection, sources)?,
                });
            }
            _ => {}
        }
    }
    Ok(input)
}

struct ReplayText {
    native: bool,
    note_at: Option<usize>,
}

impl ReplayText {
    fn append(&mut self, input: &mut Vec<InputItem>, text: &str, row: &Body) {
        let is_note = matches!(row, Body::Note(_));
        let follows_note = self.note_at.is_some_and(|index| index + 1 == input.len());
        if let Some(InputItem::Message {
            role: Role::Assistant,
            text: open,
        }) = input.last_mut()
        {
            if !is_note && !follows_note {
                open.push_str(text);
                return;
            }
            if !self.native {
                let trailing = open
                    .bytes()
                    .rev()
                    .take(2)
                    .take_while(|&b| b == b'\n')
                    .count();
                let leading = text.bytes().take(2).take_while(|&b| b == b'\n').count();
                for _ in (trailing + leading)..2 {
                    open.push('\n');
                }
            }
        }
        self.note_at = is_note.then_some(input.len());
        input.push(InputItem::Message {
            role: Role::Assistant,
            text: text.to_owned(),
        });
    }
}

struct KeyReplay<'a> {
    recipient: Option<&'a PictureRecipient>,
    live_at: usize,
    results: &'a [(CallId, ToolOutput)],
    protected: BTreeMap<String, KeyHistory>,
}

impl<'a> KeyReplay<'a> {
    fn new(
        recipient: Option<&'a PictureRecipient>,
        items: &[Item],
        results: &'a [(CallId, ToolOutput)],
    ) -> Result<Self, StoreError> {
        let live_at = items
            .len()
            .checked_sub(results.len())
            .ok_or(StoreError::RoundRecord)?;
        if !items[live_at..].iter().zip(results).all(|(item, (id, _))| {
            matches!(&item.body, Body::Result { call, .. } | Body::Recall { call, .. } if call == id)
        }) {
            return Err(StoreError::RoundRecord);
        }
        Ok(Self {
            recipient,
            live_at,
            results,
            protected: BTreeMap::new(),
        })
    }

    fn render(
        &mut self,
        snapshot: &Snapshot<'_>,
        origin: Origin,
        body: &Body,
        at: usize,
        sources: &mut BTreeSet<ThreadId>,
    ) -> Result<Option<InputItem>, StoreError> {
        let call = match body {
            Body::Native {
                item,
                connection,
                screen_model,
                ..
            } => {
                if screen_model.is_none() && self.protected.is_empty() {
                    return Ok(None);
                }
                let call = ToolUse::stored(item.bytes()).ok_or(StoreError::RoundRecord)?;
                let Some(model) = screen_model else {
                    self.protected.remove(call.id());
                    return Ok(None);
                };
                let history = if self.recipient.is_some_and(|target| {
                    target.route.kind == ConnectionKind::AnthropicKey
                        && target.route.tag == *connection
                        && target.model == *model
                }) {
                    KeyHistory::Scrubbed
                } else {
                    KeyHistory::Neutral
                };
                self.protected.insert(call.id().to_owned(), history);
                let item = Opaque::new(call.scrubbed(history).json().into_bytes())
                    .map_err(|_| StoreError::RoundRecord)?;
                return Ok(Some(InputItem::Native(item)));
            }
            Body::Result { call, .. } | Body::Recall { call, .. } => call,
            _ => return Ok(None),
        };
        let live = at
            .checked_sub(self.live_at)
            .and_then(|index| self.results.get(index));
        let output = match (self.protected.get(call.as_str()), live) {
            (Some(KeyHistory::Scrubbed), Some((_, ToolOutput::Text(text)))) => text.clone(),
            (Some(KeyHistory::Scrubbed), Some((_, ToolOutput::Recall(selection)))) => {
                snapshot.render_recall(origin, selection, sources)?
            }
            (Some(KeyHistory::Scrubbed), Some((_, output))) => output.stored(),
            (Some(KeyHistory::Scrubbed), None) => crate::dispatch::PICTURE_RESULT.to_owned(),
            (Some(KeyHistory::Neutral), None) => {
                "Tool result not available on this model.".to_owned()
            }
            (_, Some(_)) => return Err(StoreError::RoundRecord),
            (None, None) => return Ok(None),
        };
        Ok(Some(InputItem::FunctionOutput {
            call: call.clone(),
            output,
        }))
    }
}

fn carried_reply(items: &[Item]) -> (Option<usize>, BTreeMap<&str, String>) {
    let last = items.iter().rposition(|item| {
        matches!(
            item.body,
            Body::Native { .. } | Body::Result { .. } | Body::Recall { .. }
        )
    });
    // shortcut: native replay groups each call's lines at its boundary, so it can't preserve
    // same-call text interleaving; add position evidence if a provider interleaves in practice.
    let mut lines = BTreeMap::<_, String>::new();
    for item in items {
        if let Body::Narration { text, call } = &item.body {
            lines.entry(call.as_str()).or_default().push_str(text);
        }
    }
    if !lines.is_empty() {
        let calls: BTreeSet<_> = items
            .iter()
            .filter_map(|item| match &item.body {
                Body::Native { item, .. } => called(item),
                _ => None,
            })
            .collect();
        lines.retain(|call, _| calls.contains(*call));
    }
    (last, lines)
}

/// Whether a run's stored rounds replay natively on `kind` and `tag`: at least one native item,
/// every one from that route, and each result answering a call made before it, once. The key
/// route requires typed calls unique within each group, and a complete group before more text;
/// `ChatGPT` keeps unfinished rounds as before. A foreign or unpaired row makes the whole run text.
fn replayable(kind: ConnectionKind, tag: ConnectionTag, items: &[Item]) -> bool {
    let key_route = facts::of(kind).replay == Replay::Calls;
    let mut calls = BTreeSet::new();
    let mut answered = BTreeSet::new();
    let mut natives = false;
    let mut in_results = false;
    for item in items {
        let fits = match &item.body {
            Body::Native {
                kind: made,
                connection,
                item,
                ..
            } => {
                if *made != Some(kind) || *connection != tag {
                    return false;
                }
                if key_route && in_results {
                    if answered.len() != calls.len() {
                        return false;
                    }
                    calls.clear();
                    answered.clear();
                }
                in_results = false;
                natives = true;
                if key_route {
                    ToolUse::stored(item.bytes())
                        .is_some_and(|call| calls.insert(call.id().to_owned()))
                } else {
                    called(item).is_none_or(|call| calls.insert(call))
                }
            }
            Body::Result { call, .. } | Body::Recall { call, .. } => {
                in_results = true;
                calls.contains(call.as_str()) && answered.insert(call.as_str())
            }
            _ => !key_route || answered.len() == calls.len(),
        };
        if !fits {
            return false;
        }
    }
    natives && (!key_route || answered.len() == calls.len())
}

/// The call a stored item of `kind` makes, if it makes one.
fn called(item: &Opaque) -> Option<String> {
    let item: Value = serde_json::from_slice(item.bytes()).ok()?;
    let call = item["call_id"]
        .as_str()
        .filter(|_| item["type"] == "function_call")?;
    Some(call.to_owned())
}

/// Re-reads one reference as quoted data, only where `origin` may reach. A task that's gone or
/// being deleted renders as removed; a store failure stays a failure.
fn quote(
    snapshot: &Snapshot<'_>,
    origin: Origin,
    reference: HistoryRef,
    sources: &mut BTreeSet<ThreadId>,
) -> Result<Value, StoreError> {
    let task = reference.thread.0;
    if matches!(origin, Origin::Task(own) if own != reference.thread) {
        return Ok(json!({ "task": task, "note": UNAVAILABLE }));
    }
    let Some(source) = snapshot
        .source(reference.thread)?
        .filter(|source| source.live)
    else {
        return Ok(json!({ "task": task, "note": REMOVED }));
    };
    // A local task's text never reaches another route.
    if source.local || origin == Origin::Kumo && source.kind != ThreadKind::Thread {
        return Ok(json!({ "task": task, "note": UNAVAILABLE }));
    }
    // Its title is shown even for an empty range, so it's a source either way.
    sources.insert(reference.thread);
    let excerpt = snapshot.excerpt(
        reference.thread,
        reference.first,
        reference.last,
        snapshot.tuning().reread,
    )?;
    Ok(json!({
        "task": task,
        "title": source.title,
        "events": excerpt.shown.map(|(first, last)| [first.0, last.0]),
        "text": excerpt.text,
        "truncated": excerpt.cut || excerpt.more.is_some(),
        "continue_from": excerpt.more.map(|id| id.0),
    }))
}

/// The instructions for `run`: its names and role, read once when the run started.
pub(super) fn instructions(run: &RunSnapshot) -> String {
    let role = match run.origin {
        Origin::Kumo => KUMO_ROLE,
        Origin::Task(_) => TASK_ROLE,
    };
    let template = INSTRUCTIONS
        .lines()
        .filter(|line| run.user.is_some() || !line.contains("{user}"))
        .collect::<Vec<_>>()
        .join("\n");
    let role = role.lines().collect::<Vec<_>>().join("\n");
    fill(
        &template,
        &[
            ("{product}", DISPLAY_NAME),
            ("{assistant}", run.assistant.as_str()),
            ("{user}", run.user.as_ref().map_or("", |user| user.as_str())),
            ("{role}", role.trim_end()),
        ],
    )
}

fn turn_instructions(run: &RunSnapshot, tools: &[super::ToolSchema]) -> String {
    let mut instructions = instructions(run);
    if !tools.is_empty()
        && run
            .choice
            .as_ref()
            .is_some_and(|choice| facts::of(choice.connection).repair_notes)
    {
        instructions.push_str("\n\n");
        instructions.push_str(REPAIR_NOTES.trim_end());
    }
    instructions
}

/// Replaces each `{key}` in `template` in one pass, so a value is never read as a key.
pub(crate) fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        if let Some((key, value)) = values.iter().find(|(key, _)| tail.starts_with(key)) {
            out.push_str(value);
            rest = &tail[key.len()..];
        } else {
            out.push('{');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}
