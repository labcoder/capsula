//! The two lines on the peek, projected from the same task and session as the character.

use std::borrow::Cow;
use std::fmt;

use kumochi_protocol::message::{ErrorKey, PartState};
use kumochi_shell_core::presence::kumo::Mood;
use kumochi_shell_core::strings::{Strings, Text};

use super::{KeysRole, LinkState, Offer, Session, Settings};

thread_local! {
    static WORDS: Strings = Strings::english();
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PeekCopy {
    pub first: String,
    pub state_end: Option<usize>,
    pub second: String,
    pub retry: Option<u64>,
    pub destructive: bool,
}

impl fmt::Debug for PeekCopy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PeekCopy")
            .field("retry", &self.retry)
            .field("destructive", &self.destructive)
            .finish_non_exhaustive()
    }
}

impl Default for PeekCopy {
    fn default() -> Self {
        Key::mood(Mood::Offline).render()
    }
}

impl PeekCopy {
    pub(crate) fn first_parts(&self) -> (&str, &str) {
        self.state_end
            .and_then(|end| self.first.split_at_checked(end))
            .unwrap_or((&self.first, ""))
    }

    pub(crate) fn preset(mood: Mood) -> Self {
        WORDS.with(|words| {
            let task = words.get(Text::PeekExampleTask);
            let model = words.get(Text::PeekExampleModel);
            let glance = if mood == Mood::Offline {
                Glance::default()
            } else {
                Glance {
                    voice: Some(if mood == Mood::Quiet {
                        Text::PeekVoiceOff
                    } else {
                        Text::PeekVoiceConfigured
                    }),
                    model: &model,
                }
            };
            Key::project(
                mood,
                Some(&task),
                Some(ErrorKey::AnthropicCredit),
                glance,
                LinkState::Connected,
                KeysRole::default(),
                Offer::None,
            )
            .render()
        })
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Glance<'a> {
    voice: Option<Text>,
    model: &'a str,
}

impl<'a> Glance<'a> {
    pub(super) fn read(session: Option<&Session>, prefs: &'a Settings) -> Self {
        let Some(generation) = session.filter(|pair| pair.open()).map(Session::generation) else {
            return Self::default();
        };
        let Some(view) = prefs
            .view()
            .filter(|_| prefs.view_generation() == Some(generation))
        else {
            return Self::default();
        };
        let voice = if view.hold_to_talk {
            prefs.speech_input(generation).map(|part| match part {
                PartState::NotInstalled => Text::PeekVoiceNotInstalled,
                PartState::Ready | PartState::Unloaded => Text::PeekVoiceConfigured,
                PartState::Verifying => Text::VoiceVerifying,
                PartState::Downloading { .. } => Text::VoiceDownloading,
                PartState::Loading => Text::VoiceLoading,
                PartState::Failed { .. } | PartState::Unavailable => Text::PeekVoiceUnavailable,
            })
        } else {
            Some(Text::PeekVoiceOff)
        };
        Self {
            voice,
            model: view
                .default_model
                .as_ref()
                .map_or("", |model| model.model.as_str()),
        }
    }

    pub(super) fn voice_off(&self) -> bool {
        self.voice == Some(Text::PeekVoiceOff)
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Key<'a> {
    first: Text,
    second: Option<Text>,
    detail: Cow<'a, str>,
    model: Cow<'a, str>,
    retry: Option<u64>,
    destructive: bool,
}

impl Default for Key<'_> {
    fn default() -> Self {
        Self::mood(Mood::Offline)
    }
}

impl fmt::Debug for Key<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Key")
            .field("first", &self.first)
            .field("second", &self.second)
            .finish_non_exhaustive()
    }
}

impl<'a> Key<'a> {
    fn mood(mood: Mood) -> Self {
        Self {
            first: mood.word(),
            second: None,
            detail: Cow::Borrowed(""),
            model: Cow::Borrowed(""),
            retry: None,
            destructive: mood == Mood::Failed,
        }
    }

