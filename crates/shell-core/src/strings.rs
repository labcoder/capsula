//! User-facing text, from `locales/en/`. English only for now.

use fluent_bundle::{FluentArgs, FluentBundle, FluentResource};
use kumochi_protocol::message::{
    ConnectionKind, DockPosition, ErrorArg, ErrorKey, HeldScreen, ScreenClass, ScreenHolds,
    UserError,
};
use unic_langid::LanguageIdentifier;

const ENGLISH: &str = include_str!("../../../locales/en/shell.ftl");
mod claude;
mod issues;

/// Declares [`Text`] from one table. Each line names a string and its ID in
/// `locales/en/shell.ftl`. The enum, the ID lookup and the test's list of every string all come
/// from it, so a new string is one line here and one message in the catalog.
macro_rules! texts {
    ($($key:ident => $id:literal),* $(,)?) => {
        /// Every string the shell shows. A unit test checks each one is in the catalog.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Text {
            $($key),*
        }

        impl Text {
            #[cfg(test)]
            const ALL: [Self; [$($id),*].len()] = [$(Self::$key),*];

            const fn id(self) -> &'static str {
                match self {
                    $(Self::$key => $id),*
                }
            }
        }
    };
}

texts! {
    // Shell
    Connecting => "status-connecting",
    Connected => "status-connected",
    Reconnecting => "status-reconnecting",
    Failed => "status-failed",
    OutputUnavailable => "status-output-unavailable",
    StoreFull => "status-store-full",
    Retry => "action-retry",
    Stop => "action-stop",
    Quit => "action-quit",
    OpenApp => "action-open-app",
    Chat => "action-chat",

    // Dock
    DockPosition => "dock-position",
    DockTooltip => "dock-tooltip",
    TopLeft => "position-top-left",
    TopCenter => "position-top-center",
    TopRight => "position-top-right",
    MiddleLeft => "position-middle-left",
    Center => "position-center",
    MiddleRight => "position-middle-right",
    BottomLeft => "position-bottom-left",
    BottomCenter => "position-bottom-center",
    BottomRight => "position-bottom-right",
    DockError => "dock-error",
    DockBrainError => "dock-brain-error",
    KumoReady => "kumo-ready",
    KumoListening => "kumo-listening",
    KumoSpeaking => "kumo-speaking",
    KumoThinking => "kumo-thinking",
    KumoWorking => "kumo-working",
    KumoDone => "kumo-done",
    KumoNeedsYou => "kumo-needs-you",
    KumoFailed => "kumo-failed",
    KumoOffline => "kumo-offline",
    KumoQuiet => "kumo-quiet",
    PeekVoiceOff => "peek-voice-off",
    PeekVoiceConfigured => "peek-voice-configured",
    PeekVoiceNotInstalled => "peek-voice-not-installed",
    PeekVoiceUnavailable => "peek-voice-unavailable",
    PeekDefaultModel => "peek-default-model",
    PeekShortcutFailed => "peek-shortcut-failed",
    PeekCheckShortcut => "peek-check-shortcut",
    PeekCheckConnections => "peek-check-connections",
    PeekKeyboardOpen => "peek-keyboard-open",
    PeekKeyboardRetry => "peek-keyboard-retry",
    PeekStoreFull => "peek-store-full",
    PeekReplyFailed => "peek-reply-failed",
    PeekChatGptSignedOut => "peek-chatgpt-signed-out",
    PeekChatGptLimit => "peek-chatgpt-limit",
    PeekAnthropicKeyRejected => "peek-anthropic-key-rejected",
    PeekAnthropicCredit => "error-anthropic-credit",
    PeekClaudeSignedOut => "peek-claude-signed-out",
    PeekModelUnavailable => "peek-model-unavailable",
    PeekConnectionNeeded => "peek-connection-needed",
    PeekTaskRunning => "peek-task-running",
    PeekExampleTask => "peek-example-task",
    PeekExampleModel => "peek-example-model",
    PerchOn => "carry-perch-on",
    PerchUntitled => "carry-perch-untitled",

    // Turns
    RecoverySignIn => "recovery-sign-in",
    DismissNotice => "dismiss-notice",
    ChatLiveCut => "chat-live-cut",
    ChatEmpty => "chat-empty",
    ChatFixtureEngine => "chat-fixture-engine",
    ChatLoading => "chat-loading",
    ChatHistoryFailed => "chat-history-failed",
    TurnBusy => "turn-busy",
    AnotherTaskWorking => "another-task-working",
    TurnOffline => "turn-offline",
    TurnTooLong => "turn-too-long",

    // Tasks
    Threads => "threads-title",
    OpenThreads => "action-threads",
    NewThread => "action-new-thread",
    SearchThreads => "threads-search",
    EmptyThreads => "threads-empty",
    EmptyThreadSearch => "threads-search-empty",
    ThreadGone => "thread-gone",
    SelectThread => "thread-select",
    ThreadCut => "thread-cut",
    OlderMessages => "thread-older",
    CloseThreads => "threads-close",
    ThreadUser => "thread-user",
    ThreadAssistant => "thread-assistant",
    ThreadNoVisual => "thread-no-visual",
    ThreadDrawingShown => "thread-drawing-shown",
    ThreadsOffline => "threads-offline",
    ThreadSearchTooLong => "threads-search-too-long",
    ThreadsFailed => "threads-failed",
    DeleteThread => "thread-delete",
    DeleteThreadTitle => "thread-delete-title",
    DeleteThreadBody => "thread-delete-body",
    DeleteThreadCancel => "thread-delete-cancel",
    ThreadDeleting => "thread-deleting",
    ThreadDeleteFailed => "thread-delete-failed",
    ThreadDeletesFull => "thread-deletes-full",
    ThreadDeleted => "thread-deleted",
    BackToKumo => "action-back-to-kumo",
    SwitchThread => "action-switch-task",
    RenameThread => "action-rename-task",
    SaveRename => "action-save-rename",
    CancelRename => "action-cancel-rename",
    RenameEmpty => "rename-empty",
    RenameTooLong => "rename-task-too-long",
    RenameNameTooLong => "rename-name-too-long",
    RenameOneLine => "rename-one-line",
    TaskFallback => "task-fallback",

    IssueLoading => "issue-loading",
    IssueUnavailable => "issue-unavailable",
    IssueDetailsLoading => "issue-details-loading",
    IssueDetailsUnavailable => "issue-details-unavailable",
    IssueReadOnly => "issue-read-only",
    IssueConsentTitle => "issue-consent-title",
    IssueConsentOpen => "issue-consent-open",
    IssueDismiss => "issue-dismiss",
    IssueCheckAgain => "issue-check-again",
    IssueReplacement => "issue-replacement",
    IssueListRepositories => "issue-list-repositories",
    IssuePending => "issue-pending",
    IssueQueueFailed => "issue-queue-failed",
    IssueActionUnavailable => "issue-action-unavailable",
    IssueReviewPending => "issue-review-pending",
    IssueReviewNotSaved => "issue-review-not-saved",
    IssueReviewCapacity => "issue-review-capacity",
    IssueAttemptNotSaved => "issue-attempt-not-saved",
    IssueConsentConsequence => "issue-consent-consequence",
    IssueConsentCancel => "issue-consent-cancel",
    IssueConsentConfirm => "issue-consent-confirm",
    IssueDuplicate => "issue-duplicate",

    // Settings
    Settings => "settings-title",
    OpenSettings => "action-settings",
    CloseSettings => "settings-close",
    General => "settings-general",
    Accounts => "settings-accounts",
    GitHubWaiting => "github-waiting",
    GitHubSignedOut => "github-signed-out",
    GitHubRemoving => "github-removing",
    GitHubRemovalFailed => "github-removal-failed",
    GitHubNotDurable => "github-not-durable",
    GitHubRequesting => "github-requesting",
    GitHubAwaiting => "github-awaiting",
    GitHubConnected => "github-connected",
    GitHubNotInstalled => "github-not-installed",
    GitHubNeedsSignIn => "github-needs-sign-in",
    GitHubNotVerified => "github-not-verified",
    GitHubCheckAgain => "github-check-again",
    GitHubConnect => "github-connect",
    GitHubSignInAgain => "github-sign-in-again",
    GitHubRefresh => "github-refresh",
    GitHubSignOut => "github-sign-out",
    GitHubTimeout => "github-timeout",
    GitHubFailure => "github-failure",
    GitHubOffline => "github-offline",
    GitHubCredentials => "github-credentials",
    GitHubRefused => "github-refused",
    GitHubUnavailable => "github-unavailable",
    GitHubProvider => "github-provider",
    GitHubConfiguration => "github-configuration",
    GitHubSavingDefault => "github-saving-default",
    GitHubDefaultRetained => "github-default-retained",
    GitHubDefaultRepository => "github-default-repository",
    GitHubChooseRepository => "github-choose-repository",
    GitHubEmptyRepositories => "github-empty-repositories",
    GitHubUnlistedRepositories => "github-unlisted-repositories",
    GitHubTruncatedRepositories => "github-truncated-repositories",
    GitHubVerification => "github-verification",
    GitHubCopyCode => "github-copy-code",
    GitHubCodeExpired => "github-code-expired",
    GitHubCanceling => "github-canceling",
    GitHubRefreshing => "github-refreshing",
    Voice => "settings-voice",
    SpeakAnswersAloud => "speak-answers-aloud",
    TalkBackBusy => "talk-back-busy",
    Privacy => "settings-privacy",
    SpeechInput => "voice-speech-input",
    SpokenReplies => "voice-spoken-replies",
    SpokenRepliesModel => "voice-spoken-replies-model",
    SpokenRepliesInstall => "voice-spoken-replies-install",
    SpokenRepliesInstallHelp => "voice-spoken-replies-install-help",
    SpokenPlaybackUnavailable => "voice-spoken-playback-unavailable",
    SpokenRepliesInstallAccessible => "voice-spoken-replies-install-accessible",
    SpokenRepliesRetry => "voice-spoken-replies-retry",
    SpokenRepliesRetryAccessible => "voice-spoken-replies-retry-accessible",
    SpokenRepliesUnknown => "voice-spoken-replies-unknown",
    SpokenRepliesVerifying => "voice-spoken-replies-verifying",
    SpokenRepliesDownloading => "voice-spoken-replies-downloading",
    SpokenRepliesLoading => "voice-spoken-replies-loading",
    SpokenRepliesRestartRequired => "voice-spoken-replies-restart-required",
    SpokenRepliesRestartToHear => "voice-spoken-replies-restart-to-hear",
    SpokenRepliesInstalledFailed => "voice-spoken-replies-installed-failed",
    SpokenRepliesNotInstalledFailed => "voice-spoken-replies-not-installed-failed",
    VoiceIdlePolicy => "voice-idle-policy",
    VoiceKept => "voice-idle-kept",
    Voice15Minutes => "voice-idle-15m",
    Voice1Hour => "voice-idle-1h",
    VoiceIdleHelp => "voice-idle-help",
    VoiceStatusUnknown => "voice-status-unknown",
    VoiceNotInstalled => "voice-not-installed",
    VoiceVerifying => "voice-verifying",
    VoiceDownloading => "voice-downloading",
    VoiceLoading => "voice-loading",
    VoiceReady => "voice-ready",
    VoiceUnloaded => "voice-unloaded",
    HoldPreparing => "hold-preparing",
    HoldToTalk => "hold-to-talk",
    HoldToTalkHelp => "hold-to-talk-help",
    HoldDisabled => "hold-disabled",
    HoldListening => "hold-listening",
    HoldNearLimit => "hold-near-limit",
    HoldStopping => "hold-stopping",
    HoldTranscribing => "hold-transcribing",
    HoldThinking => "hold-thinking",
    HoldEmpty => "hold-empty",
    HoldCancelled => "hold-cancelled",
    HoldUnavailable => "hold-unavailable",
    HoldMicrophoneUnavailable => "hold-microphone-unavailable",
    HoldUnconfirmed => "hold-unconfirmed",
    HoldFailed => "hold-failed",
    HoldNoConnection => "hold-no-connection",
    HoldLost => "hold-lost",
    HoldLostRestored => "hold-lost-restored",
    HoldLostPictured => "hold-lost-pictured",
    HoldLostRestoredPictured => "hold-lost-restored-pictured",
    ScreenNotIncludedModel => "screen-not-included-model",
    ScreenNotIncludedNotReady => "screen-not-included-not-ready",
    ScreenNotIncludedNothingThere => "screen-not-included-nothing-there",
    ScreenNotIncludedCantShare => "screen-not-included-cant-share",
    ScreenNotIncludedUnreadable => "screen-not-included-unreadable",
    ScreenNotIncludedTooLarge => "screen-not-included-too-large",
    ScreenNotIncludedChanged => "screen-not-included-changed",
    ScreenNotIncludedTurnedOff => "screen-not-included-turned-off",
    ScreenHistoryAttached => "screen-history-attached",
    ShowScreenHistory => "show-screen-history",
    ShowScreen => "show-screen",
    ShowScreenHelp => "show-screen-help",
    ShowScreenHelpClaudeCode => "show-screen-help-claude-code",
    ShowScreenChanged => "show-screen-changed",
    ScreenNotIncludedPictureTooLarge => "screen-not-included-picture-too-large",
    ScreenHistoryChanged => "screen-history-changed",
    ScreenNoteCant => "screen-note-cant",
    ScreenNoteCan => "screen-note-can",
    ScreenAccessTitle => "screen-access-title",
    ScreenAccessExplain => "screen-access-explain",
    ScreenAccessRequest => "screen-access-request",
    ScreenAccessForward => "screen-access-forward",
    ScreenAccessPending => "screen-access-pending",
    ScreenAccessOpenSettings => "screen-access-open-settings",
    ScreenAccessPath => "screen-access-path",
    ScreenAccessGranted => "screen-access-granted",
    MarksSkipped => "marks-skipped",
    VoiceRestartRequired => "voice-restart-required",
    VoiceInstalledFailed => "voice-installed-failed",
    VoiceNotInstalledFailed => "voice-not-installed-failed",
    VoiceDefaultModel => "voice-default-model",
    VoiceInstallModel => "voice-install-model",
    VoiceRetryModel => "voice-retry-model",
    VoiceLoadModel => "voice-load-model",
    VoiceCancelSetup => "voice-cancel-setup",
    VoiceCancelHelp => "voice-cancel-help",
    VoiceCancelAccessible => "voice-cancel-accessible",
    VoiceRequestPending => "voice-request-pending",
    AssistantName => "settings-assistant-name",
    UserName => "settings-user-name",
    UserNameHelp => "settings-user-name-help",
    SettingsSaving => "settings-saving",
    SettingsOffline => "settings-offline",
    RenameBusy => "rename-busy",
    SettingsUnavailable => "settings-unavailable",
    SettingsNotSaved => "settings-not-saved",
    SettingsSaveHelp => "settings-save-help",
    SettingsFieldSaved => "settings-field-saved",
    SettingsFieldUnsaved => "settings-field-unsaved",
    SettingsVersion => "settings-version",
    SettingsCopyBuild => "settings-copy-build",
    SettingsPositionUnavailable => "settings-position-unavailable",
    SettingsTaskbar => "settings-taskbar",
    TaskbarAddFailed => "taskbar-add-failed",
    TaskbarRemoveFailed => "taskbar-remove-failed",
    MaxFrameRate => "settings-max-frame-rate",
    FrameRateAutomatic => "settings-frame-rate-automatic",
    DefaultModel => "settings-default-model",
    ModelOnConnection => "settings-model-on-connection",
    ModelsNotListed => "settings-models-not-listed",

    // Delete everything
    EraseTooOld => "erase-too-old",
    EraseOthersLeft => "erase-others-left",
    EraseGroup => "erase-group",
    EraseTitle => "erase-title",
    EraseRowHelp => "erase-row-help",
    EraseOpen => "erase-open",
    EraseConfirmTitle => "erase-confirm-title",
    EraseScopeHistory => "erase-scope-history",
    EraseScopeConnections => "erase-scope-connections",
    EraseScopeSettings => "erase-scope-settings",
    EraseScopeLogs => "erase-scope-logs",
    EraseOutside => "erase-outside",
    EraseModelsChoice => "erase-models-choice",
    EraseModelsHelp => "erase-models-help",
    EraseWarning => "erase-warning",
    EraseCancel => "erase-cancel",
    EraseOffline => "erase-offline",
    EraseInUse => "erase-in-use",
    EraseLocalBusy => "erase-local-busy",
    EraseUnsent => "erase-unsent",
    EraseRequesting => "erase-requesting",
    EraseBusy => "erase-busy",
    EraseFailed => "erase-failed",
    EraseOldHelp => "erase-old-help",
    EraseOldGuide => "erase-old-guide",
    EraseRestarting => "erase-restarting",
    EraseErasing => "erase-erasing",
    EraseOwed => "erase-owed",
    EraseIncomplete => "erase-incomplete",
    EraseRemaining => "erase-remaining",
    EraseRemHistory => "erase-rem-history",
    EraseRemConnections => "erase-rem-connections",
    EraseRemClaude => "erase-rem-claude",
    EraseRemSettings => "erase-rem-settings",
    EraseRemLogs => "erase-rem-logs",
    EraseRemModels => "erase-rem-models",
    EraseRemOther => "erase-rem-other",
    EraseConnectionsHelp => "erase-connections-help",
    EraseConnectionsGuide => "erase-connections-guide",
    EraseTryAgain => "erase-try-again",
    EraseRetryPending => "erase-retry-pending",
    EraseMaintBusy => "erase-maint-busy",
    EraseOpening => "erase-opening",
    EraseComplete => "erase-complete",
    EraseCompleteUnconfirmed => "erase-complete-unconfirmed",
    ClearChatTitle => "clear-chat-title",
    ClearChatOpen => "clear-chat-open",

    // Onboarding
    OnboardingClose => "onboarding-close",
    OnboardingContinue => "onboarding-continue",
    OnboardingFinish => "onboarding-finish",
    OnboardingNotNow => "onboarding-not-now",
    OnboardingPlan => "onboarding-plan",
    OnboardingWelcomeHelp => "onboarding-welcome-help",
    ShortcutKeys => "shortcut-keys",

    // ChatGPT accounts
    AccountProvider => "accounts-provider",
    AccountWaiting => "accounts-waiting",
    AccountOffline => "accounts-offline",
    UnsupportedPlatform => "error-unsupported-platform",
    AccountUsePlan => "accounts-use-plan",
    AccountContinue => "accounts-continue",
    AccountSignedOut => "accounts-signed-out",
    AccountSigningIn => "accounts-signing-in",
    AccountReplaceHelp => "accounts-replace-help",
    AccountCancel => "accounts-cancel",
    AccountOpenAgain => "accounts-open-again",
    AccountBusy => "accounts-busy",
    AccountBusyHelp => "accounts-busy-help",
    AccountTryAgain => "accounts-try-again",
    AccountCheckAgain => "accounts-check-again",
    AccountSavedSignInRecovered => "accounts-saved-sign-in-recovered",
    AccountLoadModels => "accounts-load-models",
    AccountLoadModelsHelp => "accounts-load-models-help",
    AccountCheckingSavedSignIn => "accounts-checking-saved-sign-in",
    AccountSavedSignInMissing => "accounts-saved-sign-in-missing",
    AccountSavedSignInMissingHelp => "accounts-saved-sign-in-missing-help",
    AccountSavedSignInMissingRestartHelp => "accounts-saved-sign-in-missing-restart-help",
    AccountSavedSignInMalformed => "accounts-saved-sign-in-malformed",
    AccountSavedSignInUnreadable => "accounts-saved-sign-in-unreadable",
    AccountSavedSignInChanged => "accounts-saved-sign-in-changed",
    AccountSavedSignInChangedHelp => "accounts-saved-sign-in-changed-help",
    AccountSavedSignInCheckHelp => "accounts-saved-sign-in-check-help",
    AccountIdentity => "accounts-identity",
    AccountUsingPlan => "accounts-using-plan",
    AccountPlanOff => "accounts-plan-off",
    AccountEnable => "accounts-enable",
    AccountUnavailable => "accounts-unavailable",
    AccountAttention => "accounts-attention",
    AccountRetryHelp => "accounts-retry-help",
    AccountSignInAgain => "accounts-sign-in-again",
    AccountSessionEnded => "accounts-session-ended",
    AccountManageUsage => "accounts-manage-usage",
    AccountSignOut => "accounts-sign-out",
    AccountSignOutTitle => "accounts-sign-out-title",
    AccountSignOutBody => "accounts-sign-out-body",
    AccountSignOutRegistration => "accounts-sign-out-registration",
    AccountSignOutConfirm => "accounts-sign-out-confirm",
    AccountDialogCancel => "accounts-dialog-cancel",
    AccountForget => "accounts-forget",
    AccountForgetTitle => "accounts-forget-title",
    AccountForgetBody => "accounts-forget-body",
    AccountForgetConfirm => "accounts-forget-confirm",
    AccountSigningOut => "accounts-signing-out",
    AccountStopped => "accounts-stopped",
    AccountCleanupRefused => "accounts-cleanup-refused",

    AccountNotDurable => "accounts-not-durable",
    AccountRevocationPending => "accounts-revocation-pending",
    AccountRevocationUnconfirmed => "accounts-revocation-unconfirmed",
    AccountEarlierRevocationUnconfirmed => "accounts-earlier-revocation-unconfirmed",
    AccountSendFailed => "accounts-send-failed",
    AccountLocal => "accounts-local",
    AccountRemote => "accounts-remote",
    AccountSignOutNeedsRetry => "accounts-sign-out-needs-retry",
    AccountCleanupRefusedHelp => "accounts-cleanup-refused-help",
    AccountNotDurableHelp => "accounts-not-durable-help",
    AccountBacklogLead => "accounts-backlog-lead",
    AccountBacklogRetry => "accounts-backlog-retry",
    AccountBacklogExpiry => "accounts-backlog-expiry",
    AccountBacklogRecovery => "accounts-backlog-recovery",

    // Anthropic API key
    AnthropicTitle => "anthropic-title",
    AnthropicIntro => "anthropic-intro",
    AnthropicDisclosure => "anthropic-check-disclosure",
    AnthropicBilling => "anthropic-billing",
    AnthropicPaste => "anthropic-paste",
    AnthropicReplaceNote => "anthropic-replace-note",
    AnthropicMissing => "anthropic-missing",
    AnthropicSaving => "anthropic-saving",
    AnthropicChecking => "anthropic-checking",
    AnthropicSaved => "anthropic-saved",
    AnthropicReady => "anthropic-ready",
    AnthropicRejected => "anthropic-rejected",
    AnthropicUnconfirmed => "anthropic-unconfirmed",
    AnthropicCheck => "anthropic-check",
    AnthropicRetry => "anthropic-retry",
    AnthropicClipboardInvalid => "anthropic-clipboard-invalid",
    AnthropicClipboardTooLong => "anthropic-clipboard-too-long",
    AnthropicSaveFailed => "anthropic-save-failed",
    AnthropicSaveUnconfirmed => "anthropic-save-unconfirmed",
    AnthropicRemoving => "anthropic-removing",
    AnthropicRemovePending => "anthropic-remove-pending",
    AnthropicRemoveChanged => "anthropic-remove-changed",
    AnthropicRemoveOpen => "anthropic-remove-open",
    AnthropicRemove => "anthropic-remove",
    AnthropicRemoveTitle => "anthropic-remove-title",
    AnthropicRemoveBody => "anthropic-remove-body",
    AnthropicFormat => "error-anthropic-key-format",
    AnthropicSubscriptionToken => "error-anthropic-key-subscription-token",
    AnthropicAdminKey => "error-anthropic-key-admin-key",
    AnthropicWorkspaceRequired => "error-anthropic-key-workspace-required",
    AnthropicRefused => "error-anthropic-key-rejected",

    // Claude Code
    ClaudeProvider => "claude-provider",
    LocalProvider => "local-provider",
    ClaudeReview => "claude-review",
    ClaudeConnect => "claude-connect",
    ClaudeDisconnect => "claude-disconnect",
    ClaudeFind => "claude-find",
    ClaudePolicyNotice => "claude-policy-notice",
    ClaudeBefore => "claude-before",
    ClaudeDuring => "claude-during",
    ClaudeFallback => "claude-fallback",
    ClaudeDeadline => "claude-deadline",
    ClaudeDisconnectBody => "claude-disconnect-body",
}

