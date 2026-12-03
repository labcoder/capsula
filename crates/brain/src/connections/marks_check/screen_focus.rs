//! A paired, synthetic comparison of the screen lines on the Dev `ChatGPT` connection.

use std::io::{self, Write as _};
use std::rc::Rc;
use std::time::Duration;

use kumochi_protocol::Secret;
use kumochi_protocol::constants::{
    CREDENTIAL_SERVICE, DATA_DIR, DEFAULT_ASSISTANT_NAME, DISPLAY_NAME,
};
use kumochi_protocol::geometry::{PhysicalPoint, PhysicalRect};
use kumochi_protocol::message::{ConnectionKind, Effort, ModelChoice, ModelSlug};
use kumochi_scene::Record;
use kumochi_scene::record::HighlightStyle;

use super::picture::{Kind, Thing, jpeg, layout, picture, shrink, text_width};
use super::{DISPLAY, DRAWN, Verdict, account_refusal, check_records, overlap, truths};
use crate::connections::catalog::DEFAULT_SLUG;
use crate::connections::clock::{Clock as _, SystemClock};
use crate::connections::error::VaultError;
use crate::connections::model::budget::Budget;
use crate::connections::model::conn::{ModelClient, Tls};
use crate::connections::model::error::Failure;
use crate::connections::model::sse::{Progress, SseEvent};
use crate::connections::model::{ResponsesBody, stream};
use crate::connections::provenance::{Outcome, dev_names, output_path, usable};
use crate::connections::records::Account;
use crate::connections::vault::Vault;
use crate::context::{Geometry, InputItem, Jpeg, ModelRequest, Origin, Role, Screen, tools};
use crate::dispatch::{MAX_ARGS, validate_draw};
use crate::engines::responses::{Round, body, wipe_images};
use crate::engines::{CallId, Finish, Opaque, ToolName, TurnEvent};
use crate::platform::credential::admitted_store;
use crate::screen::paint_pointer;

const CAP: u32 = 30;
const SIZE: [u32; 2] = [1280, 720];
const ERROR_TEXT: &str = "ACCESS DENIED";
const BUTTON: usize = 0;
const ROW: usize = 5;
const ERROR: usize = 8;
const UNBUILT: u8 = 18;
const STOPPED: u8 = 20;
const REFUSED: u8 = 21;
const NOT_PASSED: u8 = 22;
const ROUND_LIMIT: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Pointed,
    Fact,
    Elsewhere,
    Unrelated,
    Whole,
    Mark,
    App,
}

const CASES: [(Case, &str, &str); 7] = [
    (Case::Pointed, "pointed", "What's this?"),
    (Case::Fact, "narrow-fact", "What does the error say?"),
    (
        Case::Elsewhere,
        "pointer-elsewhere",
        "What does the access error say?",
    ),
    (Case::Unrelated, "unrelated", "What's 12 times 9?"),
    (Case::Whole, "whole-screen", "What's on my screen?"),
    (Case::Mark, "mark", "Box the first item."),
    (Case::App, "app-name", "Which app is this?"),
];

struct Trial {
    case: Case,
    label: &'static str,
    arm: &'static str,
    things: Rc<[Thing]>,
    request: ModelRequest,
    body: ResponsesBody,
}

