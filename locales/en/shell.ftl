# The shell's text. Product names come from the constants file, never from here.

# Shell

status-connecting = Starting…
status-connected = Ready
status-reconnecting = Reconnecting…
status-failed = Can't reach Kumochi's background process.
status-output-unavailable = Couldn't confirm that speech stopped. Restart the app to reconnect.
status-store-full = Credential Manager is full. Free some entries, then choose Retry.
action-retry = Retry
action-stop = Stop
action-quit = Quit
action-open-app = Open { $app }
action-chat = Chat…

# Dock

dock-position = Dock position
dock-tooltip = { $app } · { $state }
# The position grid and tray reuse these captions for the nearest named position.
position-top-left = Top left
position-top-center = Top center
position-top-right = Top right
position-middle-left = Middle left
position-center = Center
position-middle-right = Middle right
position-bottom-left = Bottom left
position-bottom-center = Bottom center
position-bottom-right = Bottom right
dock-error = Check settings
dock-brain-error = Needs attention
kumo-ready = Ready
kumo-listening = Listening
kumo-speaking = Speaking
kumo-thinking = Thinking
kumo-working = Working
kumo-done = Done
kumo-needs-you = Needs you
kumo-failed = Something failed
kumo-offline = Offline
kumo-quiet = Quiet
peek-voice-off = Voice off
peek-voice-configured = Voice configured
peek-voice-not-installed = Voice not installed
peek-voice-unavailable = Voice unavailable
peek-default-model = Default: { $model }
peek-shortcut-failed = { $app } can’t hear your shortcut.
peek-check-shortcut = Check your shortcut settings.
peek-check-connections = Check your connections.
peek-keyboard-open = Double-tap the shortcut, or choose Open { $app } in the notification area menu.
peek-keyboard-retry = Choose Retry in the notification area menu.
peek-store-full = Credential Manager is full.
peek-reply-failed = The reply failed.
peek-chatgpt-signed-out = ChatGPT is signed out.
peek-chatgpt-limit = Your ChatGPT plan is used up for now.
peek-anthropic-key-rejected = Anthropic turned my key down.
peek-claude-signed-out = Claude Code is signed out.
peek-model-unavailable = This conversation’s model is unavailable.
peek-connection-needed = I need a connected model to answer.
peek-task-running = Task still running
peek-example-task = Example task
peek-example-model = Example model
peek-pair = { $lead } · { $detail }
carry-perch-on = Drop on { $app }
carry-perch-untitled = Drop on this app

# Turns

recovery-sign-in = Sign in
dismiss-notice = Dismiss
chat-live-cut = Earlier streamed text isn't shown here.
chat-empty = Start a conversation.
chat-fixture-engine = Fixture mode
chat-loading = Loading messages…
chat-history-failed = Couldn't load messages. Try again.
turn-busy = Still answering earlier messages. Try again in a moment.
another-task-working = Another task is working. Wait for it to finish or stop it first.
turn-offline = Not sent: the background process isn't connected.
turn-too-long = That message is too long to send.

# Tasks

threads-title = Tasks
action-threads = Tasks…
action-new-thread = New task
threads-search = Search tasks
threads-empty = No tasks yet. Start a new task.
threads-search-empty = No matching tasks.
thread-gone = This task is no longer available.
thread-select = Select a task to read its messages.
thread-cut = This message was shortened.
thread-older = Older messages
threads-close = Close
thread-user = You
thread-assistant = { $assistant }
thread-no-visual = Drawing step
thread-drawing-shown = Drawing shown on screen
thread-issue-title = Issue: { $title }

# Saved issue states never authorize a send without explicit confirmation.
issue-loading = Loading saved issue
issue-unavailable = Saved issue unavailable
issue-details-loading = Loading saved details…
issue-details-unavailable = The saved details aren't available in this view.
issue-read-only = Saved details stay unchanged. Filing requires your explicit confirmation.
issue-consent-title = File this issue on GitHub?
issue-consent-open = Review to file…
issue-dismiss = Dismiss
issue-check-again = Check again
issue-replacement = This saved destination or approval isn't usable. Dismiss this draft and ask for a replacement after connecting the intended account and repository. This draft won't be retargeted.
issue-list-repositories = Open Settings → Accounts and select Refresh to check this repository.
issue-pending = Waiting for this action's result…
issue-queue-failed = The action wasn't queued. Try again when connected.
issue-action-unavailable = This action couldn't be completed. Review the saved details before trying again.
issue-review-pending = Saving a fresh review…
issue-review-not-saved = The review couldn't be saved. Nothing was sent to GitHub. Restore storage, then explicitly review again.
issue-review-capacity = Other reviews are open or finishing. Finish or cancel one, then review again.
issue-attempt-not-saved = The confirmed outcome couldn't be saved. GitHub may have received this issue. Do not file it again.
issue-refusal =
    { $reason ->
        [approval] The approval changed. Review the current saved details before trying again.
        [content] The saved details changed. Review them before trying again.
        [connection] GitHub isn't connected. Reconnect before trying again.
        [account] This draft belongs to another account. Dismiss it and ask for a replacement; it won't be retargeted.
        [repository] This draft's repository isn't available. Dismiss it and ask for a replacement; it won't be retargeted.
        [busy] This action isn't available right now. Try again after the current work finishes.
        [thread] This draft's thread is no longer available.
       *[unresolved] An earlier matching draft has an uncertain outcome. Resolve that draft before filing a replacement.
    }