impl Text {
    /// Captions for named positions only. An along-edge place checks its nearest named position.
    pub const POSITIONS: [Self; DockPosition::ALL.len()] = [
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::MiddleLeft,
        Self::Center,
        Self::MiddleRight,
        Self::BottomLeft,
        Self::BottomCenter,
        Self::BottomRight,
    ];

    /// The line saying why a screen hold's picture wasn't included.
    pub const fn screen_not_included(class: ScreenClass) -> Self {
        match class {
            ScreenClass::NotReady => Self::ScreenNotIncludedNotReady,
            ScreenClass::NothingThere => Self::ScreenNotIncludedNothingThere,
            ScreenClass::CantShare => Self::ScreenNotIncludedCantShare,
            ScreenClass::Unreadable => Self::ScreenNotIncludedUnreadable,
            ScreenClass::TooLarge => Self::ScreenNotIncludedTooLarge,
            ScreenClass::Changed => Self::ScreenNotIncludedChanged,
            ScreenClass::ModelCantSee => Self::ScreenNotIncludedModel,
        }
    }

    /// The Privacy tab's help for `offered`. Claude Code, a program running as the user, gets its
    /// own narrower promise while the offer goes to it.
    pub const fn show_screen_help(offered: Option<&ScreenHolds>) -> Self {
        match offered {
            Some(ScreenHolds::On {
                connection: ConnectionKind::ClaudeCode,
                ..
            }) => Self::ShowScreenHelpClaudeCode,
            _ => Self::ShowScreenHelp,
        }
    }