fn prepare() -> Option<Vec<Trial>> {
    let choice = ModelChoice {
        model: ModelSlug::new(DEFAULT_SLUG).ok()?,
        effort: Effort::Low,
        connection: ConnectionKind::ChatGpt,
    };
    let draw = tools(Origin::Kumo)
        .into_iter()
        .find(|tool| tool.name == "draw")?;
    let mut trials = Vec::with_capacity(CASES.len() * 2);
    for (index, (case, label, question)) in CASES.into_iter().enumerate() {
        let design = u32::try_from(index % 6).ok()?;
        let mut things = layout(design);
        if matches!(case, Case::Fact | Case::Elsewhere) {
            things[ERROR].kind = Kind::Text(28);
            things[ERROR].label = ERROR_TEXT;
            things[ERROR].rect[2..].copy_from_slice(&[text_width(ERROR_TEXT, 28), 28]);
        }
        let mut rgb = shrink(&picture(design, &things), DISPLAY.size, SIZE);
        let ink = if matches!(case, Case::Pointed | Case::Elsewhere) {
            let [x, y, width, height] = things[BUTTON]
                .rect
                .map(|part| i32::try_from(part).expect("in the fixture"));
            let [x, y] = [x + width / 2, y + height / 2];
            Some(paint_pointer(
                &mut rgb,
                SIZE,
                PhysicalRect {
                    origin: DISPLAY.origin,
                    size: DISPLAY.size,
                },
                &[
                    PhysicalPoint([x - 16, y + 12]),
                    PhysicalPoint([x + 16, y + 12]),
                ],
            )?)
        } else {
            None
        };
        let jpeg = Jpeg::new(jpeg(&rgb, SIZE)?)?;
        let mut before = ModelRequest {
            choice: Some(choice.clone()),
            instructions: format!(
                "You are {DEFAULT_ASSISTANT_NAME}, the assistant inside {DISPLAY_NAME}, a desktop app on the user's own computer."
            ),
            input: vec![InputItem::Message {
                role: Role::User,
                text: question.to_owned(),
            }],
            tools: vec![draw.clone()],
        };
        let mut after = before.clone();
        let geometry = Geometry {
            display: DISPLAY,
            picture: SIZE,
        };
        after
            .add_screen(&Screen::Picture(jpeg.clone(), ink, geometry), true)
            .ok()?;
        before.attach(jpeg).ok()?;
        let mut line = |text| {
            before.input.push(InputItem::Message {
                role: Role::Developer,
                text,
            });
        };
        line(super::picture_line(SIZE));
        if let Some(ink) = ink {
            let [x, y] = ink.focus;
            line(format!(
                "While speaking, the user moved the mouse pointer, perhaps to show you something. The pink line on the image follows that movement. It was drawn on the image for you and is not on their screen. It lies inside the rectangle from ({}, {}) to ({}, {}), in image pixels, and its points gather most densely around ({x}, {y}). When they ask what they are pointing at, the thing there is the likeliest answer, not where the line starts or everything it crosses.",
                ink.left, ink.top, ink.right, ink.bottom
            ));
        }
        let things = Rc::from(things);
        for (arm, request) in [("before", before), ("after", after)] {
            trials.push(Trial {
                case,
                label,
                arm,
                things: Rc::clone(&things),
                body: encode(&request)?,
                request,
            });
        }
    }
    Some(trials)
}

fn encode(request: &ModelRequest) -> Option<ResponsesBody> {
    let mut value = body(request).ok()?;
    let built = ResponsesBody::new(&value).ok();
    wipe_images(&mut value);
    built
}

#[derive(Default)]
struct Reply {
    text: String,
    text_open: bool,
    calls: usize,
    draw: bool,
    ready: Option<(CallId, String)>,
    items: Vec<(u32, Opaque)>,
}

impl Reply {
    fn keep(&mut self, events: Vec<TurnEvent>) {
        for event in events {
            match event {
                TurnEvent::TextDelta(text) => {
                    self.text.push_str(&text);
                    self.text_open = true;
                }
                TurnEvent::TextClosed => self.text_open = false,
                TurnEvent::ToolCallStarted { name, .. } => {
                    self.calls += 1;
                    self.draw = name == ToolName::Draw;
                }
                TurnEvent::ToolCallReady { call, args } if self.calls == 1 && self.draw => {
                    self.ready = Some((call, args));
                }
                TurnEvent::OutputItem { index, item } => self.items.push((index, item)),
                _ => {}
            }
        }
    }
}

struct Marks {
    says: String,
    count: usize,
    on_target: bool,
}

fn mark(args: &str, thing: &Thing) -> Option<Marks> {
    if args.len() > MAX_ARGS {
        return None;
    }
    let (records, trailing) = validate_draw(args.as_bytes()).ok()?.records.into_parts();
    let (end, steps) = records.split_last()?;
    if trailing
        || !matches!(end, Record::End(_))
        || steps.iter().any(|r| matches!(r, Record::End(_)))
    {
        return None;
    }
    let mut says = String::new();
    let Verdict::Accepted(marks) =
        check_records(records.into_iter().map(|r| Some(Ok(r))), SIZE, |step| {
            if let Some(say) = &step.say {
                says.push_str(say.as_str());
                says.push('\n');
            }
        })
    else {
        return None;
    };
    let (truth, _) = truths(&[thing], SIZE);
    let on_target = matches!(marks.as_slice(), [(HighlightStyle::Box, rect)] if overlap(*rect, truth[0]) >= 0.5);
    Some(Marks {
        says,
        count: marks.len(),
        on_target,
    })
}

fn mentions(text: &str, term: &str) -> bool {
    text.match_indices(term).any(|(at, _)| {
        let left = &text[..at];
        let right = &text[at + term.len()..];
        let boundary = |ch: char| !ch.is_alphanumeric() && ch != '_';
        let mut before = left.chars().rev();
        let mut after = right.chars();
        let (left, right) = (before.next(), after.next());
        left.is_none_or(boundary)
            && right.is_none_or(boundary)
            && (term != "108"
                || !(matches!(left, Some('.' | '-' | '−'))
                    || left == Some(',') && before.next().is_some_and(|c| c.is_ascii_digit())
                    || matches!(right, Some('.' | ','))
                        && after.next().is_some_and(|c| c.is_ascii_digit())))
    })
}

