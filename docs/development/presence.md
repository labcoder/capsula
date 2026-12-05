# Presence and native surfaces

On macOS the shell logs through the admitted storage owner, not a filesystem path. Startup
takes the per-user instance lock first, then starts and installs the logger in that lock's
storage. The logger and the lock travel together as one admission in the dock's app-wide
custody, which the Quit action owns rather than the dock view: losing the view never drops
the logger on the UI thread, and Quit still works without a window. Rollback and Quit must
close and join the logger off the UI thread before releasing that lock: both run the one
release, which drops the admission on the background executor (after the link finishes, once
the dock opened) and only then removes the window and quits. Quits that AppKit starts itself
(the Dock menu, logout) reach the same custody through GPUI's opt-in termination negotiation,
and every request gets an answer: before the dock opens it is refused; while the admission is
live it starts the release, or joins the one under way, and is approved after it; once the
release has finished it is approved at once. A request approved that way ends the app by itself.
For its own quit after the release, the app goes through GPUI's platform quit rather than
`cx.quit()`, because GPUI sends that one from a main-queue block where a reply queued behind the
block could never arrive. The platform approves later requests
ahead, so they answer Now, leaves a request already in flight to end the app, waits for a
refusal already queued to return, and asks AppKit itself only when it can answer Now.
The backend preserves terminal
storage-admission refusals; ordinary I/O failures remain best effort. The Windows logger is
unchanged.

Known limits on macOS:

- Refusals before the logger starts (a missing or unsafe support folder, a failed lock or
  logger start) exit without a log line.
- A second shell finds the lock held and exits before it would start logging, so it leaves
  no log line either.

