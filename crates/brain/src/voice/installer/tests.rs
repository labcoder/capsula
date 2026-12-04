//! The installer's start-up, install, cancel and loss rules, on literal views and effects.

use kumochi_protocol::message::{ErrorKey, PartState, VoiceView};
use kumochi_protocol::voice::VoicePart::{self, SpeechInput, SpokenReplies};

use super::{Durable, Effect, Installer};
use crate::voice::download::{DownloadError, FetchPhase, Progress};
use crate::voice::{LoadEvent, LoadReport};

fn report(ask: u64, event: LoadEvent) -> LoadReport {
    LoadReport { ask, event }
}

fn view(speech_input: PartState, spoken_replies: PartState) -> VoiceView {
    VoiceView {
        speech_input,
        spoken_replies,
    }
}

fn failed(key: ErrorKey) -> PartState {
    PartState::Failed {
        key,
        installed: true,
    }
}

fn failed_absent(key: ErrorKey) -> PartState {
    PartState::Failed {
        key,
        installed: false,
    }
}

#[test]
fn off_retires_a_loading_input_ask_and_does_not_replay_a_request_on_enable() {
    let mut installer = both_loading();
    assert_eq!(
        installer.set_input_enabled(false),
        [Effect::Unload {
            part: SpeechInput,
            ask: 1
        }]
    );
    assert_eq!(
        installer.load_input_refusal(),
        Some(ErrorKey::HoldToTalkOff)
    );
    assert_eq!(installer.reload_input(), []);
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Loaded)),
        []
    );
    assert_eq!(
        installer.reported(SpeechInput, report(10, LoadEvent::Lost)),
        []
    );
    assert_eq!(installer.view().speech_input, PartState::Loading);
    assert_eq!(
        installer.reported(SpokenReplies, report(2, LoadEvent::Loaded)),
        []
    );
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Discarded)),
        []
    );
    assert_eq!(
        installer.view(),
        view(PartState::Unloaded, PartState::Ready)
    );
    assert_eq!(installer.set_input_enabled(true), []);
    assert_eq!(
        installer.view(),
        view(PartState::Unloaded, PartState::Ready)
    );
    assert_eq!(
        installer.reload_input(),
        [Effect::Load {
            part: SpeechInput,
            ask: 4
        }]
    );
}

#[test]
fn a_fresh_off_install_that_loses_its_worker_during_activation_does_not_reload() {
    for (enabled_at_loss, enabled_at_ack) in [(false, false), (false, true), (true, false)] {
        let mut installer = fresh();
        assert_eq!(installer.set_input_enabled(false), []);
        assert_eq!(installer.install(SpeechInput), [fetch(SpeechInput, 4)]);
        assert_eq!(
            installer.fetched(SpeechInput, 4, Ok(())),
            [Effect::Load {
                part: SpeechInput,
                ask: 4
            }]
        );
        assert_eq!(
            installer.reported(SpeechInput, report(4, LoadEvent::Loaded)),
            [Effect::Activate {
                part: SpeechInput,
                token: 4
            }]
        );
        assert_eq!(installer.set_input_enabled(enabled_at_loss), []);
        assert_eq!(
            installer.reported(SpeechInput, report(4, LoadEvent::Lost)),
            []
        );
        assert_eq!(installer.view().speech_input, PartState::Loading);
        assert_eq!(installer.set_input_enabled(enabled_at_ack), []);
        assert_eq!(installer.activated(SpeechInput, 4, Ok(())), []);
        assert_eq!(installer.view().speech_input, PartState::Unloaded);
    }
}

#[test]
fn stale_load_does_not_start_install_or_retry() {
    let mut absent = fresh();
    assert_eq!(
        absent.load_input_refusal(),
        Some(ErrorKey::VoiceUnavailable)
    );
    assert_eq!(absent.reload_input(), []);
    assert_eq!(absent.view().speech_input, PartState::NotInstalled);
    let (mut broken, startup) = Installer::start(
        [Durable::Installed, Durable::Absent, Durable::Absent],
        [false, true, false].map(Ok),
        [true, true, false],
        &[],
        true,
    );
    assert_eq!(startup, []);
    assert_eq!(
        broken.load_input_refusal(),
        Some(ErrorKey::VoiceUnavailable)
    );
    assert_eq!(broken.reload_input(), []);
    assert_eq!(broken.view().speech_input, failed(ErrorKey::VoiceCorrupt));
    assert_eq!(broken.install(SpeechInput), [fetch(SpeechInput, 4)]);
}

#[test]
fn each_part_is_indexed_by_its_place_in_all() {
    for (place, part) in VoicePart::ALL.into_iter().enumerate() {
        assert_eq!(super::index(part), place, "{part:?}");
    }
}

#[test]
fn an_unsupported_platform_never_restarts_downloads() {
    for part in VoicePart::ALL {
        let mut installer = fresh();
        assert_eq!(installer.install(part), [fetch(part, 4)]);
        assert_eq!(
            installer.fetched(part, 4, Err(DownloadError::UnsupportedPlatform)),
            []
        );
        assert_eq!(
            installer.parts[super::index(part)].state(),
            failed_absent(ErrorKey::UnsupportedPlatform)
        );
        assert_eq!(installer.install(part), []);
    }
}