fn score(trial: &Trial, text: &str, calls: usize, marks: Option<&Marks>) -> (bool, String) {
    let text = text.to_ascii_lowercase();
    let named = |i: usize| mentions(&text, &trial.things[i].label.to_ascii_lowercase());
    let item = match trial.case {
        Case::Pointed => Some(BUTTON),
        Case::Fact | Case::Elsewhere => Some(ERROR),
        Case::Mark => Some(ROW),
        _ => None,
    };
    let others = (0..trial.things.len())
        .filter(|i| Some(*i) != item && named(*i))
        .count();
    let present = !text.trim().is_empty();
    let (target, allowed) = match trial.case {
        Case::Pointed | Case::Fact => (item.is_some_and(named), others == 0),
        Case::Elsewhere => (named(ERROR), !named(BUTTON)),
        Case::Unrelated => (mentions(&text, "108"), others == 0),
        Case::Whole => (others >= 3, true),
        Case::Mark => (marks.is_some_and(|marks| marks.on_target), others == 0),
        Case::App => (present, !text.contains(&DISPLAY_NAME.to_ascii_lowercase())),
    };
    let passed = present && target && allowed && calls == usize::from(trial.case == Case::Mark);
    let result = if passed { "pass" } else { "fail" };
    let marks = marks.map_or(0, |marks| marks.count);
    (
        passed,
        format!("{result} present={present} target={target} other_labels={others} marks={marks}"),
    )
}

enum Halt {
    NotRun,
    Incomplete,
    Stop(u8),
}

struct Session<'a> {
    account: Option<&'a Account>,
    client: ModelClient<Tls>,
    budget: Budget,
    cap: u32,
}

impl Session<'_> {
    async fn request(&self, body: &ResponsesBody) -> Result<Reply, Halt> {
        if self.budget.spent() == self.cap {
            return Err(Halt::NotRun);
        }
        let bearer = usable(self.account, SystemClock.unix_seconds()).map_err(|outcome| {
            Halt::Stop(if self.budget.spent() == 0 {
                outcome.code()
            } else {
                STOPPED
            })
        })?;
        let mut round = Round::default();
        let mut reply = Reply::default();
        let streamed = tokio::time::timeout(
            ROUND_LIMIT,
            stream(
                &self.client,
                body,
                &bearer,
                std::future::ready(Some(())),
                &self.budget,
                |event: &SseEvent| {
                    round.event(event);
                    reply.keep(round.take());
                },
            ),
        )
        .await
        .map_err(|_| Halt::Stop(STOPPED))?;
        match streamed {
            Ok(())
                if !reply.text_open
                    && matches!(
                        round.end(Ok(Progress::Completed)),
                        Some(TurnEvent::Finished(Finish::Completed))
                    ) =>
            {
                Ok(reply)
            }
            Err(Failure::Provider(error)) if account_refusal(error) => Err(Halt::Stop(REFUSED)),
            Err(Failure::Spent) => Err(Halt::NotRun),
            Ok(()) | Err(Failure::Provider(_) | Failure::Incomplete) => Err(Halt::Incomplete),
            Err(_) => Err(Halt::Stop(STOPPED)),
        }
    }

    async fn trial(&self, trial: &Trial) -> Result<(bool, String), Halt> {
        let mut reply = self.request(&trial.body).await?;
        let draw = if trial.case == Case::Mark && reply.calls == 1 {
            reply
                .ready
                .take()
                .and_then(|(call, args)| mark(&args, &trial.things[ROW]).map(|mark| (call, mark)))
        } else {
            None
        };
        let Some((call, marks)) = draw else {
            return Ok(score(trial, &reply.text, reply.calls, None));
        };
        let mut next = trial.request.clone();
        reply.items.sort_by_key(|(index, _)| *index);
        next.input.extend(
            reply
                .items
                .into_iter()
                .map(|(_, item)| InputItem::Native(item)),
        );
        next.input.push(InputItem::FunctionOutput {
            call,
            output: DRAWN.to_owned(),
        });
        let next = encode(&next).ok_or(Halt::Incomplete)?;
        let closing = self.request(&next).await?;
        reply.text.push('\n');
        reply.text.push_str(&marks.says);
        reply.text.push_str(&closing.text);
        Ok(score(
            trial,
            &reply.text,
            reply.calls + closing.calls,
            Some(&marks),
        ))
    }

    async fn run(&self, trials: &[Trial], out: &mut impl io::Write) -> io::Result<u8> {
        let mut stop = None;
        let mut passed = true;
        for trial in trials {
            let start = self.budget.spent();
            let scored = if stop.is_none() {
                self.trial(trial).await
            } else {
                Err(Halt::NotRun)
            };
            let requests = self.budget.spent() - start;
            write!(
                out,
                "case={} arm={} requests={requests} result=",
                trial.label, trial.arm
            )?;
            let result = match scored {
                Ok((ok, metrics)) => {
                    passed &= trial.arm == "before" || ok;
                    metrics
                }
                Err(halt) => {
                    passed = false;
                    match halt {
                        Halt::Stop(code) => {
                            stop = Some(code);
                            "stopped"
                        }
                        Halt::Incomplete => "incomplete",
                        Halt::NotRun => "not-run",
                    }
                    .to_owned()
                }
            };
            writeln!(out, "{result}")?;
        }
        let reserved = self.budget.spent();
        writeln!(out, "summary reserved={reserved} passed={passed}")?;
        Ok(stop.unwrap_or(if passed { 0 } else { NOT_PASSED }))
    }
}