    /// The history line under a held turn saying why its screen hold's picture wasn't included.
    /// None for a turn whose picture was taken, which [`Strings::pictured`] speaks for.
    pub const fn held_screen(screen: HeldScreen) -> Option<Self> {
        Some(match screen {
            // A stored turn doesn't say which flow it came from, so these two read true for both.
            HeldScreen::NotIncluded(ScreenClass::TooLarge) => {
                Self::ScreenNotIncludedPictureTooLarge
            }
            HeldScreen::NotIncluded(ScreenClass::Changed) => Self::ScreenHistoryChanged,
            HeldScreen::NotIncluded(class) => Self::screen_not_included(class),
            HeldScreen::Withdrawn => Self::ScreenNotIncludedTurnedOff,
            HeldScreen::Attached | HeldScreen::Screen => return None,
        })
    }
}

/// The loaded catalog, kept as a GPUI global on the UI thread.
pub struct Strings {
    bundle: FluentBundle<FluentResource>,
}

impl std::fmt::Debug for Strings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Strings").finish_non_exhaustive()
    }
}

impl Strings {
    /// Two pieces of one glanceable line, in the locale's order.
    pub fn peek_pair(&self, lead: &str, detail: &str) -> String {
        let mut args = FluentArgs::new();
        args.set("lead", lead);
        args.set("detail", detail);
        self.format("peek-pair", Some(&args))
    }