#[test]
fn model_paths_have_one_actionable_failure_after_fetch_startup_and_load() {
    for part in [SpeechInput, SpokenReplies] {
        let mut installer = fresh();
        assert_eq!(installer.install(part), [fetch(part, 4)]);
        assert_eq!(
            installer.fetched(part, 4, Err(DownloadError::ModelPath)),
            []
        );
        assert_eq!(
            installer.parts[super::index(part)].state(),
            failed_absent(ErrorKey::VoiceModelPath)
        );

        let (installer, effects) = Installer::start(
            [Durable::Installed, Durable::Installed, Durable::Absent],
            [Err(ErrorKey::VoiceModelPath); 3],
            [true, true, false],
            &[],
            true,
        );
        assert_eq!(effects, []);
        assert_eq!(
            installer.parts[super::index(part)].state(),
            failed(ErrorKey::VoiceModelPath)
        );

        let mut installer = both_loading();
        let ask = u64::try_from(super::index(part)).unwrap() + 1;
        assert_eq!(
            installer.reported(part, report(ask, LoadEvent::ModelPath)),
            []
        );
        assert_eq!(
            installer.parts[super::index(part)].state(),
            failed(ErrorKey::VoiceModelPath)
        );
        assert_eq!(installer.reported(part, report(ask, LoadEvent::Loaded)), []);
        assert_eq!(
            installer.parts[super::index(part)].state(),
            failed(ErrorKey::VoiceModelPath)
        );
        assert_eq!(
            installer.remove(part, super::Folder::Present),
            (super::RemoveAnswer::Intent { token: 4 }, vec![])
        );
    }
}

#[test]
fn an_unavailable_owner_keeps_its_phase_and_models_and_cannot_be_revived_or_deleted() {
    use super::{Folder, RemoveAnswer, index};

    for stage in 0..4 {
        let mut installer = both_loading();
        if stage > 0 {
            assert_eq!(
                installer.reported(SpeechInput, report(1, LoadEvent::Loaded)),
                []
            );
        }
        if stage > 1 {
            assert_eq!(
                installer.remove(SpeechInput, Folder::Present),
                (RemoveAnswer::Intent { token: 4 }, vec![])
            );
        }
        if stage > 2 {
            assert_eq!(
                installer.intended(SpeechInput, 4, Ok(())),
                [Effect::Unload {
                    part: SpeechInput,
                    ask: 1
                }]
            );
        }
        let phase = installer.parts[index(SpeechInput)].phase;
        let token = installer.parts[index(SpeechInput)].token;
        assert_eq!(
            installer.reported(SpeechInput, report(100, LoadEvent::Unavailable)),
            []
        );
        assert!(installer.parts[index(SpeechInput)].available);
        assert_eq!(
            installer.reported(SpeechInput, report(1, LoadEvent::Unavailable)),
            []
        );
        assert_eq!(installer.view().speech_input, PartState::Unavailable);
        assert!(!installer.ready(SpeechInput));
        assert_eq!(installer.install(SpeechInput), []);
        assert_eq!(installer.reload_input(), []);
        assert_eq!(installer.cancel(), []);
        for event in [
            LoadEvent::Loaded,
            LoadEvent::Lost,
            LoadEvent::Unloaded,
            LoadEvent::Failed,
            LoadEvent::ModelPath,
        ] {
            assert_eq!(installer.reported(SpeechInput, report(1, event)), []);
            assert_eq!(installer.view().speech_input, PartState::Unavailable);
        }
        assert_eq!(
            installer.remove(SpeechInput, Folder::Present),
            (RemoveAnswer::Refused, vec![])
        );
        let entry = &installer.parts[index(SpeechInput)];
        assert_eq!(entry.models, [1]);
        assert_eq!(entry.phase, phase);
        assert_eq!(entry.token, token);
    }
}

/// Both parts installed, whole and with their handles; each is loading.
fn both_loading() -> Installer {
    let (installer, loads) = Installer::start(
        [Durable::Installed, Durable::Installed, Durable::Absent],
        [true, true, false].map(Ok),
        [true, true, false],
        &[],
        true,
    );
    assert_eq!(
        loads,
        [
            Effect::Load {
                part: SpeechInput,
                ask: 1
            },
            Effect::Load {
                part: SpokenReplies,
                ask: 2
            }
        ]
    );
    installer
}

#[test]
fn an_idle_unloaded_part_removes_without_an_extra_unload_or_reload() {
    use super::{Folder, RemoveAnswer};

    let mut installer = both_loading();
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Loaded)),
        []
    );
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Unloaded)),
        []
    );
    assert_eq!(installer.view().speech_input, PartState::Unloaded);
    assert_eq!(
        installer.remove(SpeechInput, Folder::Present),
        (RemoveAnswer::Intent { token: 4 }, vec![])
    );
    assert_eq!(
        installer.intended(SpeechInput, 4, Ok(())),
        [Effect::Delete {
            part: SpeechInput,
            token: 4
        }]
    );
    assert_eq!(installer.install(SpeechInput), []);
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Loaded)),
        []
    );
    assert_eq!(installer.view().speech_input, PartState::NotInstalled);
}

