# ChatGPT accounts

Open the dock's **Settings…**, then **Accounts**. Choose **Continue with ChatGPT** to sign
in using your browser. Finish there, then return to the app. **Cancel** stops waiting for the
browser; once you've finished there, the sign-in completes even if you press Cancel.
**Open again** replaces the waiting sign-in attempt.

Closing Settings cancels a ChatGPT or Claude Code sign-in you started there that hasn't
finished, however Settings closes: for example the close button, Esc, closing its window with
Alt+F4, a double-tap of the shortcut, opening Tasks, moving the dock, starting to hold the
shortcut to talk, pressing **Settings…** again, or onboarding opening.
Switching to your browser or to Claude Code's window doesn't close Settings. A sign-in you
started from chat isn't cancelled. Onboarding's account step offers the same sign-in buttons, and
closing that window cancels a sign-in it started the same way.

The connected account shows its email, when provided, and **Using ChatGPT plan** when plan
use is enabled. If plan use is off, **Enable** asks for permission in your browser. If the
account or workspace can't use its plan here, the panel says so. **Manage usage** opens
ChatGPT's public usage page in your browser.

**Retry** tries a temporary failure again. **Sign in again** means your session ended and
needs a new browser sign-in. If another Windows session owns the account, close its copy of
the app, then use **Try again**. If the background process disconnects, account controls
wait until it reconnects and reports the current state.

If earlier sessions still need to end, new sign-in stays unavailable. Choose **Retry**;
the panel separates the immediate recovery from the expiry and ChatGPT settings help.

## Check a saved sign-in

If the app can't read your saved ChatGPT sign-in, Settings → Accounts and the onboarding
account step say why: part of it wasn't found, its format wasn't recognized, it couldn't be
read, or it changed. The app doesn't use the account while the saved sign-in is unavailable.
This doesn't mean it was permanently lost.

Choose **Check again** to reread the saved sign-in on this computer. The panel shows when
the check is running and reports the result. This check doesn't open a browser, contact
OpenAI, or delete or replace the saved sign-in. It's separate from **Retry** and **Sign out…**.
After a successful local check, choose **Load models** if shown to contact ChatGPT and resume
using your plan. If the app couldn't verify which saved sign-in to check or it changed, the
panel doesn't offer **Check again**. Restarting checks the current sign-in as part of normal
startup, which may also run account maintenance.

While part of the saved sign-in is missing, signing in again won't reconnect ChatGPT, even
if **Check again** isn't available. This happens when Kumochi's files are copied from another
computer. Choose **Forget saved sign-in** and confirm to remove what's left of it here. Then
choose **Sign in** to connect again. Your tasks and conversations stay, and the account that
signs in next can use them and the permissions you gave before. If another account you've already connected has an
available model, choose it in **Settings → General** to keep working.

## Sign out

**Sign out…** asks first. **Cancel** or Escape leaves the account alone. Confirming stops
account use, tries to end its session at OpenAI, and removes its saved sign-in from Windows
Credential Manager. Tasks aren't deleted. If plan use wasn't available, sign-out also removes
the app registration; signing in again registers the app anew. Switching to a different
ChatGPT account isn't supported yet: an ordinary sign-out keeps the registration.

If Credential Manager refuses part of sign-out, the account stays unused and a warning
remains. **Retry** tries now; the app also tries at each start. If the sign-out couldn't be
recorded at all, the warning explains that restarting before Retry works signs the account
in again. Don't treat that warning as a completed sign-out.

Local cleanup and OpenAI's confirmation are separate. If OpenAI hasn't confirmed yet, the
panel says so. After local sign-out finishes, it may still say OpenAI didn't confirm that
the session ended. You can also disconnect the app in ChatGPT settings.
The panel labels the local risk **On this computer** and an unconfirmed remote outcome
**At OpenAI**. A cleanup waiting for Retry says **Sign-out needs attention**.

Your sign-in is held in the system credential store, never in the settings file. Development
builds use their own account storage, separate from an installed copy.