    pub fn dock_tooltip(&self, state: Text) -> String {
        let mut args = FluentArgs::new();
        args.set("app", kumochi_protocol::constants::DISPLAY_NAME);
        args.set("state", self.get(state));
        self.format(Text::DockTooltip.id(), Some(&args))
    }

    pub fn taskbar(&self) -> String {
        let mut args = FluentArgs::new();
        args.set("app", kumochi_protocol::constants::DISPLAY_NAME);
        self.format(Text::SettingsTaskbar.id(), Some(&args))
    }

    /// What the icon under a held turn says: which picture may have been sent with the turn. None for a
    /// turn with no picture. The brain clears a picture no request carried, so this over-reports
    /// only for a request that failed before its upload began, or after a crash before the
    /// clear. The catalog may name the app.
    pub fn pictured(&self, screen: HeldScreen) -> Option<String> {
        let text = match screen {
            HeldScreen::Attached => Text::ScreenHistoryAttached,
            HeldScreen::Screen => Text::ShowScreenHistory,
            HeldScreen::NotIncluded(_) | HeldScreen::Withdrawn => return None,
        };
        let mut args = FluentArgs::new();
        args.set("app", kumochi_protocol::constants::DISPLAY_NAME);
        Some(self.format(text.id(), Some(&args)))
    }