#[test]
fn key_down_reloads_only_after_the_matching_idle_report_with_a_fresh_ask() {
    let mut installer = both_loading();
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Loaded)),
        []
    );
    assert_eq!(
        installer.reported(SpokenReplies, report(2, LoadEvent::Loaded)),
        []
    );
    assert_eq!(installer.reload_input(), []);
    assert_eq!(
        installer.reported(SpeechInput, report(10, LoadEvent::Unloaded)),
        []
    );
    assert_eq!(installer.reload_input(), []);
    assert_eq!(installer.view(), view(PartState::Ready, PartState::Ready));
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Unloaded)),
        []
    );
    assert_eq!(
        installer.reload_input(),
        [Effect::Load {
            part: SpeechInput,
            ask: 4
        }]
    );
    assert_eq!(installer.parts[0].durable, Durable::Installed);
    assert_eq!(installer.parts[0].models, [4]);
    assert_eq!(installer.view(), view(PartState::Loading, PartState::Ready));
    assert_eq!(installer.reload_input(), []);
    assert_eq!(installer.next_token, 5);
    assert_eq!(
        installer.reported(SpeechInput, report(4, LoadEvent::Loaded)),
        []
    );
    assert_eq!(installer.view(), view(PartState::Ready, PartState::Ready));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one state sequence checks reload suppression through removal and shutdown"
)]
fn ineligible_key_down_never_queues_an_install_or_replays_after_removal() {
    use super::{Folder, RemoveAnswer};

    fn dropped(installer: &mut Installer) {
        let before = installer.view();
        let token = installer.parts[0].token;
        let next = installer.next_token;
        assert_eq!(installer.reload_input(), []);
        assert_eq!(installer.view(), before);
        assert_eq!(installer.parts[0].token, token);
        assert_eq!(installer.next_token, next);
        assert!(!installer.parts[0].install_after);
    }

    for (durable, whole, available, expected) in [
        (Durable::Absent, true, true, PartState::NotInstalled),
        (
            Durable::Installed,
            false,
            true,
            failed(ErrorKey::VoiceCorrupt),
        ),
        (
            Durable::Installed,
            true,
            false,
            failed(ErrorKey::VoiceUnavailable),
        ),
        (Durable::Installed, true, true, PartState::Loading),
    ] {
        let (mut installer, _) = Installer::start(
            [durable, Durable::Absent, Durable::Absent],
            [whole, true, false].map(Ok),
            [available, true, false],
            &[],
            true,
        );
        assert_eq!(installer.view(), view(expected, PartState::NotInstalled));
        dropped(&mut installer);
    }

    let mut cancelling = both_loading();
    assert_eq!(
        cancelling.reported(SpeechInput, report(1, LoadEvent::Loaded)),
        []
    );
    assert_eq!(
        cancelling.reported(SpeechInput, report(1, LoadEvent::Unloaded)),
        []
    );
    assert_eq!(
        cancelling.reload_input(),
        [Effect::Load {
            part: SpeechInput,
            ask: 4
        }]
    );
    assert_eq!(
        cancelling.cancel(),
        [Effect::Unload {
            part: SpeechInput,
            ask: 4
        }]
    );
    dropped(&mut cancelling);

    for committed in [false, true] {
        let mut installer = both_loading();
        assert_eq!(
            installer.reported(SpeechInput, report(1, LoadEvent::Loaded)),
            []
        );
        assert_eq!(
            installer.reported(SpeechInput, report(1, LoadEvent::Unloaded)),
            []
        );
        assert_eq!(
            installer.remove(SpeechInput, Folder::Present),
            (RemoveAnswer::Intent { token: 4 }, vec![])
        );
        assert_eq!(installer.view().speech_input, PartState::Unloaded);
        dropped(&mut installer);
        if committed {
            assert_eq!(
                installer.intended(SpeechInput, 4, Ok(())),
                [Effect::Delete {
                    part: SpeechInput,
                    token: 4
                }]
            );
            dropped(&mut installer);
            assert_eq!(
                installer.deleted(SpeechInput, 4, Folder::Missing),
                [Effect::Clear { part: SpeechInput }]
            );
            dropped(&mut installer);
            assert_eq!(installer.cleared(SpeechInput, Ok(())), []);
            assert_eq!(installer.view().speech_input, PartState::NotInstalled);
            dropped(&mut installer);
        } else {
            assert_eq!(
                installer.intended(SpeechInput, 4, Err(ErrorKey::SettingsRefused)),
                []
            );
            assert_eq!(installer.view().speech_input, PartState::Unloaded);
            assert_eq!(
                installer.reload_input(),
                [Effect::Load {
                    part: SpeechInput,
                    ask: 5
                }]
            );
            assert_eq!(
                installer.reported(SpeechInput, report(5, LoadEvent::Failed)),
                []
            );
            assert_eq!(installer.view().speech_input, failed(ErrorKey::VoiceLoad));
            dropped(&mut installer);
        }
    }

    let mut removing = both_loading();
    assert_eq!(
        removing.remove(SpeechInput, Folder::Present),
        (RemoveAnswer::Intent { token: 4 }, vec![])
    );
    assert_eq!(
        removing.intended(SpeechInput, 4, Ok(())),
        [Effect::Unload {
            part: SpeechInput,
            ask: 1
        }]
    );
    dropped(&mut removing);
    assert_eq!(
        removing.reported(SpeechInput, report(1, LoadEvent::Unloaded)),
        [Effect::Delete {
            part: SpeechInput,
            token: 4
        }]
    );
    assert_eq!(removing.deleted(SpeechInput, 4, Folder::Present), []);
    dropped(&mut removing);
    assert_eq!(
        removing.view().speech_input,
        failed_absent(ErrorKey::VoiceStorage)
    );

    let mut quitting = both_loading();
    assert_eq!(
        quitting.reported(SpeechInput, report(1, LoadEvent::Loaded)),
        []
    );
    assert_eq!(
        quitting.reported(SpeechInput, report(1, LoadEvent::Unloaded)),
        []
    );
    assert_eq!(quitting.quit(), []);
    dropped(&mut quitting);
    assert_eq!(quitting.view().speech_input, PartState::Unloaded);
}