## Turning off Claude Code

Kumochi looks for an installed Claude Code when it starts. To stop that, add this to
`config.toml` in `%APPDATA%\Kumochi` and restart Kumochi:

```toml
[claude_code]
enabled = false
```

Turning it off doesn't start a sign-out or deletion. If a previous Disconnect is still waiting
to delete Kumochi's Claude Code folder, Kumochi still tries to finish that cleanup at startup.

## Claude Code

Settings → Accounts shows Claude Code beside ChatGPT. Looking for Claude Code means discovery
is still running; **Connect…** becomes available only after an installation is found and signed
out. **Look again** retries discovery. An installation Kumochi can't use is shown with its
reason. If Claude Code doesn't start correctly, the question says so; update Claude Code or try
again.

Choose **Connect…** to review the guidance without starting sign-in. Kumochi shows this notice:
your Team or Enterprise organization's server-managed Claude Code settings, and any managed
settings files on this PC, apply to Kumochi's questions too. Kumochi can't see those settings.
Personal plans have no organization-managed settings.

Then choose **Connect Claude Code** to open Claude Code's own window. If it asks how to sign in,
choose **Claude account with subscription**, not the Anthropic Console API option. If your
browser doesn't open, open the link shown in that window yourself, sign in and authorize access.
Copy the code from the page,
paste it into the Claude Code window, and press Enter. This paste-code fallback is the expected
path for now (OSC-244); Kumochi never reads or relays the link or code. During sign-in, Claude
Code runs with your own Windows profile folders so it can open your browser, so it may leave its
own logs or cache there, for example under `%LOCALAPPDATA%`. Disconnect removes only Kumochi's
Claude Code folder.

A Console or API-key sign-in chosen in Claude Code's window also works. It's kept inside
Kumochi's Claude Code folder too, and Disconnect removes it.

Sign-in stops after five minutes. **Cancel** stops it sooner; if a sign-in was already saved,
Cancel does not sign it out. **Disconnect Claude Code** asks for confirmation, signs Claude Code
out of Kumochi, and removes Kumochi's Claude Code folder. Your other apps' sign-ins are not
changed.

**Cleanup pending** means removing the folder has not finished. Choose **Look again** to retry
that cleanup without another confirmation; Kumochi also retries at startup.

**In use** can mean another Kumochi session is using Claude Code. Close that session, then choose
**Look again**. **Unavailable** means Kumochi cannot start Claude Code work; restart Kumochi
before trying again.

## Pictures with Claude Code

Kumochi works with any version of Claude Code you have installed, and every Claude Code model it
lists can take pictures. With **Kumo can see what you see** on in **Settings → Privacy**,
releasing a screen hold sends a picture of the display under your pointer with your words to the
Claude Code model you chose. If your version of Claude Code can't take it, that question fails;
update Claude Code or try again.

The picture goes through Claude Code, a local process on your computer. Kumochi passes it on
standard input, not on the command line, and doesn't save it in chat history. Claude Code may keep
a copy in the question's private temporary folder, which Kumochi tries to remove once the process
stops; that cleanup can be delayed or fail. Kumochi can't guarantee what copies Claude Code or its
provider keep.

## Anthropic API key

Settings → Accounts also has an **Anthropic API key** row. Copy a workspace-scoped API key from
the Anthropic Console, then choose **Paste and check key**. Kumochi reads only the text on your
clipboard and saves the key in Windows Credential Manager. It checks the key with Anthropic when
you paste it and each time Kumochi starts. Anthropic bills your account for model usage.