    /// The Privacy tab's setting, named for the assistant.
    pub fn show_screen(&self, assistant: &str) -> String {
        let mut args = FluentArgs::new();
        args.set("assistant", assistant);
        self.format(Text::ShowScreen.id(), Some(&args))
    }

    /// What that setting sends and where, with the product name: `help` is
    /// [`Text::show_screen_help`] for the offer.
    pub fn show_screen_help(&self, help: Text) -> String {
        let mut args = FluentArgs::new();
        args.set("app", kumochi_protocol::constants::DISPLAY_NAME);
        self.format(help.id(), Some(&args))
    }

    /// A text that names the product, with the name from the constants file.
    pub fn with_app(&self, text: Text) -> String {
        let mut args = FluentArgs::new();
        args.set("app", kumochi_protocol::constants::DISPLAY_NAME);
        self.format(text.id(), Some(&args))
    }

    /// A text that names the assistant as well as the product.
    pub fn with_names(&self, text: Text, assistant: &str) -> String {
        let mut args = FluentArgs::new();
        args.set("app", kumochi_protocol::constants::DISPLAY_NAME);
        args.set("assistant", assistant);
        self.format(text.id(), Some(&args))
    }

    /// A complete erase's note that `count` credentials other profiles wrote are still in the
    /// credential store.
    pub fn erase_others_left(&self, count: u32) -> String {
        let mut args = FluentArgs::new();
        args.set("app", kumochi_protocol::constants::DISPLAY_NAME);
        args.set("count", count);
        self.format(Text::EraseOthersLeft.id(), Some(&args))
    }

    /// Loads the English catalog compiled into the binary.
    pub fn english() -> Self {
        let resource = FluentResource::try_new(ENGLISH.to_owned())
            .expect("the bundled English catalog parses; strings::tests checks it");
        let language: LanguageIdentifier = "en".parse().expect("\"en\" is a valid language id");
        let mut bundle = FluentBundle::new(vec![language]);
        // shortcut: isolation is off because GPUI doesn't prove FSI/PDI render invisibly; revisit with the first right-to-left locale.
        bundle.set_use_isolating(false);
        bundle
            .add_resource(resource)
            .expect("the bundled catalog has no duplicate ids; strings::tests checks it");
        Self { bundle }
    }

    /// The text for `text`. A missing entry shows its id, which the unit test rules out.
    pub fn get(&self, text: Text) -> String {
        self.format(text.id(), None)
    }

    pub fn assistant(&self, assistant: &str) -> String {
        let mut args = FluentArgs::new();
        args.set("assistant", assistant);
        self.format(Text::ThreadAssistant.id(), Some(&args))
    }

    /// A model row whose name another connection's model shares, with its connection's name.
    pub fn model_on(&self, model: &str, connection: &str) -> String {
        let mut args = FluentArgs::new();
        args.set("model", model);
        args.set("connection", connection);
        self.format(Text::ModelOnConnection.id(), Some(&args))
    }

    /// The onboarding window's heading, with the product name.
    pub fn onboarding_title(&self) -> String {
        let mut args = FluentArgs::new();
        args.set("app", kumochi_protocol::constants::DISPLAY_NAME);
        self.format("onboarding-title", Some(&args))
    }

    /// The welcome's words before and after the name input, which may sit anywhere in it. Both
    /// are trimmed, since the row spaces the input itself.
    pub fn onboarding_welcome(&self) -> (String, String) {
        let mut args = FluentArgs::new();
        args.set("name", SPOT);
        around_spot(self.format("onboarding-welcome", Some(&args)))
    }

    /// The shortcut step's words before and after the keys, which may sit anywhere in it, then
    /// its help line, with the assistant's name.
    pub fn onboarding_shortcut(&self, assistant: &str) -> [String; 3] {
        let mut args = FluentArgs::new();
        args.set("assistant", assistant);
        args.set("keys", SPOT);
        let (before, after) = around_spot(self.format("onboarding-shortcut", Some(&args)));
        [
            before,
            after,
            self.format("onboarding-shortcut-help", Some(&args)),
        ]
    }

    /// The question for the user's name and its help line, with the assistant's name.
    pub fn onboarding_user(&self, assistant: &str) -> [String; 2] {
        let mut args = FluentArgs::new();
        args.set("assistant", assistant);
        ["onboarding-user", "onboarding-user-help"].map(|id| self.format(id, Some(&args)))
    }

    /// The account step's heading and help line, with the assistant's name.
    pub fn onboarding_accounts(&self, assistant: &str) -> [String; 2] {
        let mut args = FluentArgs::new();
        args.set("assistant", assistant);
        ["onboarding-accounts", "onboarding-accounts-help"].map(|id| self.format(id, Some(&args)))
    }

    pub fn issue_title(&self, title: &str) -> String {
        let mut args = FluentArgs::new();
        args.set("title", title);
        self.format("thread-issue-title", Some(&args))
    }

    /// The delete dialog's body, with what Kumo keeps.
    pub fn delete_body(&self, assistant: &str) -> String {
        let mut args = FluentArgs::new();
        args.set("assistant", assistant);
        format!(
            "{} {}",
            self.get(Text::DeleteThreadBody),
            self.format("thread-delete-kumo", Some(&args))
        )
    }

    /// The drop label under a carried Kumo: `app` is the window's title, which is screen text.
    pub fn perch_on(&self, app: &str) -> String {
        let mut args = FluentArgs::new();
        args.set("app", app);
        self.format(Text::PerchOn.id(), Some(&args))
    }

    pub fn back_to_kumo(&self, assistant: &str) -> String {
        let mut args = FluentArgs::new();
        args.set("assistant", assistant);
        self.format(Text::BackToKumo.id(), Some(&args))
    }

    /// A screen-hold line that names the model the window goes to, as the picker shows it.
    pub fn with_model(&self, text: Text, model: &str) -> String {
        let mut args = FluentArgs::new();
        args.set("model", model);
        self.format(text.id(), Some(&args))
    }

    pub fn frame_rate(&self, fps: f64) -> String {
        let mut args = FluentArgs::new();
        args.set("fps", (fps * 10.0).round() / 10.0);
        self.format("settings-frame-rate-now", Some(&args))
    }

    pub fn focus(&self, task: &str) -> String {
        let mut args = FluentArgs::new();
        args.set("task", task);
        self.format("task-focus", Some(&args))
    }

