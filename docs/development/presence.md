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

The native tray menu offers position, Retry and Quit. Position is deliberately session-local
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
  same name with another procedure is refused and left alone.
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
  At the upper end of a side edge his square lies above the work area.
- **Panel.** 520 wide, at most 600 tall and never taller than the work area less 48, radius 22,
  24 from the edge, centred on the bar and kept 12 inside the work area.

The bare peek shows the saved centre-of-screen position at top centre without changing the
setting. GPUI still uses its 56 × 3 `LineFrame` and places along-edge choices at the nearest named
anchor. Settings and the tray check that same named anchor without resaving it.

`Position::snapped` turns a released drag into the place to save: the bar's centre is clamped to
the edge's usable span, then the nearest named place within 24 wins, a tie going to the lower
permille, and otherwise the point is saved as `Along`. Neighbouring places on a top or bottom edge
are (L − 152) / 2 apart, so two are within reach of one release only on an edge of 248 or less.

`PeekHolders` tracks hover and hold independently: ending either one leaves the peek open
while the other is active. Leaving the owned rows gets 260 ms of grace; a touch or pen tap on
the bar holds the peek for six seconds. At rest only the bar's band owns input. When open, the mask also owns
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

Two envelopes size the overlay. The Dock envelope bounds the corridor and card, pads them by 32
for shadow, squash and overshoot, and clips to the work area; the proxy's mask bitmap is sized from
it too. The Panel envelope grows the Dock envelope out to the panel, padded the same way. The
bounding rectangle only sizes things; it never fills gaps in the rows. The
[NativeShell adapter](shell-nsh.md#the-dock) owns applying those rows and requesting panel
activation. Dragging, voice linger and the general surface lifecycle are separate.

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