issue-consent-consequence = Confirming asks to file this exact saved issue using the bound GitHub account and repository. GitHub will interpret mentions, links and Markdown in this text. A queued decision does not mean an issue was filed.
issue-consent-cancel = Cancel
issue-consent-confirm = File issue
issue-duplicate = More than one issue may exist on GitHub.
issue-repository-unbound = Not selected
issue-account-unbound = Not bound
issue-details =
    Repository: { $repo }
    Bound account: { $account }

    { $body }
issue-status-draft = Draft
issue-status-sending = Preparing or sending
issue-status-filed =
    Filed #{ $number }
    { $confirmation ->
        [user] Confirmed by you.
       *[remote] Confirmed by GitHub.
    }
    { $url }
issue-status-failed =
    Not filed. No issue was created by this attempt.
    { $reason ->
        [connection] GitHub wasn't connected.
        [permission] The account didn't have permission.
        [repository] The repository wasn't found.
        [content] GitHub refused the issue's content.
        [rate] GitHub required a wait before another attempt.
        [network] The connection failed before sending.
        [preflight] The check before sending couldn't complete safely.
        [interrupted] The attempt was interrupted before sending.
       *[rejected] GitHub refused the attempt.
    }
issue-status-unknown =
    Outcome unknown. An issue may already exist on GitHub.
    { $lookup ->
        [none] No matching issue was visible; it may still exist.
        [several] More than one issue matched.
        [failed] The lookup failed or was incomplete.
        [unplaced] Candidate #{ $number } is not confirmed as this issue.
            { $url }
       *[pending] No completed lookup is available.
    }
issue-status-discarded =
    { $risk ->
        [possible] Dismissed. An issue may already exist on GitHub.
       *[none] Dismissed
    }
threads-offline = Reconnect to load tasks.
threads-search-too-long = That search is too long to send.
threads-failed = Couldn't load tasks. Close this panel and open it again to retry.
thread-delete = Delete
thread-delete-title = Delete this task?
thread-delete-body = This removes the task and its drawings from this PC. It can't remove issues you already filed on GitHub, or what your model provider keeps under its own terms.
thread-delete-cancel = Cancel
thread-deleting = Deleting…
thread-delete-failed = Couldn't delete the task. It's still here; try again.
thread-deletes-full = Wait for the other deletes to finish.
thread-delete-kumo = { $assistant } keeps a note that a task was deleted. Anything already in { $assistant }'s conversation stays, including names it used.
thread-deleted = You deleted a task.
action-back-to-kumo = Back to { $assistant }
action-switch-task = Switch to this task
action-rename-task = Rename
action-save-rename = Save
action-cancel-rename = Cancel
rename-empty = Enter a name.
rename-task-too-long = Use 80 characters or fewer.
rename-name-too-long = Use 24 characters or fewer.
rename-one-line = Use one line without control characters.
task-fallback = a task
task-focus = You're in: { $task }

# Settings