    /// The text for an error the brain sent, with its typed arguments.
    pub fn error(&self, error: &UserError) -> String {
        let mut args = FluentArgs::new();
        for arg in error.args() {
            match *arg {
                ErrorArg::Seconds(seconds) => args.set("seconds", seconds),
                ErrorArg::Count(count) => args.set("count", count),
            }
        }
        self.format(error_id(error.key()), Some(&args))
    }

    fn format(&self, id: &'static str, args: Option<&FluentArgs<'_>>) -> String {
        let Some(pattern) = self.bundle.get_message(id).and_then(|m| m.value()) else {
            tracing::error!(id, "missing string");
            return id.to_owned();
        };
        let mut errors = Vec::new();
        let value = self
            .bundle
            .format_pattern(pattern, args, &mut errors)
            .into_owned();
        if !errors.is_empty() {
            tracing::error!(id, ?errors, "string failed to format");
        }
        value
    }
}

/// Stands in for an element placed inside a sentence, so the words around it can be split off.
const SPOT: &str = "\u{E000}";

/// The words before and after [`SPOT`], trimmed, since the row spaces the element itself.
fn around_spot(text: String) -> (String, String) {
    match text.split_once(SPOT) {
        Some((before, after)) => (before.trim().to_owned(), after.trim().to_owned()),
        None => (text, String::new()),
    }
}

/// Each error's catalog id, grouped by feature.
const fn error_id(key: ErrorKey) -> &'static str {
    match key {
        // Settings
        ErrorKey::SettingsRefused => "error-settings-refused",
        ErrorKey::ConfigUnreadable => "error-config-unreadable",

        // ChatGPT and provider errors
        ErrorKey::SignInTimedOut => "error-sign-in-timed-out",
        ErrorKey::SignInFailed => "error-sign-in-failed",
        ErrorKey::SignInOtherAccount => "error-sign-in-other-account",
        ErrorKey::BrowserUnavailable => "error-browser-unavailable",
        ErrorKey::AccountOffline => "error-account-offline",
        ErrorKey::CredentialsUnavailable => "error-credentials-unavailable",
        ErrorKey::RevocationBacklog => Text::AccountBacklogLead.id(),
        ErrorKey::TrustStoreUnavailable => "error-trust-store-unavailable",
        ErrorKey::UnsupportedPlatform => "error-unsupported-platform",
        ErrorKey::PlanNotEnabled => "error-plan-not-enabled",
        ErrorKey::AccountMisconfigured => "error-account-misconfigured",
        ErrorKey::SignOutNotDurable => "error-sign-out-not-durable",
        ErrorKey::SessionEnded => "error-session-ended",
        ErrorKey::PlanUnavailable => "error-plan-unavailable",
        ErrorKey::UsageLimit => "error-usage-limit",
        ErrorKey::AccountRefused => "error-account-refused",
        ErrorKey::RequestRefused => "error-request-refused",
        ErrorKey::ResponseUnreadable => "error-response-unreadable",
        ErrorKey::SignInNeeded => "error-sign-in-needed",
        ErrorKey::ModelUnavailable => "error-model-unavailable",
        ErrorKey::LocalOff => "error-local-off",
        ErrorKey::LocalUnfinished => "error-local-unfinished",
        ErrorKey::LocalRefused => "error-local-refused",
        ErrorKey::LocalIncomplete => "error-local-incomplete",
        ErrorKey::LocalUnreadable => "error-local-unreadable",
        ErrorKey::RenewalUnconfirmed => "error-renewal-unconfirmed",

        // Anthropic
        ErrorKey::AnthropicKeyRejected => "error-anthropic-key-rejected",
        ErrorKey::AnthropicKeyFormat => "error-anthropic-key-format",
        ErrorKey::AnthropicUnreachable => "error-anthropic-unreachable",
        ErrorKey::AnthropicRateLimited => "error-anthropic-rate-limited",
        ErrorKey::AnthropicCredit => "error-anthropic-credit",
        ErrorKey::AnthropicAnswerLimit => "error-anthropic-answer-limit",

        // Claude Code
        ErrorKey::ClaudeCodeNotFound => "error-claude-code-not-found",
        ErrorKey::ClaudeCodeUnsupported => "error-claude-code-unsupported",
        ErrorKey::ClaudeCodeSignedOut => "error-claude-code-signed-out",
        ErrorKey::ClaudeCodeFailed => "error-claude-code-failed",
        ErrorKey::ClaudeCodeBudget => "error-claude-code-budget",
        ErrorKey::ClaudeCodeCleanupPending => "error-claude-code-cleanup-pending",
        ErrorKey::ClaudeCodeUnavailable => "error-claude-code-unavailable",
        ErrorKey::ClaudeCodeBusy => "error-claude-code-busy",
        ErrorKey::ClaudeCodeDrawAsText => "error-claude-code-draw-as-text",

        // Voice
        ErrorKey::VoiceNoSpace => "error-voice-no-space",
        ErrorKey::VoiceDownload => "error-voice-download",
        ErrorKey::VoiceCorrupt => "error-voice-corrupt",
        ErrorKey::VoiceStorage => "error-voice-storage",
        ErrorKey::VoiceLoad => "error-voice-load",
        ErrorKey::VoiceUnavailable => "error-voice-unavailable",
        ErrorKey::VoiceModelPath => "error-voice-model-path",
        ErrorKey::HoldToTalkOff => "hold-disabled",
        ErrorKey::GitHubUnavailable => "github-unavailable",
        ErrorKey::DrawingReplacementFailed => "error-drawing-replacement-failed",
        ErrorKey::DrawingNotReturned => "error-drawing-not-returned",
        ErrorKey::ScreenUnavailable => "error-screen-unavailable",
        ErrorKey::ScreenPictureStopped => "error-screen-picture-stopped",
        ErrorKey::ScreenConnectionChanged => "error-screen-connection-changed",
        ErrorKey::ConnectionNeeded => "error-connection-needed",
        ErrorKey::LiveBudgetSpent => "error-live-budget-spent",
    }
}

#[cfg(test)]
mod tests {
    use super::{Strings, Text, error_id};
    use fluent_bundle::{FluentBundle, FluentResource};
    use kumochi_protocol::message::{
        ConnectionKind, ErrorArg, ErrorKey, ModelName, ModelSlug, NoticeRevision, ScreenHolds,
        ScreenOff, UserError,
    };

    #[test]
    fn model_paths_explain_the_local_folder_requirement_without_a_path() {
        let strings = Strings::english();
        assert_eq!(
            strings.error(&ErrorKey::VoiceModelPath.into()),
            "The speech model folder goes through a link or network location, or has unsafe permissions. Use an ordinary local folder."
        );
    }

    #[test]
    fn the_taskbar_label_uses_the_product_name() {
        assert_eq!(
            Strings::english().taskbar(),
            format!(
                "Also show {} in the taskbar",
                kumochi_protocol::constants::DISPLAY_NAME
            )
        );
    }

