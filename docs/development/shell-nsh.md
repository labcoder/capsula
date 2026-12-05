# The NativeShell shell

`crates/shell-nsh` (package `kumochi-shell-nsh`) is the shell Kumochi is moving to: the same
job as the GPUI shell in `crates/shell`, built on NativeShell instead of GPUI. For now it starts
the way the GPUI shell does, holds the same lock and log, links to its brain and follows the link's
state in a NativeShell app with a hidden window, which it binds by role. It draws nothing and plays
nothing.

It is not the app that ships. Kumochi's shell binary stays `kumochi`, built from the GPUI
shell. The Mac Dev bundle (`cargo xtask mac-bundle`) and the third-party notices both select
`-p kumochi-shell -p kumochi-brain`, so neither includes this crate. This crate builds a
separate binary, `kumochi-nsh`, so both shells can share one target folder. It is a workspace
member but not a default member: at the workspace root, a plain `cargo build` or `cargo test`
leaves it out, and `-p kumochi-shell-nsh` or `--workspace` includes it.

CI checks this crate in its own steps and leaves it out of the shared gates with
`--exclude kumochi-shell-nsh`. Cargo unifies features across every package one command
selects, so the shared gates then resolve without NativeShell's feature requests. A local
`--workspace` command still selects both shells and unifies their features.

Until it replaces the GPUI shell, it refuses the release identity: a build of `kumochi-nsh`
with the release identity exits with code 69 (unsupported) before it does anything, so it can
never touch an installed Kumochi's folders, pipe, lock or credentials. Builds with the Dev or
Gate identity pass this check, including a release-profile build with
`kumochi-protocol/gate-identity`; on Windows a build with no flags runs, since the flag is
optional, and off Windows every build exits 69. The refusal, and its test, go away when this
shell takes over.

## Staging it beside a brain

The brain admits only the shell named `SHELL_EXE` (`kumochi.exe`) beside its own executable, and
the shell checks the brain's full path too, so `kumochi-nsh` can't pair with a brain from its
build folder. `stage-nsh`, on Windows only, prepares a folder with those names, where the shell's
link (below) can reach its brain.