Once Anthropic accepts the key, the row says so and the key's models that Kumochi knows how to
use appear under **Model** in Settings → General. A model Kumochi doesn't know yet isn't listed,
so if Anthropic offers none Kumochi knows, the row still says Anthropic accepted the key and
**Model** offers no Anthropic model to choose. A saved default the key doesn't offer stays
selected by its id, as in Settings → General, and replies that would use it are refused.
Choosing a listed model makes it the default for Kumo and every task without a model of its own,
and their messages go to Anthropic with that key. Screen sharing is on by default. When you
release a screen hold, Kumochi sends a picture of the display under your pointer with your words
to the Anthropic model you chose, if the key's current model list says it accepts pictures.
To stop sharing pictures, turn off **Kumo can see what you see** in **Settings → Privacy**.
If the picture can't be included, Kumochi can still send the words on their own.
If the reply uses tools, Kumochi sends the picture again in each follow-up round, up to eight
pictured rounds in all. Anthropic bills for the picture each time it's sent.

**Check again** rechecks the saved key. **Retry** checks again when the saved state is unknown.
Pasting replaces any saved key before Anthropic checks the new one. Kumochi refuses some pastes
before saving anything, and the row says why: a Claude subscription token, an admin key or text
that isn't an Anthropic API key. If Anthropic declines a saved key when it checks it, for example
a key that needs a workspace header, the row says that instead.

One reply makes at most 17 requests to Anthropic, counting its tool rounds, any shortening of a
long conversation and the follow-up work after it. The 17th request can still finish the reply; a
reply that needs another one stops with an error instead. Follow-up work that would go past the
limit, such as naming the task or shortening its history, is skipped. Nothing retries it: a later
reply can run it if that reply leaves room, so until then a task can keep the title taken from
its first words and its history can stay unshortened.

**Remove key…** asks first. Confirming removes the key from Kumochi; it doesn't revoke the key at
Anthropic. Removing the key or replacing it stops a reply that is still using it. Tasks and
their history stay.

## If a profile is too old to erase

A profile made by an older version of Kumochi can't use Delete everything. Every copy of that
profile's folder holds the same records of its saved sign-ins, so Kumochi can't tell this copy's
sign-ins from another copy's. It deletes nothing and says the profile is too old to erase.

To start over, start a fresh profile:

1. If Claude Code is connected, choose **Disconnect Claude Code** and wait until it shows as
   disconnected. Its sign-in is a file inside the profile, so this removes it first.
2. Quit Kumochi.
3. Rename the `Kumochi` folders in `%APPDATA%` and `%LOCALAPPDATA%` where they are, for example
   to `Kumochi old`. Don't move or copy them to another drive or a synced folder.

The next start makes a new profile, which Delete everything can erase. The old profile's other
saved sign-ins stay in Credential Manager, and the new profile's Delete everything reports them
as connections left behind. If you know they're yours, the next section says how to remove them.

## If Delete everything leaves connections behind

Delete everything removes only the sign-ins this profile has a record of. A saved sign-in it has
no record for stays in place, and it reports that connections were left behind. That sign-in may
be one an older version saved, one left from before this profile's data was lost or moved, or
one that belongs to another Kumochi profile on this Windows account. Kumochi can't tell which,
so it can't tell you whose it is either.

If another Kumochi profile on this Windows account, for example a copy in another folder, still
has connections you want to keep, leave the entries as they are: Delete everything stays
incomplete, but nothing of the other profile's is lost.

If you know the remaining sign-ins are yours, for example because this is the only Kumochi
profile you've used on this Windows account, you can remove them yourself:

1. Quit Kumochi.
2. Open Control Panel → Credential Manager → Windows Credentials.
3. Under **Generic Credentials**, find entries with exactly one of these name forms:
   - `Kumochi/gen/`, then a kind, 32 letters and digits and a number, such as
     `Kumochi/gen/anthropic/0123456789abcdef0123456789abcdef/0`
   - `Kumochi/host` or `Kumochi/signout`
   - `Kumochi/chatgpt` or `Kumochi/revoke`, alone or followed by more, such as
     `Kumochi/chatgpt/0/3`
   - `anthropic-key.Kumochi` or `anthropic-key-staged.Kumochi`
4. Expand each one and choose **Remove**. Leave every other entry alone.
5. Start Kumochi and choose Delete everything again.