#[test]
fn cancelling_an_explicit_idle_reload_waits_for_release_and_fences_late_success() {
    let mut installer = both_loading();
    assert_eq!(installer.cancel(), []);
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Loaded)),
        []
    );
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Unloaded)),
        []
    );
    assert_eq!(
        installer.reload_input(),
        [Effect::Load {
            part: SpeechInput,
            ask: 4
        }]
    );
    assert_eq!(
        installer.cancel(),
        [Effect::Unload {
            part: SpeechInput,
            ask: 4
        }]
    );
    assert_eq!(installer.parts[0].durable, Durable::Installed);
    assert_eq!(installer.parts[0].models, [4]);
    assert_eq!(installer.view().speech_input, PartState::Loading);
    assert_eq!(installer.cancel(), []);
    assert_eq!(
        installer.reported(SpeechInput, report(4, LoadEvent::Loaded)),
        []
    );
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Unloaded)),
        []
    );
    assert_eq!(installer.parts[0].models, [4]);
    assert!(!installer.ready(SpeechInput));
    assert_eq!(installer.view().speech_input, PartState::Loading);
    assert_eq!(installer.install(SpeechInput), []);
    assert_eq!(
        installer.reported(SpeechInput, report(4, LoadEvent::Unloaded)),
        []
    );
    assert_eq!(installer.parts[0].models, Vec::<u64>::new());
    assert_eq!(installer.parts[0].durable, Durable::Installed);
    assert_eq!(installer.view().speech_input, PartState::Unloaded);
    assert_eq!(
        installer.reload_input(),
        [Effect::Load {
            part: SpeechInput,
            ask: 5
        }]
    );
    assert_eq!(
        installer.reported(SpeechInput, report(4, LoadEvent::Loaded)),
        []
    );
    assert_eq!(installer.view().speech_input, PartState::Loading);
    assert_eq!(installer.parts[0].models, [5]);
    assert_eq!(
        installer.reported(SpeechInput, report(5, LoadEvent::Loaded)),
        []
    );
    assert_eq!(installer.view().speech_input, PartState::Ready);
}

#[test]
fn idle_release_during_a_refused_remove_is_replayed_before_a_later_reload() {
    use super::{Folder, RemoveAnswer};

    let mut installer = both_loading();
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Loaded)),
        []
    );
    assert_eq!(
        installer.remove(SpeechInput, Folder::Present),
        (RemoveAnswer::Intent { token: 4 }, vec![])
    );
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Unloaded)),
        []
    );
    assert_eq!(installer.view().speech_input, PartState::Ready);
    assert_eq!(
        installer.intended(SpeechInput, 4, Err(ErrorKey::SettingsRefused)),
        []
    );
    assert_eq!(installer.view().speech_input, PartState::Unloaded);
    assert_eq!(
        installer.reload_input(),
        [Effect::Load {
            part: SpeechInput,
            ask: 5
        }]
    );
    assert_eq!(installer.install(SpeechInput), []);
    assert_eq!(
        installer.reported(SpeechInput, report(5, LoadEvent::Failed)),
        []
    );
    assert_eq!(installer.view().speech_input, failed(ErrorKey::VoiceLoad));
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Loaded)),
        []
    );
    assert_eq!(installer.view().speech_input, failed(ErrorKey::VoiceLoad));
}

#[test]
fn quit_does_not_reload_a_dormant_installed_model() {
    let mut installer = both_loading();
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Loaded)),
        []
    );
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Unloaded)),
        []
    );
    assert_eq!(installer.quit(), []);
    assert_eq!(installer.install(SpeechInput), []);
    assert_eq!(installer.view().speech_input, PartState::Unloaded);
}

#[test]
fn start_up_loads_each_whole_installed_part_and_nothing_else() {
    let (installer, loads) = Installer::start(
        [Durable::Installed, Durable::Absent, Durable::Absent],
        [true, false, false].map(Ok),
        [true, true, false],
        &[],
        true,
    );
    assert_eq!(
        loads,
        [Effect::Load {
            part: SpeechInput,
            ask: 1
        }]
    );
    assert_eq!(
        installer.view(),
        view(PartState::Loading, PartState::NotInstalled)
    );
    assert!(!installer.ready(SpeechInput));
}