    pub(super) fn project(
        mood: Mood,
        notice: Option<&'a str>,
        cause: Option<ErrorKey>,
        glance: Glance<'a>,
        link: LinkState,
        keys: KeysRole,
        offer: Offer,
    ) -> Self {
        let mut key = Self::mood(mood);
        if mood == Mood::Failed {
            key.first = match link {
                LinkState::StoreFull => Text::PeekStoreFull,
                LinkState::Failed => Text::Failed,
                _ => match cause {
                    Some(ErrorKey::SessionEnded | ErrorKey::SignInNeeded) => {
                        Text::PeekChatGptSignedOut
                    }
                    Some(ErrorKey::UsageLimit) => Text::PeekChatGptLimit,
                    Some(ErrorKey::AnthropicKeyRejected) => Text::PeekAnthropicKeyRejected,
                    Some(ErrorKey::AnthropicCredit) => Text::PeekAnthropicCredit,
                    Some(ErrorKey::ClaudeCodeSignedOut) => Text::PeekClaudeSignedOut,
                    Some(ErrorKey::ModelUnavailable) => Text::PeekModelUnavailable,
                    Some(ErrorKey::ConnectionNeeded) => Text::PeekConnectionNeeded,
                    _ => Text::PeekReplyFailed,
                },
            };
            if matches!(
                key.first,
                Text::PeekChatGptSignedOut
                    | Text::PeekAnthropicKeyRejected
                    | Text::PeekAnthropicCredit
                    | Text::PeekClaudeSignedOut
                    | Text::PeekConnectionNeeded
            ) {
                key.second = Some(Text::PeekCheckConnections);
            } else if link.lead().retry
                && let Offer::Shown(id) = offer
            {
                key.second = Some(Text::Retry);
                key.retry = Some(id);
            }
        } else if keys.failed {
            key.first = Text::PeekShortcutFailed;
            key.second = Some(Text::PeekCheckShortcut);
            key.destructive = true;
        } else {
            if matches!(mood, Mood::NeedsYou | Mood::Done) {
                key.detail = Cow::Borrowed(notice.unwrap_or_default());
            }
            if mood == Mood::Working && keys.current.is_some() {
                key.second = Some(Text::PeekTaskRunning);
            } else {
                key.second = glance.voice;
                key.model = Cow::Borrowed(glance.model);
            }
        }
        key
    }

    pub(super) fn changed(self, previous: &mut Key<'static>) -> Option<PeekCopy> {
        if self == *previous {
            return None;
        }
        let copy = self.render();
        *previous = Key {
            detail: Cow::Owned(self.detail.into_owned()),
            model: Cow::Owned(self.model.into_owned()),
            ..self
        };
        Some(copy)
    }

    pub(super) fn status_word(&self) -> Text {
        self.first
    }

    pub(super) fn noteworthy(&self) -> bool {
        self.destructive || matches!(self.first, Text::KumoDone | Text::KumoNeedsYou)
    }

    /// The status alone, without the task it may name: what a screen reader hears unasked.
    pub(super) fn status(&self) -> String {
        WORDS.with(|words| self.status_in(words))
    }

    fn status_in(&self, words: &Strings) -> String {
        if self.first == Text::PeekShortcutFailed {
            words.with_app(self.first)
        } else {
            words.get(self.first)
        }
    }