As the gate identity only, it builds `kumochi-shell-nsh` and `kumochi-brain` as one debug Gate
build, creates the new folder, copies the shell in as `kumochi.exe` and the brain as
`kumochid.exe`, and checks each copy as the gate tools check their images
([gate identity](gate-identity.md#starting-a-gate-tool)). Before building, it refuses a folder
that already exists or whose parent doesn't. It checks both built images before it makes the
folder, so a pair that doesn't fit leaves nothing behind. It launches neither image. It never
writes over a file, and it holds the new folder open while it copies, so the folder can't be
renamed or removed until they are done. It expects a parent folder that nothing else is changing
while it runs. It removes nothing either: if a copy fails, the folder stays and the error says it
is incomplete. On success it prints the folder. One build selects both packages, so the brain's
dependencies resolve with NativeShell's feature requests.

```bash
cargo run --release --package xtask --features kumochi-protocol/gate-identity -- stage-nsh <new-folder>
```

## Start-up

On Windows, `main` goes in this order:

1. The release identity exits 69, as above.
2. It reads the flags and keeps the result.
3. `platform::start` calls `kumochi_shell_core::startup::start`, the GPUI shell's own
   start-up. It admits the lock's folder and name, which can create the product folders; a
   refusal exits 1 without opening the daily log or taking the session lock. Then it starts the
   log (a failure exits 1), logs bad flags once as `invalid launch flags` with the parser's fixed
   text (exit 1), and takes the lock. A lock another shell holds logs `another shell is running
   in this session` and exits 0.
4. It arms the backstop (below), before anything else can block.
5. It logs `shell started` with the build, the identity and the edition.
6. `platform::run` runs the app, whose root starts the link.

Off Windows, `platform::start` exits 69 (unsupported) at step 3, before anything is admitted,
opened or logged: there's no NativeShell backend here for other systems yet.

**One lock and one log.** It uses the GPUI shell's `SHELL_LOCK` and `SHELL_LOG` on purpose: the
two shells will own the same session. For the same edition, data folder and session, once
start-up succeeds, they exclude each other (whichever starts second exits 0), and they write one
daily log file.

**The flag.** `--quit-after-ms=<n>`, from 1 to 120000 milliseconds (shell-core's
`quit_after_ms`), at most once, is optional: the brain relaunches a lost shell with no flags, and
the link is now a way to quit. A repeated or out-of-range value, or any other argument, is refused
with fixed text and exit 1; no argument value reaches the log or an error.

**The typing opener.** A Gate build (`GATE_IDENTITY`, the `kumochi-protocol/gate-identity`
feature) also takes `--open-typing-after-ms=<n>`, the same range, at most once: that long after the
root mounts, it sends the pump the one explicit request to type, the one a later shortcut will
send. Any other build refuses it as an unknown flag.

## The app

The Rust app root owns the link and quit tasks. NativeShell's host stays hidden; the root declares
a separate `window()` with id `main` for the dock's invisible marker and line (both below).
The root grants NativeShell only app lifecycle and its three windows, including the overlay
capability required for the dock's click-through. The typing panel is the second window, and the
app window ([Delete everything](#delete-everything)) the third.
The dock starts hidden, with no taskbar entry,
under the app id `SHELL_APP_ID` (`ai.kumochi.dev.shell`, `ai.kumochi.gate.shell`; release's
`ai.kumochi.shell` stays unused while it's refused) and the title `DISPLAY_NAME`. NativeShell's
image cache is off. The root runs on NativeShell's engine thread and does everything below in its
own tasks there, and hands anything that waits to the blocking pool. If the dock fails to open,
its bind refuses rather than treating the hidden host as the dock. Mounting alone doesn't disarm
the backstop: only an open connection does.

This crate writes no log on the engine thread, since a log write can block and the engine thread
still has work that frees the lock. Its logs there are written on the blocking pool: a link that
couldn't start, a refused scene refusal, `the hidden window's bind answered` and `the hidden
window's marker or proxy was destroyed before its binding retired` (both below).
The dock's proxy and hit mask return typed cleanup failures. The root records them on the
blocking pool (operation and Win32 code, where available), through a route that outlives the
link pump. The retire barrier drops the root's sender, but a dock held by a nested placement
keeps its sender through teardown. Ordered quit waits for the single consumer to finish its
last write within the same deadline. Incomplete construction releases whatever it acquired
and reports secondary cleanup failures to the same owner.
The core tray logs fixed diagnostics, with Win32 codes for native cleanup errors. None takes
the tooltip, a label or any other text. The tray's own notes in this crate (`the tray refused the icon`, `the
tray icon couldn't be added back` and `the tray menu failed`) go to the pump as fixed text and are
written on the blocking pool, as is `a retry is already pending`, since the Retry runs there.

## Theme and tokens

The theme is `crates/shell-nsh/theme.json`, compiled in, in the shadcn `cssVars` form NativeShell
reads: `theme` holds what both looks share, `dark` is Dusk and `light` is Day. On the main
thread, before `run_app`, `platform::run` reads it with `nsh-base`'s `Theme::from_json_lenient`
(`ui::theme::tokens`) and gives the root its tokens and the appearance of `Look::default()`,
Match system. If the file isn't JSON, the root keeps NativeShell's default tokens and the shell
logs `can't read the theme; drawing with NativeShell's default`.

Code names a token and never writes a raw colour, length or timing:

- NativeShell's own tokens (`background`, `foreground`, `card`, `primary`, `border`, `radius`
  and the rest of shadcn's names) are fields of `nsh_base::theme()`, with no wrapper.
- The colours the theme adds are named by `ui::theme::Tone` and its lengths, in points, by
  `ui::theme::Size`; each has its name in the file as `token()`. The first surface adds their
  readers, and decides what a token the theme lacks reads as.
- The look a person picks is `ui::theme::Look`: Match system, Dusk or Day.
- The springs are `ui::motion`'s `window` and `kumo`, each a response (how
  long one swing would take undamped) and a damping ratio, made by NativeShell's
  `Spring::new(response).damping_ratio(ratio)`.

A token is named for its role, never its look or the component that first used it
(`attention`, not `peach`). Dusk and Day define the same names. A new need adds its token to the
file and to `Tone` or `Size` first, then uses it. Tests fail when NativeShell's reader reports
leaving something out, when a value in the file isn't text, when the file and the code don't
list the same names, or when Dusk and Day don't define the same names. They check a sample of
values against the design, not every one.

The dock's pill takes the opaque `background` and Kumo's five tones draw the cloud on the peek.
The dock follows the system appearance.

### The backdrop

The peek and the Chat panel are one view, `ui::card::ground`, which grows along the reveal. What
it asks for is `ui::theme::Backdrop`: Blurred, the default, or Solid.

- **Blurred:** the `glass` tint over NativeShell's per-view Windows backdrop
  (`windows_backdrop`), a host backdrop brush placed under the view's box and corners.
- **Solid:** the opaque `background`.

Both get a one-point `border` hairline. The pill stays `background`. The composer's placeholder
is three quarters of `foreground`: composited from the tokens, `muted-foreground` comes to about
4.1:1 on Dusk glass over a white desktop.

The root owns three values:

- `requested`: the person's choice. Today only a Gate preset's `solid` option writes it. The
  live preference, its storage and the Backdrop choice in the panel belong to the theme
  preference work.
- `drawable`: the richest backdrop the system can draw now. It starts at Solid.
- `backdrop`: `requested.within(drawable)`, which the ground reads.

The ground's colour and its backdrop are reactive props, so a change repaints an open peek or
panel in place.

`platform::windows::backdrop` feeds `drawable`:

- It does nothing before Windows 11 (build 22000), the floor NativeShell keeps for the brush.
- Otherwise it subscribes to `UISettings.AdvancedEffectsEnabledChanged` (Settings → Personalization
  → Colors → Transparency effects) on the UI thread, then reads the setting once.
- Each change re-reads the setting. One lock keeps the reads and sends in order.
- It sends `NativeEvent::Drawable` down the shell's native channel. `Shell::native` hands
  `Next::Drawable` to the root only on a change, and never once a quit is accepted (the tray's
  Quit, or the link marked quitting by a close press).
- A watch that can't start (no `UISettings`, or the subscription refused) leaves the dock Solid
  and hands the UI thread's failure back for the engine to log as one fixed line. A read that
  fails later sends Solid.
- An accepted quit queues the unsubscribe on the UI thread at once, before the binding's retire,
  whose barrier a timeout skips.

```mermaid
flowchart LR
    W[UISettings change] -->|WinRT callback, under the lock| N[NativeEvent::Drawable]
    N --> S[Shell::native]
    S -->|on a change, not after a quit| E[Next::Drawable]
    E --> R[root: drawable.set]
    Q[requested] --> X[backdrop]
    R --> X
    X --> G[card::ground: tint and backdrop]
```

Blurred is a request, not a result. If NativeShell can't make or place the blur, it logs once,
stops trying for that window and tells the app nothing. The ground then shows the tint over
unblurred content.

At rest the reveal has no bounds, so the ground is hidden and no view asks for the blur.
NativeShell then drops the brush, and nothing in the panel-sized overlay is blurred.

While the ground shows Blurred, NativeShell redraws the whole overlay each frame instead of only
what changed, since it finds the backdrop's place by drawing the views. It places the blur after
the swap chain presents, and starts a fresh placement list for each such frame: one allocation a
frame inside NativeShell, not in Kumochi. That costs something while the peek or panel is open,
not at rest.

Keep the ground a plain sibling with uniform corners. A filter, a blend mode, an offscreen
transition or a rounded clip around it would lose the blur or let it show past the corners.
There's no `BoxShadow` on it: a shadow would be re-baked for every size the reveal passes
through.

Measured on Rez (Gate release builds of main before the ground and of this change, 2,560 by
1,440 at 144 Hz and 100%, transparency effects on, under the measuring lock, 2026-12-05; base,
Solid and Blurred interleaved, two 38-second launches a case, the last 30 seconds counted;
other processes used 2.3 to 5.5% of the machine, a pair at most 2.8 points apart):

| Case | Shell CPU, base / Solid / Blurred | GPU 3D, this process | GPU 3D, DWM |
| --- | --- | --- | --- |
| Rest (the pill) | 0.27 / 0.27 (Blurred build) | 0.00 | 0.00 |
| Working peek, open | 10.7 / 10.6 / 10.8% | 0.45 / 0.46 / 0.48% | 0.15 / 0.15 / 0.29 to 0.33% |
| Chat, just opened | 0.83 / 0.83 / 0.88% | 0.02 / 0.02 / 0.02% | 0.02 / 0.02 / 0.40 to 0.41% |

Shell CPU is the process's cycle count over the 30 seconds, as a share of one core at its
3.7 GHz base clock; Windows' process times can't be used here, since their 15.6 ms ticks beat
against the 48 fps frames. So Blurred costs DWM up to 0.4 points of its 3D engine while the
peek or Chat is open, and this process under 0.2% of a core and 0.03 points of its 3D engine;
Solid costs nothing measurable. Not measured: presents and missed refreshes (PresentMon needs
rights the measuring session lacked), DWM's CPU, and the allocations above.

## The link and the pump

When it mounts, the root starts the scene dropper (`kumochi_scene::deferred`), then shell-core's
link with `link::prepare` and `LinkStart::spawn`, the same link the GPUI shell runs, on its own
threads. It uses `AudioSession::Legacy` and never announces an audio output, so the brain makes no
speech for it, and it gives the empty text profile (`DrawingText::default()`); the drawing
owner's profile (below) replaces it when drawings switch on. The event channel is
unbounded and always drained, since a Legacy admission can poll a full receiver forever. The link
holds the only event sender, so the channel ends when the link does. If the dropper, `prepare` or
`spawn` fails, the shell asks the quit and logs `can't start the link` from the blocking pool.

The pump (`shell.rs`) is one task that takes the link's events in order, in batches
(`link::batch`), and hands each to a plain reducer, `Shell`, which holds the open `Session` and a
`presenter::Refuser` ([scene.md](scene.md)). It knows no NativeShell type, so it's tested without
the framework. What it does with each event:

- **`Connected`** keeps the session and tells the refuser. An open one disarms the start limit.
- **Any other state** drops the session and tells the refuser, and nothing is credited until the
  next `Connected`. `Reconnecting` waits for the link, which reconnects on its own after a first
  loss, and with no flag re-arms the backstop's attempt limit. `OutputUnavailable` means it won't
  come back: the shell quits, and that's final; nothing after it is taken. `Failed` quits the same
  way, unless the dock is placed with a live tray that confirms it shows Retry: then the shell
  waits for a Retry or Quit pick ([the tray](#the-tray)).
- **`Data` and `SceneData`**: every delivered frame goes to `Refuser::data` once, with
  `link::scene_naming`'s naming, or `Naming::Other` when it names none. Its credit is granted on
  that frame's own connection, so the brain's writer refills its 512 KiB window, and a scene a call
  draws on is refused once with `SceneFailed` through `send_control`. A stale generation earns
  nothing. If the mailbox refuses a refusal, the shell seals the session at once, forgets it and
  ends it with `LinkHandle::end` on NativeShell's blocking pool, as the GPUI shell does; the link
  then reconnects.
- **Everything else** is dropped: control lists (`ScenesV1`, legacy `Scenes`) owe no credit,
  settings and account state arrive unasked on connect and owe no reply, and the rest answer flows
  this shell never starts.

The last match names every link event, with no wildcard, so a new event doesn't compile until
its disposition is chosen there. The capture pass before it keeps its wildcard, so a new event is
checked against that pass by hand.

When the event channel ends, the pump retires the binding (below) and asks for quit. Neither the
pump nor the reducer logs, and no log carries a frame's content.

**Two routes.** Beside the link's events the pump takes the native route's `NativeEvent`s: the
UI thread's receipts, `Due` when a request's deadline comes, `Destroyed` when the bound marker's
window is destroyed, and `Quitting`. When both routes
have events, they take turns: one native event, then the link's next batch, so a flood on either
can't hold back the other, a link state or a quit included. After `TURNS` (2) turns in one poll,
one for each route, the pump returns once, already woken, so the engine polls its other tasks (an
answer's waiter, a close press, the quit) before the rest of a backlog; then it goes on in the same
order. A poll that finds nothing waiting starts the count again. Only the link's end ends the pump;
the native senders the root keeps never hold a dead link open, and the native route's end only
stops its reads. There is no timer or tick in the pump: a deadline arrives as `Due`.

**The drawing's route.** `serve` is `run` with no stage route, which is what production runs, so
the two routes and `TURNS` above are unchanged. Given a `Stage` (the drawing owner's tests do),
`run` takes a third route, the stage thread's events, in the same rotation (link, native, stage),
with a third turn per poll. After every event of any route, including each event within a link
batch, the pump settles the drawing (`Driver::settle`, below) and keeps one timer, made by
the stage's `timer` for the next deadline. A new deadline replaces it and the old one drops,
which cancels it (NativeShell's
`timer_until` cancels on drop). No deadline means no timer, so a drawing at rest never wakes the
pump. The pump takes a queued event without registering a waiter, so a backlog on one route costs
the idle ones nothing. When the link ends, the pump closes the stage route, so a later post comes
back to the stage, and gives the events still queued to the painter so their leases come home,
without applying them. A deadline already owed when the pump starts is armed before it first waits.
Native events print only their kind in `Debug`: even a prepared drawing's worker result and
metadata stay out of the output.

A reconnect repeats the credential read and the brain launch that the start limit exists for, and
the link's own attempt deadline can't interrupt them, so with no flag `Reconnecting` arms the
attempt limit again until the next open `Connected`.

### The drawing owner's port

`drawing.rs` is shell-core's drawing owner (`presenter::owner`) over this shell, built ahead of the
switch. `Shell` holds `Scenes::Refused` (the `Refuser`) or `Scenes::Drawn`, the owner, but only tests
build the second (`Shell::drawing`), so production still refuses every drawing. `Drawings` holds the
presenter, its frame loop, the scene watchdog's deadline with the session it was armed in, the
renderer's `Painter`, the `Spawn` that runs each preparation (`Work`) off the engine thread with a
text measure (its `Completion` comes back as `NativeEvent::Prepared`), the last synced sample,
whether that sample changed since the painter last painted, the painter due already asked about,
the drawing host's machine (`DrawingHost`, [presence.md](presence.md#the-drawing-host)), the
dock's anchor and the restack out for it, a refusal a receipt owes, the quit's wait for the host's
proof, whether a cut is owed, the dock's last settled geometry, the stage the drawings were last
given, and the scale the open host shows at. The painter posts to a
`Sink`: a lock-free queue (`concurrent-queue`) as deep as `SINK_EVENTS`, render's limit on what the
stage may owe at once, and the pump's `AtomicWaker`. The queue never waits, locks or allocates,
which async-channel's wake can't promise, and an event it can't take comes back to the stage.
Waking a waiting pump still runs NativeShell's task waker, which takes its own locks, so the
stage's post through that wake is measured before drawings are switched on (OSC-1359). Either
end's drop closes the route. `Driver` borrows the reducer's link, session and settings and the
`Drawings`, and implements `owner::Port`. The acts it asks for (a sealed session's `Act::End`) go
to the root through `Shell`, which forgets attention for them as the refuser's seal does:

```mermaid
flowchart LR
  link[link events] --> pump
  natives["native events (Prepared)"] --> pump
  stage[stage thread events] --> pump
  timer[one drawing timer] --> pump
  pump -->|each event| driver[Driver]
  driver -->|settle: cut, paint, deadline| painter[Painter]
  painter -->|requests| stagethread[stage thread]
  stagethread -->|Sink| stage
  driver -->|deadline| timer
  driver -->|Work| prep[preparation threads, one Measure each]
  prep -->|Completion| natives
  dock[dock placement pass] -->|DockPlaced| natives
```

- **Intake.** `connected` starts the presenter on the session's generation. `described` passes the
  connection's `ScenesV1`, or an empty list for a legacy `Scenes`. `scene` passes every scene
  frame as a live run's (`Presenter::data`), stale ones included, so the presenter drops them and
  the session earns only what it credits. `ended` forgets the session and its drawings without
  ending it (`owner::forget_scene_connection`). `connected` and `ended` then redraw, as the GPUI
  shell does after every link change, so the host follows a presenter the change emptied.
- **Controls.** `send_control` sends on the open session. `send_stop` sends through `Sent::send`:
  a control the mailbox refuses on an open session seals it (`Session::close`) and asks the root
  for one `Act::End`, and the owner then forgets the session. `tell`, a stop whose local effect
  already happened, goes through `send_stop` too, as the GPUI shell's does. No speaker plays here,
  so a run's stop counts as told. Credit is granted only when it's more than zero.
- **Cuts.** The owner cuts once for a batch that cleared or stopped a scene or failed a scene or a
  step, and again when it forgets a connection. A `ConsumptionReady` re-enters the batch, so one
  dispatch can cut twice. `cut` sets a flag and `take_cut` takes it, so any number of cuts before
  the painter takes one owe one.
- **Stage events.** `stage` gives each event to the painter (`Painter::take`). A paint that failed or
  counted is acknowledged to the owner (`owner::ack_paint`); a tick draws a frame (`owner::frame_at`)
  and asks for another only while the drawing moves and the painter is open; a barrier's report asks
  after an overdue host (`owner::overdue`). `prepared` hands a worker's `Completion` to the owner.
  Any other data frame credits its bytes only on its own connection.
- **Host receipts.** `stage` hands `Opened`, `Retired`, `Ended`, `Stopped` and the current
  anchor's `Restacked` to the host's machine, and a counted paint to `painted`. A receipt the
  machine answers with an error owes a refusal to the next settle; `Stopped` always does, so a
  drawing still preparing is refused too. The stage route's end calls `stopped(None, false)` and
  owes the same refusal, so a renderer that closed with no `Stopped` opens nothing again. The
  host opens with no lease until the drawing slot is bound to it (OSC-1378).
- **The anchor.** The dock sends `Anchored` with the dock's window after each confirmed pass that
  placed it (a first placement, a move or a display refresh), since another topmost window may
  have come between them, and `DockPlaced(None)` clears it. An open carries the last anchor, and a new one
  restacks the tracked host. Every anchor, a cleared one included, voids the restack before it,
  so only the current anchor's `Restacked` answers, and its `Wrong` stack ends the host as an
  `Ended` does. The anchor's Debug prints no window.
- **Settle.** After every event, `settle` first gives the host its turn. Once the link's quit is
  admitted (`LinkHandle::is_quitting`), the host is retired for the last time before anything
  else, so a proof that lands before `QuitBegun` opens nothing. Then the refusal a receipt
  owes, in place of the first sync, or a sync of the last sample that refuses at once when it
  errs; after either refusal, one more sync of what it left. One refusal per settle: a sample
  still refused is owed to the next. Then it takes the owed cut, so it fences every later
  submission, then paints the committed sample once if it changed (`sync` latches that, never
  painting inside an owner sequence) or the painter owes a paint. A picture that fails to record is
  refused through `ack_paint`, which can cut, so the cut is retaken and the paint tried again, at
  most once per picture. It returns the earliest deadline: the watchdog's, the painter's next
  due or the scale wait's. A due already asked about is left out, so a stuck one never wakes the pump again but can't
  hide the watchdog, and a closed painter has none while the watchdog still stands. `due` fires
  the watchdog if its deadline is past and asks after an overdue host if a painter due is.
- **Placement.** Each `DockPlaced` with a geometry gives the drawings their stage through
  shell-core's shared policy (`presence::stage::machine::settle`, the GPUI shell's too), then
  `Presenter::set_stage`, and a changed stage redraws. The dock's footprint is the pill's corridor
  with the peek's card, Kumo's square above the card, and the docked panel's rectangle while the
  overlay draws an open panel's glass. A shown drawing keeps its stage while it still fits, so a
  panel closing doesn't move it. A drag preview moves nothing, and `DockPlaced(None)` keeps the
  last stage. As in the GPUI shell, a frame of the current session places first, so a new drawing
  takes the best stage, and `connected` forgets the last stage, so recovered drawings take it too.
  The GPUI shell also places when onboarding, settings, threads or typing open and on a
  drawing-only Esc; those come with this shell's owners for them.
- **Scale.** The stage is in logical pixels of the primary work area at the dock's scale; the host
  covers the primary monitor and maps logical to physical at its own `Opened.scale`. A display or
  DPI change reaches both apart: the dock's next pass settles at the new scale, which drops a kept
  stage, and the stage thread ends the host (`HostEnd::Display`), which reopens after its proof.
  While the host the machine tracks shows at a scale other than the dock's, `settle` paints
  nothing and the changed sample stays owed. Losing agreement also cuts the painter, so a frame
  submitted before in the old units can't count when its receipt comes back. It paints again
  once either side catches up, in either order. If they still disagree `SCALE_WAIT` (2 s, not
  yet measured) after agreement was lost, the drawings are refused, and again each wait while
  they disagree, so a dock that never settles again can't leave a drawing pending.
- **Preparation and text.** `Drawings::start` is what the switch builds: a presenter on the
  overlay surface staged by render's `Stager`, a `Painter` that shapes labels in `FAMILY`
  (Segoe UI) and posts to the route it returns, and the preparation threads
  (`drawing/prepare.rs`). There is one thread per visible picture on one async-channel queue, so
  four jobs run at once; the presenter's eight job slots, cancelled jobs included, bound what
  waits. Each thread
  makes its own render `Measure` in `FAMILY`, since DirectWrite measures on the thread that made
  it, and hands each `Completion` to the pump as `NativeEvent::Prepared`. Without the family (off
  Windows) every label fails at once with the measure's failure. A job is enqueued without waiting;
  the threads end once the spawn drops. `text_profiles` is the link's per-attempt snapshot for the
  switch: the shared corpus sampled with `Measure` in `FAMILY` on its own thread, waited for until
  the attempt's deadline or 250 ms, whichever is first, never joined, one probe out at a time, kept
  once it has one, and always the family. So the profile, the preparation and the label raster
  use one text engine and one family.
- **Not wired yet.** Narration, the plain escape, line repaints, activity and run changes do
  nothing: this shell asks for plain narration and has no run state to update. Production calls
  neither `Drawings::start` nor `text_profiles` (each carries `expect(dead_code)` outside tests),
  so it measures nothing, opens no host and still refuses every drawing. What the next parts
  inherit:
  - Every frame is a live run's (`RunDisposition::Live`), so a stopped run's late commit is still
    prepared and shown until this shell records stopped runs and maps them through `scene_disposition`.
  - The switch puts `Drawings::start` and its route in `serve`, and `text_profiles` on the link.

## The hidden window's binding

Before `run_app`, `platform::run` fixes the roles' `Report`
([presence.md](presence.md#roles-and-surface-bindings)): `Surfaces`, `Keys` and `Pointer` have
the binding below, [the dock's keys](#the-docks-keys) and [the screen watch](#capture-exclusion)
as their backends. `Dock` and `Tray` report `Unavailable(NoBackend)`. It registers one native component on
`AppOptions::components`, the
marker, and the root mounts it at 0x0: a disabled, untitled window of its own class that
NativeShell initially adopts under its hidden host if the dock window doesn't exist yet.
The bind resolves the marker element's window after the mount batch and reparents the marker
from that host to the dock if needed, without waiting for paint. It refuses the host as a dock.
The marker's view has no visible rectangle, so the marker is never shown, takes no input and
covers no pixel. Only the dock's placements (below) move, show and hide the dock window.

When the pump starts, the reducer asks the bind (`presence::surface::Binding` for the dock's
slot) with `ANSWER` (1 s) to answer, and the root runs it on the UI thread with
`run_on_main_thread`. That runs after the mount's batch, so the framework has tried to adopt the
marker by then.

The marker keeps the parent it was adopted under. The root mounts it with one prop, so the pin
hands it its props in the mount's own batch on the UI thread, straight after the adoption's
`SetParent` (the pin's `native::component`, then `native::component_props`), before any closure
from `run_on_main_thread` can run. Closures don't always run one after another, though: the pin's
`WM_SIZE` waits up to 16 ms for the engine's layout and runs every closure that arrives meanwhile,
so one can run inside another's window call. The dock guards for that ([The dock](#the-dock)). Its first `set_prop` records its immediate parent then, once a
marker. The bind takes the marker's immediate parent as the dock's surface only if it is still that
recorded parent and a top-level window of this thread and process. It never searches: a missing or
destroyed marker answers `Gone`, and one never given its props, moved to another window since,
under a window that isn't top-level, or of another thread or process answers `Refused`. No title,
enumeration, foreground or class is consulted. A marker binds once: after any bind it refuses.
A successful bind records its surface in the marker's record, and only a retire for that surface,
or the marker's destruction, clears it; any other retire answers `Done` and changes nothing.
When Windows destroys the marker while it holds a binding, its procedure sends the pump
`Destroyed` with that surface: one `try_send` on the unbounded native route, which never waits
and logs nothing. The sender reaches the UI thread in a call the root queues before the pump's
first request. The dock's proxy sends the same `Destroyed` when its own window is destroyed from
outside ([The dock](#the-dock)), so either window's end settles the binding and stops the
placing; the dock may then stay where it is, without its proxy, until the quit. The pump settles
the binding, and when no bind was out the root logs `the hidden window's marker or proxy was
destroyed before its binding retired` from the blocking pool, with no field. The notice is about
the marker's or the proxy's own window: it doesn't show that the main window is gone.

The marker's record on the UI thread is this module's witness. It holds the marker's window and
its binding until Windows destroys it, and the one marker's place until its Rust owner drops, so no second marker
gets a window, even after the first one's window is gone. Its procedure ignores a close sent from
anywhere else, so only its owner's drop destroys it on the normal path. The witness guards only
this module's own reads: the framework keeps its own copy of the handle and hides that window as
it unmounts the component, before the drop, so a marker destroyed by other means first leaves that
copy stale. The class is registered once a process, with this module's procedure, and markers are
made by its atom; with no module handle or a failed registration, a taken name included, the marker
gets no window and the bind answers `Gone`.

A short task the root owns waits for each answer and hands it to the pump. A request with a
deadline sends `Due` instead when the deadline comes first, and the task ends there: the closure
still runs on the UI thread, and the retire the pump then asks is queued behind it. An answer that
never comes back (the closure dropped or panicked) arrives as `Lost`. The binding's rules are in
presence.md: one bind, only the matching receipt before its deadline, a failure is final, and the
retire is queued behind the bind and stays owed until it is confirmed or the window's destruction
settles it.

The reducer decides the bind's outcome once, and the root logs it from the blocking pool as `the
hidden window's bind answered` with two fields: `kind`, and `ms`, the whole milliseconds from the
ask to the pump's decision. `kind` is `done` only as the binding takes the answer, `late` when
the deadline fails the bind first, a success already queued included, and `refused`, `gone` or
`lost` for a failure answered in time. The marker's destruction ending the bind is `gone` before
the deadline and `late` at or after it, even if `Due` hasn't been heard. A bind the quit retires
before its answer logs nothing. The line carries no handle, id or other value; the retire logs
nothing.

## The dock

The dock keeps its overlay attributes: no frame, never focusable or activated, `AboveDock`
(topmost), click-through, transparent, without a shadow or a taskbar entry, and neither resizable,
movable, minimizable nor maximizable. `closable` keeps its default: the quit's close route doesn't
read it. The settled 64 × 6 pill and 340 × 92 card share one overlay. Both are drawn
from the same physical `Position::peek_shapes` that classifies input. The dock envelope
contains the corridor and card, with 32 logical pixels of room, and 78 above the card for Kumo
and its light, clipped to the work area. Only the window grows for Kumo: the card, the band and
every hit row stay where they were.
The proxy uses this smaller bitmap. The click-through overlay covers the union with the panel
from the first placement. Hovering, opening Chat and withdrawing never move or resize either
window; a previously presented peek stays at the same screen coordinates while the next frame
is drawn. The view converts rectangles and radii to points relative to the overlay, not the proxy.

The resting pill takes the theme's background. Its soft state light follows Kumo's mood;
Ready has none. Needs you adds a ring in Day. A standing task notice changes the light
and the tray's status word without opening the peek. A new failure opens it briefly.

At rest, only the 96 × 24 band against the edge takes input. Hover opens the peek; its
corridor and rounded card then take input too. An ordinary click on the band does nothing.
A touch or pen tap there holds the peek for six seconds. A click in the rest of the corridor
or the card requests the Chat field, except on its Retry link. Rounded-corner gaps pass through
even during the 260 ms leave grace: crossing the gap needn't close the card. A recognized hold
keeps it open independently. The shared `Surfaces` reducer keeps one deadline: a later,
shorter grace cannot cut a failure's six seconds short. A stale timer only asks the reducer
to check the current time. Only the explicit typing route can take the foreground.

On the band or corridor, a press can also move the dock. The proxy takes mouse capture
without activating; the shared drag owner latches after six logical pixels. During a drag the
peek closes and the pill follows the closest edge. These placements are previews, not settings.
Only the initiating release saves: clamp to the usable edge span, snap to a named place within
24 logical pixels, or keep the fraction in `Along`. Cancellation restores the saved placement;
loss of capture is never a release. A press on the card cannot move the dock.

On Windows a nonactivating proxy can miss an up outside its window. Before taking capture,
it checks whether the physical primary button is down, respecting swapped buttons. If it reads
up or cannot be read, the press stays an ordinary click: it cannot start a drag or save.
Once a drag is admitted, a timer on the proxy checks the button independently of drawing
and lets a queued button-up dispatch first. An up or unreadable state from the timer cancels;
it cannot save, since Windows also returns zero when the foreground thread is inaccessible.
Only the proxy's matching button-up is evidence for a drop. The watch ends with the press.
The hit region never widens
to cover another app, and the gesture neither installs a global hook nor uses the screen watch.

The connection's settings carry the saved `DockPosition`. The pump keeps the core's `Settings`,
as the GPUI shell does: a settings event goes through `receive_and_replay_dock`, which also sends a
position picked while offline, and an error on the current connection through `link_error`, which
puts back a refused save. Either way the pump wants `dock_position_choice`, so a snapshot older
than a save still out doesn't move the dock back. The pump hands it to
`presence::dock::Dock` ([presence.md](presence.md#roles-and-surface-bindings)), which asks
`Place` once the bind is confirmed. Nothing shows before both. One request is out at a time, a
placement due by `ANSWER`; a newer position waits for its answer. On the UI thread, `Place` checks that the
surface is still bound (else `Gone`), makes the core's hit proxy at the first placement, reads the
primary monitor's work area and the window's DPI fresh, and tries up to three times in that
turn: upload the settled mask, place the nonactivating overlay if its rectangle or visibility
changed, then show the proxy above it. A placement counts only once Windows reads both
windows back as shown and topmost at the requested rectangles; otherwise the line is closed and the answer is `Os`. A proxy
that could be neither hidden nor emptied answers `Refused`, which stops the dock for good. The
proxy's window destroyed from outside is told to the pump as the surface's `Destroyed`, and the next
placement answers `Gone`.

On Windows, NativeShell 0.8.0's `WindowPointerEvents::BoxNone` samples the cursor and switches
transparency for the entire window. In a native point-ownership check, the clipped corner and
clear margin belonged to the overlay while the cursor was over its child; with the cursor over
the corner, even that child belonged to the window underneath. This is why the visual window
remains click-through. The proxy's per-pixel mask instead uses the disjoint spans of each row
from the same shapes that are drawn. Each bitmap upload includes its size, even when the
window stays put, so Windows refreshes the hit area as the dock opens or closes.
Once the panel confirms its show the mask is empty; the overlay still paints the panel card
but owns no input.

The bound window handles DPI, display and work-area changes. It re-places a visible dock at its
current position, growing the proxy bitmap before moving the overlay; the proxy HWND, tray and
key registrations stay live. NativeShell receives the resulting rectangle instead of first
showing Windows' suggested DPI rectangle. A display change nested inside a move is reconciled
before that turn returns. A hidden or retired dock isn't reopened.
If Windows refuses the refresh, the line closes but keeps its tray, keys and wanted position
for the next placement or display change. Only a proxy that cannot be hidden or emptied is retired.

The window is shown by core's `SetWindowPos`, not by the framework's own first show, so the
framework draws after it receives the confirmed geometry. The proxy can own the settled shapes
before the engine paints them; window bounds do not confirm a rendered frame.

A placement that misses its deadline has failed, and a `Hide` goes out behind it unless a newer
position is wanted. A `Hide` is an undo, so it has no deadline: it stays out until it is answered
or the surface is gone, its answer counts whenever it comes, and a newer position waits behind it.
A `Hide` that Windows reads back as still shown answers `Os`, and the dock stays `Uncertain`.
The quit stops the placing, so a placement out ends and nothing more is asked, and retires the
binding at once, posted on the UI thread behind anything already posted; it asks no `Hide`.
`Retire` drops the proxy, whose window goes with it, so it takes no more clicks, hides the dock if
Windows lets it, and answers `Done`.

A placement's `SetWindowPos` resizes the window, and the pin's `WM_SIZE` can then run a later
closure inside it, a `Retire` or a newer `Place` or `Hide` among them. So each `Place` and `Hide`
takes the dock out of its thread-local cell for its turn and holds no borrow across a Windows call.
A `Place` or `Hide` that finds a turn open touches nothing and is handed back unanswered, and
the root asks it again behind the turn, still by its own deadline. A `Retire` or the
marker's end inside the turn marks it, and the dock is dropped as the turn ends, never put back:
its proxy's window goes, and the dock hides unless its marker went. A turn that answers `Refused`
drops the dock the same way, so a proxy that could be neither hidden nor emptied doesn't keep its
band. The proxy ignores a `WM_CLOSE` from anywhere, as the marker does.

### Kumo on the peek

While the peek is open, Kumo sits on the card's top edge with its state's word in the card under
it, drawn by a shader in the same overlay ([kumo.md](kumo.md#the-shader-kumo)). Neither takes
input: the proxy's rows are the card's and the corridor's, as before. The pump tells the root
Kumo's facts as `Next::Kumo`, once per change: the link's state, a task at work, a completion's
hop with what follows it, and the standing notice. Before the first `Connected` the root holds
`Told::UNLINKED`, which shows Offline. The view mounts with the open peek and goes with it, so a
closed peek keeps no pose animator or shader view, apart from the one-second warm-up after
placement. The root tracks the mood independently: a completion schedules one wake to restore
the standing notice in the light, tooltip and card. The second row reports voice configuration
and the saved default model only when known. A failed shortcut or connection has its own
wording; only an offered link Retry is actionable. Task titles and model names aren't logged.

One 150 ms path moves the card between the pill and its settled bounds. Growth uses
NativeShell's `EaseOut`; shrinking uses `EaseIn`. Kumo follows the card, and his light touches
the edge on the way out and back. The text fades in at full size. Reduced motion keeps the
geometry still and fades the card linearly over 120 ms. Neither mode uploads a new hit mask on
an animation frame.

### What a screen reader hears

The peek never takes focus, so a screen reader hears it only through an announcement. The
shared contract is `shell::Announcement` and its rule, `PeekVoice`: each time the confirmed
geometry opens the peek (no Chat panel or drag preview), the pump owes one `Next::Announce`.
While it stays open, a newly displayed completion or failure speaks. Completions and run
failures use the connection and run identity, so two runs can both say “Done” or the same
failure. A refresh, a change to the task title, model or Retry offer, or the return to an
existing Needs you notice after a completion doesn't speak. The alert carries only the
localized status, never the task title, and its `Debug` prints a length.

The adapter delivers in pump order and defers an alert during a nested native placement.
Before raising it, the UI thread checks the opening read back as shown, the pump's live
witness, and whether the link is quitting or restarting after an erase. Closing, replacing the
peek with Chat or a drag preview, losing the dock, or ending the shell invalidates a queued alert.
This does not cancel speech Windows already accepted.
An announcement is polite where the platform has a polite level for a window without focus.
There is no live region on the status sentence, where it would speak the title unasked. Chat
takes focus as it opens, so Narrator reads its composer, whose accessible name is its placeholder.

```mermaid
sequenceDiagram
    participant UI as UI thread
    participant Pump as Shell (pump)
    participant Win as platform::windows::announce
    UI->>Pump: DockPlaced(open peek)
    Pump->>UI: DockPlaced, then Announce(status)
    UI->>Win: say(status)
    Win->>Win: UIA system alert from the dock's window
```

On Windows the adapter raises a UI Automation system alert from a text element named by the
status and hosted by the dock's own window, on the UI thread, only while the dock is bound and a
client listens; Narrator says "Alert, Ready". What was measured on Windows 11 with Narrator, from
a shown window without focus: a UIA notification (three processing modes), a polite live region
change and a tooltip opening all reached a UI Automation client and none was spoken; the system
alert was spoken on each of three peek openings; a notification was spoken once its window was
made foreground. NativeShell 0.8's `announce_for_accessibility` raises its notification from the
app's hidden host window, which was silent too, so it isn't used. An event raised on a window's
host provider reached no UI Automation client, so the alert has its own provider, written by hand
because windows-rs's `#[implement]` can't answer an unsupported pattern with a null pointer. It
isn't agile, so COM calls it on the UI thread, and once the dock's binding retires it answers
`UIA_E_ELEMENTNOTAVAILABLE`. NVDA, JAWS, other Narrator settings and macOS are unverified; a
macOS adapter would post `NSAccessibilityAnnouncementRequestedNotification` on the application
at medium priority.

### The tray

The dock's first placement adds the core's tray icon to its proxy (`IDI_APPLICATION`). Primary
activation toggles the panel; secondary activation opens the menu. Its **Settings…** opens the app window's Settings ([Delete everything](#delete-everything)). Its
tooltip joins the display name to the localized state word, never a task title or error detail.
The secondary menu anchors to the registered icon rectangle, including on keyboard activation.
If Explorer cannot report that rectangle, the menu does not open at an unrelated screen point.
Explorer re-adds the latest wording on restart. A refused icon leaves the dock without a tray and is told to the pump. The menu's
labels come from the English catalog once per proxy, its check follows the last placement Windows
read back, and its Retry is greyed out unless the pump offered it. An available Retry is the
first item and has the same offer ID as the link on the card; an old press or menu can never
retry a newer failure. A pick goes to the pump: a
position is saved through `Settings` and wanted, so it moves the dock and the brain keeps it; Quit
asks the one quit. The proxy's callback reads only the tray's own state, never the dock, since the
pin's `WM_SIZE` wait runs posted closures that can let a message sent from another thread through,
so a tray message inside a turn still reaches the pump. The dock's drop removes the icon before the
proxy's window goes, and `WM_NCDESTROY` removes it if the window goes first. After Explorer
restarts, the icon is added again; a refused re-add marks the tray lost. An icon refused at its
first add isn't recovered by `TaskbarCreated`, so that session has no tray menu, and the link's
`Failed` still quits.

When the link fails for good and the dock was placed, the pump asks the tray to offer Retry and
waits up to `ANSWER` for its answer. Only a tray that answers it shows Retry, with its proxy alive
and its icon not lost, makes the shell wait: the backstop's attempt limit is suspended until the
user picks. Anything else quits as before: an unplaced dock, no answer in time, a stale answer, a
lost tray, the dock's end or a refused placement, while asked or waiting. A Retry pick counts once:
the link tries again on the blocking pool, the attempt limit is armed again and Retry is greyed
out; the next failure asks a new offer. A refused re-add while waiting quits, so a duplicate
`TaskbarCreated` can quit a shell whose icon is still there.

### Fullscreen on the primary display

The Windows adapter takes one sample at startup, then resamples on foreground, candidate-window
and display changes. Its WinEvent callbacks run on the existing UI message loop and are removed
at quit; there is no fullscreen poll. The foreground application's client area must match
the full primary monitor rectangle in device pixels, not the work area. If the window retains
its maximized style, its outer rectangle must also match the monitor. Chromium sets those bounds
in fullscreen, while a normally maximized resize frame overhangs the display even when its
client area reaches every edge with taskbar auto-hide. A custom maximizer whose client and outer
bounds both exactly match the monitor is indistinguishable from fullscreen by geometry alone.
The adapter excludes the desktop and tool surfaces, and rechecks the previous app while the
shell's tray or typing panel temporarily has the foreground. Fullscreen on other displays,
background fullscreen, and exclusive modes without a matching window are not detected.

Only the process whose window is being checked supplies location-change events. A foreground
switch updates that subscription and reads the new window's current bounds. While the tray
menu or typing panel holds focus, the subscription stays with the previous app because its
window can still affect the dock. Foreground, desktop, minimize, visibility, destroy and cloak
events remain global.

The pump passes the observation to `Surfaces`, which treats an unavailable reading as clear.
Fullscreen hides the bar and peek, dismisses docked typing without restoring focus, and ignores
double tap. The tray remains usable, but cannot open a docked panel over the fullscreen app.
The dock starts each placement lifetime with an empty hit mask and draws nothing
until the pump asks it to show; keys and tray stay installed while the dock is covered. The
existing display-change turn places the dock again when the primary display, resolution or DPI
changes, without changing the saved dock position. Gate builds log aggregate sample and
unavailable-state counts at exit without reporting any window identifiers.

## The typing panel

The click-through overlay draws the panel's glass, Kumo and his trail. A separate, transparent,
frameless `Panel` owned by the overlay draws the Chat field at its final size; the conversation
body is empty. A click inside the exposed peek, a double tap, the tray icon, or **Open Kumochi**
asks for the keyboard. The bar, hover, voice and status changes cannot make that request.
The native editor uses the theme's body font, line height, and text and hint colours. Equal
padding above and below the line keeps the editor centred in its minimum 44-point hit area.
The icon toggles; the menu command only opens. Dismissing an activated tray request does not
restore focus to the taskbar.

A secondary press on the shell's own notification icon is not a departure from Chat. Explorer
can take foreground before it requests the context menu, so the adapter distinguishes that press
from a switch to another app. When Chat owns the menu, Escape dismisses the menu and leaves
the field in front. A click into another app still closes the panel.

`presence::wanted::Surfaces` issues one opening ticket and distinguishes a request, a confirmed
show and a confirmed activation. The native panel starts no work until a dock is placed.
Native requests and their replies carry that ticket. Callbacks from the mounted field belong
to the window lifetime; discarding the window retires its callbacks.

```mermaid
sequenceDiagram
    participant S as Surfaces
    participant D as Overlay and proxy
    participant P as Typing panel
    S->>D: Request the panel target and current input mask together
    P->>D: Admit this live opening
    D-->>P: Confirmed physical panel rectangle for this opening
    P-->>S: Shown (rounded region installed)
    par Native input ownership
        S->>D: Release the proxy mask
    and Keyboard activation
        P->>P: Request foreground and focus Chat
    end
    P-->>S: Activated or Refused
```

The reducer publishes the opening ticket and the proxy's wanted input mask as one decision.
Only the still-live opening can take the dock for Chat; an obsolete receipt cannot paint it.
Closing an active Chat therefore goes directly from panel to bar, not through a hidden picture
while waiting for the bar's mask. Fullscreen still requests a hidden picture. The glass grows
from the peek (from the pill on a direct open), while Kumo moves to the header. The same 150 ms
curves drive Chat growth and withdrawal. Every retarget starts a new path from the last drawn
picture, so reopening during withdrawal does not snap. A fresh display or scale ends the old motion.
The field installs the shape of the placement the dock confirms when that step runs, and takes the
foreground only while that placement is still current. One owner per opening (`typing/fit.rs`)
keeps the newest confirmed placement, the one whose region is installed, and the single shaping
step allowed out. A placement confirmed before the frame answer is where the panel opens; a step
that finds a newer placement shapes again instead of refusing; the opening is activated at most
once, within the arrival's deadline. A field that already holds the foreground goes mouse-passive
and is reshaped within its own deadline, and takes the pointer only once the newest placement's
region is installed. Only losing the placement, or an unfinished arrival's deadline, ends the
opening.
Animation does not resize the panel window and typing does not wait for the motion to finish.
Each field frame clips to its sampled rounded outline in panel-local coordinates. The overlay
and the field window present independently; a shared sample does not synchronize their scanout.
The editor stays mounted at its final position behind that clip, including when motion reverses.

The panel's native marker identifies its HWND by parent, lifetime and process. The panel stays
mouse-passive until its explicit foreground request succeeds. If the field then fails to confirm
focus, the panel returns the foreground it acquired before retiring, unless the user has already
switched away. A reopen waits for the previous opening to retire its foreground claim, including
a return deferred by a dock placement. Failure to place, shape or activate it ends the opening.
A refusal discards a partial first window but hides a reused
window without destroying its mounted field. The root keeps committed draft text in memory across both. Enter does
not send a request, and the draft never enters the pump, logs or storage.

### Keyboard and accessibility

Double-tapping the shortcut or choosing Open Kumochi in the notification-area menu opens Chat.
The overlay and hit proxy are not keyboard surfaces. The peek exposes names and hints for its
pointer actions without advertising a keyboard stop or a separate Invoke action. The native menu
offers the same Open and Retry actions with localized names, as well as Position and Quit. Retry
still requires its live offer. The tray callback receiver does not own the popup: either the
confirmed Chat handoff or a separate temporary menu window takes foreground for the menu.

Chat's draft field is the only Tab stop. The expanded panel's eventual tree order is header,
sections, content, then composer; it doesn't add stops for regions that haven't shipped.
The editor's focused outline uses the theme's primary color, two logical pixels wide with a
two-pixel gap. Escape outside composition may restore the previous window only if the panel
still has the foreground and the previous HWND still belongs to its original process. A confirmed
departure to another app closes without restoring. An activation change within Kumochi or an
input-method interaction is not by itself evidence of departure.

## Capture exclusion

Core's lease (`presence::exclusion::machine`) runs on the engine thread, in `capture.rs`, and the
UI thread answers its asks one window at a time (`platform/windows/capture.rs`). The asks go down
the same first-in, first-out route as every other request, so one window's asks arrive in the order
the lease took them. The engine holds a receipt only as a serial (`Held`); the window's affinity,
which isn't `Send`, stays on the UI thread under it. Three slots have windows here: the dock (the
main window the binding adopted, which its placements show), its hit proxy and the typing panel.
Each is read at every ask with its destruction witness, so an exclude or restore acts only for the
receipt its slot holds now, and a destroyed window answers `Gone`, which settles only that
receipt. Every other slot answers that it has no window.

- A typing open that is only `Asked`, or a close awaiting its hidden receipt, refuses a capture;
  a shown panel is covered with the rest,
  and a shown panel the UI thread can't find fails the lease. The quit refuses every capture.
- A window that opens under a lease would show before it is covered, so a typing open, or a
  placement, which can make the proxy, revokes the lease first.
- A failed snapshot or exclude, one still out at the 250 ms acquire bound, a lost UI route, the
  link's failure or reconnect, the quit and the lease's 3 s deadline each revoke it. Its restores
  are asked; a failed one stays as debt, which refuses the next lease until the deadline, or a
  later revoke, asks it again and it lands. Debt made at or after the deadline, the deadline's own
  failed restores included, waits for a later revoke: a link state, a placement, a typing open or
  the quit. A lost route is final: an ask the UI thread drops unanswered revokes any lease, granted
  or not. An ask the UI thread never gets to isn't lost; the bound fails a snapshot or exclude, and
  a restore waits.
- The pump wakes once for each instant, the bound and then the deadline, and again for one whose
  tick came early.
- `CaptureDone` or `CaptureFailed` for the lease's own connection and input releases it.
  `ExclusionLapsed` goes to the brain once, only for a lease a `ScreenRelease` named that stopped
  protecting capture before its capture ended.

Nothing here admits a screen hold yet. A hold's end asks for its capture, and the request is
refused (`NoAdmission`) before any lease begins, so no window's affinity changes and no
`ScreenRelease` is written. The tests drive the lease with an admitted request.

For an admitted request, the first dock snapshot prepares core's mouse worker without
registering for input. Only after exclusion is granted does the UI thread synchronously start
`ScreenSources`: the mouse Raw Input registration and foreground hook supplement the proxy's
keyboard and lifecycle notifications. A denied start disables screen release, not the dock.
No mouse move or hover invalidates the watch.

The acknowledgement names the lease it started. Release readiness also requires an open
matching session and input, unexpired cover, and unchanged watch and display generations.
The proxy invalidates its old display bit on a display or DPI change or destruction, before
notifying the pump. Reading these bits never clears them: a queued wake or late acknowledgement
can't hide a change. Revocation stops the sources and restores the covered windows. A ready
watch alone neither authorizes a hold nor sends a release.

The worker creates its message window asynchronously. Until the hold owner exists, no
production path even prepares it. When wiring screen admission, prepare it at recognition:
if the window isn't ready by release, the synchronous start refuses instead of waiting.

## The dock's keys

The dock's proxy also carries the hold keys (`Role::Keys`) through core's dispatcher
(`platform::keys::dispatch`), the GPUI shell's. `platform/windows/keys.rs` owns them on the UI
thread:

- `KeysUi`, one per dock, is made before the dock's proxy and reads its messages before the tray
  does. The placement that makes the proxy arms Raw Input on it (`dispatch::arm`), after the dock
  it replaced has dropped. The dock's `Drop` stops the keys, then the tray icon, then the proxy:
  the keys deliver a `Reset`, which ends the hold and gives its Esc back, then `dispatch::disarm`
  runs while the proxy's window lives. Raw Input, the session watch and the desktop hook are the
  process's, so one armed dispatcher per process is this shell's own invariant: one dock per UI
  thread, armed only after the last one dropped. An arm that still fails tells the pump
  `KeysLost` and loses the hold (below), so no later dock arms either.
- The hold the keys feed (core's `Fence`, `Gesture` and `HoldPresses`, and the talk Esc's
  `TalkEscape`) lives on the UI thread for the process's life, so a rebuilt dock's gestures stay
  newer than any the link's collection gate has seen. A hold is admitted as in the GPUI shell: on
  the link's generation, when `can_start_voice_gesture` allows it, and with both presses queued
  after the link's voice was ready.
- A recognized hold tries once for Ctrl+Alt+Esc (`EscapeHotkey::register_with_talk_keys`). On a
  release, a reset, an Esc or another key, core's dispatcher retires that lease before it delivers
  the event and unregisters it right after. This shell has no microphone yet, so the hold's
  collection generation is retired at once, taken or refused, and nothing reaches the wire: no
  `track_input_on`, no cancel and no microphone. Only a taken hold is told `Recognized`.
  `Ended` also comes for a refused hold, and again on every later reset, since the fence ends
  its last hold on each one; the pump ignores an end that isn't its current hold's. After an Esc
  release that may have failed, that dispatcher trusts no later Esc lease and decodes every later
  key as a reset, so it refuses later holds and double taps until a rebuilt dock brings new keys.
- No plain Esc is registered, since nothing here owns one (no drawing, speech or run). `owns_escape`
  answers only whether the typing panel is in front, and a bare Esc reaches the app in front.
- Each effect goes to the pump as `NativeEvent::Keys { stamp, effect }` (`KeyEffect::OpenInput`,
  `Recognized(gesture)` or `Ended(gesture)`, with nothing of the keys or the layout), over a send
  of its own that sees failure. A failed send loses the hold: it gives the talk Esc back, delivers
  nothing more, and no later dock gets keys. `stamp` counts the `KeysUi` made on the UI thread,
  armed or not: the pump's `KeysRole` drops an older one's effects, and an end for any hold but
  its current one. `KeysLost`, or a `Report`
  without `Keys`, fails the role for good.
- A double tap (`Effect::OpenInput`) opens the typing panel, as the Gate opener does.

```mermaid
sequenceDiagram
    participant W as Windows
    participant U as UI thread (KeysUi)
    participant P as pump (Shell)
    W->>U: WM_INPUT: left Ctrl, left Alt held
    U->>U: Fence recognizes the hold, the gate arms
    U->>W: RegisterHotKey Ctrl+Alt+Esc
    U->>U: the generation retires
    U->>P: Keys(stamp, Recognized(g))
    W->>U: WM_INPUT: a key up
    U->>P: Keys(stamp, Ended(g))
    U->>W: UnregisterHotKey (core, right after delivery)
```

## Quit

There is one way out, owned by the root: a quit, or the restart an erase asks for (below).
There is one quit, owned by the root. Every way out asks it: the dock window's close press (the
window keeps `close_on_press` off and listens with `on_close_press`), the app's quit request
(`on_quit_request`), the tray's Quit, the deadline, the link's `OutputUnavailable`, its
`Failed` unless the tray shows Retry for it ([the tray](#the-tray)), the event channel's end, and
a link that couldn't start. The first ask goes on and later asks do nothing:

1. It switches the backstop to the quit grace, and sends the pump `QuitBegun`: the drawing owner
   retires the host for the last time and holds the sender it carries until that retire is
   answered.
2. It calls `LinkHandle::begin_quit`.
3. It waits for `finish_quit` on NativeShell's blocking pool, since that can take 13 s and quit
   hooks get 200 ms. A link that never started has nothing to wait for. However that wait
   ends, a failed blocking task included, the quit goes on, and nothing is logged for it. Then it
   waits for the host's proof, the sender's drop, until `RETIRE_DEADLINE` (3 s) from the ask, so
   the two waits together take the longer of the two, not their sum. A native route too full to
   take `QuitBegun` skips this wait.
4. It retires the binding while the UI thread still pumps (`shell::retired`): it sends the
   pump `Quitting`, and the pump stops the dock's placing and asks the retire at once, with no
   hide before it, since the retire hides the dock itself. An open typing panel's hide, with no
   restore, is queued right behind the retire, and nothing opens it after. It lets the quit go on once nothing is
   owed, at once if the window's destruction settles it first; a pump that has ended retired it as
   it ended. Then a no-op queued on the UI thread after the
   retire runs. Both waits share one deadline, `ANSWER` from the start of this step, inside the
   1.8 s the grace keeps spare; a deadline in the first skips the second, and the quit goes on
   however they end. The no-op is a best-effort barrier, not proof that the retire ran.
5. It calls NativeShell's `quit()`, once.

The link's `Restarting` (an erase this shell asked for may be recorded) takes the same one ask
as `Act::Restart` instead: `Quit::restart` arms the grace but never calls `begin_quit` or
`finish_quit`, since the link already ended and must send no `Quitting`. The link decides the
restart on the owed `Restarting` answer itself, before anything hears it, so a quit asked after
that, before the pump heard it, finds `LinkHandle::restarting` and ends as the restart too. If the restart outstays its grace, the backstop exits with 76, not 124. The pump owes
the window's restarting row before the restart, so the root hears them in that order. Steps 1, 4 and the host's
proof run as above, and then the root ends the process itself with `SHELL_EXIT_RESTART` (76),
because `run_app` would end it with 0 or 1. Every later ask, an event channel's end, a quit
request or the tray's Quit, finds the ask taken and does nothing. The brain starts the fresh shell.

With `--quit-after-ms`, `main` takes the deadline from taking the lock. The app can't carry an
instant in its props, which take numbers, so the engine samples the milliseconds left when it
mounts the root, which can come late (up to 10 s after a replaced process): none at all when it
mounted late. The root's task waits those milliseconds on NativeShell's `timer`, starting one
commit after the mount, so the quit can trail the deadline by that commit, and then asks the quit.

The root sets `QuitMode::Explicit`: closing an individual window, including the last window,
doesn't end the app. Once `quit()` runs, NativeShell stops the engine and `run_app` ends the
process: 0 when the Windows message loop ends with 0, or 1 when it ends with a nonzero code.
The OS closes the lock's file handle; nothing in `main` is dropped on that path. If the framework's
host window can't be created, the error dialog precedes exit 1 unless the backstop ends the
process first. The shell's own code uses no Tokio API; NativeShell runs its own runtime inside.

## Delete everything

The app window (`erase.rs`, id `app`) is a normal, resizable window with a taskbar entry and a
520 by 480 minimum. It is the smallest Settings host Delete everything needs: one page with
Settings → Privacy's "Your data" group, and the maintenance page. The tray's **Settings…** opens
it. The panel has no Settings tab yet, and there is no Welcome: NativeShell has no onboarding, so
the one-time Complete notice that shell-core keeps (`Runs::erase_notice`) has nowhere to show
until it does. Activation waits on that too.

```mermaid
stateDiagram-v2
    Hidden --> Settings: tray Settings…
    Settings --> Hidden: close press
    Hidden --> Maintenance: maintenance status
    Settings --> Maintenance: maintenance status
    Maintenance --> Hidden: ordinary settings snapshot
```

**Who owns what.**

- shell-core's `Runs` holds admission, correlation, the retry offer and the status ([ipc.md](ipc.md#the-shells-side)).
- The pump's `Shell` (`shell/erase.rs`) feeds it the link's events and is the only writer of the page. After every event it hands the root a `Screen`: the page, the erase status, the link state, the page's link Retry and whether a confirmation can go. Only while the window shows, or as it closes.
- The root opens, focuses or closes the one window for it.
- What each page says is a plain projection, `row` and `maintenance`, tested without NativeShell. The views only lay it out.
- The dialog's checkbox and open state live in the view. The checkbox is unchecked at every opening.

**Settings → Privacy.** "Your data" holds Clear's row, placed with an inert **Clear…** (its flow
isn't built here), and the Delete everything row.

- **Delete…** opens a solid alert dialog with the approved consent. Cancel takes the focus as it opens. The dialog is never taller than the window: its body scrolls and its buttons stay in reach.
- Escape closes the dialog. A press on its backdrop does nothing, and nothing clicks through.
- The final **Delete everything** takes its press before anything re-renders and tells the pump `Confirm { opening, remove_models }`.
- The pump issues each opening (`Screen::opening`): one as Settings opens, one when the profile opens under a shown Settings, and a new one after every press. A close or a new connection ends it, and the view closes a dialog made under an older one. So a press made before the profile opened, repeated, or carried across a close or a reconnect sends nothing. Only a press for the current opening, while the profile is open, reaches `Runs::confirm_erase`.
- Opening, the checkbox, Cancel, Escape and closing the window send nothing.
- The row then reads the status: requesting, the brain's refusal, a local refusal, offline, in use, or restarting. It never reads "deleted".

**Off until activation.** `shell/erase.rs`'s `OFFERED` is false. While it is false, `Shell` takes no
confirmation at all, and the dialog's final button shows disabled. The row and dialog still show,
so they can be reviewed. `erase_is_off_in_the_shipped_shell` fails if it flips, and activation
changes both on purpose. Maintenance's Try again isn't gated: it exists only after an erase was
recorded.

**Maintenance.** The first maintenance status opens the window on the maintenance page, even on a
launch that never visited Settings. Nothing then reveals Settings: tray Settings…, the close press
and Escape do nothing there.

- **No dock or tray.** The dock is never placed: placement waits for an ordinary settings snapshot, and the pump ignores any settings on a maintenance connection. So there's no tray either.
- **A window that can't open.** If NativeShell refuses the window, or it isn't open 5 seconds after it was declared, the root closes it and tells the pump (`Press::Unshown`). The pump issues an id for each window, one each time the page leaves hidden, and every close or unshown press carries the id of the window it came from, so a press about a window the page has since left changes nothing. The root opens at most one window per id. A maintenance page then takes the bounded quit, and the erase stays owed for the next shell, since nothing could ever answer the page.
- **Quit and Retry live on the page.** Its Quit is the one quit. When the link fails while the page shows, the page offers the link's **Retry** under a new offer ID, and the backstop waits as it does for the tray's. That Retry is distinct from the erase's **Try again**, which only the current maintenance connection's Incomplete offers, under that offer's own ID.
- **Incomplete** lists exactly the reported categories in `Category::ALL` order, and adds the Connections help only while Connections is reported.
- **Opening.** A handover's `Complete` shows "Opening the new profile…" through the expected reconnect. A real link failure gets the link's own recovery instead.
- **Inert while owed.** While an erase is requested or owed, the typing panel, the double tap, holds, tray clicks, dock moves and the dock's hover and bar tap do nothing. A typing panel open when the request goes is dismissed. The link's fence already refuses every write but `Quitting` and `EraseProfile`.

Guide links ship only with activation, which picks the corrected public guide. Until then the
help text stands alone. The window isn't one of the capture exclusion's slots yet, so a capture is
refused while it shows. Screen holds aren't admitted in this shell. Not covered by tests: the
views themselves (a headless check would need `nsh-testing`, whose driver brings a network stack into
the test build), native focus and announcements, scaled text and reduced motion.

## The backstop

NativeShell can keep running without the root that runs the link and the quit: if the engine
thread can't start, it only logs that and keeps a hidden window with no root, and a window or
UI-thread failure waits on a message box for a person. Either way a hidden process would keep the
session's lock, and the GPUI shell of that edition couldn't start. So right after taking the lock,
before even its first log line (a log write can block), `main` starts a thread of its own that
waits on a channel with a timeout and then exits 124. It's armed in every case but one, a shell
whose tray shows Retry, which the user can always quit from:

| Case | Fires at |
|---|---|
| With `--quit-after-ms` | The deadline plus the grace. A connection never disarms it and a quit never moves it later |
| With no flag | `START_LIMIT` after the lock, and again `START_LIMIT` after each `Reconnecting`, unless an open `Connected` is applied before that limit passes, which disarms it |
| While the tray shows Retry | Nothing, with no flag: the user decides, and a Retry arms `START_LIMIT` again. With the flag, the deadline plus the grace still holds; an offer never moves a quit's grace |
| Once a quit begins | The grace from the ask. With the flag, the deadline plus the grace if that's sooner; with no flag, the grace replaces the limit, so a quit just before it still gets its whole grace |

Each notice carries the instant it was decided, so one decided at or after the time the backstop
would fire changes nothing, however late its thread reads it. Nothing disarms a quit's grace.

Losing the backstop's channel disarms nothing: what's armed still fires. A terminal state or a
start error asks the quit, which switches to the grace before shutdown begins, so a quit that hangs in `finish_quit` still ends the process.
The thread writes nothing, since a log write can block; the code is how a run shows the backstop
fired, because nothing else in this shell or in `run_app` exits with it. If the thread can't
start, the shell lets go of the lock, logs `can't start the deadline backstop` and exits 1
without running the app.

The grace, 15 s, is a budget, not a bound: 13 s for `finish_quit` (10 s to connect, 3 s to quit),
200 ms for quit hooks, and the rest spare, which also covers the pin's 10 s wait for a process it
replaces (only when `NSH_RESTART_AFTER` is set) at a start with the flag. `START_LIMIT`, 30 s,
covers a brain launch and one connect attempt, at start or after a loss. One native run measured
a warm start connecting in 1.1 s, a reconnect after a killed brain in 0.2 s and a healthy linked
quit ending 68 ms past its deadline, so both limits have wide margins there; a cold start isn't
measured. Window creation, mounting and the engine's join have no time limit of their own, so a
start or quit that is slow but healthy can end with 124. The waits are minimums, and a suspended
machine stretches them.

## What isn't covered

- A brain that is alive but wedged stays `Connected`: nothing here detects it, and with no flag the
  shell runs on.
- An engine that hangs while a connection is open and no quit is in progress isn't caught with
  no flag; with a flag it is caught only at the deadline plus the grace.
- A Windows session end (`WM_ENDSESSION` stops the surface directly), a killed process and exit
  124 skip the ordered quit. A forced exit neither guarantees `Quitting` reaches the brain nor
  undoes one already sent, and a brain that survives may relaunch the shell.
- A close press or a quit request that arrives before the root has registered its listeners isn't
  guaranteed to be intercepted: it can close the app without the ordered quit, and with
  `close_on_press` off an early close press can simply be ignored.
- The marker and the bind are unproved in the app: the order of the mount's batch, its props and
  the bind's closure are read from the pin, not run. The tests drive the binding's machine, the
  two routes, the pump's yield and the quit's waits without a window, and the marker's checks on
  hidden windows of their own.
- `ANSWER` is a budget, not a measurement: no UI-thread round trip has been measured.
- The typing panel is unproved in the app: its first show, activation, focus and the foreground's
  return are native rows. The tests drive the pump's panel state, and the UI thread's once-per-opening
  activation, opening checks and dock-turn waits through a scripted activation on hidden windows of
  their own; no test takes the foreground. Nothing drives the root's `Panel` (its open, reuse and
  answer), which needs the NativeShell runtime: a reopen over a visible panel, the answer's
  recheck and the frameless rect are native rows. The pump's reopen after a dismissal is tested
  through the double tap. No unit test reaches the foreground's restore either: a scripted
  activation never yields a `Foreground`, so Q-18's native row owes it.
- No unit test reaches the pin's mount order or its first frame's move, so only the native
  typing-set rows show the panel's marker is under the panel at its first state.
- The keys are unproved in the app. No test registers Raw Input, the session watch, the desktop
  hook or a hotkey: the tests drive the hold's delivery with no window, an uncertain Esc release
  on a hidden window of their own, and the pump's `KeysRole`. This shell's `Legacy` link is
  voice-ready once it connects, so a hold is recognized in the app; only the native rows show it.
- `owns_escape` is tested only false: nothing registers a plain Esc yet, so core never asks it, and
  its true case waits for the first plain-Esc owner.
- A placement that shows the dock is native only: the tests show no window, so they drive the
  dock's machine, the shell's wiring and the failure paths on hidden windows of their own.
- Placement still targets the primary work area only.
- A lost retire is never asked again: it settles only when its window's destruction is told. That
  notice wakes a waiting pump through `async_channel`, whose wake takes event-listener's short
  internal lock on the UI thread.
- The tests run the reducer on `Session::detached` and `LinkHandle::detached()` with
  `record_controls()`: they show its credit and refusals and that quit is asked once. `Quitting`
  on the wire, a real reconnect and a real kill are left to the native session.

NativeShell's `log` lines go nowhere: no logger is installed, and no NativeShell crate uses
`tracing`, so none reach Kumochi's log. Their content isn't vetted for it.

## What `run_app` does that matters to a user

Read at the pin, in `nsh-platform-windows/src/app.rs` and what it calls:

| What | Effect for this shell |
|---|---|
| Sets the process's AppUserModelID and registers a toast class factory with COM | For the process's life, and reachable by COM activation while it runs, with no persistent key. The registry key `HKCU\Software\Classes\AppUserModelId\<id>` is written only when an app asks for notification permission or shows a toast, and this one does neither |
| URL schemes, file types and one-instance handling | None are set, so it returns before any registry write or mutex |
| Login item | Off by default: no `Run` key |
| Data folder `%APPDATA%\<app id>` | Its storage file is made only on a first write, and this app writes nothing, so no file is created |
| Image cache | Off |
| Waiting for a replaced process | Only when `NSH_RESTART_AFTER` is set |
| DPI awareness and OLE | Process-local |
| A window or UI thread that can't start | A message box with the error text, which waits for a person, then exit 1; the backstop ends it first, with 124, if nobody answers |
| A message-only dispatcher window and a `WH_GETMESSAGE` hook on the UI thread | Thread-local, for keys a capture takes |
| Watches of this process's window cloaking, the session and the display's power | Notifications to this process's own windows only |
| F11 | Toggles full screen in the app's own window, which is hidden here |
| An inherited `NSH_FPS` set to anything but empty, `0` or `false` | Turns on the performance monitor, which keeps a refresh ticker running |

## The updater and network

NativeShell's update, network, web view, media and JS features are off, and `deny.toml` bans
them: its `[[bans.features]]` entries fail `cargo deny check` if `nsh-platform-windows`'s
`net`, `updater`, `websocket`, `webview`, `dev`, `js` or `media`, `nsh-core`'s `updater`,
`loader` or `websocket`, or `nsh-engine`'s `net`, `updater` or `js-core` is turned on. With
them off, this root asks for no connection: the engine gets no network, the updater serves only
JS apps, `nsh_engine::updates::launch` is called only by NativeShell's packaged runners, and only
the `updater` feature's code can leave work to run at exit.

That isn't the same as no network code in the binary. `nsh-core` still compiles its native
networking module (`runtime/net.rs`, on Tokio's `net`), but this root doesn't call it.
`nsh-updater` is now optional and isn't in this graph.

## The NativeShell pin

The framework is consumed from upstream, `github.com/longbridge/nsh`, at one pinned revision:
NativeShell v0.8.0, `9a8afffa70042b74600217e0862ae7e364635e61`. No local copy or patch of it is
kept. The pin is written in three `[workspace.dependencies]` entries in the root `Cargo.toml`,
`nsh-core`, the Windows backend `nsh-platform-windows` and `nsh-base`, for the theme, with the
same revision; the backend's and `nsh-base`'s default features are off, and the update and
network features are banned (above). `deny.toml` allows that one git source.

The backend has one feature on, `shader`, for Kumo. It brings NativeShell's `nsh-gpu` and the
wgpu 29 stack the renderer crate already builds (the same vendored `wgpu-core`), with
`pollster`; the lock gains seven packages and no new licence.

Move all three together in a dedicated change. This app embeds NativeShell directly; it
doesn't launch through the `nsh` CLI, which checks a Rust app's pin against its own revision.