#[test]
fn a_part_with_a_short_file_is_corrupt_and_never_loads() {
    let (mut installer, loads) = Installer::start(
        [Durable::Installed, Durable::Installed, Durable::Absent],
        [false, true, false].map(Ok),
        [true, true, false],
        &[],
        true,
    );
    assert_eq!(
        loads,
        [Effect::Load {
            part: SpokenReplies,
            ask: 2
        }]
    );
    assert_eq!(
        installer.view(),
        view(failed(ErrorKey::VoiceCorrupt), PartState::Loading)
    );
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Loaded)),
        []
    );
    assert_eq!(
        installer.view().speech_input,
        failed(ErrorKey::VoiceCorrupt)
    );
}

#[test]
fn a_handle_that_didnt_start_cannot_be_retried_in_the_same_session() {
    let (mut installer, loads) = Installer::start(
        [Durable::Installed, Durable::Absent, Durable::Absent],
        [true, true, false].map(Ok),
        [false, false, false],
        &[],
        true,
    );
    assert_eq!(loads, []);
    let fixed = view(
        failed(ErrorKey::VoiceUnavailable),
        failed_absent(ErrorKey::VoiceUnavailable),
    );
    assert_eq!(installer.view(), fixed);
    for part in [SpeechInput, SpokenReplies] {
        assert_eq!(installer.install(part), []);
        for ask in 1..=2 {
            assert_eq!(installer.reported(part, report(ask, LoadEvent::Loaded)), []);
        }
    }
    assert_eq!(installer.view(), fixed, "never Loading or Ready");
}

#[test]
fn removal_cleanup_does_not_make_an_absent_owner_retryable() {
    for result in [Ok(()), Err(ErrorKey::VoiceStorage)] {
        let (mut installer, _) = Installer::start(
            [Durable::Absent, Durable::Removing, Durable::Absent],
            [true; 3].map(Ok),
            [true, false, false],
            &[],
            true,
        );
        let unavailable = failed_absent(ErrorKey::VoiceUnavailable);
        assert_eq!(installer.view().spoken_replies, unavailable);
        assert_eq!(installer.cleared(SpokenReplies, result), []);
        assert_eq!(installer.view().spoken_replies, unavailable);
        assert_eq!(installer.install(SpokenReplies), []);
    }
}

#[test]
fn a_loaded_part_is_ready_and_the_other_part_waits_for_its_own_report() {
    let mut installer = both_loading();
    assert_eq!(
        installer.reported(SpokenReplies, report(2, LoadEvent::Loaded)),
        []
    );
    assert!(installer.ready(SpokenReplies));
    assert!(!installer.ready(SpeechInput));
    assert_eq!(installer.view(), view(PartState::Loading, PartState::Ready));
}

#[test]
fn a_failed_load_is_a_load_failure_of_an_installed_part() {
    for event in [LoadEvent::Failed, LoadEvent::Discarded, LoadEvent::Unloaded] {
        let mut installer = both_loading();
        assert_eq!(installer.reported(SpeechInput, report(1, event)), []);
        assert_eq!(
            installer.view(),
            view(failed(ErrorKey::VoiceLoad), PartState::Loading),
            "{event:?}"
        );
    }
}

#[test]
fn a_loss_reloads_once_and_a_second_loss_is_a_load_failure() {
    for ready in [false, true] {
        let mut installer = both_loading();
        if ready {
            installer.reported(SpeechInput, report(1, LoadEvent::Loaded));
        }
        assert_eq!(
            installer.reported(SpeechInput, report(1, LoadEvent::Lost)),
            [Effect::Load {
                part: SpeechInput,
                ask: 4
            }]
        );
        assert_eq!(installer.view().speech_input, PartState::Loading);
        installer.reported(SpeechInput, report(4, LoadEvent::Loaded));
        for event in [LoadEvent::Lost, LoadEvent::Loaded, LoadEvent::Failed] {
            assert_eq!(installer.reported(SpeechInput, report(1, event)), []);
            assert_eq!(installer.view().speech_input, PartState::Ready);
            assert!(installer.ready(SpeechInput));
        }
        assert_eq!(
            installer.reported(SpeechInput, report(4, LoadEvent::Lost)),
            []
        );
        assert_eq!(
            installer.view(),
            view(failed(ErrorKey::VoiceLoad), PartState::Loading)
        );
    }
}

#[test]
fn a_loss_while_loading_reloads_too_and_each_part_has_its_own_allowance() {
    let mut installer = both_loading();
    assert_eq!(
        installer.reported(SpeechInput, report(1, LoadEvent::Lost)),
        [Effect::Load {
            part: SpeechInput,
            ask: 4
        }]
    );
    assert_eq!(
        installer.reported(SpokenReplies, report(2, LoadEvent::Lost)),
        [Effect::Load {
            part: SpokenReplies,
            ask: 5
        }]
    );
    assert_eq!(
        installer.view(),
        view(PartState::Loading, PartState::Loading)
    );
}