settings-title = Settings
action-settings = Settings…
settings-close = Close
settings-general = General
settings-accounts = Accounts
github-waiting = GitHub connections are unavailable. Waiting for the brain.
github-signed-out = Signed out
github-removing = Removing saved sign-in…
github-removal-failed = Signed out. Couldn't remove the saved sign-in. Retry removal before connecting again.
github-not-durable = Signed out. Couldn't save the removal. Retry before restarting, or the saved sign-in may return.
github-requesting = Connecting to GitHub…
github-awaiting = Enter this code on GitHub
github-connected = Connected
github-not-installed = Install the GitHub App on your repositories, then sign out and connect again.
github-needs-sign-in = Sign in again to use this GitHub account.
github-not-verified = Saved sign-in, not verified
github-check-again = Check again
github-connect = Connect
github-sign-in-again = Sign in again
github-refresh = Refresh
github-sign-out = Sign out
github-timeout = GitHub sign-in timed out. Connect again when you're ready.
github-failure = Couldn't complete the GitHub operation. Try again.
github-offline = Couldn't reach GitHub. Check your connection and try again.
github-credentials = Couldn't access the saved GitHub sign-in. Try again.
github-refused = GitHub refused that operation. Check the connection and try again.
github-unavailable = GitHub connection controls aren't available in this build.
github-provider = GitHub
github-configuration = Connecting is unavailable until this build has a registered GitHub App client ID. No token or client secret can be entered here.
github-saving-default = Saving the default repository…
github-default-retained = Couldn't save the default repository. The previous default is unchanged. Try again.
github-default-repository = Default repository
github-choose-repository = Choose a repository
github-empty-repositories = No repositories are available. Refresh to check the GitHub App's repository access.
github-unlisted-repositories = Repositories haven't been listed yet. Select Refresh to check.
github-truncated-repositories = This list is incomplete. Refresh before choosing a default repository.
github-verification = Open GitHub verification
github-copy-code = Copy code
github-code-expired = This code is no longer available. Cancel and connect again for a new code.
github-canceling = Canceling GitHub sign-in…
github-refreshing = Refreshing repositories…
settings-voice = Voice
speak-answers-aloud = Speak answers aloud
talk-back-busy = Finish or stop the current work, then try again.
settings-privacy = Privacy
voice-speech-input = Speech input
voice-spoken-replies = Spoken replies
voice-spoken-playback-unavailable = Spoken replies need an available audio output.
voice-spoken-replies-model = Phonon 31M (Q8) · Juniper · 65 MB
voice-spoken-replies-install = Install spoken replies
voice-spoken-replies-install-help = The first install turns on Speak answers aloud if you haven't saved a preference. An unchecked box on its own doesn't save an Off choice.
voice-spoken-replies-install-accessible = { voice-spoken-replies-install }. Downloads about 65 MB. { voice-spoken-playback-unavailable } { voice-spoken-replies-install-help }
voice-spoken-replies-retry = Retry spoken replies setup
voice-spoken-replies-retry-accessible = { voice-spoken-replies-retry }. May download about 65 MB again. { voice-spoken-playback-unavailable } { voice-spoken-replies-install-help }
voice-spoken-replies-unknown = Spoken replies status unavailable
voice-spoken-replies-verifying = Verifying spoken replies…
voice-spoken-replies-downloading = Downloading spoken replies…
voice-spoken-replies-loading = Loading or stopping spoken replies…
voice-spoken-replies-restart-required = Spoken replies unavailable. Restart the app.
voice-spoken-replies-restart-to-hear = Spoken replies are installed. Restart Kumochi to hear answers.
voice-spoken-replies-installed-failed = Installed · spoken replies unavailable
voice-spoken-replies-not-installed-failed = Not installed · spoken replies unavailable
voice-idle-policy = Unload speech input when idle
voice-idle-kept = Keep warm
voice-idle-15m = After 15 minutes
voice-idle-1h = After an hour
voice-idle-help = This preference applies when speech input is installed. It doesn't start recording or change spoken replies.
voice-status-unknown = Speech input status unavailable
voice-not-installed = Not installed
voice-verifying = Verifying speech input…
voice-downloading = Downloading speech input…
voice-loading = Loading or stopping speech input…
voice-ready = Installed · ready
voice-unloaded = Installed · unloaded
hold-preparing = Preparing speech input…
hold-to-talk = Hold to talk
hold-to-talk-help = Hold left Ctrl+Alt to speak, then release to send. Requires an installed speech input model.
hold-disabled = Hold to talk is off. Turn it on in Settings → Voice.
hold-listening = Listening…
hold-near-limit = Release soon. The microphone stops at 60 seconds.
hold-stopping = Stopping microphone…
hold-transcribing = Transcribing…
hold-thinking = Thinking…
hold-empty = No speech detected. Try again.
hold-cancelled = Speech input cancelled.
hold-unavailable = Speech input unavailable. Restart the app if the microphone stays active.
hold-microphone-unavailable = Microphone unavailable. Check microphone access and your input device, then try again.
hold-unconfirmed = Replies stay paused until the microphone is confirmed closed.
hold-failed = Speech input failed. Try again.
hold-no-connection = No account is ready to answer. Open Settings → Accounts to check or connect one.
hold-lost = Not sent. Hold to try again.
hold-lost-restored = Not sent. Your words are in the box.
hold-lost-picture = The picture wasn't kept.
hold-lost-pictured = { hold-lost } { hold-lost-picture }
hold-lost-restored-pictured = { hold-lost-restored } { hold-lost-picture }
screen-not-included-model = Screen not included: screen sharing isn't available with this model
screen-not-included-not-ready = Screen not included: the screen wasn't ready
screen-not-included-nothing-there = Screen not included: nothing under the pointer
screen-not-included-cant-share = Screen not included: that window can't be shared
screen-not-included-unreadable = Screen not included: something is drawn over the window under your pointer, so I couldn't tell which one you meant
screen-not-included-too-large = Screen not included: the window image was too large
screen-not-included-changed = Screen not included: the window changed
screen-not-included-turned-off = Screen not included: you turned screen sharing off
screen-history-attached = A screenshot of the window under your pointer may have been sent with this message. { $app } does not save the image in chat history.
show-screen = { $assistant } can see what you see
show-screen-help = When you let go of the shortcut, { $app } sends one screenshot of the screen your pointer is on, as it is, with your words to the model you're using. It sends it nowhere else and keeps no copy once the answer is done.
# Shown instead of show-screen-help only while the screen offer goes to Claude Code.
show-screen-help-claude-code = { $app } passes the picture to Claude Code on standard input, not on the command line, and does not save the image in chat history. It gives each question a private temporary folder and tries to remove it after the process stops. Cleanup can be delayed or fail. { $app } cannot guarantee what copies Claude Code or its provider retains.
show-screen-changed = Screen not included: the display changed
screen-not-included-picture-too-large = Screen not included: the screenshot was too large
screen-history-changed = Screen not included: it changed while the screenshot was being taken
# An unavailable offer doesn't identify a model.
screen-note-cant = Hold to talk can't include a screenshot right now.
screen-note-can = At this point, holding to talk could send a screenshot to { $model }.
marks-skipped = Marks skipped: your screen changed
# macOS Screen Recording access, asked for only from a press in the app's own window.
screen-access-title = Screen Recording
screen-access-explain = When you ask to share your screen, { $app } can include one screenshot with your request. macOS needs your permission first.
screen-access-request = Request Screen Recording access
screen-access-forward = This window needs to be in front first. Press the button again once it is.
screen-access-pending = macOS asks only once each time { $app } opens, so turn on { $app } in Screen Recording settings instead. Screen capture stays off until you do. If access still doesn't show after you allow it, quit and reopen { $app }.
screen-access-open-settings = Open Screen Recording settings
screen-access-path = System Settings → Privacy & Security → Screen & System Audio Recording (or Screen Recording if that's the label shown)
screen-access-granted = macOS allows Screen Recording for this app.
show-screen-history = A screenshot of your screen may have been sent with this message. { $app } does not save the image in chat history.
voice-restart-required = Speech input unavailable. Restart the app.
voice-installed-failed = Installed · speech input unavailable
voice-not-installed-failed = Not installed · speech input unavailable
voice-default-model = Parakeet TDT 0.6B v3 · int8
voice-install-model = Install model
voice-retry-model = Retry setup
voice-load-model = Load model
voice-cancel-setup = Cancel voice setup
voice-cancel-help = Applies to pending setup for all voice features. Some loading or finishing work cannot be stopped. Installed files are kept.
voice-cancel-accessible = { voice-cancel-setup }. { voice-cancel-help }
voice-request-pending = Waiting for the request answer…
settings-assistant-name = Assistant's name
settings-user-name = Your name
settings-user-name-help = Leave blank to unset.
settings-save-help = Press Enter, Tab, or click outside a name field to save it.
settings-field-saved = Saved
settings-field-unsaved = Unsaved
settings-version = Version and build
settings-copy-build = Copy version and build
settings-position-unavailable = Couldn't move the dock.
settings-taskbar = Also show { $app } in the taskbar
taskbar-add-failed = Couldn't add to the taskbar.
taskbar-remove-failed = Couldn't remove the taskbar button.
settings-max-frame-rate = Max frame rate
settings-frame-rate-automatic = Automatic
settings-frame-rate-now = Drawing at { $fps } frames a second on this display.
settings-default-model = Model
settings-model-on-connection = { $model } ({ $connection })
settings-models-not-listed = No models listed yet. Connect an account to choose one.
settings-saving = Saving…
settings-offline = Reconnect to change settings.
rename-busy = The assistant's name is still saving. Try again in a moment.
settings-unavailable = Couldn't send that change. Try again in a moment.
settings-not-saved = Settings not saved
error-settings-refused = Couldn't save that setting. Try again.
error-config-unreadable = Your settings file can't be read, so changes aren't saved. Repair or delete config.toml, then restart.

# Delete everything

erase-group = Your data
erase-title = Delete everything
erase-row-help = Remove this profile’s data from this computer.
erase-open = Delete…
erase-confirm-title = Delete everything in this profile?
erase-scope-history = { $assistant }’s chat, every task, and all their messages and drawings
erase-scope-connections = This profile’s saved connections, keys and Claude Code sign-in folder. { $app } tries to sign out with the providers that support it.
erase-scope-settings = Your settings and options, including the names you chose
erase-scope-logs = { $app }’s diagnostic logs
erase-outside = This won’t delete anything already sent to a provider, issues filed on GitHub, or exports and other files saved outside this profile. It won’t close your provider accounts or revoke your API keys.
erase-models-choice = Also remove downloaded voice models
erase-models-help = Leave unchecked to keep fully installed voice models.
erase-warning = This can’t be undone. Deletion can continue offline. You won’t be able to use this profile again until deletion finishes. { $app } will restart. If it doesn’t reopen, open it again.
erase-cancel = Cancel
erase-offline = Connect to the background process to delete this profile.
erase-in-use = Wait for the current operation to finish before deleting this profile.
erase-local-busy = The request wasn’t sent. Wait for the current operation to finish.
erase-unsent = Couldn’t send the request to the background process.
erase-requesting = Requesting deletion…
erase-busy = This profile is in use. Nothing was deleted. When the current work has finished, reopen { $app } to request deletion again.
erase-failed = Couldn’t start deleting this profile. Nothing was deleted.
erase-too-old = This profile was made by an older version of { $app } and can't be erased, so nothing was deleted. Start a fresh profile instead.
erase-old-help = Starting fresh leaves the old profile and its saved sign-ins in place. Deleting the new profile can stop on those sign-ins too.
erase-old-guide = How to start a fresh profile (opens in browser)
erase-restarting = Restarting { $app } to check this profile…
erase-erasing = Deleting this profile’s data…
erase-owed = You can’t use this profile until deletion finishes. If you quit, { $app } will try again when you open it.
erase-incomplete = Couldn’t finish deleting this profile.
erase-remaining = Still to clear or verify:
erase-rem-history = Chats, tasks and drawings
erase-rem-connections = Saved connections and keys
erase-rem-claude = Claude Code sign-in folder
erase-rem-settings = Settings and names
erase-rem-logs = Diagnostic logs
erase-rem-models = Downloaded voice models
erase-rem-other = Other profile files
erase-connections-help = A saved sign-in may belong to another profile. If { $app } can’t tell, it leaves the sign-in alone. You may return to this page every time you open the app. Only remove a sign-in yourself if you know it’s yours. If you’re unsure, leave it in place.
erase-connections-guide = What to do about remaining sign-ins (opens in browser)
erase-try-again = Try again
erase-retry-pending = Requesting another deletion attempt…
erase-maint-busy = Another deletion attempt couldn’t start. This profile’s deletion is still pending.
erase-opening = Opening the new profile…
erase-complete = This profile’s local data was deleted.
erase-complete-unconfirmed = This profile’s local data was deleted. Not all provider sign-outs were confirmed. You can check your sessions with your providers.
clear-chat-title = Clear { $assistant }’s chat
clear-chat-open = Clear…
erase-others-left = { $count ->
    [one] 1 other { $app } sign-in entry was left in Windows Credential Manager. This profile didn't create it, so it wasn't touched. It may belong to another copy of { $app } or an earlier install.
   *[other] { $count } other { $app } sign-in entries were left in Windows Credential Manager. This profile didn't create them, so they weren't touched. They may belong to another copy of { $app } or an earlier install.
}

# Onboarding

onboarding-title = Welcome to { $app }
onboarding-close = Finish later
onboarding-continue = Continue
# { $name } marks where the name input sits; text may come before or after it.
onboarding-welcome = Hi, I'm { $name }
onboarding-welcome-help = Call me something else if you like. You can change it later in Settings.
onboarding-user = What should { $assistant } call you?
onboarding-user-help = Optional. It's sent to the model you chat with, so { $assistant } can use it.
onboarding-accounts = Connect an account for { $assistant }
onboarding-accounts-help = Connect now or later in Settings.
onboarding-not-now = Not now
onboarding-plan = You're using your ChatGPT plan
# { $keys } marks where the shortcut's keys sit; text may come before or after them.
onboarding-shortcut = Double-tap { $keys } to chat with { $assistant }
onboarding-shortcut-help = Try it now: two quick presses of both keys open a typing box under the dock.
onboarding-finish = Finish
shortcut-keys = left Ctrl + left Alt

# ChatGPT accounts

accounts-provider = ChatGPT
accounts-waiting = Waiting for account status…
accounts-offline = Reconnect to manage your ChatGPT account.
accounts-use-plan = Use your ChatGPT plan
accounts-continue = Continue with ChatGPT
accounts-signed-out = Signed out on this computer
accounts-signing-in = Finish signing in with your browser
accounts-replace-help = Opening again replaces this sign-in attempt.
accounts-cancel = Cancel
accounts-open-again = Open again
accounts-busy = Account in use in another Windows session
accounts-busy-help = Close the other session's copy of the app, then try again.
accounts-try-again = Try again
accounts-check-again = Check again
accounts-saved-sign-in-recovered = Saved sign-in recovered
accounts-load-models = Load models
accounts-load-models-help = Load models contacts ChatGPT to get the models your plan can use.
accounts-checking-saved-sign-in = Checking the saved sign-in on this computer
accounts-saved-sign-in-missing = Part of the saved sign-in wasn't found
-accounts-missing-next-step =
    You can't reconnect ChatGPT by signing in while this part is missing.
    If another account you've already connected has an available model, choose it in { settings-title } → { settings-general } to keep working.
accounts-saved-sign-in-missing-help =
    { accounts-saved-sign-in-check-help }
    { -accounts-missing-next-step }
    If Kumochi's files were copied from another computer, choose { accounts-forget } in { settings-title } → { settings-accounts }, then sign in again.
accounts-saved-sign-in-missing-restart-help =
    { accounts-saved-sign-in-changed-help }
    { -accounts-missing-next-step }
accounts-saved-sign-in-malformed = The saved sign-in has an unrecognized format
accounts-saved-sign-in-unreadable = Couldn't read the saved sign-in
accounts-saved-sign-in-changed = The saved sign-in changed
accounts-saved-sign-in-changed-help = Restart Kumochi to check the current saved sign-in.
accounts-saved-sign-in-check-help = Check again only reads the saved sign-in on this computer. It doesn't open a browser or contact OpenAI.
accounts-identity = ChatGPT account
accounts-using-plan = Using ChatGPT plan
accounts-plan-off = Plan use is off
accounts-enable = Enable
accounts-unavailable = ChatGPT plan use isn't available for this account or workspace.
accounts-attention = ChatGPT needs attention
accounts-retry-help = Something temporarily failed. Retry to try the account again.
accounts-sign-in-again = Sign in again
accounts-session-ended = Sign in to ChatGPT again
accounts-manage-usage = Manage usage
accounts-sign-out = Sign out…
accounts-sign-out-title = Sign out of ChatGPT?
accounts-sign-out-body = This stops using your account now, tries to end its session at OpenAI, and removes its saved sign-in from Windows Credential Manager. It doesn't delete your tasks.
accounts-sign-out-registration = Signing out may also remove the app registration saved on this computer. If it does, signing in again registers the app anew.
accounts-sign-out-confirm = Sign out
accounts-forget = Forget saved sign-in
accounts-forget-title = Forget the saved ChatGPT sign-in?
accounts-forget-body = Part of the saved sign-in isn't on this computer, as when Kumochi's files are copied from another one. Forgetting it removes what's left here so you can sign in again. OpenAI may still list the old session. Your tasks and conversations stay, and whichever account signs in next can use them and the permissions you gave before.
accounts-forget-confirm = Forget
accounts-dialog-cancel = Cancel
accounts-signing-out = Signing out…
accounts-stopped = The app has stopped using this account.
accounts-cleanup-refused = Your saved sign-in may still be on this computer.
accounts-not-durable = Until Retry succeeds, restarting the app will sign you in again.
accounts-revocation-pending = OpenAI hasn't confirmed that the session ended yet. You can also disconnect this app in ChatGPT settings.
accounts-revocation-unconfirmed = OpenAI didn't confirm that the session ended. You can disconnect this app in ChatGPT settings.
accounts-earlier-revocation-unconfirmed = OpenAI hasn't confirmed that an earlier session ended. You can disconnect this app in ChatGPT settings.
accounts-send-failed = Couldn't send that account action. Try again.
accounts-local = On this computer
accounts-remote = At OpenAI
accounts-sign-out-needs-retry = Sign-out needs attention
accounts-cleanup-refused-help = The app stopped using this account, but Windows Credential Manager refused part of the sign-out. Retry tries again now; the app also retries at each start.
accounts-not-durable-help = The app stopped using this account for now, but couldn't record the sign-out. Choose Retry to finish.
accounts-backlog-lead = Still ending earlier ChatGPT sessions. A new sign-in can't start yet.
accounts-backlog-retry = Retry tries now. The app also retries the next time it starts.
accounts-backlog-expiry = An expired session is normally removed from this list about 32 days after it was added. If this computer's clock changed, restart the app with the right time first.
accounts-backlog-recovery = You can also disconnect this app in your ChatGPT settings.
error-sign-in-timed-out = Sign-in took too long. Try again.
error-sign-in-failed = Couldn't finish signing in to ChatGPT. Try again.
error-sign-in-other-account = That's a different ChatGPT account from the one this computer signed in with. Sign in with the same account.
error-browser-unavailable = Couldn't open your browser to sign in.
error-account-offline = Can't reach ChatGPT right now. Try again.
error-credentials-unavailable = Kumochi couldn't read or save your ChatGPT sign-in.
error-trust-store-unavailable = Couldn't load trusted certificates from Windows, so the app can't connect to ChatGPT safely.
error-unsupported-platform = This feature isn't supported on this platform.
error-plan-not-enabled = Plan use wasn't turned on. Enable it to use your ChatGPT plan.
error-account-misconfigured = ChatGPT didn't accept this app's sign-in. Trying again won't help.
error-sign-out-not-durable = Couldn't record the sign-out in the system's credential store. The account stays unused, but if the app restarts before Retry works, it will be signed in again.
error-session-ended = Your ChatGPT session ended. Sign in again to keep using your plan.
error-renewal-unconfirmed = ChatGPT didn't confirm your sign-in renewal. Sign in again to keep going.
error-plan-unavailable = This ChatGPT account can't use its plan in this app.
error-usage-limit = You've reached a ChatGPT usage limit for this app. Check your usage in ChatGPT settings.
error-account-refused = ChatGPT didn't accept this account for that request. Signing in again may help.
error-request-refused = That request couldn't be accepted. Trying again won't help.
error-live-budget-spent = The test request budget for this session is used up. Relaunch to reset it.
error-response-unreadable = The answer couldn't be read. Try again.
error-sign-in-needed = Sign in to ChatGPT to get an answer.
error-connection-needed = Connect an account in Settings to get an answer.
error-model-unavailable = This thread's model isn't available on your account. Pick another in Settings.
error-local-off = Models on this computer can't answer in this build yet.
error-local-unfinished = The request to the model on this computer didn't finish.
error-local-refused = The model on this computer didn't accept that request.
error-local-incomplete = The answer stopped at the model's length limit.
error-local-unreadable = The answer from the model on this computer couldn't be read.

# Anthropic

anthropic-title = Anthropic API key
anthropic-intro = Copy a workspace-scoped API key from the Anthropic Console.
anthropic-check-disclosure = Kumochi checks the key with Anthropic when you paste it and each time Kumochi starts.
anthropic-billing = Anthropic bills your account for model usage.
anthropic-paste = Paste and check key
anthropic-replace-note = Pasting replaces any saved key before Anthropic checks the new one.
anthropic-missing = No key saved
anthropic-saving = Saving key
anthropic-checking = Checking key
anthropic-saved = Key saved
anthropic-ready = Anthropic accepted the key
anthropic-rejected = Key not accepted
anthropic-unconfirmed = Couldn't confirm the key. Try again.
anthropic-check = Check again
anthropic-retry = Retry
anthropic-clipboard-invalid = Copy one API key as text, then paste it again.
anthropic-clipboard-too-long = That text is too long for an API key. Copy only the key and try again.
anthropic-save-failed = Couldn't save the key. Paste it again.
anthropic-save-unconfirmed = Couldn't confirm the save. Check the key before pasting again.
anthropic-removing = Removing key
anthropic-remove-pending = Removal not confirmed — retry
anthropic-remove-changed = The saved key changed. Review it before removing it.
anthropic-remove-open = Remove key…
anthropic-remove = Remove key
anthropic-remove-title = Remove this key from Kumochi?
anthropic-remove-body = This removes the key from Kumochi. It does not revoke the key at Anthropic.

error-anthropic-key-rejected = Anthropic didn't accept this API key. Check it and paste it again.
error-anthropic-key-format = That doesn't look like an Anthropic API key.
error-anthropic-key-subscription-token = This is a Claude subscription token. Paste an Anthropic API key instead.
error-anthropic-key-admin-key = Admin keys can't send messages. Paste an Anthropic API key instead.
error-anthropic-key-workspace-required = This key needs a workspace header. Paste a key scoped to a workspace instead.
error-anthropic-unreachable = Anthropic couldn't be reached. Check your connection and try again.
error-anthropic-rate-limited = Anthropic is limiting requests for this key. Try again in a moment.
error-anthropic-credit = Your Anthropic account is out of credit.
error-anthropic-answer-limit = The answer reached the limit Kumochi sets for one reply. Try asking for something shorter.

# Claude Code

error-claude-code-not-found = Claude Code isn't installed, or isn't where Kumochi looks for it.
error-claude-code-unsupported = Kumochi can't use this Claude Code install yet.
error-claude-code-signed-out = Claude Code isn't signed in. Connect it in Accounts.
error-claude-code-failed = Claude Code didn't start correctly. Update Claude Code or try again.
error-claude-code-budget = The Claude Code test request limit for this session is used up. Relaunch to reset it.
error-claude-code-cleanup-pending = Disconnecting Claude Code isn't finished yet. Kumochi keeps retrying.
error-claude-code-unavailable = Claude Code is unavailable. Restart Kumochi before trying again.
error-claude-code-busy = Claude Code is still finishing an earlier question. Try again in a moment.
error-claude-code-draw-as-text = The drawing came back as text instead of being drawn. Try asking again.
claude-provider = Claude Code
local-provider = This computer
claude-review = Connect…
claude-connect = Connect Claude Code
claude-disconnect = Disconnect Claude Code
claude-find = Look again
claude-policy-notice = Your Team or Enterprise organization’s server-managed Claude Code settings, and any managed settings files on this PC, apply to Kumochi’s questions too. Kumochi can’t see those settings. Personal plans have no organization-managed settings.
claude-before = A Claude Code window will open. If it asks how to sign in, choose “Claude account with subscription,” not the Anthropic Console API option.
claude-during = Continue in the Claude Code window. If it asks how to sign in, choose “Claude account with subscription,” not the Anthropic Console API option.
claude-fallback = If your browser doesn’t open, open the link shown in that window yourself, sign in and authorize access. Copy the code from the page, paste it into the Claude Code window, and press Enter.
claude-deadline = Sign-in stops after five minutes. You can cancel it or try again afterwards.
claude-disconnect-body = This signs Claude Code out of Kumochi and removes Kumochi’s Claude Code folder. Your other apps’ sign-ins are not changed.
claude-status-waiting = Waiting for Claude Code status…
claude-status-finding = Looking for Claude Code…
claude-status-not-found = Claude Code was not found.
claude-status-off = Claude Code is turned off in config.
claude-status-out = Claude Code { $version } is signed out.
claude-status-ready = Claude Code { $version } is ready.
claude-status-signing = Signing in…
claude-status-cleanup = Cleanup is pending. Choose Look again to retry removing Kumochi’s Claude Code folder.
claude-status-in-use = Another Kumochi session is using Claude Code. Close that session, then look again.
claude-status-unavailable = Claude Code is unavailable. Restart Kumochi before trying again.
claude-status-unsupported =
    { $reason ->
        [shim] This Claude Code installation is a wrapper or shim, not the native executable.
       *[store] This build cannot use Claude Code’s sign-in store.
    }

# Voice

error-voice-no-space = There isn't enough free disk space to install voice.
error-voice-download = Voice couldn't be downloaded. Check your connection and try again.
error-voice-corrupt = A voice file didn't match what Kumochi expected, so it wasn't used.
error-voice-storage = Kumochi couldn't read, write or delete its voice files.
error-voice-load = Voice couldn't start.
error-voice-model-path = The speech model folder goes through a link or network location, or has unsafe permissions. Use an ordinary local folder.
error-drawing-replacement-failed = The replacement couldn't be drawn. Your previous drawings were removed.
error-drawing-not-returned = No drawing came back.
error-screen-unavailable = The screen is no longer available, so this turn was stopped.
error-screen-picture-stopped = Kumochi can no longer confirm that this model can receive screenshots, so it stopped this answer. The screenshot may already have reached the model.
error-screen-connection-changed = Claude Code's connection changed during this answer, so it was stopped. The screenshot may already have reached the model.
error-voice-unavailable = Voice can't be installed, loaded or removed right now.