    #[test]
    fn the_screen_access_texts_name_the_product() {
        let strings = Strings::english();
        let app = kumochi_protocol::constants::DISPLAY_NAME;
        assert_eq!(
            strings.with_app(Text::ScreenAccessPending),
            format!(
                "macOS asks only once each time {app} opens, so turn on {app} in Screen Recording settings instead. Screen capture stays off until you do. If access still doesn't show after you allow it, quit and reopen {app}."
            )
        );
    }

    #[test]
    fn a_too_old_profile_is_told_to_start_fresh() {
        let app = kumochi_protocol::constants::DISPLAY_NAME;
        assert_eq!(
            Strings::english().with_app(Text::EraseTooOld),
            format!(
                "This profile was made by an older version of {app} and can't be erased, so nothing was deleted. Start a fresh profile instead."
            )
        );
    }

    #[test]
    fn the_erase_consent_names_the_assistant_and_the_product() {
        let app = kumochi_protocol::constants::DISPLAY_NAME;
        let strings = Strings::english();
        assert_eq!(
            strings.with_names(Text::EraseScopeHistory, "Mochi"),
            "Mochi’s chat, every task, and all their messages and drawings"
        );
        assert_eq!(
            strings.with_names(Text::ClearChatTitle, "Mochi"),
            "Clear Mochi’s chat"
        );
        assert_eq!(
            strings.with_app(Text::EraseWarning),
            format!(
                "This can’t be undone. Deletion can continue offline. You won’t be able to use this profile again until deletion finishes. {app} will restart. If it doesn’t reopen, open it again."
            )
        );
        assert_eq!(
            strings.get(Text::EraseModelsChoice),
            "Also remove downloaded voice models",
            "no size: installed models vary"
        );
    }

    #[test]
    fn a_complete_erase_counts_the_other_profiles_sign_ins_it_left() {
        let app = kumochi_protocol::constants::DISPLAY_NAME;
        let strings = Strings::english();
        assert_eq!(
            strings.erase_others_left(1),
            format!(
                "1 other {app} sign-in entry was left in Windows Credential Manager. This profile didn't create it, so it wasn't touched. It may belong to another copy of {app} or an earlier install."
            )
        );
        assert_eq!(
            strings.erase_others_left(7),
            format!(
                "7 other {app} sign-in entries were left in Windows Credential Manager. This profile didn't create them, so they weren't touched. They may belong to another copy of {app} or an earlier install."
            )
        );
    }

    #[test]
    fn onboarding_splits_the_shortcut_at_its_keys() {
        assert_eq!(
            Strings::english().onboarding_shortcut("Kumo"),
            [
                "Double-tap".to_owned(),
                "to chat with Kumo".to_owned(),
                "Try it now: two quick presses of both keys open a typing box under the dock."
                    .to_owned()
            ]
        );
    }

    #[test]
    fn onboarding_splits_the_welcome_at_the_name_and_fills_in_the_names() {
        let strings = Strings::english();
        assert_eq!(
            strings.onboarding_welcome(),
            ("Hi, I'm".to_owned(), String::new())
        );
        assert_eq!(
            strings.onboarding_title(),
            format!("Welcome to {}", kumochi_protocol::constants::DISPLAY_NAME)
        );
        assert_eq!(
            strings.onboarding_user("Mochi"),
            [
                "What should Mochi call you?".to_owned(),
                "Optional. It's sent to the model you chat with, so Mochi can use it.".to_owned()
            ]
        );
    }

    #[test]
    fn a_full_store_says_where_to_make_room_and_to_choose_retry() {
        let text = Strings::english().get(Text::StoreFull);
        assert!(text.starts_with("Credential Manager is full."), "{text}");
        assert!(text.ends_with("then choose Retry."), "{text}");
    }

    #[test]
    fn each_text_has_a_distinct_catalog_id() {
        let mut entries = std::collections::HashMap::new();
        for text in Text::ALL {
            let id = text.id();
            assert_eq!(entries.insert(id, text), None, "{text:?} shares {id}");
        }
    }

    #[test]
    fn every_text_is_in_the_catalog() {
        let strings = Strings::english();
        for text in Text::ALL {
            let shown = strings.get(text);
            assert_ne!(shown, text.id(), "{text:?} fell back to its id");
            assert!(!shown.trim().is_empty(), "{text:?} has no visible text");
        }
    }

    #[test]
    fn cancellation_scope_is_available_in_the_buttons_accessible_name() {
        let strings = Strings::english();
        assert_eq!(
            strings.error(&ErrorKey::VoiceLoad.into()),
            "Voice couldn't start."
        );
        assert_eq!(
            strings.get(Text::VoiceCancelHelp),
            "Applies to pending setup for all voice features. Some loading or finishing work cannot be stopped. Installed files are kept."
        );
        assert_eq!(
            strings.get(Text::VoiceCancelAccessible),
            "Cancel voice setup. Applies to pending setup for all voice features. Some loading or finishing work cannot be stopped. Installed files are kept."
        );
    }

    #[test]
    fn every_error_is_in_the_catalog() {
        let strings = Strings::english();
        for key in ErrorKey::ALL {
            let shown = strings.error(&key.into());
            assert_ne!(shown, error_id(key), "{key:?} fell back to its id");
            assert!(!shown.trim().is_empty(), "{key:?} has no visible text");
        }
    }

    #[test]
    fn backlog_notices_use_the_short_recovery_lead() {
        assert_eq!(
            Strings::english().error(&UserError::from(ErrorKey::RevocationBacklog)),
            "Still ending earlier ChatGPT sessions. A new sign-in can't start yet."
        );
    }

    #[test]
    fn an_error_fills_in_each_argument_by_name() {
        let id = error_id(ErrorKey::SettingsRefused);
        let ftl = format!("{id} = Wait {{ $seconds }} s for {{ $count }} more\n");
        let resource = FluentResource::try_new(ftl).expect("the test message parses");
        let mut bundle = FluentBundle::new(vec!["en".parse().expect("valid")]);
        bundle.set_use_isolating(false);
        bundle.add_resource(resource).expect("one message");
        let strings = Strings { bundle };
        let error = UserError::new(
            ErrorKey::SettingsRefused,
            vec![ErrorArg::Count(3), ErrorArg::Seconds(30)],
            Vec::new(),
        )
        .expect("within the limits");
        assert_eq!(strings.error(&error), "Wait 30 s for 3 more");
    }

    #[test]
    fn a_spent_test_budget_says_so_rather_than_a_refusal() {
        let strings = Strings::english();
        let text = |key: ErrorKey| strings.error(&key.into());
        assert_eq!(
            text(ErrorKey::LiveBudgetSpent),
            "The test request budget for this session is used up. Relaunch to reset it."
        );
        assert_eq!(
            text(ErrorKey::ClaudeCodeBudget),
            "The Claude Code test request limit for this session is used up. Relaunch to reset it."
        );
        assert_eq!(
            text(ErrorKey::RequestRefused),
            "That request couldn't be accepted. Trying again won't help."
        );
    }