#[test]
fn a_held_install_downloads_nothing_until_the_erase_lets_go() {
    let mut installer = fresh();
    assert_eq!(installer.hold_fetches(), []);
    assert_eq!(installer.install(SpeechInput), [], "queued, not fetched");
    assert!(!installer.fetching());
    assert_eq!(installer.release_fetches(), [fetch(SpeechInput, 4)]);
    assert!(installer.fetching());
}

/// Neither part installed, both handles started; the next token is 3.
fn fresh() -> Installer {
    let (installer, effects) = Installer::start(
        [Durable::Absent; 3],
        [true; 3].map(Ok),
        [true; 3],
        &[],
        true,
    );
    assert_eq!(effects, []);
    installer
}

fn fetch(part: VoicePart, token: u64) -> Effect {
    Effect::Fetch { part, token }
}

fn load(part: VoicePart, ask: u64) -> Effect {
    Effect::Load { part, ask }
}

#[test]
fn a_fresh_install_verifies_downloads_loads_and_is_ready_only_once_written() {
    for (part, downloading) in [(SpeechInput, true), (SpokenReplies, false)] {
        let mut installer = fresh();
        let expected_view = |state| match part {
            SpeechInput => view(state, PartState::NotInstalled),
            _ => view(PartState::NotInstalled, state),
        };
        assert_eq!(installer.install(part), [fetch(part, 4)]);
        assert_eq!(installer.view(), expected_view(PartState::Verifying));
        let (phase, done, expected) = if downloading {
            (
                FetchPhase::Downloading,
                3,
                PartState::Downloading { done: 3, total: 9 },
            )
        } else {
            (FetchPhase::Verifying, 9, PartState::Verifying)
        };
        installer.progress(
            part,
            4,
            Progress {
                phase,
                done,
                total: 9,
            },
        );
        assert_eq!(installer.view(), expected_view(expected));
        assert_eq!(installer.fetched(part, 4, Ok(())), [load(part, 4)]);
        assert_eq!(installer.view(), expected_view(PartState::Loading));
        assert_eq!(
            installer.reported(part, report(4, LoadEvent::Loaded)),
            [Effect::Activate { part, token: 4 }]
        );
        assert_eq!(installer.cancel(), []);
        assert_eq!(
            installer.view(),
            expected_view(PartState::Loading),
            "not before the write"
        );
        assert!(!installer.ready(part));
        assert_eq!(installer.activated(part, 4, Ok(())), []);
        assert_eq!(installer.view(), expected_view(PartState::Ready));
        assert!(installer.ready(part));
    }
}

#[test]
fn a_failed_fetch_shows_its_key_and_loads_nothing() {
    for (error, key) in [
        (DownloadError::NoSpace { needed: 1 }, ErrorKey::VoiceNoSpace),
        (DownloadError::Refused, ErrorKey::VoiceDownload),
        (DownloadError::Timeout, ErrorKey::VoiceDownload),
        (DownloadError::Transport, ErrorKey::VoiceDownload),
        (DownloadError::Cancelled, ErrorKey::VoiceDownload),
        (DownloadError::Size, ErrorKey::VoiceCorrupt),
        (DownloadError::Hash, ErrorKey::VoiceCorrupt),
        (DownloadError::Io, ErrorKey::VoiceStorage),
    ] {
        let mut installer = fresh();
        installer.install(SpeechInput);
        assert_eq!(
            installer.fetched(SpeechInput, 4, Err(error)),
            [],
            "{error:?}"
        );
        assert_eq!(
            installer.view().speech_input,
            failed_absent(key),
            "{error:?}"
        );
    }
}

#[test]
fn a_fresh_install_that_fails_to_load_is_not_installed_and_writes_nothing() {
    let mut installer = fresh();
    installer.install(SpeechInput);
    installer.fetched(SpeechInput, 4, Ok(()));
    assert_eq!(
        installer.reported(SpeechInput, report(4, LoadEvent::Failed)),
        []
    );
    assert_eq!(
        installer.view().speech_input,
        failed_absent(ErrorKey::VoiceLoad)
    );
}

#[test]
fn a_refused_activate_unloads_and_fails_uninstalled() {
    let mut installer = fresh();
    installer.install(SpokenReplies);
    installer.fetched(SpokenReplies, 4, Ok(()));
    installer.reported(SpokenReplies, report(4, LoadEvent::Loaded));
    assert_eq!(
        installer.activated(SpokenReplies, 4, Err(ErrorKey::SettingsRefused)),
        [Effect::Unload {
            part: SpokenReplies,
            ask: 4
        }]
    );
    assert_eq!(
        installer.view().spoken_replies,
        failed_absent(ErrorKey::SettingsRefused)
    );
    assert!(!installer.ready(SpokenReplies));
}