    fn render(&self) -> PeekCopy {
        WORDS.with(|words| {
            let mut first = self.status_in(words);
            let state_end = if self.detail.is_empty() {
                None
            } else {
                let sentence = words.peek_pair(&first, &self.detail);
                let end = sentence.starts_with(&first).then_some(first.len());
                first = sentence;
                end
            };
            let mut second = self.second.map_or_else(String::new, |word| words.get(word));
            if !self.model.is_empty() {
                let model = words.with_model(Text::PeekDefaultModel, &self.model);
                second = if second.is_empty() {
                    model
                } else {
                    words.peek_pair(&second, &model)
                };
            }
            PeekCopy {
                first,
                state_end,
                second,
                retry: self.retry,
                destructive: self.destructive,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Instant, UNIX_EPOCH};

    use kumochi_protocol::message::{
        ConnectionKind, DockPosition, Effort, GestureId, Incarnation, ModelChoice, ModelSlug,
        Phase, RunId, TaskFact, TaskRun, TaskRunOutcome, TaskState, ThreadId, ThreadKind,
        ThreadRow, VoiceView,
    };

    use super::*;
    use crate::platform::shell::{
        KeyEffect, LinkEvent, LinkHandle, NativeEvent, Next, Owed, Pick, Shell, tests::settings_at,
    };

    fn shell() -> Shell {
        let mut shell = Shell::new(LinkHandle::detached());
        shell.apply(LinkEvent::Connected(Session::detached(1, Incarnation(1))));
        assert_lines(&mut shell, "Ready", "", None, false);
        shell
    }

    fn lines(shell: &mut Shell) -> Option<PeekCopy> {
        let mut rows = shell.owed.drain(..).filter_map(|owed| match owed {
            Owed::Next(Next::PeekCopy(row)) => Some(row),
            _ => None,
        });
        let row = rows.next();
        assert_eq!(rows.next(), None);
        row
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the fixture checks the posted destructive flag"
    )]
    fn assert_lines(
        shell: &mut Shell,
        first: &str,
        second: &str,
        retry: Option<u64>,
        destructive: bool,
    ) {
        let row = lines(shell).expect("changed copy");
        assert_eq!(
            (
                row.first.as_str(),
                row.second.as_str(),
                row.retry,
                row.destructive
            ),
            (first, second, retry, destructive)
        );
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the fixture sets the saved hold-to-talk flag"
    )]
    fn settings(generation: u64, model: &str, hold: bool) -> LinkEvent {
        let mut event = settings_at(generation, DockPosition::Center);
        let LinkEvent::Settings { view, .. } = &mut event else {
            unreachable!()
        };
        view.default_model = Some(ModelChoice {
            model: ModelSlug::new(model).unwrap(),
            effort: Effort::Low,
            connection: ConnectionKind::ChatGpt,
        });
        view.hold_to_talk = hold;
        event
    }

    #[test]
    fn voice_and_default_are_shown_only_for_their_open_pair() {
        let mut shell = shell();
        let voice = |generation, speech_input| LinkEvent::Voice {
            generation,
            view: VoiceView {
                speech_input,
                spoken_replies: PartState::Ready,
            },
        };
        shell.apply(voice(1, PartState::Ready));
        assert_eq!(lines(&mut shell), None);
        shell.apply(settings(1, "first", true));
        assert_lines(
            &mut shell,
            "Ready",
            "Voice configured · Default: first",
            None,
            false,
        );
        shell.apply(LinkEvent::Connected(Session::detached(2, Incarnation(1))));
        assert_lines(&mut shell, "Ready", "", None, false);
        shell.apply(settings(1, "stale", true));
        shell.apply(voice(1, PartState::Ready));
        assert_eq!(lines(&mut shell), None);
        shell.apply(settings(2, "current", true));
        assert_lines(&mut shell, "Ready", "Default: current", None, false);
        shell.apply(voice(2, PartState::NotInstalled));
        assert_lines(
            &mut shell,
            "Ready",
            "Voice not installed · Default: current",
            None,
            false,
        );
        shell.apply(settings(2, "current", false));
        assert_lines(
            &mut shell,
            "Quiet",
            "Voice off · Default: current",
            None,
            false,
        );
        shell.apply(voice(2, PartState::Ready));
        shell.native(NativeEvent::Tick, Instant::now());
        assert_eq!(lines(&mut shell), None);
    }

    fn phase(phase: Phase) -> LinkEvent {
        LinkEvent::RunState {
            generation: 1,
            run: RunId(7),
            thread: ThreadId(2),
            phase,
            error: None,
            origin: None,
        }
    }

    #[test]
    fn a_recognized_hold_does_not_collect_or_interrupt_a_working_task() {
        let mut shell = shell();
        shell.apply(settings_at(1, DockPosition::Center));
        shell.apply(phase(Phase::Thinking));
        assert_lines(&mut shell, "Working", "", None, false);
        let now = Instant::now();
        let key = |effect| NativeEvent::Keys { stamp: 1, effect };
        shell.native(key(KeyEffect::Recognized(GestureId(7))), now);
        assert_lines(&mut shell, "Working", "Task still running", None, false);
        shell.native(key(KeyEffect::Ended(GestureId(8))), now);
        assert_eq!(lines(&mut shell), None);
        shell.native(key(KeyEffect::Ended(GestureId(7))), now);
        assert_lines(&mut shell, "Working", "", None, false);
        shell.native(NativeEvent::KeysLost, now);
        assert_lines(
            &mut shell,
            "Kumochi can’t hear your shortcut.",
            "Check your shortcut settings.",
            None,
            true,
        );
    }

    #[test]
    fn a_hop_labels_its_own_task_until_the_standing_notice_returns() {
        let mut shell = shell();
        let marker = "private-sentinel";
        shell.apply(settings(1, marker, true));
        shell.apply(phase(Phase::Thinking));
        shell.apply(phase(Phase::Done));
        shell.owed.clear();
        let ms = i64::try_from(UNIX_EPOCH.elapsed().unwrap().as_millis()).unwrap();
        let row = |id, title: &str, state| {
            Box::new(ThreadRow {
                id: ThreadId(id),
                title: title.into(),
                updated_ms: ms,
                kind: ThreadKind::Thread,
                choice: None,
                task: Some(TaskFact {
                    latest_run: Some(TaskRun {
                        id: RunId(7),
                        outcome: TaskRunOutcome::Done,
                    }),
                    last_activity_ms: ms,
                    state,
                }),
            })
        };
        shell.apply(LinkEvent::TaskAttention {
            generation: 1,
            completed: Some(row(2, marker, TaskState::Done)),
            task: Some(row(3, "Other task", TaskState::NeedsYou)),
        });
        let diagnostic = format!("{shell:?}");
        assert!(!diagnostic.contains(marker));
        assert!(!diagnostic.contains(&format!("{:?}", marker.as_bytes())));
        assert_lines(
            &mut shell,
            "Done · private-sentinel",
            "Default: private-sentinel",
            None,
            false,
        );
        let end = shell.kumo.then.unwrap().0;
        shell.native(NativeEvent::Tick, end);
        assert_lines(
            &mut shell,
            "Needs you · Other task",
            "Default: private-sentinel",
            None,
            false,
        );
        shell.native(NativeEvent::Tick, end);
        assert_eq!(lines(&mut shell), None);
    }

    #[test]
    fn only_the_confirmed_offer_gets_a_recovery_link_and_it_is_withdrawn_on_pick() {
        let mut shell = shell();
        shell.linked = LinkState::StoreFull;
        shell.offer = Offer::Asked(9);
        let now = Instant::now();
        shell.native(NativeEvent::Offered { id: 8, shown: true }, now);
        assert_lines(&mut shell, "Credential Manager is full.", "", None, true);
        shell.native(NativeEvent::Offered { id: 9, shown: true }, now);
        assert_lines(
            &mut shell,
            "Credential Manager is full.",
            "Retry",
            Some(9),
            true,
        );
        shell.native(NativeEvent::Picked(Pick::Retry(9)), now);
        assert_lines(&mut shell, "Credential Manager is full.", "", None, true);
    }

    #[test]
    fn the_cause_of_the_accepted_chat_failure_is_not_a_retry_grant() {
        let mut shell = shell();
        shell.apply(settings_at(1, DockPosition::Center));
        let fail = |generation, id, key: ErrorKey| LinkEvent::RunState {
            generation,
            run: RunId(id),
            thread: ThreadId(1),
            phase: Phase::Failed,
            error: Some(key.into()),
            origin: None,
        };
        shell.apply(fail(2, 8, ErrorKey::UsageLimit));
        assert_eq!(lines(&mut shell), None);
        shell.apply(fail(1, 7, ErrorKey::AnthropicCredit));
        assert_lines(
            &mut shell,
            "Your Anthropic account is out of credit.",
            "Check your connections.",
            None,
            true,
        );
        shell.apply(fail(1, 6, ErrorKey::SessionEnded));
        assert_eq!(lines(&mut shell), None);
    }

    #[test]
    fn gate_examples_use_both_lines_but_not_the_live_defaults_or_recovery_action() {
        let need = PeekCopy::preset(Mood::NeedsYou);
        assert_eq!(need.first, "Needs you · Example task");
        assert_eq!(need.second, "Voice configured · Default: Example model");
        assert_eq!(PeekCopy::preset(Mood::Failed).retry, None);
        assert_eq!(PeekCopy::default().second, "");
    }
}