Overlay hit testing belongs to the presenter's `OverlayOwner`, not to a view. The native
`OverlayWindows` adapter binds the dock paint window and body proxy in the Dock layer,
panels in Panels, and every newly created drawing host in Overlay before it can be shown.
Regional and selection surfaces attach through the same seam. The dock paint and drawing
windows pass mouse input through their entire bounds, including painted pixels; only the
dock's separate body proxy takes its input. Regions enables only the
currently registered input windows. The [mode diagram and exit rules](input.md#overlay-pointer-ownership)
cover the temporary Selecting mode; no production hold enters it yet.

Every bound Windows surface must be created topmost. Both the shared GPUI `PopUp` options and
the native dock proxy set `WS_EX_TOPMOST` at construction; new native bindings must preserve
this precondition.

The adapter restacks top-first as panels, dock/body proxy, regional input, drawing overlay,
then dormant selection. Showing a drawing reapplies this order after its native placement,
even when the input mode has not changed. Each host a show opens, including the first after clearing or
reconnecting, binds and configures while still hidden, before it is shown. Selecting puts its surface above those
groups, then drops it back on exit. Every restack uses
`SWP_NOACTIVATE`, and every non-panel surface keeps `WS_EX_NOACTIVATE`; only the existing
explicit panel activation path can take foreground. GPUI cannot express cross-process regional
click-through or these Win32 restacks. The macOS equivalent is nonactivating `NSPanel`,
`ignoresMouseEvents` and window levels: it must ignore mouse events over the entire drawing,
never activate it, and restore this order after every show or placement. It is not implemented
or verified here.

The shell owns the dock, status panel, typing panel and tray on GPUI's UI thread. The dock opens
and the keyboard is armed before the brain link starts connecting; [input.md](input.md) covers
the shortcut, the typing panel and Esc. A link failure shows in the status panel; Retry never sends
the previous input again.

The shared disconnected dock is staged separately from the connected presence owner. It opens
one bounded, opaque normal GPUI window on the primary display, consumes the workerless link's
initial Failed event before painting, and offers only Quit. GPUI delivers local button input;
the button, app menu and native window close share the same one-time link teardown. This surface
has no global keyboard, retry, capture or background link, and is not topmost or click-through.
The ordinary macOS launcher selects this route and opens the window only after the instance
lock is taken and logging has started in its storage.
The local route also refuses connected diagnostic launch modes.

If the admitted local dock cannot open, the launch callback records the error synchronously
and runs the same release as Quit, so the logger closes and the instance lock is released off
the UI thread before GPUI quits. A successful open keeps the admission for the app lifetime.
AppKit termination does not return a caller-selected process status through GPUI; a failure
status after native termination requires a separately validated native boundary.

The connected presence requires native desktop geometry before opening any of its windows.
On Windows the primary GPUI display supplies the visible work area and the scale used to compute
it. The connected shell rounds that snapshot back to physical pixels. Win32 still supplies the
physical client origin and moves, shows, and hides windows without activation. Platforms without
connected geometry refuse these operations; the local disconnected window uses GPUI's logical
visible bounds and does not cross this boundary.

Shell Core's `presence/desktop.rs` holds the geometry a Mac presence will place with. Nothing
calls it yet. It takes Quartz displays (top-left global points, each mode's pixel size and
whether it mirrors) and maps them onto physical pixels with one integer scale. It refuses the
same arrangements the screen worker's `capture/layout.rs` refuses: none, mirrored, a fractional
or mixed scale, a fractional or overflowing rectangle, or overlapping displays. It also refuses an
arrangement with no display at the Quartz origin. So the shell never places onto a desktop whose
picture the worker would refuse. A pointer is given to its display in points, before scaling.
The work area comes from AppKit's bottom-left `visibleFrame`, flipped against the primary display
and rounded inwards to whole pixels; a frame that is empty or leaves the primary display has no work area.
Connected overlay bindings also require an admitted native owner before allocating windows.
The local route never constructs that owner and does not bind overlay hit regions.
Legacy panel activation similarly requires a native foreground backend; there is no placeholder
receipt for restoring focus. The local window follows GPUI's ordinary focus behavior.
The tray, proxy, global keys, host watch, and capture exclusion require the connected native
backend. The disconnected route installs none of them. Shared input dispatch uses the native
counter when available and rejects a held-screen release without it, before acquiring exclusion.

The optional gate observer and input diagnostics require the Windows QPC backend before
opening an output file. A normal launch requests neither, and an unsupported target cannot
substitute a portable clock or emit native timing receipts.

The shell's GPUI tests can run the connected presence's shared reducers on macOS without
starting the connected desktop. Their detached owner uses GPUI test windows, a fixture work
area and input stamp, and an in-memory talk-Escape lease. It cannot bind native surfaces
or supply native capture exclusion. Tests that use Win32 named pipes, Raw Input decoding,
native overlay order or Windows font shaping stay on Windows, as do the recovery tests'
measured allocation ceilings. The recovery tests still check the same owner behavior.

The shell and its offline fixtures register `shell::assets::Assets`: GPUI Kit's default
component bundle plus the `Monitor` icon used for a held picture in history and screen notes.
An `IconName` supplies a path, not its SVG bytes; icons outside the default bundle must be
selected with `icon_assets!` before they can paint. The asset tests load that icon through
the same source startup installs, not just its layout and tooltip.

`presence::stage` unions the accepted dock layout, the status peek's minimum reservation
and the accepted bounds of the visible typing, Threads or Settings panel. It chooses the
largest-area usable band below, above, left or right, in that tie order, with a
32-logical-pixel inset and at least 240×160 logical pixels left after the inset. While a drawing
is held, keep its current band if it remains usable and its raw area is within 1% of the largest
usable band. A resize can refit the drawing within that same band rather than jump across the
panel, even if the dock re-anchors after the resize arrives. A change to the work-area origin or
scale starts with a fresh choice. If no band is usable, retry with only the dock and peek reserved,
then use the inset work area as a last resort. On a display too small for both, an open panel
can cover a drawing and its entrance can play unseen. Opening or closing a panel updates
placement before the next paint;
when the dock lands, panels re-anchor before the stage is recomputed. While a drawing is on
screen it keeps its stage as long as that stage still fits inside the newly chosen one, or
inside its own band's stage, for the same work area, dock layout and scale. The second check
matters beside a corner dock, where closing a panel can make another band the largest. A drawing that stays put is easier to follow than one
that re-centres every time space frees up. So closing a panel, including the typing panel a
held voice request hides while it runs, leaves the drawing where it is. Losing usable space
to a panel, a dock move or a display change can re-place it, and a drawing that starts on a cleared
screen takes the best stage at that moment. "On screen" means any scene the presenter holds,
including one that hasn't painted yet. A reconnect counts as a cleared screen, so recovered
drawings take the best stage. A drawing that replaces one still held takes the kept stage,
which may be smaller than the best one, until the screen clears. The typing panel
retains its accepted size when re-anchored, like Threads and Settings.
A retained GPUI display observer refreshes the dock's scale and anchor,
the drawing stage and a shown overlay's bounds after display changes. Existing views snap
to the new stage; their scene clocks and prepared geometry stay intact. See
[scene.md](scene.md#canvas-and-overlay-placement) for the canvas and scale-envelope rules.
The work area is read fresh at placement transitions, not polled while sampling frames.
Work-area-only changes wait for the next placement; add a work-area notification through
the presence adapter.

Before the link starts, the shell starts the scene dropper or fails startup. Typed scene frames
are protected at the pipe reader, including stale frames and queued or undelivered event batches.
Preparation and recovery inputs and answers keep that protection through cancellation, rejected
results and lost recipients. Clear, Stop and disconnect swap out their owned containers; the UI
does not destroy their scene payloads. A dead dropper stops scene intake and new preparation.

```mermaid
flowchart LR
    Link["Brain link thread"] -->|status| Owner["Presence owner, UI thread"]
    Native["Native tray and hit proxy"] -->|commands / button-down / pointer boundary| Owner
    Owner --> Dock["Transparent GPUI popup"]
    Owner --> Panel["Nonactivating status panel"]
    Owner -->|Quit off the UI thread| Link
```

The dock is a transparent `PopUp` overlay, sized to its slot. Its native styles include
layered, transparent, no-activate and tool-window; app-window is removed. A separate native hit
proxy owns exactly the line's trigger band and reports pointer entry and exit (see
[The line and hit testing](#the-line-and-hit-testing)). The panel is interactive, nonactivating and excluded from the taskbar in the same way.
The panel is created hidden at startup and reused on each hover. While it is open, the
leave timer rechecks the click-through gap between the painted line and the panel so crossing
it keeps the peek open without enlarging the proxy. The typing panel is the
one exception to never activating: it's a tool window without no-activate, created on the first
double tap, activated only explicitly, and hidden rather than closed. While it's open, pointer
events and dock clicks leave it alone and the status panel stays hidden. Shell Core's
`presence::typing` decides visibility, typed-submit admission and notice precedence.
The shell's `presence/text.rs` owns the window, retained draft and GPUI activation subscription.
The Win32 foreground calls are Shell Core's, for every shell: `platform::windows::presence::focus`
has `activate` (the tagged focus input, then `SetForegroundWindow`, returning the window it
replaced with that window's process), `restore` (only while the surface still holds the front and
the saved handle still names the same process's window) and `foreground`. GPUI's
`activate_presence_window` and `restore_foreground` wrap them with the window's handle.
A previously active, visible typing surface hides on deactivation, preserving its `InputState` and dropping
the saved foreground without restoring it. Reopening an already visible surface preserves its
activation latch; only a hidden-to-visible transition resets it. Initial inactive notifications
leave an unactivated box clickable, and hiding clears the latch before Esc restores focus.
GPUI's activation state is queued, not a current native foreground query: rapid away/back
within one queued activation can still hide a now-active box. Revisit that limit if reproduced.
Esc and explicit dismiss keep their existing conditional foreground restoration.
On submit, only a sent turn clears the draft and its local refusal. Shell-core chooses the notice:
a local refusal hides the retained error and its recovery controls without replacing the error
shown on the dock or in Tasks. The composer renders that choice; a queued recovery action must
also recheck that its notice still wins. Notice strings stay in the catalog.
Neither surface uses GPUI's normal title bar. Native creation, styles, placement and lifetime
live under `platform/windows`; the raw place, hide, pointer, clock and capture calls are in
shell-core's `platform/windows/presence`, with no UI framework. Rust view code handles no raw
window pointers.

The nine positions are calculated from the primary display's physical work area, not its
entire screen. Logical dimensions are converted using the dock's scale factor. The panel
touches the dock and clamps inward at an edge. Crossing their shared edge keeps it open.
Pointer entry on the band opens it without activation; a button-down does nothing. A Stop
fallback stays open regardless of pointer departure while needed.
Leaving both starts one 80 ms grace timer; there is no idle polling. The timer rechecks typing
and Stop ownership before hiding. Synchronous native
placement calls `bounds_changed` afterwards so GPUI receives its otherwise-dropped resize.

The native tray menu offers position, Retry and Quit. NativeShell also offers Open Kumochi:
the command opens the panel, while a primary click on its tray icon toggles it. Position is session-local
until the brain's settings flow and Settings → General arrive. No settings file is written by
the shell. Closing a transient panel is not Quit. Quit immediately revokes local capture and
leaves wire cancellation and shutdown to the background link owner, without waiting for the
outbox on the UI thread. It also drops the screen line locally before presenter disconnection,
without trying to repaint, open a host, or report a scene failure on the closing pair.

The icon and its menu are shell-core's `TrayIcon`
(`crates/shell-core/src/platform/windows/presence/tray.rs`), on any shell's owner window: the
owner lends the labels, the checked position and whether Retry is enabled for each menu, and
turns the pick into its own event. A Retry picked while disabled picks nothing. The icon is
removed on the window's `WM_NCDESTROY`, while the handle still names it, and from then on
neither Explorer's `TaskbarCreated` re-add nor the drop touches the handle. A re-add is a plain
add, so one sent while the icon still exists is refused and leaves one icon. After the menu,
nothing is posted to the window once its destruction witness is set. The notification area
returns no error code, so a refusal is `WindowError::Tray`.

`kumochi --smoke` shows the panel programmatically after one second and requests the same
graceful Quit after ten seconds, without moving the pointer or sending input. Initial surfaces are
small even before placement, so a transparency failure cannot cover the desktop. This is a
bounded launch check, not a performance benchmark or permission to inject input.

For an idle measurement in a quiet hold, run `bench idle --prebuilt <shell-sha256> <brain-sha256>`
with the [prepared release Gate images](gate-identity.md#prebuilt-idle-and-cold-start).
It never starts Cargo, and it checks both children for the Gate identity and their pinned
hashes before launch. Without `--prebuilt`, the task builds the shell and brain first;
use that form outside the hold.
Before launching the shell, the benchmark spins one thread in three two-second trials,
measuring `QueryThreadCycleTime` divided by wall time and printing each rate and the highest.
Each role and the process-tree total report calibrated cycle CPU as
`cycles / (highest_rate * wall) * 100`, beside `GetProcessTimes`. The slice 1 CPU gate reads
the calibrated column because tick-charged process times can alias the 144 Hz workload.
This is a measured saturated-thread normalization, not a fixed clock-frequency assumption;
preemption and frequency changes can affect calibration, so retain the rates and both columns.
It refuses an existing product process, launches the release shell at normal priority with a
bounded graceful-quit deadline, settles for thirty seconds, and samples user plus kernel time
over sixty seconds. CPU is percent of one core; memory is endpoint private bytes, not working
set or peak memory. `--duration 1..60` shortens a harness smoke check, not an acceptance run.
`--onboarding` leaves onboarding owed, so the sample covers the shell with the onboarding window
open; a gate launch is otherwise onboarded.
The task checks that the same shell, brain and both workers survive the sample and waits for all
four to exit. Run only in an agreed quiet window; the benchmark sends no input.
`--baseline <checkout>` builds and samples older Gate source with the same counters. After the sample,
it sends `WM_CLOSE` to the spawned shell's presence proxy, which requests the normal graceful
Quit path. Pre-dock binaries fall back to closing their single visible status window. Both
paths verify the spawned shell's PID; neither targets another app.
`--panel` opens the current shell's panel programmatically before settling, so the sample
includes the panel's steady-state resources rather than only the dock before any panel opens.
Current and baseline measurements both omit input diagnostics and use the same thirty-second
settle. For a separate dock-paint check on the current shell, add `--paint-check` (also works
with `--prebuilt`, not `--baseline`). That run passes `--input-diagnostics` and
`--settle-after-ms=30000`, checks that the shell started the interval, and fails unless
`dock paints settled=N` at Quit reports zero. Don't compare its instrumented CPU or memory
rows against an ordinary baseline.

Geometry tests cover all anchors, negative work-area origins, edge containment, the
hidden-panel boundary and the overlay. Transparency, cross-process click-through, native
focus and Alt-Tab behavior need desktop evidence; a style bit or unit test alone cannot certify
them.

The ignored five-second `presence::overlay_fixture::smoke_primary_overlay` test uses the
production dock/drawing setup and drawing-show functions. It checks the real GPUI windows'
pass-through styles, dock-above-drawing order and UI-thread activation before painting;
run it only in an approved native window turn. Hidden adapter tests serialize their windows,
take one owned-handle z-order snapshot per assertion batch and inspect only their own thread's
activation, so ordinary desktop app switching does not invalidate them.

## Roles and surface bindings

`presence::role` names the five parts the presence asks of its platform: `Surfaces` (paint
surfaces, their stack order and capture exclusion), `Pointer` (the pointer and the screen
watch's sources), `Dock` (work area, placement, hit band and mask, typing focus), `Tray` and
`Keys` (the hold chord and Esc ownership). A shell fixes a `Report` before any window opens,
one `Capability` per role: `Available` when it has a backend for the role, which only means its
requests can be asked, or `Unavailable(NoBackend)`. A role that isn't available refuses its
requests before anything is asked. The Mac's `NotGranted` and a `Refused` reason come with
their first consumer.

`presence::surface` is a surface's binding to its native window as requests and receipts. A
`SurfaceId` is one of the exclusion's eight slots and a life its owner never reuses. A
`Request` (`Bind`, `Retire`, `Place` or `Hide`) quotes its id and surface, and the adapter on the
window's own thread answers it once with a `Receipt`: `Done` or a fixed `Failure` (`Refused`,
`Gone`, `Lost` when the answer never came back, or `Os` when Windows refused a step). Nothing in them carries a handle, a title or a foreign
error. `Binding` is one slot's machine, owned by the presence owner and doing no I/O:

- It binds once. An unavailable role, a second bind or any refusal uses it up.
- Only the answer to the request still out counts, and only before its deadline; a deadline is
  reached when the instant equals it. A wrong life, an unknown id or a duplicate changes nothing.
- A failed or overdue bind is final, and its `Retire` goes out behind it on the same ordered
  route, since the adapter may still apply the bind. A retire asked while the bind is out is
  queued the same way.
- A `Retire` has no deadline. Its own `Done` settles it, or the destruction below; a failed or
  lost answer leaves it owed, and no timer forgives it.
- The adapter's word that the surface's window was destroyed settles whatever is bound, out or
  owed for that surface, since nothing of it is left to undo: a bind out ends failed, and an
  answer after the word changes nothing. Another life, a binding never asked or one already
  settled is unchanged.

The caller gives each bind its deadline. Once bound, `Binding::ask` mints the bound window's
`Place` and `Hide` from the same counter, so no id repeats.

`presence::dock::Dock` asks the dock's placements of its binding, also with no I/O:

- One request is out at a time; a newer want waits for its answer, and only the newest goes then.
- `Shown` (`Hidden`, `At` or `Uncertain`) changes only on the answer to the request out: a
  `Place`'s before its deadline, a `Hide`'s whenever it comes. A stale or duplicate id changes
  nothing.
- At its deadline a `Place` has failed for good: the dock is `Uncertain`, a `Hide` goes out behind
  it unless something newer is wanted, and a late `Done` is dropped.
- A `Hide` is an undo, so it has no deadline: it waits for its answer or the surface's end, and a
  newer want waits behind it.
- A `Refused` or `Gone` answer, the window's destruction and the quit stop it: what is out ends
  and nothing more is asked. The quit asks no `Hide`: the binding's `Retire` hides the dock and
  drops its proxy.

Only `kumochi-nsh` uses them yet ([shell-nsh.md](shell-nsh.md#the-dock)).

## The line and hit testing

At rest the dock is a short line, 56 × 3 logical pixels, near the work area's edge
(`presence/line.rs`). GPUI draws it as a rounded rect with a fill and a 1 px border, so its ends
are antialiased. The hit proxy owns the line plus a trigger band 8 logical pixels above and
below it, so the pointer finds the line without it growing. Paint and hit are kept apart: a
`LineFrame` holds the line's snapped device pixels (`paint`, each edge rounded half toward zero
as GPUI snaps what it draws) and the band (`hit`, `paint` grown by the trigger and rounded
outward), and only `hit` is owned.

```mermaid
flowchart LR
    Pos["Position choice"] --> Owner["Presence owner"]
    Owner --> Frame["LineFrame<br/>paint + hit band"]
    Frame --> Mask["Hit mask<br/>the band, one UpdateLayeredWindow"]
    Mask -->|accepted| Overlay["Overlay window<br/>moves to the slot"]
    Overlay -->|placed| Dock["Dock<br/>publishes the layout, draws paint"]
    Mask -->|refused| Retry["Next frame<br/>at most three tries"]
    Overlay -->|refused: mask put back| Retry
```

- **The hit proxy** is a per-pixel-alpha layered window, shell-core's `Proxy`
  (`crates/shell-core/src/platform/windows/presence/{proxy,hit_mask}.rs`). It owns the window,
  its class, the mask and the destruction witness. Its window procedure refuses activation
  first. When the window is destroyed from outside, it retires the window and sets the witness.
  Then the owner's callback runs, where the GPUI shell answers the keys (through shell-core's
  `Keys` in `crates/shell-core/src/platform/windows/keys/dispatch.rs`), the observer, the tray
  (one forward to `TrayIcon::on_message`) and the pointer; `None` leaves the message to default
  processing, which is how the pointer and display handlers fall through after their work. Once
  retired, `reshape`, `show` and `hide` refuse with `NotWin32` and the drop leaves the handle
  alone, since Windows may reuse it.
  Owned pixels have alpha 1, which is invisible but hit-tested. The rest have alpha 0, which
  Windows passes through to whatever lies beneath, in any process. It never gets
  `WS_EX_TRANSPARENT` or a region. Its bitmap is allocated once, sized to the dock's slot, and
  the proxy sits exactly on the band. Raw Input, the tray, the Esc hotkey and capture exclusion
  stay on this same window. A `Proxy` dropped inside its own `WM_NCDESTROY` can't unregister its
  class, since the window still exists there; the next `Proxy::new` finds the class still
  registered with the proxy's procedure, unregisters it and registers it again. That succeeds
  only once no proxy window is left, so a live proxy still refuses a second, and a class of the
  same name with another procedure is refused and left alone. Proxy and hit-mask cleanup hand
  typed failures to the shell. GPUI logs them inline; NativeShell sends them to its root to
  log off the UI thread.
- **Acceptance.** `Line`, in `crates/shell-core/src/presence/line/machine.rs` with no GPUI,
  keeps the accepted placement, the requested one, and what Windows holds: the proxy's mask,
  the overlay's position and whether the proxy is shown. A request becomes current only when all
  three hold it, in that order: the mask upload, the overlay move, then showing the proxy and
  checking its tray entry.
  Only then are the layout, the overlay's origin and the line published. A refused upload moves
  nothing. A refused overlay move puts the accepted mask back first; if that's refused too, the
  surfaces are apart, and the next attempt finishes the move under the mask Windows already
  holds. A refused show is retried the same way. Each attempt carries on from what Windows
  holds, at the dock window's next frame and with that frame's own window, at most three times
  in a row. A new position choice replaces the request and gets three more. If the last attempt
  fails with the surfaces apart, or with the proxy never shown, the dock fails closed: its line
  is cleared and the overlay and the proxy are hidden, so no line shows without its band and no
  band takes clicks without its line. An overlay that won't hide is left empty. A proxy that
  won't hide has its mask emptied instead, and if that's refused too the shell quits with a
  logged error rather than leave a band taking clicks. The dock comes back on the next position
  choice; a display change doesn't bring it back yet, under the display limitation (OSC-188).
  Drawing frames come from the dock's window, so drawings stop moving while it's hidden
  (frame-rate.md). The surfaces sit behind a small `Surfaces` trait, so the tests run every
  failure against a fake desktop. Windows may not report the mask moving under a still pointer,
  so the owner rechecks hover after the dock moves.
- **Painting.** The dock window is the click-through overlay, placed once per accepted
  placement. It repaints when the accepted placement changes and whenever the dock is refreshed:
  Listening, a link change or a settings notice. A settled dock has none of these, so it costs
  nothing.
- **Listening** turns the line's fill to the theme's primary colour.
- **Peek.** Pointer entry on the band opens the status panel as the peek, with Kumo beside the
  link status, the offline notice and the settings-not-saved notice; a button-down does
  nothing. An open peek stays while the pointer is over the band or the panel, and the 80 ms
  grace timer covers the gap between them. The panel's background is blurred where Windows
  allows it, with 85% opacity as the fallback. The stretch is gone with the old pill: motion
  trials return with the pull (C2a), and `cargo xtask bench stretch` says so.
- **Screen line.** The dock and its peek say nothing about the screen, in any state: no icon
  and no tooltip, whether a hold will send the picture, the setting is off, or something else
  stops it. A hold says nothing about the picture it will send, and shows the
  [pointer's line](#a-screen-holds-pointer-line) instead. When the picture isn't included,
  the line under the status says why, in place of the settings notice; when it is, nothing
  shows and history carries its icon. The typing panel shows the same line when no voice
  status does. A hold that is voice only from the start shows nothing.
  `Presence::refresh_screen` pushes the line after link events and dock refreshes; it
  compares first, so a batch that changes nothing allocates nothing.
- **Screen note.** The same refresh tells the conversation's model (`Threads::screen_sees`)
  what [the check](ipc.md#screen-holds) says of the default model: a hold sends it the picture
  (`On`), or it can't take one (`ModelCantSee`). The first answer after start-up is
  remembered and says nothing. A changed answer leaves one `ScreenNote` in the hold's target
  conversation when that is the open one and its first page has landed: a centred, muted line
  with the picture's icon, after the newest message, saying the model doesn't support
  screenshots or that it does. The other states (the setting off, not ready, a thread with
  its own model, no capture) say nothing and leave what is remembered alone. The note lives
  in the shell only and is never stored: a newer one replaces it, a change while the target
  is another conversation, one with no thread yet or one whose page hasn't landed drops it,
  and a restart forgets it. It isn't a message, so paging up skips it when it looks for the
  first one (`first_message` in `presence/messages.rs`).
- **Kumo in the peek.** `presence/kumo_view.rs` owns a 64-pixel Kumo. Its body is baked once,
  on the background executor at the launch scale, and kept across hiding as a prewarm; a scale
  change needs a restart (OSC-188 wires display changes). The peek is 380 wide and only as tall
  as its content (124): Kumo, the name and the status form one row, with Chat…, Tasks… and
  Settings… below; Quit lives in the tray. Size and weight carry the hierarchy, since muted
  text fails AA contrast over the glass. Chat… opens the typing panel in its own 380×140
  rect, anchored to the accepted dock like the threads and settings panels, so a refused
  move never detaches it. The typing and threads panels get their notices pushed by
  presence instead of reading presence when they draw, because a new window draws its first
  frame while presence is still opening it. Opening the peek blinks once, or shows one still
  frame under reduced motion, and Listening changes the mood. Each opening and each Listening
  edge re-reads the system's reduced-motion preference through Kit's
  `apply_system_reduce_motion`, since Windows posts no change Kit can follow. Frames come from the peek window's next-frame
  callback, paced by the frame-rate cap, and stop once nothing animates, so a settled peek
  shades nothing. Each animated frame is a new image and the one it replaced is dropped a
  frame later (OSC-175's exception until the images are pooled). Quit logs how many frames
  were shaded and how many repeated the one before.

Unit tests put the line at 125% and 150% from a fractional origin and check the last owned
pixel and the first pass-through pixel on each side, check that the band fits its slot at
every scale, and check that only an accepted upload moves the line. Real click receipt on the
band and pass-through beyond it are desk checks.

## Dock shapes

Shell core places every shape of the dock from one edge. `Position::peek_shapes` takes the saved
place, the physical work area and the current scale, and returns all the shapes or none: an area
too small for any of them refuses the whole place. Centres are computed in physical pixels and
rounded once. Sizes below are logical pixels.

- **Bar.** The pill is 64 × 6, 5 from its edge, upright on the side edges. Along-edge positions run
  left to right or top to bottom between the 76 centre insets, which keep the bar's ends 44 from
  the corners; an edge too short for both insets puts the bar at its middle.
- **Band and corridor.** The band is 96 × 24 against the edge around the bar. The corridor is the
  band's width from the edge to the card.
- **Peek.** The 340 × 92 card, radius 22, is 64 from a top edge and 30 from the others, centred on
  the bar and pushed to stay 12 inside the work area. On a work area too small for it, the card
  shrinks to what fits inside those margins (140 × 110 gives a 116 × 34 card) rather than leave it.
- **Kumo.** A 64 square centred on the card's upper side. Kumo is a picture and owns no input pixels.
  On a side edge, the card moves down only as far as needed to make room for Kumo above it,
  stopping at the card's lower margin if the work area is too short for both. The bar stays put,
  and Kumo keeps the same place on the card at either end. A place whose Kumo square would
  leave the coordinate range is refused.
- **Panel.** 520 wide, at most 600 tall and never taller than the work area less 48, radius 22,
  24 from the edge, centred on the bar and kept 12 inside the work area.

The bare peek shows the saved centre-of-screen position at top centre without changing the
setting. GPUI still uses its 56 × 3 `LineFrame` and places along-edge choices at the nearest named
anchor. Settings and the tray check that same named anchor without resaving it.

`Position::snapped` turns a released drag into the place to save: the bar's centre is clamped to
the edge's usable span, then the nearest named place within 24 wins, a tie going to the lower
permille, and otherwise the point is saved as `Along`. Distances are measured to the places'
exact centres; only painting rounds. An empty edge or an unusable scale saves nothing.
Neighbouring places on a top or bottom edge are (L − 152) / 2 apart, so two are within reach of
one release only on an edge of 248 or less.

[What the dock wants](#what-the-dock-wants) decides when the peek is open. At rest only the bar's band owns input. When open, the mask also owns
the corridor from the band to the card and the card's rounded shape. Rows are the exact union of
those shapes, never their bounding interval: they sample the card at pixel centres, so a side-edge
row at the card's rounded corner holds two spans, the corridor and the card, with the app's pixels
between them. That is two of the mask's four spans a row. Hover opens the peek; a click on the band
does nothing, and a click on the open corridor or card opens the panel.

```mermaid
flowchart LR
    P[Position + work area + scale] --> S[Shapes]
    S --> R[mask rows: band, or corridor + card]
    S --> D[Dock envelope]
    S --> PE[Panel envelope]
    D --> PE
```

Two envelopes separate paint from input. The Dock envelope bounds the corridor and card, pads them by 32
for shadow, squash and overshoot, keeps 78 above the card for Kumo and its light, clips to the
work area, and sizes the proxy's mask bitmap. The Panel envelope includes the Dock envelope and
the panel, padded the same way. It sizes the visual overlay in every pose, so changing pose
never changes the window origin under a presented frame. Neither rectangle fills gaps in the
rows. The [NativeShell adapter](shell-nsh.md#the-dock) owns applying those rows and requesting
panel activation. Dragging is separate.

## What the dock wants

`presence::wanted::Surfaces` is the one writer of what is wanted: which surface should be open
(the dock, the docked panel or the window, and whether that window is minimized), what holds
the peek, and which surface is live. It never claims anything is on screen. Each native window's
owner reports what it shows, tagged with the opening or generation `Surfaces` issued, and a
report for any other one is dropped. `step(now, event)` returns `[Option<Effect>; 3]`: at most
one request to a window's owner, the window ask that waited for a panel, and one wake, as `Copy`
values, so it allocates nothing.
Only `Surfaces` asks for a hide, and the hide names its opening.

- **The peek's holders.** `PeekHolders` tracks the pointer and a voice turn, each on its own, and one
  deadline that every holder only extends, so none ever shortens another. Leaving the owned rows
  gives 260 ms of grace, a touch or pen tap on the bar six seconds, a spoken turn's end 1.5 s and a
  failed one's six seconds; a turn dropped before anything was said gives none. A tick carries
  only the clock, so a late timer closes nothing whose deadline still runs. The dock owns no pixel
  under a fullscreen app, once the panel reports `Shown`, or while the window is shown and not
  minimized. Showing the panel or the window, and entering or leaving fullscreen, releases the
  pointer and the deadlines; a voice turn stays. The NativeShell pump starts unplaced and
  forwards the native dock's receipts to `Surfaces`. A drag temporarily shows just the band:
  it releases hover but preserves a running turn and the maximum deadline.
- **Requests to type.** Only a click inside the open peek, the shortcut's double tap, the tray's
  icon or Open command and the window's "Back to the dock" make one; a hover, a tap or click on the bar, voice and
  every report never do. While a window exists, minimized or not, every request but "Back to the
  dock" shows that window on the asked tab instead. The double tap does nothing under a
  fullscreen app; an unknown fullscreen state counts as clear. Esc restores the previous app
  only for a peek click or a double tap, never for a tray ask.
- **Leaving.** A departure to another app closes the panel only after its activation. The tray's
  icon closes a wanted panel, and a tray click within 250 ms of a departure's close is that same
  gesture and does nothing. A fullscreen report closes the docked panel itself and leaves the
  window alone. A refusal is answered with the opening's hide, like every other close.
- **The live surface** may paint Kumo and accept draft edits, and moves at one handover: to the
  window at its `Shown`, to the docked panel at its `Activated`, which hides the window. A
  refusal before then changes nothing live. A minimized window gives live to the dock, and its
  restore takes it back. One change is in flight at a time: the window asked for while a panel
  arrives waits for that panel's activation, any other request during a change is dropped, and
  every native owner ends each new arrival with a terminal report from its own deadline. Closing the live window mid-handover ends the arriving panel too; a
  window minimized or closed before it arrives leaves the panel live.

```mermaid
stateDiagram-v2
    Dock --> Panel: peek click, double tap, tray
    Panel --> Dock: Esc, departure, tray, fullscreen, refused
    Panel --> Window: open as window, live at Shown
    Window --> Panel: back to the dock, live at Activated
    Window --> Minimized: minimized, live to the dock
    Minimized --> Window: any request to type, live at Shown
    Window --> Dock: closed
```

## Gate observer

`kumochi --gate-observer=<file>` records what the dock really did, for the gate harness. Like
the fixtures it needs `--quit-after-ms` or `--smoke`, or the shell refuses to start, and so
does `--receipt-fixture`, which also needs the observer and only starts the dock middle-left
for the gate's click-receipt phases. The tray's nine positions are unchanged. A normal run has no observer, no file and no writer thread.

The observer, the input diagnostics and the paint stamps are compiled only with the shell's
`gate-recorder` feature, and in its tests. Release and default builds leave them out, along
with the hit proxy's stamps, and refuse `--gate-observer` and `--input-diagnostics` at launch
rather than ignore them. xtask's gate and bench builds turn the feature on, and
`gate-draw-replay` implies it. With the feature, a run without the observer pays only the
check that it is absent.

```mermaid
sequenceDiagram
    participant UI as UI thread
    participant Proxy as Hit proxy (same thread)
    participant W as Writer thread
    UI->>UI: place: UpdateLayeredWindow
    UI->>W: commit + geometry (exact rows)
    UI->>UI: draw: the dock's stamp paints
    UI->>W: paint frame=F
    UI->>Proxy: PostMessage(frame F)
    UI->>UI: Present returns, WM_PAINT ends
    Proxy->>W: drawn frame=F (dispatched after)
```

`main` creates the file, a bounded queue of 256 fixed-size records, 256 spare row tables and the
writer thread before GPUI starts. The UI thread only stamps the performance counter and moves a
record into the queue without waiting; the writer formats it and flushes whenever it catches up.
A record is a few words. A geometry's 512-row table stays on the heap: the UI thread fills its
own table, swaps it for a spare and moves only the pointer through the queue, and the writer
hands the table back once it's written. So a commit allocates nothing and never copies a row
table on the stack; with no spare left, the geometry is dropped and counted like a full queue.
Each record is one line:

- `startup version=2 pid= dock_hwnd= panel_hwnd= proxy_hwnd= scale= position= work_area= dock= overlay=
  panel= qpc_frequency= row_cap=512 queue=256 repaint_message=0x8010 marker=0x43505331`. It
  follows the first position's commit and the paints GPUI makes while it opens each window.
  Rectangles are `x,y,width,height` in physical pixels.
- `geometry id=G origin_y=Y rows=N trimmed=true|false spans=…`, sent the first time a mask
  proposal's rows differ from the last one sent. Each of the `N` rows from `Y` is
  two `drawn` spans and then four `owned` spans, comma-separated, rows separated by `;`, each
  span `left:right` (half-open) or `-`. The drawn spans are one per shape: the line with its
  drip, then the body with its stub. Four is `ROW_SPANS`, what a hit-mask row holds: two shapes,
  each with a current and a previous snapshot. For the line, the first `drawn` is its `paint`
  and the first `owned` the band's `row_spans` the mask is given, not a copy; the rest are `-`,
  and `trimmed` is always `true`. Version 2 is this row; version 1 had one drawn and two owned.
  The gate harness requires
  each row to own what it draws, and a committed geometry to own exactly its `proxy` rectangle.
  Taller than 512 rows, it's `… overflow` with no rows, never truncated.
- `commit seq= begin_qpc= qpc= result=shape|moved|unchanged|failed proposal=G epoch=E
  geometry=A proxy=…`, after every `UpdateLayeredWindow` call. `begin_qpc` is read right before
  the call and `qpc` when it returned, so `[begin_qpc, qpc]` holds the whole upload; when Windows
  starts routing by the new mask inside it isn't known. A gate excludes a click whose input
  interval overlaps a changed-epoch upload's. Without the observer, no counter is read. `proposal` is the
  uploaded geometry; `epoch` and `geometry` are the accepted state after it. Only an accepted
  change of rows (initial, or a new position) advances the epoch; a failure logs its proposal
  and leaves both.
- `hover id=H qpc= visible=true|false click_qpc=`, on every status panel show or hide. The
  legacy name and paint IDs are unchanged. `qpc` is state entry, before native placement;
  `click_qpc` keeps its legacy name but carries the native pointer-entry counter when a pointer
  entry opened the panel, and zero otherwise; older builds always log zero.
- `paint frame=F qpc= kind=dock|panel hover= drawn_epoch= drawn_geometry= mask_epoch=`. A dock
  frame is stamped by the dock's zero-size `Stamp` element with `hover=0`; `drawn_geometry`'s `drawn` spans
  are the rows it paints, and `0` means no commit yet. A panel frame is stamped by a zero-size
  element in the panel, present only with the observer, with the latest `hover` id and
  `drawn_epoch=0 drawn_geometry=0`. Frame ids count across both.
- `target frame=F qpc= kind=stop hover=H rect=x,y,w,h inside=true|false`, from the status
  panel's Stop button each time it paints: its painted bounds in physical screen pixels (the
  panel's client origin plus the bounds GPUI laid out, times the scale), not a guessed spot. A
  wrapper hands every phase to the button, so its layout and handling are unchanged. The
  panel's stamp is its first child, so `frame` is the panel frame this paint belongs to and
  the paint lies in its `[paint qpc, drawn qpc]`; `inside` says the bounds lie within the
  panel's client area. Only the status panel's Stop is recorded, not the typing panel's.
- `drawn frame=F qpc=`: the paint posts its frame id to the proxy. GPUI on Windows draws and
  calls `Present(0, 0)` synchronously inside the window's paint message, so the proxy, on the same
  thread, dispatches the post only after that returns, for the panel as for the dock. A present
  in `[paint qpc, drawn qpc]` on that surface's swap chain is that frame's; this bounds when it
  was submitted, not when it was shown. `open_window` paints each window once before the proxy
  exists, and presents it on a later frame. Up to 8 such frames are kept and posted from that
  window's next frame after `startup`, ahead of its present, so the dock's cold first frame
  keeps a wider but still bounding interval. A ninth counts as `post_failed`.
- `click qpc= point=x,y mask_epoch= marker=0x43505331`: a left press on the proxy whose extra
  info is `INPUT_SESSION_MARKER`. `point` is the press's physical screen point from
  `GetMessagePos`, as Windows routed it, not the client point converted with the proxy's
  origin at dispatch, which a move in between would shift. Other clicks are never read or
  recorded.
- `repaint qpc=`: the harness posted `OBSERVER_REPAINT_MESSAGE` to the proxy, and the dock is
  asked to repaint with no input. Without the observer, the proxy ignores it.
- `close commits= frames= dropped= overflow= post_failed= unposted=`, then the writer's `end
  lines= write_errors=`. A missing close or end line, or any nonzero `dropped`, `overflow`,
  `post_failed` or `write_errors`, makes the run invalid for the gate. `unposted` counts early
  frames whose window never drew again, such as the hidden panel's; they have no `drawn` line,
  so a gate that joins one of them is invalid. At Quit the observer stops before it takes these
  counts: later frames, commits and proxy notes record nothing, so the counts match the lines
  above them, and frames still in flight keep no `drawn` line. The writer then writes every
  record it already accepted, then `close` and `end`.

Records hold geometry, handles and times only: no text, prompts, screenshots or other apps'
content. Unit tests cover the exact rows, the overflow, the epoch rule and every line's format;
display timing and click receipt need an approved session.

## The drawing

`crates/shell-core/src/drawing.rs` holds what's drawn: at most four scenes by `SceneId`, each a
list of steps, and the recovery that restores them on each connection. It's plain state, no
GPUI, so its rules are unit-tested. `runs.rs`, beside it, keeps the runs, turns, the fence and
the answer text, and hands it the steps it lets through.

- A live step for a new scene admits it the way the brain does: the newest four, evicting the
  oldest, so a `ClearDrawing` never names more than four.
- `drawing()` is true while a scene is shown or a recovery Esc could cancel is awaiting or
  receiving, so Esc with nothing moving clears, recovery included. A moving run still stops
  first.
- On a disconnect the shown scenes stay until the next `Scenes` reconciles them; recovery state
  and held chunks go.
- Scene ids, revisions and counts are the only things it reports; its errors never carry labels.

An Esc press that revoked a pending hold's input belongs to that hold, and to the run the
hold became, once the hold is torn down. It never goes on to the ordinary Esc action, so it
leaves the drawing up. The teardown can be applied before the press is:

- by the hold's cancelled `End`, at the raw Esc-down a delivery ahead of the hotkey's, or in
  the hotkey's own delivery just before `native_escape`;
- by the brain's reply to the press's `GestureCancel` or by the hold's own run, which arrive
  on the link while the press still waits for a busy app: the hold's `Cancelled` status, or
  its run's `Answering`, `Done`, `Failed` or `Interrupted`.

So `Voice.ended` is a receipt for the pending hold torn down last, whichever road tore it
down, with the run the hold became once a run state has named it. `end_voice` writes it
where it takes the hold, and `voice_run` where the held run's state removes it.
`native_escape` takes only the receipt matching the captured gesture. A press naming it does three
things at most:

1. It takes the marks that are up, as any press does.
2. If the receipt's run is the run Esc's stop would stop at that moment, it stops that run
   with a scoped `Stop` or `StopScenes`, without promoting its run id. Selection uses the
   ordinary effective target, including its conditional promotion to newer Presenter work.
   With no live run, only moving Presenter work supplies a target. A terminal `RunState` doesn't settle it:
   the run's data can still be arriving, and its drawing can still be entering after its
   end.
3. It brings `Activity` up to date.

It makes no other stop or clear decision and clears no ordinary drawing. When another run is
what Esc would stop, or the hold's run has ended and nothing of it moves, the press stops
nothing.

The pending hold and ended receipt each retain one `RunTail`: run, thread, control closure
and raw data end. Updates OR the two closure bits before teardown or suppressed feedback.
Control closes on a terminal RunState or an accepted successful ThreadDeleted for that thread,
even without last_run. Raw matching-session RunEnd closes data before credit is returned;
an end held before the first naming state is reported by that state's Applied.input_ended.
These stamps are not screen-watch completion and survive Answering until receipt consumption.

Runs owns one pending-stop map for selected receipts and automatically cancelled holds still
missing either closure. A rejected hold's genuinely new first naming folds uncredited held
data before registration, so a prebind raw end is retained even after its voice receipt was
consumed or replaced. Its original automatic stop remains owed and uses exact Presenter
dispatch, without the direct key path's target-equality test: owned cuts use StopScenes;
otherwise the original Stop is sent. Historical/repeated origins still receive exact local
cancellation but cannot create a new input entry from closure knowledge no longer retained.
Duplicate registration preserves observed bits; both closures retire the entry, and connection
loss clears the map and stamps. Stopped disposition is captured before terminal retirement,
so the retiring callback cannot show feedback or restore a retry. Already-received Presenter
work keeps its own stopped tag after raw input retires. No completed-stop history is retained.

The receipt cancels nothing itself, and one left behind takes no later press. A press names a
gesture only when it revoked that hold's input itself: `cancel_input_gesture` hands a tracked
id out once, a teardown clears it, and the fence never reuses an id. A hold that was never
pending leaves no receipt, so the press after a refused hold is an ordinary one, and a lost
session drops the receipt.

Before owner effects and again before deferred intents, a named native Esc whose captured
session is no longer live is consumed without touching the replacement session. A fresh
unnamed Esc still follows the ordinary route. A consumed current-session receipt discards
held-word recovery only for its own gesture, leaving a newer hold's copy recoverable.

[ipc](ipc.md#scenes-and-recovery) has the recovery states and the install rules.

### The drawing owner's sequencing

`presenter/owner.rs` in shell-core holds the shell's sequencing of the presenter, with no GPUI
import: the order a paint is acknowledged in (`ack_paint`: a failure's effects first, then each
`StepShown` while the paint counts, then the first paint's start) and the scene watchdog's arming
(`watchdog`, and `watchdog_fired`, which does nothing once the deadline or the session has changed).
It also dispatches the presenter's effects in order (`scene_effects_at`: a broken stream or a
refused control ends the connection, and a consumption that ends the session stops the dispatch),
applies a worker's completion after the effects already ready (`completed`), routes a stop
(`stop_run`) and ends or forgets the connection. It also runs the frame step (`frame_at`: the pacer
first, then the scenes and the runs when the activity changed; `draw_current_at`: placement, the
presenter's advance, narration, the sample, the overlay's sync, where a drawing that can't be shown
is refused, then the watchdog). It drives the shell through `owner::Port`. The GPUI shell's port is
`overlay::driver::Driver`, the presence and its context; it also runs the preparation workers, arms
frame callbacks and syncs the overlay. `Presence` keeps thin wrappers named `paint_observed`,
`scene_watchdog`, `scene_effects`, `end_scene_connection`, `stop_run`, `want_frames`, `frame_at`,
`draw_changed`, `draw_changed_at` and `line_changed`, with `scene_effects_at` for tests only.
`paint_observed` keeps the App-phase paint guard and the recovery tests' hooks around the call, and
`frame_at` arms the window's next frame or idles the loop.

Two port hooks serve a shell that paints through the renderer's `Painter`; the GPUI driver keeps
both empty defaults. `Port::cut` runs once per dispatch that sends a `ClearDrawing`, `StopScenes`,
`StepFailed` or `SceneFailed`, and when the connection is forgotten (`forget_scene_connection`,
public so a shell's own link end can call it). Hooking the dispatch rather than its callers means
every clear, stop and failed scene cuts, whichever path made it: `stop_run`, Esc's stop, a failed
step or paint, a refusal or a refused send. A `StepFailed` always carries the scene's stop point,
so it always cuts. A scene the brain removes sends nothing, so it doesn't cut; the next frame
drops it. The frame step never cuts. A compound dispatch can cut twice, through a nested
consumption or a refused send; the renderer holds a barrier sent while one is out and replaces any
other that waits. `overdue` asks `Port::host_overdue`, which retires a host past one of its
deadlines, and then refuses every drawing as failed. A shell asks it on a tick and at the painter's
next deadline, never from the frame step.

`presenter/text_profile.rs` in shell-core holds the drawing font's startup sample, with no GPUI
import: the corpus, the weights and sizes it is measured at, the floors and the padding, behind a
`Shaper` the shell supplies ([the brain's count](scene.md#the-brains-count) says what it
measures). The GPUI shell's shaper and the cache that reuses a sample per family are in its own
`presenter/text_profile.rs`.

### The drawing host

A shell that paints through the renderer's `Painter` decides when to open, count, hide and retire
its window with `presence/drawing_host/machine.rs` in shell-core. The window lives on the stage
thread, so every step is a control whose receipt comes later. The GPUI overlay keeps its own
`Visibility` in crates/shell, and both follow the same rules: a host is never shown before its
receipt says so, blank before hide, one window at a time, and a host whose show or hide is
uncertain is never shown again. The two copies last until the GPUI shell is removed.

`DrawingHost<H>` is generic over the renderer's host id and drives it through `HostPort`: `open`,
`retire`, `shown` and `hidden` go to the painter, and `bind`, `revoke` and `gone` go to the
capture lease. It writes `Frames::shown` itself, so that flag is true exactly while `counted()`.
The lease comes in fresh on every call as `Terms`, built from the exclusion's `Stand` by
`Lease::of`. The machine keeps only generations: the one each open was asked under, and the one
an open host is kept out of capture under.

```mermaid
stateDiagram-v2
    [*] --> Closed
    Closed --> Opening: visible sample / open, bind if a lease is in force
    Opening --> Open: Opened shown
    Opening --> Closed: Opened failed, gone / revoke, gone
    Opening --> Retiring: hidden sample, Ended, overdue or quit / retire
    Open --> Retiring: hidden sample, Ended, overdue or quit / blank, hidden, retire
    Retiring --> Closed: Retired gone / gone
    Retiring --> Lost: Retired gone after the last retire / gone
    Closed --> Lost: open refused or quit
    Opening --> Lost: Opened with a window left, retire refused
    Open --> Lost: retire refused
    Retiring --> Lost: Retired not gone
```

`stopped` sends every state to `Lost`; the diagram leaves those edges out. No receipt opens a
host: after a proof, the next sync that still has something to paint opens one.

- **Counting.** Paints count while the host is `Open` and either no lease is live or the host is
  kept out of capture under the live one, by its `Opened` or a later `Excluded`. A lease in force
  but still acquiring isn't live. A newer live lease with no cover uncounts the host; it isn't
  retired.
- **The lease.** An open asked under a lease in force binds the drawing slot to the host, and a
  failed open revokes that generation only. `gone` runs on every proof: `Retired { gone: true }`,
  a failed open that left no window, or `Stopped { gone: true }` for the tracked host.
- **Lost is final.** It comes only from render's final cases: a `gone: false` receipt, `open`
  answering none, `retire` answering false, or `stopped`, and from the last retire. A visible
  sample then fails every time
  and nothing opens. A missed deadline isn't one of them: `overdue` retires an open or opening
  host, names a late retire once, and the host reopens after the late proof, as render does.
  A retire refused from `Opening` drops the lease that open was asked under, so a later failed
  open revokes nothing; the bound slot still holds captures back until the host is proved gone,
  so it fails closed.
- **Order.** A retire can queue behind an open, so a failed open while retiring stays retiring
  and the retire's receipt decides. No open is sent before the last host is proved gone. A
  failed open that left no window returns to `Closed`, so each visible sample opens again with
  no bound, as GPUI does, until a later rule bounds it.
- **Unasked ends.** An `Ended` retires the host. The first since a paint counted lets the next
  sync reopen it after the proof. A second before a paint counts makes that retire the last and
  refuses, so a host the system keeps ending stops instead of reopening forever.
- **The last retire.** `quit`, or a second unasked end, retires the host for the last time. While
  that retire is out, a visible sample is refused at once rather than waiting for the proof, and
  its proof ends in `Lost`.
- **Departure from GPUI.** After a refused hide or a failed open that left a window, GPUI opens a
  fresh window at the next show. The renderer admits no second window before the first is proved
  gone, so the drawing host goes to `Lost` instead. GPUI also reopens after every `Ended`; the
  drawing host stops at the second before a paint counts.

What the callers owe:
- The shell maps each `Report` for the current host into these calls, holds no `Ref<Frames>`
  across them, refuses drawings when a call answers an error or `overdue` answers true, and on
  `Stopped`, pending ones included. It calls `stopped(None, false)` when the stage's route ends
  with no `Stopped`: a closed painter's stage thread sees its inbox go, posts `Stopped` and drops
  the route, so every receipt still queued is applied first.
- The shell's `Sample` follows the presenter: a connection that starts or ends redraws, so an
  emptied presenter leaves no visible sample behind.
- The lease's owner builds `Lease` only through `Lease::of`, routes `Excluded` to the host before
  the exclusion, and calls `lease` after every change in liveness.
- The shell calls `painted` for each counted paint, `quit` once when the quit begins, and holds
  the quit until `awaiting()` turns false or its deadline passes.

## A screen hold's pointer line

While a screen hold's keys are down, the shell draws where the pointer goes, in the drawing
overlay, as the picture will show it. `presence/ink.rs` holds the three pieces.

- **The sampler.** `Sampler` owns one hold's [path recorder](input.md#a-holds-pointer-path) and
  the line as the overlay strokes it: the recorder's points and then the pointer's own place.
  The kept points trail the pointer by the recorder's easing, so the last stretch is what makes
  the stroke reach the pointer. The line is reserved once, for 2,048 points, and is copied from
  the recorder only on a frame that changed it, so the sampler allocates nothing. Asking GPUI
  for the next frame (`on_next_frame`) allocates twice a frame, pointer moving or not.
- **The strokes.** `strokes` builds the line as two paths: a white edge, then a pink core to
  paint over it. The brain paints the same path on the hold's image as one capsule per segment
  (`crates/brain/src/screen/ink.rs`), so the strokes have round joins and round ends
  (`Scratch::capsules`). The colours and half-widths are the painter's: pink `255, 20, 147`,
  1.5 image pixels for the core and 2.5 with the edge. A width on screen is the picture's width
  mapped back to the display: the brain shrinks a display to fit 1,280 by 720 and never enlarges
  it, so on a 2,560 by 1,440 display the line is 6 physical pixels of pink inside 10 of white.
  Neither crate sees the other's numbers; a test on each side pins the same literals.
- **What a frame costs.** GPUI takes each path by value, so the line is two exactly sized
  allocations per frame, handed to GPUI like every other stroke in the overlay. A line that
  needs more vertices than the stroke scratch holds is refused, not grown.
- **The stamp.** `Presence::acquire_stamped` takes the capture lease and then reads the
  performance counter. Every surface was excluded before that reading, so the brain's capture
  can refuse any frame drawn before it. A reading that isn't a positive number gives the lease
  back and refuses.

Points are physical desktop pixels, and the overlay covers the primary display from the
desktop's origin, so a point needs only the display's scale to become the overlay's logical
pixels. A point is drawn at its pixel's centre, where the painter puts it.

**While the keys are down** (`presence/voice.rs`). A hold whose recognition went out as
`ScreenHoldRecognized` starts a sampler from where the pointer was read at recognition. A hold
whose pointer couldn't be read then still sends the screen, with no line.

The pointer is read once on every frame, with no timer (`line_frame`), and each frame asks for
the next (`want_line_frame`). Until the overlay shows, the frames are the dock's, because
Windows paints no hidden window. Once it shows they are the overlay's own, so the pointer a
frame reads is in that frame's paint. These frames come at the display's refresh and not at
the [Max frame rate](frame-rate.md): the line follows a hand, and a capped line trails it. A
frame ends the line when the pending hold is no longer this one, was released or has ended. It
reads the pointer without blocking and skips a failed read. It repaints only when the line
changed. So once the eased line has caught up with a pointer that rests, about 45 ms and up
to 3 more points, a frame keeps no point and asks for no paint. The line also stops in
`end_voice`, which every cancel and failure reaches, and as soon
as the standing notice stops being `On` (`screen_changed`, after every batch of link events).
That last stop is the gesture's one ask about its release, so the release sends nothing even
if the notice comes back, and the hold's line says why.

The overlay shows while a drawing is visible or the line has points (`sync_overlay`), so a line
alone shows it and a line's end hides it when no drawing is up. The show opens the overlay's
window and a successful hide closes it, so after a successful hide no overlay window exists
until the next show. As before, a refused show keeps its window until a hide or the next show
retires it, and a refused hide keeps its window until the next show replaces it. A line's
first show waits for that open, about 20 ms on Rez and about 230 ms in a build with debug
assertions, where the window backend compiles its shaders at run time; until the overlay
shows, the line's frames are the dock's. If an open fails, the next show tries again.

The overlay's window was once opened hidden at launch and again after every hide, to save that
wait. Kept open hidden, it made the UI thread use a full core while the app was idle, mostly in
kernel time, with nothing painting. The Windows-level reason was never found. Don't open the
overlay ahead of a show again without an idle measurement (`cargo xtask bench idle`) that shows
the idle CPU stays near zero.

Both strokes are rebuilt on
every overlay paint, about 1.2 ms at the 2,048-point cap on Rez. That isn't what costs a long
line frames: a frame is shown only if its time to Present and its GPU work fit the compositor's
pickup point together ([The present budget](frame-rate.md#the-present-budget)), so the
`shortcut:` at the build, keeping the triangles between paints, wouldn't be enough alone.

**At release** (`release_screen`), the line stops. If the release still owns its input,
`Runs::releases_screen` checks consent and the pointer read with the release picks the
display. A release without a pointer sends nothing. `acquire_stamped` takes the lease and
the stamp; `Runs::screen_release` builds the one `ScreenRelease`. The owner checks input and
lease ownership again before starting the watch and again before sending the message.
`KeyUp` follows for an uncancelled hold. A stale release leaves the hold voice-only; a
reset cancels it. Cleanup drops only the failed release's watch and lease. A release
while the preceding capture still owns its lease is refused. A successful hide never opens
a replacement: the next overlay window opens with its show. A release can still open one in one
case: when the overlay isn't showing as the line stops (its line never drew, or its show
failed), the line's stop (`stop_line`) resamples the drawings, and a different timed drawing
that comes due at that instant opens its window before `acquire_stamped`, which then covers
it. A window opened under a held lease joins it before it is shown, as every late surface does.
A new window's show covers it itself, so `reach_overlay` checks the lease after every show and
hide: if the cover was refused and revoked a sent lease, the brain hears `ExclusionLapsed`
before the drawing's own recovery runs.

The line is drawn on the primary display only, like every drawing. A release with the pointer
on another display sends that display's picture with an empty path: what the model gets never
shows a line the user didn't see on it.

The line and the screen marks take the primary display's scale from the overlay's window when
one is open, and from the dock's otherwise (`line_display`). The line's recorder keeps the scale
it took at recognition for the line's geometry; the marks take theirs again at release. With no
overlay window open, either can be the dock's, which is wrong when the dock sits on a display
whose scale differs from the primary's. Rez has one display, so that case is untested.

`measure_the_hold_line`, an ignored test beside the code, times building both paths for lines
of 2, 256 and 2,048 points, and a sampler's worst case of a new point on every frame.

## The screen watch's sources

Screen marks stay up only while nothing may have changed the screen
([Screen scenes in the shell](scene.md#screen-scenes-in-the-shell)). What tells the
watch on Windows is shell-core's `platform/windows/screen_watch.rs`, beside the `Sources` trait
it implements, so any shell can start it. The GPUI shell makes it with a wake (`Wake`, an
`Arc<dyn Fn()>`) that queues a `PresenceEvent::ScreenWoke`, and `Presenter::watch_sources`
installs it once when a Windows presence is created. The shell's keyboard arm, proxy and overlay
call its `heard` and `changed`.
The Windows platform guard stays: other platforms install no source, so the watch refuses
and a screen scene is skipped. There is no evidence-only feature or launch switch. The
former check-shipped task was removed with its now-empty evidence-feature list; clean builds
still use the shell and brain packages with default features, with release validation separate
from any external instrumented Dev build.

Every build reports a hold's recognition, its run and its end to the watch, sources or not:
where each report is made is in [The shell's reports](scene.md#the-shells-reports). A
release is reported only when sources are installed. Without them no watch runs, and a
screen scene that arrives all the same is skipped.

Every source does one thing: it sets the watch's bit and calls the wake, which carries nothing.
The call allocates nothing; what the wake queues is the shell's, and the GPUI shell's queues a
`PresenceEvent::ScreenWoke`, which may allocate. The keys, the window in front and the proxy's
messages queue at most one wake while a watch listens, because the presenter's read of a set
bit ends the watch. The mouse thread queues at most one for each arm, however often its bit is
read and set again, and that one can arrive after the watch has stopped. The event loop
answers with `Presenter::source_woke`. Which key it was, where the pointer was and which
window came forward stay inside the module and are never logged. An answer a source can't get
counts as a change: a record that can't be read, a window that can't be named.

| Source | Heard by | Registered | Counts when |
|---|---|---|---|
| Keys | The proxy's keyboard Raw Input, as `Keys::on_message` reduced it | Always; inert unless a watch is armed | A key goes down while another process's window is in front, unless it repeats a talk key the released hold still had down |
| Lock, desktop switch, suspend, lost keys | The same adapter's `Reset` | Always; inert unless armed | Always |
| Display and scaling | `WM_DISPLAYCHANGE` on the proxy, `WM_DPICHANGED` on the overlay's subclass | Always; inert unless armed | Always |
| Window in front | One `EVENT_SYSTEM_FOREGROUND` hook, out of context, so on the UI thread | `start` to `stop` | The window is another process's |
| Mouse | Raw Input to a message-only window on the `screen-watch` thread | `start` to `stop` | A button goes down or the wheel turns while the window under the pointer is another process's. A move ends after one read and one mask |

- **The mouse thread** (`screen_watch/sources.rs`) is spawned once with the sources and lives
  as long as the process. A mouse can report thousands of times a second, and with its own
  window as the target none of those records reaches the UI's queue or the proxy. Arming and
  disarming are messages on its own queue, so neither interrupts a record being handled. An
  arm's bit waits in a queue the two threads share, under a lock held for one push or pop,
  until the thread dispatches that arm's message. A record costs one `GetRawInputData` and
  one mask; only a press or a wheel turn goes on to ask which window is under the pointer.
  An arm's one wake is called without waiting; what it queues, and any allocation that
  takes, is the shell's. No record takes a lock, and none logs.
- **`start`**, on the UI thread, never joins the mouse thread or waits for its
  acknowledgement. It and `stop` share one lock with that thread, held for a push or a pop
  of a short queue; its contention was not measured. `start` first gives back
  anything a failed `stop` left, and says no if that still fails. It says no, and takes
  nothing, when the process already has a mouse registration it didn't make, or when the
  registrations can't be read. Then it posts the arm for the new bit, registers the mouse to
  the thread's window and sets the hook, in that order: the arm is queued before the
  registration exists, so no record is handled ahead of it. A step that fails undoes the
  steps before it. Last it arms the UI thread's half with the talk keys the hold still had
  down.
- **`stop`** makes the UI thread's half inert at once, posts the disarm, gives back the
  registration and unhooks. The registration is removed only when it reads as still
  targeting the mouse window. It is forgotten when it reads as gone or as another
  component's, and it stays owed when it can't be read: nothing says it is gone. A second
  `stop` does nothing. What is still owed is logged with a fixed word, and the next `stop`
  or `start` tries again before anything is armed. A record the thread handles after `stop`
  returned and before it reaches the disarm sets only the stopped watch's own bit, never a
  newer watch's, and queues that arm's one wake if it hasn't been queued.
- **The thread's end**, whether its window closed, a message couldn't be read or it unwound,
  runs one guard. Nothing stays published, so a later `start` says no. The watch the thread
  was armed for, and every watch whose arm it never dispatched, counts as changed and is
  woken, the armed one only if its arm's one wake wasn't queued before, so no marks stay up
  trusting a mouse source that is gone. The window is destroyed if it is still there, and
  then its class is unregistered. A registration still standing goes with the window:
  Windows drops a mouse registration when its target window is destroyed, which the ignored
  test `a_mouse_registration_ends_with_the_worker_s_window` saw on build 10.0.26200. A
  `stop` between the publication's clearing and that destruction reads the registration as
  another component's and forgets it, and the destruction then removes it. The thread is
  not started again: no marks show until Kumochi restarts.
- **Quit** sets a flag and then posts the window a close. A thread that hasn't published its
  window yet sees the flag, destroys the window and ends. The UI never joins it.

Run natively so far: the two ignored tests in `sources_tests.rs`, once each on Windows build
10.0.26200. One registers the mouse to the thread's own window, removes it and leaves
nothing; the other sees the registration go with the window. An isolated native shell test
also exercised watch start and stop and mark expiry. These tests did not use real input or
run a normal product session.

## Held words after a lost brain

`Voice.recovery` is one slot, created when a hold is accepted and separate from the
microphone hold's teardown. It records `Stamp.session`, the gesture, the target thread and
selection revision, whether the hold asked for a picture, and the words once a matching
`HoldWords` arrives on the same session.

- A matching `HoldStored` consumes it. Thinking doesn't.
- `end_voice` discards its pending gesture's copy before any cancel goes to the brain;
  `cancel_voice` discards recovery as part of ordinary cancellation, so
  Esc, a cancel, a typed submit, a target change, deleting the thread, quitting and the brain's
  Empty, Cancelled and failures (Busy and ChoiceChanged included) all drop it. `escape` also
  drops it when no hold is pending, for an Esc during the answer. A newer accepted hold
  replaces it. Late words for a dropped slot have nothing to fill.
- A held run's `Failed` or `Interrupted` drops it too, matched by the hold's gesture or by the
  run its Thinking named, so a run that wasn't stored never gives its words back, even after
  Answering ended the microphone hold. Another run's failure leaves a newer hold's slot alone.
- Its lifetime is bounded by events, not time: a receipt that never comes keeps the one
  bounded copy until the next accepted hold, Esc, cancel, quit, a failed or stopped run, or the
  first loss.
- At the first `LinkEvent::State` loss, `recover_hold` runs before `cancel_voice`, the session
  is cleared and `Runs::disconnected` drops the main thread. It puts the words into the
  composer only when the target is the same thread (not `None`) and selection revision, a
  composer exists and it's empty. `TextView::restore` says whether it inserted. Nothing is
  shown, focused or switched. Then the slot is gone, whether or not the words went in.
- The notice is `Voice.lost`, outside `voice.status`, so the teardown, Connected and Retry
  leave it. The status panel and composer show it before the voice status. "Not sent. Your words
  are in the box." needs a real insertion; otherwise it's "Not sent. Hold to try again.", and a
  hold with a picture adds "The picture wasn't kept." A newer hold attempt, accepted or
  refused, a typed submit and the microphone owner's `HoldUnavailable` replace it, so a newer
  reason always shows; the restored draft stays where it is.

There is no composer until one has been created, by typing or by a voice answer's panel, so
a loss before that shows the plain notice.

## Perch hosts

The perch (C2b) drops Kumo on another app's title bar. C2b-1 adds the reads and the geometry.
C2b-2's carry calls them; kumo.md, "The carry", says how.

- `platform::host` holds the plain data: `PhysicalRect`, `HostId`, `WatchGen`, `HostChange`,
  the raw caption `Facts` and `Label`. A `Label` is another app's window title, so it's screen
  text. It sits in an inline buffer of 64 UTF-16 units, cut at a unit boundary without half of a
  surrogate pair, and its `Debug` prints only its length. Nothing logs it or sends it to the brain.
- `platform::windows::host::host_at` walks the z-order under a point, skipping Kumochi's own
  windows and any hidden, minimized, cloaked or click-through ones. The desktop and the
  taskbars end the walk with no host. It reads the window rectangle, the DWM frame, the
  monitor's work area and effective DPI, the host's own DPI, the title bar, DWM's caption-button
  bounds, and the standard top inset and button width. A host without `WS_CAPTION` gets a
  standard resizable window's metrics at its DPI instead of its own zero inset. The title comes
  from `GetWindowTextW`, which for another process's window reads the copy the system keeps
  and sends no message into that app's thread.
- `watch_host` installs five out-of-context `SetWinEventHook`s (location change, minimize,
  hide, cloak and destroy), filtered to the host's process and thread. They deliver
  `PresenceEvent::HostChanged { w, change }` on the UI thread's message loop. If any hook fails,
  the ones before it are removed in reverse order. Dropping the watch unhooks every hook before
  its route is cleared. A hook that `UnhookWinEvent` refuses stays in its route, marked no
  longer live so its callback sends nothing, and keeps that slot taken; the next `watch_host`
  retries it, and the slot frees only once every hook is gone.
- `presence::perch::caption` applies §10.4's caption rules. When the reported title bar and
  buttons agree, the caption is the bar left of the leftmost exclusion. Otherwise it's the
  standard band, scaled from host units by `monitor_dpi / layout_dpi` and rounded up, cut to the
  frame and the work area. For a host without a caption, the band runs from the frame's top
  (revision 12's guess). A usable reported button always stays an exclusion, and while the two
  DPIs differ it's read both as physical pixels and as host units.
- `presence::perch::place` sits the body above the title bar if the work area has room, and
  otherwise just below the caption inside the frame, with the card beside the body. Sizes
  convert at the host monitor's scale. A placement counts only if the body and the card stay
  in the work area and 4 px clear of every exclusion along the whole straight settle from the
  drop point.