#[test]
fn a_loss_during_a_refused_activate_fails_and_writes_nothing_more() {
    let mut installer = fresh();
    installer.install(SpokenReplies);
    installer.fetched(SpokenReplies, 4, Ok(()));
    installer.reported(SpokenReplies, report(4, LoadEvent::Loaded));
    assert_eq!(
        installer.reported(SpokenReplies, report(4, LoadEvent::Lost)),
        []
    );
    assert_eq!(
        installer.activated(SpokenReplies, 4, Err(ErrorKey::SettingsRefused)),
        [Effect::Unload {
            part: SpokenReplies,
            ask: 4
        }]
    );
    assert_eq!(
        installer.reported(SpokenReplies, report(5, LoadEvent::Loaded)),
        []
    );
    assert_eq!(
        installer.view().spoken_replies,
        failed_absent(ErrorKey::SettingsRefused)
    );
    assert!(!installer.ready(SpokenReplies));
}

#[test]
fn a_loss_during_the_activate_reloads_once_it_commits() {
    let mut installer = fresh();
    installer.install(SpokenReplies);
    installer.fetched(SpokenReplies, 4, Ok(()));
    installer.reported(SpokenReplies, report(4, LoadEvent::Loaded));
    installer.reported(SpokenReplies, report(4, LoadEvent::Lost));
    assert_eq!(
        installer.activated(SpokenReplies, 4, Ok(())),
        [load(SpokenReplies, 5)]
    );
    assert_eq!(
        installer.reported(SpokenReplies, report(5, LoadEvent::Loaded)),
        []
    );
    assert!(installer.ready(SpokenReplies));
}

#[test]
fn a_loss_during_the_activate_does_not_reload_after_quit() {
    let mut installer = fresh();
    installer.install(SpokenReplies);
    installer.fetched(SpokenReplies, 4, Ok(()));
    installer.reported(SpokenReplies, report(4, LoadEvent::Loaded));
    installer.reported(SpokenReplies, report(4, LoadEvent::Lost));
    assert_eq!(installer.quit(), []);
    assert_eq!(installer.activated(SpokenReplies, 4, Ok(())), []);
    assert_eq!(installer.view().spoken_replies, failed(ErrorKey::VoiceLoad));
    assert!(!installer.ready(SpokenReplies));
}

#[test]
fn a_second_install_waits_for_the_first_fetch() {
    let mut installer = fresh();
    assert_eq!(installer.install(SpeechInput), [fetch(SpeechInput, 4)]);
    assert_eq!(installer.install(SpokenReplies), []);
    assert_eq!(
        installer.view(),
        view(PartState::Verifying, PartState::Verifying)
    );
    assert_eq!(
        installer.fetched(SpeechInput, 4, Ok(())),
        [load(SpeechInput, 4), fetch(SpokenReplies, 5)]
    );
    assert_eq!(
        installer.fetched(SpeechInput, 4, Ok(())),
        [],
        "a repeated completion is stale"
    );
}

#[test]
fn a_cancelled_fetch_ends_before_the_next_one_starts() {
    let mut installer = fresh();
    installer.install(SpeechInput);
    assert_eq!(installer.cancel(), [Effect::CancelFetch]);
    assert_eq!(installer.view().speech_input, PartState::NotInstalled);
    assert_eq!(
        installer.install(SpeechInput),
        [],
        "the cancelled fetch still holds the part's files"
    );
    assert_eq!(installer.view().speech_input, PartState::Verifying);
    assert_eq!(
        installer.fetched(SpeechInput, 4, Err(DownloadError::Cancelled)),
        [fetch(SpeechInput, 6)]
    );
}

#[test]
fn a_cancelled_load_goes_back_and_its_late_success_is_dropped() {
    let mut installer = fresh();
    installer.install(SpeechInput);
    installer.fetched(SpeechInput, 4, Ok(()));
    assert_eq!(
        installer.cancel(),
        [Effect::Unload {
            part: SpeechInput,
            ask: 4
        }]
    );
    assert_eq!(installer.view().speech_input, PartState::NotInstalled);
    assert_eq!(installer.install(SpeechInput), [fetch(SpeechInput, 6)]);
    assert_eq!(
        installer.reported(SpeechInput, report(4, LoadEvent::Loaded)),
        [],
        "a stale success sends nothing, not even an unload"
    );
    assert_eq!(installer.view().speech_input, PartState::Verifying);
    installer.fetched(SpeechInput, 6, Ok(()));
    installer.reported(SpeechInput, report(6, LoadEvent::Loaded));
    installer.activated(SpeechInput, 6, Ok(()));
    assert!(installer.ready(SpeechInput));
}

#[test]
fn a_gpu_reinstall_waits_for_the_cancelled_workers_exit() {
    let gpu = VoicePart::SpokenRepliesGpu;
    let (mut installer, startup) = Installer::start(
        [Durable::Absent; VoicePart::COUNT],
        [Ok(false); VoicePart::COUNT],
        [true; VoicePart::COUNT],
        &[],
        true,
    );
    assert_eq!(startup, []);
    assert_eq!(installer.install(gpu), [fetch(gpu, 4)]);
    assert_eq!(
        installer.fetched(gpu, 4, Ok(())),
        [Effect::Load { part: gpu, ask: 4 }]
    );
    assert_eq!(installer.cancel(), [Effect::Unload { part: gpu, ask: 4 }]);
    assert_eq!(installer.install(gpu), []);
    assert_eq!(installer.reported(gpu, report(4, LoadEvent::Loaded)), []);
    assert_eq!(
        installer.reported(gpu, report(4, LoadEvent::Unloaded)),
        [fetch(gpu, 6)]
    );
}