    #[test]
    fn the_screen_lines_say_what_happened_without_claiming_more() {
        let strings = Strings::english();
        let text = |key: ErrorKey| strings.error(&key.into());
        assert_eq!(
            text(ErrorKey::ScreenUnavailable),
            "The screen is no longer available, so this turn was stopped."
        );
        assert_eq!(
            text(ErrorKey::ScreenPictureStopped),
            "Kumochi can no longer confirm that this model can receive screenshots, so it stopped this answer. The screenshot may already have reached the model."
        );
        assert_eq!(
            text(ErrorKey::ScreenConnectionChanged),
            "Claude Code's connection changed during this answer, so it was stopped. The screenshot may already have reached the model."
        );
    }

    #[test]
    fn each_screen_class_has_its_line_and_the_model_lines_name_the_model() {
        use kumochi_protocol::message::{HeldScreen, ScreenClass};
        let strings = Strings::english();
        for (class, reason) in [
            (ScreenClass::NotReady, "the screen wasn't ready"),
            (ScreenClass::NothingThere, "nothing under the pointer"),
            (ScreenClass::CantShare, "that window can't be shared"),
            (
                ScreenClass::Unreadable,
                "something is drawn over the window under your pointer, so I couldn't tell which one you meant",
            ),
            (ScreenClass::TooLarge, "the window image was too large"),
            (ScreenClass::Changed, "the window changed"),
            (
                ScreenClass::ModelCantSee,
                "screen sharing isn't available with this model",
            ),
        ] {
            assert_eq!(
                strings.get(Text::screen_not_included(class)),
                format!("Screen not included: {reason}"),
            );
        }
        assert_eq!(
            strings.get(Text::ScreenNoteCant),
            "Hold to talk can't include a screenshot right now."
        );
        assert_eq!(
            strings.with_model(Text::ScreenNoteCan, "GPT-5.5"),
            "At this point, holding to talk could send a screenshot to GPT-5.5."
        );
        // A hold that sends the screen at release: its own word for a display that changed, and
        // the Privacy tab's row.
        assert_eq!(
            strings.get(Text::ShowScreenChanged),
            "Screen not included: the display changed"
        );
        assert_eq!(
            strings.show_screen("Nuage {青}"),
            "Nuage {青} can see what you see"
        );
        // A held turn's history says one thing: why no picture was included, as a line, or
        // which picture was taken, on its icon.
        let app = kumochi_protocol::constants::DISPLAY_NAME;
        for (screen, line, icon) in [
            (
                HeldScreen::Attached,
                None,
                Some(format!(
                    "A screenshot of the window under your pointer may have been sent with this message. {app} does not save the image in chat history."
                )),
            ),
            (
                HeldScreen::Screen,
                None,
                Some(format!(
                    "A screenshot of your screen may have been sent with this message. {app} does not save the image in chat history."
                )),
            ),
            // A stored turn doesn't say which flow it came from, so these two read true of both.
            (
                HeldScreen::NotIncluded(ScreenClass::Changed),
                Some("Screen not included: it changed while the screenshot was being taken"),
                None,
            ),
            (
                HeldScreen::NotIncluded(ScreenClass::TooLarge),
                Some("Screen not included: the screenshot was too large"),
                None,
            ),
            (
                HeldScreen::NotIncluded(ScreenClass::NotReady),
                Some("Screen not included: the screen wasn't ready"),
                None,
            ),
            (
                HeldScreen::Withdrawn,
                Some("Screen not included: you turned screen sharing off"),
                None,
            ),
        ] {
            let shown = Text::held_screen(screen).map(|text| strings.get(text));
            assert_eq!(shown.as_deref(), line, "{screen:?}");
            assert_eq!(strings.pictured(screen), icon, "{screen:?}");
        }
    }

    /// Claude Code's own words only while the offer goes to it; any other offer, a closed one or
    /// none keeps the general promise.
    #[test]
    fn the_privacy_help_follows_the_offers_route() {
        let strings = Strings::english();
        let app = kumochi_protocol::constants::DISPLAY_NAME;
        let general = format!(
            "When you let go of the shortcut, {app} sends one screenshot of the screen your pointer is on, as it is, with your words to the model you're using. It sends it nowhere else and keeps no copy once the answer is done."
        );
        let offer = |connection| ScreenHolds::On {
            model: ModelName::new("Fixture model").expect("valid"),
            connection,
            slug: ModelSlug::new("fixture").expect("valid"),
            revision: NoticeRevision::FIRST,
        };
        for (offered, help) in [
            (None, &general),
            (Some(offer(ConnectionKind::ChatGpt)), &general),
            (Some(offer(ConnectionKind::AnthropicKey)), &general),
            (Some(ScreenHolds::Off(ScreenOff::TurnedOff)), &general),
            (
                Some(offer(ConnectionKind::ClaudeCode)),
                &format!(
                    "{app} passes the picture to Claude Code on standard input, not on the command line, and does not save the image in chat history. It gives each question a private temporary folder and tries to remove it after the process stops. Cleanup can be delayed or fail. {app} cannot guarantee what copies Claude Code or its provider retains."
                ),
            ),
        ] {
            let text = Text::show_screen_help(offered.as_ref());
            assert_eq!(&strings.show_screen_help(text), help, "{offered:?}");
        }
    }

    #[test]
    fn names_and_task_context_have_no_isolation_marks() {
        let strings = Strings::english();
        let assistant = "Nuage {青}";
        let task = "誕生日 — {plans}";
        assert_eq!(strings.assistant(assistant), assistant);
        for (shown, name) in [
            (strings.back_to_kumo(assistant), assistant),
            (strings.focus(task), task),
        ] {
            assert_eq!(shown.matches(name).count(), 1, "{shown:?}");
            assert!(
                !shown.contains(['\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}']),
                "{shown:?}"
            );
        }
    }

    #[test]
    fn the_deletion_note_never_names_the_task_and_the_dialog_says_names_stay() {
        let strings = Strings::english();
        assert_eq!(strings.get(Text::ThreadDeleted), "You deleted a task.");
        assert_eq!(
            strings.delete_body("Cloud"),
            "This removes the task and its drawings from this PC. It can't remove issues you \
             already filed on GitHub, or what your model provider keeps under its own terms. \
             Cloud keeps a note that a task was deleted. Anything already in Cloud's \
             conversation stays, including names it used."
        );
    }

    #[test]
    fn issue_history_fills_the_title_without_interpreting_it() {
        let title = "Fix {layout} — 窓";
        let shown = Strings::english().issue_title(title);
        assert_eq!(shown.matches(title).count(), 1, "{shown:?}");
    }

    #[test]
    fn the_frame_rate_shows_its_fraction() {
        let strings = Strings::english();
        for (fps, expected) in [(72.0, "72"), (28.8, "28.8"), (170.0 / 3.0, "56.7")] {
            let shown = strings.frame_rate(fps);
            let numbers: Vec<_> = shown
                .split(|c: char| !c.is_ascii_digit() && !matches!(c, '.' | '-'))
                .map(|word| word.trim_end_matches('.'))
                .filter(|word| word.bytes().any(|byte| byte.is_ascii_digit()))
                .collect();
            assert_eq!(numbers, [expected], "{shown:?}");
        }
    }
}