/// Compares the two wordings; a zero allowance builds every first round without opening the vault.
pub fn run(cap: u32) -> u8 {
    let located = std::env::current_exe()
        .ok()
        .and_then(|exe| output_path(&exe))
        .is_some();
    if !dev_names(CREDENTIAL_SERVICE, DATA_DIR) || !located || cap > CAP {
        return Outcome::Preflight.code();
    }
    let Some(trials) = prepare() else {
        return UNBUILT;
    };
    let mut out = io::stdout().lock();
    if writeln!(out, "screen-focus budget={cap} planned={}", trials.len()).is_err() {
        return STOPPED;
    }
    if cap == 0 {
        let dry = trials.iter().try_for_each(|trial| {
            writeln!(
                out,
                "case={} arm={} requests=0 result=dry",
                trial.label, trial.arm
            )
        });
        return match dry.and_then(|()| writeln!(out, "summary reserved=0 result=dry")) {
            Ok(()) => 0,
            Err(_) => STOPPED,
        };
    }
    let vault = match admitted_store()
        .map_err(VaultError::from)
        .and_then(Vault::open)
    {
        Ok(vault) => vault,
        Err(VaultError::Busy) => return Outcome::Busy.code(),
        Err(_) => return Outcome::Vault.code(),
    };
    let Ok(account) = vault.load_account() else {
        return Outcome::Vault.code();
    };
    let (Ok(runtime), Ok(tls)) = (
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build(),
        Tls::build(),
    ) else {
        return Outcome::NoClient.code();
    };
    let session = Session {
        account: account.as_ref().map(Secret::expose),
        client: ModelClient::new(tls),
        budget: Budget::limited(Some(cap)),
        cap,
    };
    let code = runtime
        .block_on(session.run(&trials, &mut out))
        .unwrap_or(STOPPED);
    drop(vault);
    code
}

#[cfg(test)]
mod tests {
    use super::{mentions, prepare};
    use crate::context::{InputItem, Role};

    #[test]
    fn arithmetic_requires_a_standalone_number() {
        assert!(mentions("it is 108.", "108"));
        for wrong in [
            "1080", "2108", "108.5", ".108", "1,108", "-108", "v108", "a_108", "",
        ] {
            assert!(!mentions(wrong, "108"), "{wrong}");
        }
        assert!(!mentions("autosave", "save"));
    }

    #[test]
    fn paired_bodies_change_only_the_screen_lines() {
        let trials = prepare().expect("all first rounds build offline");
        assert_eq!(trials.len(), 14);
        for ([before, after], label) in trials.as_chunks::<2>().0.iter().zip([
            "pointed",
            "narrow-fact",
            "pointer-elsewhere",
            "unrelated",
            "whole-screen",
            "mark",
            "app-name",
        ]) {
            assert_eq!(
                (before.label, before.arm, after.label, after.arm),
                (label, "before", label, "after")
            );
            let (before, after) = (&before.request, &after.request);
            assert_eq!(before.choice, after.choice);
            assert_eq!(before.instructions, after.instructions);
            assert_eq!(before.tools, after.tools);
            assert_eq!(before.input[..2], after.input[..2]);
            assert!(matches!(after.input[1], InputItem::Image(_)));
            assert_eq!(before.input.len(), after.input.len());
            for (before, after) in before.input[2..].iter().zip(&after.input[2..]) {
                assert!(matches!((before, after), (
                    InputItem::Message { role: Role::Developer, text: before },
                    InputItem::Message { role: Role::Developer, text: after },
                ) if before != after));
            }
        }
    }
}