#[test]
fn cancel_sends_every_install_back_to_where_it_was() {
    let mut installer = fresh();
    installer.install(SpeechInput);
    installer.fetched(SpeechInput, 4, Err(DownloadError::Timeout));
    assert_eq!(installer.install(SpeechInput), [fetch(SpeechInput, 5)]);
    assert_eq!(installer.install(SpokenReplies), []);
    assert_eq!(installer.cancel(), [Effect::CancelFetch]);
    assert_eq!(
        installer.view(),
        view(
            failed_absent(ErrorKey::VoiceDownload),
            PartState::NotInstalled
        )
    );
    assert_eq!(
        installer.fetched(SpeechInput, 5, Err(DownloadError::Cancelled)),
        [],
        "nothing is left queued"
    );
}

#[test]
fn a_fresh_install_lost_twice_is_not_installed_and_a_retry_gets_a_new_reload() {
    let mut installer = fresh();
    installer.install(SpeechInput);
    installer.fetched(SpeechInput, 4, Ok(()));
    assert_eq!(
        installer.reported(SpeechInput, report(4, LoadEvent::Lost)),
        [load(SpeechInput, 5)]
    );
    assert_eq!(
        installer.reported(SpeechInput, report(5, LoadEvent::Lost)),
        []
    );
    assert_eq!(
        installer.view().speech_input,
        failed_absent(ErrorKey::VoiceLoad)
    );
    assert_eq!(installer.install(SpeechInput), [fetch(SpeechInput, 7)]);
    installer.fetched(SpeechInput, 7, Ok(()));
    assert_eq!(
        installer.reported(SpeechInput, report(7, LoadEvent::Lost)),
        [load(SpeechInput, 8)]
    );
}

#[test]
fn a_retry_of_an_installed_part_is_ready_without_a_write() {
    let (mut installer, effects) = Installer::start(
        [Durable::Installed, Durable::Absent, Durable::Absent],
        [false, true, false].map(Ok),
        [true, true, false],
        &[],
        true,
    );
    assert_eq!(effects, []);
    assert_eq!(installer.install(SpeechInput), [fetch(SpeechInput, 4)]);
    installer.fetched(SpeechInput, 4, Ok(()));
    assert_eq!(
        installer.reported(SpeechInput, report(4, LoadEvent::Loaded)),
        []
    );
    assert!(installer.ready(SpeechInput));
}

#[test]
fn a_removal_whose_last_write_fails_stays_removing_and_installs_nothing() {
    let (mut installer, effects) = Installer::start(
        [Durable::Removing, Durable::Absent, Durable::Absent],
        [true, true, false].map(Ok),
        [true, true, false],
        &[],
        true,
    );
    assert_eq!(effects, []);
    assert_eq!(installer.view().speech_input, PartState::NotInstalled);
    assert_eq!(
        installer.cleared(SpeechInput, Err(ErrorKey::SettingsRefused)),
        []
    );
    assert_eq!(
        installer.view().speech_input,
        failed_absent(ErrorKey::VoiceStorage)
    );
    assert_eq!(
        installer.install(SpeechInput),
        [Effect::Delete {
            part: SpeechInput,
            token: 4
        }],
        "the cleanup is retried before anything fetches"
    );
    assert_eq!(installer.view().speech_input, PartState::NotInstalled);
}

#[test]
fn an_install_during_a_removals_last_write_starts_once_it_commits() {
    let (mut installer, _) = Installer::start(
        [Durable::Removing, Durable::Absent, Durable::Absent],
        [true, true, false].map(Ok),
        [true, true, false],
        &[],
        true,
    );
    assert_eq!(installer.install(SpeechInput), []);
    assert_eq!(installer.view().speech_input, PartState::NotInstalled);
    assert_eq!(
        installer.cleared(SpeechInput, Ok(())),
        [fetch(SpeechInput, 4)]
    );
    assert_eq!(installer.view().speech_input, PartState::Verifying);
}

/// L2: both parts waiting behind a cancelled fetch start in the order they were asked for, not in
/// part order.
#[test]
fn installs_waiting_behind_a_cancelled_fetch_start_in_request_order() {
    let mut installer = fresh();
    assert_eq!(installer.install(SpeechInput), [fetch(SpeechInput, 4)]);
    assert_eq!(installer.cancel(), [Effect::CancelFetch]);
    assert_eq!(installer.install(SpokenReplies), []);
    assert_eq!(installer.install(SpeechInput), []);
    assert_eq!(
        installer.view(),
        view(PartState::Verifying, PartState::Verifying)
    );
    assert_eq!(
        installer.fetched(SpeechInput, 4, Err(DownloadError::Cancelled)),
        [fetch(SpokenReplies, 6)]
    );
    assert_eq!(
        installer.fetched(SpokenReplies, 6, Ok(())),
        [load(SpokenReplies, 6), fetch(SpeechInput, 7)]
    );
}
