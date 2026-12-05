# The drawing renderer

`crates/render` (package `kumochi-render`) is the renderer the NativeShell shell will draw
drawings with, in place of the GPUI overlay's painter. It builds each view's geometry into a
mesh once and writes each frame as a list of small records, so a frame that animates uploads
records and never tessellates. It draws those records with wgpu on Direct3D 12 into an image or
presents them to a compositor surface from its own stage thread and host window, and rasters
label text into a page whose used part each geometry's upload copies into a texture its labels
are drawn from. No shell uses it, and nothing ships it.

## Two sides

The renderer works on two threads that share no scene memory.

- **The owner side** runs where the presenter runs. `Stager` is the presenter's `Stage`: it
  stages a `RenderCache` for each committed view, which collects the view's shared primitive
  lists (`SceneView::shared_sources`) sorted by handle and builds nothing. When a host needs a
  view's geometry, the owner copies the view into `BuildInput` batches with
  `BuildInput::add`: primitive headers, points and label text, with each rect's corner pieces
  already counted. A batch has a fixed size, so a view copies from a `Cursor` (an object and a
  primitive in it), each primitive whole, until the view ends or a part of the batch is full;
  `add` returns where the next batch starts. One batch can hold parts of several views. Each
  frame, `record` writes the frame's paint items into a `FrameBuf` as records, under the
  picture's hold, and `FrameBuf::set_swap` names the swap the frame waits on.
- **The stage side** (`src/stage`) is what the stage thread will hold. `Mesh::begin` starts
  one geometry, `Mesh::extend` builds each of its batches in order, and `Mesh::finish` ends it.
  A batch out of order or for another geometry is refused as `Failure::Order`, and any refused
  batch leaves the mesh as it was before it. A `Record` names an object, a range of its
  primitives and the sampled pose, and `Mesh::range` resolves it to indices inside that object.

A `Mesh` builds one geometry at a time, and `Mesh::begin` discards whatever it held. So all of
one geometry's batches must arrive before another geometry begins on the same mesh, or the
first is copied again from its start. A copy names only cursors `add` returned, `Cursor::START`
included, and a batch holds at most one part of a view; anything else is `Failure::Order`. A
batch whose view table, headers or other parts are full returns the cursor it was given.

Whoever owns a batch wipes it with `BuildInput::wipe`, which overwrites its points and text, on
every path: after its build, when a copy or a build is refused, and before dropping it. The mesh
never wipes a batch, because the batch may hold other views' parts.

`cargo xtask check-core` lints the stage side: a stage-side file that names `kumochi_scene`,
`kumochi_shell_core` or another `crate::` module than `stage` and `limits` fails it, and so
does a `super::super` path under `stage/` or any `super::` path in `stage.rs`. It reads
spellings, so it catches a slip and proves nothing. The scene's memory never reaches the stage
thread, so a retired view or a dead dropper leaves nothing there.

```mermaid
flowchart LR
  subgraph owner["Owner thread"]
    view["SceneView"] -->|shared_sources| cache["RenderCache"]
    cache -->|"BuildInput::add, batch by batch"| input["BuildInput batch"]
    frame["Frame"] -->|record| buf["FrameBuf"]
  end
  subgraph stage["Stage thread (later units)"]
    mesh["Mesh"] -->|"Gpu::upload"| built["Built"]
    built -->|"Gpu::draw"| target["Target image"]
  end
  input -->|"begin, extend per batch, finish"| mesh
  buf -->|"records: object, range, pose"| target
```

Records follow `Frame::paint_items`: every object's ordinary geometry first, then edge-label
chips and text. Writing them is arithmetic into reserved buffers and a binary search per item,
so it never allocates, waits or locks.

## Tessellation

The mesh is built with lyon, the tessellator main's painter uses, at the shell's pin
(`=1.0.19`), so fills and strokes match main's: polygons and rect bodies fill nonzero through
the scene's `tessellate_fill`, the fill its charge counts (see below), and
lines stroke with lyon's default joins, ends, miter limit and tolerance (`src/limits.rs`). A
border is the band between a rect's outline and its inset, one quad of its own per outline
edge. Main fills that band even-odd, which covers the same area.

A draw-in or a dash phase changes per frame without a rebuild, so each vertex carries what a
rasterizer needs to place it. A consumer interpolates `along`, `reveal` and `weight` across a
triangle, and reads `skip` flat from the triangle's first index:

- **Strokes.** A pixel's source distance, which dashes and reveal walk, is the interpolated
  `along` plus the first vertex's `skip`, and its reveal is that distance over its piece's
  `length`. The mesh tessellates by endpoint ids, so each vertex names the source point it
  came from. lyon drops a point closer than its merge distance to the last one it kept, and
  decides closure from the points it kept, so the mesh walks the same kept points. `along` is
  continuous across a join: each kept edge adds the source length from the last point merged
  into the point before to this one. `skip` is the source length merged into the vertex's
  point. Each stroke triangle's first index is the vertex at its earliest point, so an edge
  arriving at a merged run reaches main's distance there, and the edge leaving it starts past
  the run, as main's walk does. A closed line keeps its seam however its last point is
  written. Where lyon folds the join at its first point, the opening edge's triangles name a
  vertex of the closing side; the mesh gives them a copy at the opening distance. A closed
  line lyon keeps two points of goes out and back as two open lines, the return leg a piece of
  its own marked `retrace`.
- **Borders.** A vertex carries its reveal times a weight, 1 on the outer edge and the inner
  edge's length over the outer edge's on the inner one. A pixel is revealed when the
  interpolated `reveal` is at most the frame's draw fraction times the interpolated `weight`,
  which gives main's cut exactly: a straight line joining the same fraction of the outer and
  the inner edge. Don't divide: where the inset collapses a corner, the inner edge has length
  0, so `reveal` and `weight` are both 0 there and every cut meets at the inner corner. Draw a
  full reveal whole and an empty one not at all, without the comparison.

Known differences from main's painter:

- **A cut at a join.** At a partial reveal, main tessellates the revealed prefix again and ends
  it with a butt cap along the last segment's perpendicular. The mesh is built once, so the
  moving end of a reveal, and a dash end inside a join, interpolate across the join's own
  triangles instead: the cut bends through the miter's vertices. Away from joins the two agree.
- **The turn of an out-and-back line.** Where a dash run or the reveal's end crosses the turn
  of a closed line of two kept points, main strokes that run as one open polyline with lyon's
  folded join, and this mesh draws both legs at full width, so the two cover different areas
  near the turn. Drawn whole and undashed, a consumer skips the `retrace` piece and draws the
  line once, as main does.

Main counts a rect's corner pieces at the pose's scale, and refuses a pose that needs more than
the scale the scene crate charged. The mesh is built once for every pose, so the owner counts
the pieces at the charged scale with the scene crate's `corner_segments`, and every pose,
those main refuses included, draws from that mesh. The scene crate's charge doesn't change;
the pieces count against this crate's own buffers. A primitive lyon refuses, or one that would
pass the mesh's reservation, fails its picture as `Failure::Build`.

## Drawing with the GPU

`Gpu` (`src/stage/gpu.rs`, with drawing in `gpu/draw.rs` and its shader `gpu/draw.wgsl`) is the
stage side's one Direct3D 12 device. Only the stage side names wgpu.

- **Opening.** `Gpu::open` refuses as `GpuFailure::NoAdapter` when the build has no Direct3D
  12 back end (`wgpu::Instance::enabled_backend_features`, checked before an instance exists,
  since wgpu panics without one) or no adapter answers. It refuses as `NoDevice` when the
  adapter lacks what drawing needs: 4x multisampling and resolve of `Bgra8Unorm`,
  sample-rate shading (`DownlevelFlags::MULTISAMPLED_SHADING`) and storage buffers in the
  vertex stage. wgpu's native futures for the adapter, the device and its error scopes are ready
  when made, so each is polled once; one still pending fails closed as `NoDevice` and nothing
  spins. A device lost while opening answers `NoDevice` too, and so does a pipeline that fails to
  link: wgpu reports that as an internal error, which neither the validation scope nor the
  out-of-memory scope catches, so it reaches the uncaptured-error handler and sets the flag.
- **Memory blocks.** The device asks wgpu for its small memory blocks
  (`MemoryHints::MemoryUsage`: 8 MiB for device memory and 4 MiB for host memory, growing to 64
  and 32). wgpu's default reserves a 128 MiB and a 64 MiB block at the first allocation, before
  anything is drawn. Measured once on the upload workload below, the small blocks left the
  median about level and raised the 99th percentile about 1.7 times (0.73 ms to 1.24 ms); the
  product never uploads that fast, and the frame loop's own measurement decides whether they stay.
- **Descriptor heap.** The device asks for `max_non_sampler_bindings` of 1,024. Direct3D 12
  makes a shader-visible heap that many descriptors deep when the device opens, and wgpu's
  default is a million; the stage binds a few per uploaded geometry. On Rez the default heap
  cost 31.6 MiB of dedicated GPU memory and as much committed memory, for as long as the device
  lived ("Memory across a host's life", below).
- **Loss.** The device-loss callback and the uncaptured-error handler are installed before any
  resource exists, and both set one sticky flag that carries nothing of the error. An upload or
  a draw sets it too when wgpu refuses a write with both error scopes clean: wgpu drops a lost
  device's errors, so nothing else explains it, and an explicit destroy invalidates the device
  before wgpu runs the callback. Every call checks the flag first, and an upload and a draw
  check it again before they answer, so once it is set every later call answers `Lost`.
  Releases of geometry and targets still take back their slots and charges; a surface's
  release drops it when the device was at rest and otherwise forgets it and poisons (below).
- **Budget.** `Gpu` keeps a budget of requested resource bytes: the sizes its buffers and
  textures ask wgpu for, not measured video memory. The record buffer, 6,000 records of 64
  bytes, is the first charge: the most one of the stage's lists holds
  (`limits::STAGE_RECORDS`).
  An operation reserves its whole charge with checked arithmetic
  before it creates anything and creates inside validation and out-of-memory error scopes.
  wgpu holds a resource until the last submission that uses it, so a released charge waits for
  the last draw that read it, or for the device's next submission, which carries an upload's
  queued writes, when no draw read it; one that nothing read or queued comes back at once. Only
  the `Queue::on_submitted_work_done` callback of each counted submission, a draw's or a flush of
  queued writes with no commands, moves what has retired: a returned submission index proves
  nothing. Every submission runs inside both error scopes, and only one they and the flag pass is
  counted and gets that callback: a refused one retires nothing, so what it would have read stays
  charged. Nothing waits for it. A reservation that doesn't fit submits the queued writes once,
  with no commands, when a waiting charge needs a submission not yet made, as a released upload's
  does when nothing has drawn; then it polls the device once without blocking, which runs finished
  work's callbacks, and tries again. So it can answer `Budget` and a later reservation succeed.
  That poll runs the loss callback in the same pass as stale work-done callbacks, so the flag is
  checked before anything is taken back, and a reservation that finds a loss answers `Lost`. Once
  a loss is latched no reservation is allowed again, whatever the balance says. Eight waits are
  tracked one by one; past them a release merges into the newest, which only holds that charge
  longer.
- **The one poll.** That poll is the one call here wired to wgpu's fatal handler, for a poll
  error wgpu can't convert. It can't reach it: a non-blocking poll on Direct3D 12 sets no wait,
  so its only error is reading the fence, which never fails there. It must be rechecked if
  another back end is ever enabled; check-core pins the feature set.
- **Upload.** `Gpu::upload` takes the geometry the mesh last finished, `Mesh::geometry`, and
  stages its vertices, indices and pieces for buffers created unmapped, each encoded field by
  field, through `Queue::write_buffer_with`, inside the same error scopes. The staged bytes are
  wgpu's own, outside the budget, and go to the GPU with the device's next submission. A write
  wgpu refuses answers `Refused` when a scope caught why and `Lost` otherwise. A geometry with
  labels also takes a `Page`: the sheet's placements and the label page, read in place. Its
  atlas, a `Bgra8Unorm` texture of the part of the page the cells cover, is written by
  `Queue::write_texture` straight from the page, and its 32-byte labels are staged like the
  pieces; both are charged with the mesh in one reservation and released with it. wgpu copies
  the atlas's rows, up to the page's 2,621,440 bytes, into an upload buffer of its own, as it
  does a mesh's bytes: that copy is uncounted, can hold label pixels until the submission that
  carries it retires, and isn't zeroed, as with any GPU upload. A failure gives
  the slot back at once and the charge as above. A `Built` is provisional: its buffers were
  created and its writes handed to wgpu with no error and no loss seen, not confirmed on the
  GPU. A device lost under a write reports nothing then; once the loss is latched every later
  upload answers `Lost`, and nothing of that `Built` is drawn. Nothing here maps a buffer,
  and the one poll can't reach wgpu's fatal handler, so this crate's own calls reach none of
  the wgpu entries that end there; the known limits below are wgpu's own.
- **Range tables.** An upload also copies the mesh's range tables into one of five reserved
  slots (`limits::UPLOADED`): one per picture of a frame and one more for a geometry uploading
  in place of a shown one. So the mesh can build the next geometry while this one stays, and
  `Built::range` resolves a record as the mesh did when it was uploaded. A slot also keeps each
  label's primitive, in order, so a record finds its labels. With every slot held,
  an upload answers `Budget`. `Gpu::release_built` gives the slot back at once and the charge
  as above; one from another device is handed back unreleased, so its own device can still take
  it. A `Built` dropped instead keeps both for the device's life.
- **Targets.** A `Target` is a 4x multisampled `Bgra8Unorm` texture resolved into a
  single-sampled one, as GPUI's Windows renderer draws paths. It charges both: 20 bytes a pixel.
  It is provisional, as a `Built` is, and a draw of a frame with no records stages no write
  that could notice a loss.
  `Gpu::release_target` gives the charge back as above, at once when no draw used it; one from
  another device is handed back unreleased. A `Target` dropped instead keeps its charge for the
  device's life.
- **Drawing.** `Gpu::draw` clears the target and draws one chosen picture or every picture of a
  frame, each from the `Built` of its geometry. It stages the records through
  `Queue::write_buffer_with` inside the same error scopes, with an upload's rules: `Refused` when
  a scope caught why, the flag and `Lost` otherwise, before anything is drawn. The GPU reads
  them in place: a record's index there is its place in the frame, so the one chosen picture and
  all of them read the same slots. A target or geometry of another device, a geometry no drawn
  picture shows, a picture the frame doesn't list or a record outside its geometry is refused as
  `Mismatch` before any GPU command. `View` places the frame: its origin is subtracted once,
  then everything is scaled. The answer, `Drawn`, counts commands, not ink: pictures for which
  a draw was issued, of a range or of labels, built pictures that issued none (empty ranges
  without labels, or opacity 0 or not finite) and pictures whose geometry wasn't given. A
  stroke-only picture at a reveal of 0 issues a draw and covers nothing. It is provisional, as a
  `Built` is: submitted with no error and no loss seen, not confirmed on the GPU, and never
  presented. Text primitives keep their range boundaries and draw no triangles; their labels
  are drawn as the next section says.

The fragment stage runs per sample. `along`, `reveal` and `weight` are interpolated at each of
the four samples, so the end of a reveal or a dash inside a pixel covers part of it, as an edge
does; `skip`, the piece and the record are read flat from each triangle's first vertex
(`@interpolate(flat, first)`, Direct3D's provoking vertex). A pixel's alpha is the primitive's
opacity times the colour override's, when there is one, times the record's, clamped to 0 to 1,
and the colour is premultiplied by it once and blended over. A full reveal draws a revealed piece
whole and an empty one nothing, without the comparison; fills are never revealed. A retraced leg
is skipped when its line is drawn whole and undashed.

The device tests build on Windows only. They ask for Direct3D 12's software adapter
(`force_fallback_adapter`, a CPU adapter) and fail with a fixed message when it is absent; they
never skip. They read the resolved image back and check pixels worked by hand. The software
adapter faults when two devices in one process work on different threads at once, so the device
tests take turns through one lock. Product code only drops a device and never calls
`wgpu::Device::destroy`, which those faults needed; `clippy.toml` disallows it everywhere but the
loss tests' helper. Without Direct3D 12 in the build, on Linux, one test checks that `Gpu::open`
answers `NoAdapter`.

**Known limits.** This crate's own calls avoid every wgpu entry that reaches wgpu's fatal
handler, and the carried wgpu-core (below) reports a device removed under a queue write as lost.
Other Direct3D failures can still panic inside wgpu, and a release build aborts on panic. Known
examples: wgpu-hal unwraps the timestamp frequency while a device opens (`dx12/mod.rs:1653`,
reached from wgpu-core's `device/resource.rs:652`), so a removal that makes that query fail
panics in `Gpu::open`, while one caught as the queue is built returns an error. It also unwraps
in adapter discovery and the format-capability query (`dx12/adapter.rs` lines 121 to 128 and
1099 to 1108). Dropping the device after a submission waits for the GPU, and panics when a
wait fails unexpectedly, or when the last of its waits runs out of memory or times out on a GPU
that hangs without being removed. These must be closed before a shell hosts the renderer.
A poison (below) leaves drawing unavailable until the app restarts. A device lost with a surface
configured and work in flight poisons too, at that surface's release; one lost at rest is
recovered in the process ("A device lost at rest", below).
Poison can't reach inside `Queue::submit`: when Direct3D 12 runs the command lists
and then fails to signal the fence, wgpu-core drops the submission's encoders and temporary
resources on its way out, before this crate sees the error (`dx12/mod.rs` 1611 to 1617;
wgpu-core's `device/queue.rs` 1204 to 1224 and 1451 to 1475). That path is `Gpu::draw`'s too,
and it stays a known limit. A configure that fails after Direct3D 12 made the
swap chain, because a buffer can't be fetched, can leak one handle each time (`dx12/mod.rs`
1504 to 1533).

Measured with a device removed through `ID3D12Device5::RemoveDevice`, on the software adapter
and on a hardware one: a removal before a write is refused cleanly, with no view and the loss
callback fired; a poll, waiting or not, doesn't report a removal; dropping a removed device
returns while no surface was configured on it. With a surface configured when the device was
removed, releasing that surface and then dropping the device crashed the test process with an
access violation in 81 of 140 runs on the software adapter; "A device lost at rest" names the
fault and the case that is safe.

## Presenting to a surface

A `Surface` (`src/stage/gpu/surface.rs`) is one swap chain of two buffers on a
`DirectComposition` visual, with the 4x multisampled image its draws resolve from. The visual
comes from the stage side's platform module (`src/stage/platform/`), where every unsafe block of
the stage side sits; off Windows the same names exist and `Visual::new` answers none.

- **Opening.** `Gpu::surface` refuses a zero side or one past the device's limit as `Size`, then
  makes the wgpu surface and answers `NoDevice` unless the adapter presents `Bgra8Unorm` with
  premultiplied alpha first in first out. It charges 24 bytes a pixel, 16 for the samples and 8
  for the two buffers, then configures with a latency of one frame inside both error scopes. On
  any error the surface is dropped there: it was never acquired, viewed or submitted to, and no
  image is ever asked of it.
- **A frame.** `Gpu::present` stages the records as a draw does, takes the next image, draws
  every picture into it and presents it; the image never leaves the call, and a guard holds it
  from before the take. A failure before the take is clean. With no image, `NoImage` is clean
  only when the scopes caught nothing and neither latch is set, since Direct3D 12's acquire fails
  before it counts an image out. The draw is prepared, encoded and finished inside the scopes; a
  refusal there with both latches clear discards the image and answers `Refused`. The
  submission is checked alone, and counted with its callback.
- **The receipt point.** `Ok` only when the present ran inside both scopes with nothing caught
  and neither latch set after it, which on Direct3D 12 means `IDXGISwapChain::Present` returned
  success: the compositor took the image, which is not ink on the glass. No compositor commit
  happens per frame; a host commits where its visual tree changes. Any answer from Direct3D's
  present consumes the image, so a loss seen there holds no image and answers `Lost`. Anything else
  caught at the present poisons: on Direct3D 12 every failing `Present` loses the device, so a
  caught error with the device live is one of core's own refusals before the native call, which
  leaves the image in doubt.
- **Release.** `Gpu::release_surface` reads the device's watch and polls without blocking, up to
  2,000 times a millisecond apart, about 2 s, until the device's rest is proved (see "A device
  lost at rest") and every submission it counted has retired by its own callback, then drops the
  surface and gives its charge back (`Released::Dropped`). Otherwise it forgets the surface,
  keeps the charge and poisons (`Forgotten`). A device still there owes the proof like a lost
  one: unconfiguring a swap chain whose device was removed with work in flight, or tearing that
  device down, can crash the process, and a check that finds the device there can't rule out a
  removal just after it. A lost device, latched or reported removed by Direct3D, answers
  `Forgotten` unless its rest was proved before the loss. A surface dropped without a release
  poisons too, since a drop can't prove the GPU is done with it.
- **Poison.** One flag for the process, never cleared, set by whatever leaves an image or a
  submission in doubt: no image with something seen, a latch set after the draw or its
  submission, a submission not counted while a surface is configured, an error caught at the
  present with the device live, a panic or early return with the image held, a release
  whose work didn't retire or whose device's rest stayed unproved through its polls, and a
  device lost while a surface is configured and its rest not proved, decided at the surface's
  release. It forgets a clone of the device and the queue so wgpu-core never tears them down,
  `Gpu::open` answers `NoDevice` and every other call `Poisoned`, and a poisoned device is
  never polled. A loss seen at the records' write or Direct3D's present answers
  `Lost` and doesn't poison there; the surface's release decides. A loss at the write, with
  nothing handed since rest was last proved, leaves that proof standing and the surface is
  dropped. A loss at the present comes after the frame was handed, so nothing proves its rest
  and the release poisons.
- **Waits.** Taking an image can wait up to 1 s for a free buffer, and Direct3D 12 swallows the
  timeout, so there is no status to act on. A configure first waits, without bound, for every
  earlier submission core tracks. Presenting and configuring wait as long as Direct3D does, and
  dropping a released surface still waits for its present queue.

```mermaid
flowchart TD
    W[records staged] -->|loss or refusal| C[Lost or Refused, clean]
    W --> T[image taken]
    T -->|none, nothing seen| N[NoImage]
    T -->|none, or something seen| P[poison]
    T --> D[draw prepared]
    D -->|refused, latches clear| X[discarded: Refused]
    D -->|a latch set| P
    D --> S[submitted]
    S -->|not counted| P
    S --> R[presented]
    R -->|nothing seen| K[Ok]
    R -->|loss| L[Lost, consumed]
    R -->|anything else seen| P
    C -->|loss, at the release, rest unproved| P
    L -->|at the release| P
    C -->|loss, at the release, rest proved| G[surface dropped, device reopened]
```

The tests present on the software adapter. A case that removes the device or poisons runs alone
in a copy of the test binary, because both belong to the process. No test reaches a panic inside
the submission of a draw or a flush while a surface is configured, which poisons too; a removal
first seen at Direct3D's present on a hardware adapter; a configure Direct3D itself refuses; an
error caught at the present with the device live, which the `Gpu` and its `Surface` owning the
surface, image and queue rule out; or real work that outlasts the release's 2,000 polls. A test
does run a release's polls out against a counted submission that never retires, and shows the
surface forgotten, its charge kept and the process poisoned.

## A device lost at rest

A lost device used to end drawing until restart whenever a surface was configured on it. Now a
loss that finds the device at rest is recovered in the process: the stage ends the host, gives the
surface back, drops the device and opens a new one for the next host. A loss with work in flight
still poisons; that is a stated limit (below).

- **Why rest decides.** With a frame in flight at the removal, Microsoft's software renderer
  keeps running that frame on its worker threads, while wgpu, seeing the device lost, skips its
  waits and frees the swap chain's buffers under them: a use after free inside `d3d10warp.dll`.
  No order of teardown that was tried avoided it (the table below), and forgetting the device
  doesn't help, since Direct3D 12 keeps one device per adapter per process and opens no new one
  while a removed one is still held.
  With nothing in flight there is nothing to free under, and the same teardown is safe.
- **The proof.** Rest has to be proved before the loss: after a removal every fence reads
  complete, so nothing read then can tell finished work from abandoned work. `Gpu` keeps one
  state, `Rest` (`src/stage/gpu/rest.rs`): `Handed` once a submission, the present that follows
  it or a configure hands the queue work; `Marked` once a marker is queued behind that work;
  `Proved` once the marker was read as reached. The marker is a fence of the platform's `Watch`
  (`platform/windows/watch.rs`), signalled on the device's one queue, the check wgpu makes
  itself before it unconfigures a live device. One read of the fence answers the marker's value
  when the queue reached it and `u64::MAX` once the device is removed, so "reached" is only ever
  read from a device that was still there, and a removal, which can't be undone, then finds
  nothing in flight. A device just opened is `Proved`: it was handed nothing.
- **The wake.** The watch owns one event, armed once for the removal
  (`SetEventOnCompletion(u64::MAX)`, Direct3D 12's documented removal callback) and again for
  each marker. The stage thread's wait takes it beside the signal and the timer and answers
  `Woke::Device`: there is something to read, which a late wake can make nothing. A resting
  device raises nothing, so the idle stage still takes no turn; each burst of frames costs one
  more wake, when its marker is reached.
- **The read.** `Gpu::observe` reads the watch without polling wgpu: it latches a removal as
  `Lost`, queues a marker behind handed work, or proves rest. The stage calls it once a turn,
  where the turn is about to wait, after any frame's answer. A marker the queue or the wake
  refuses leaves the work handed: the next read tries again, nothing wakes for it meanwhile, and
  a loss before then counts as one with work in flight.
- **The release.** `Gpu::release_surface` makes the same read at each poll and drops a surface
  only once rest is proved, on a device still there as on a lost one, so a removal at any moment
  of the teardown finds nothing in flight. On a lost device whose rest is proved, wgpu's own
  count retires at the first poll, the surface is dropped and its charge comes back
  (`Released::Dropped`). Lost without the proof, it forgets and poisons as before.
- **A new device.** The stage drops a device that is lost at rest with no surface left on it
  (`Gpu::spent`): after the read that found the loss, after the retire's release, or as an
  `Open` is about to use it. Once an open or a retire has settled that no host is held, it
  drops a healthy one too, at rest with no surface or geometry (`Gpu::unused`), so a stage
  with no host holds no device; a window not proved gone keeps it. That `Open`, or the next,
  makes a new one. With no host held, the mesh's reservations and lyon's working memory go
  too, and so does a made label raster (a refused one stays refused): an open reserves the
  mesh at its cap again before it makes the window, and the next build with labels makes the
  raster. A refused open whose configure handed work keeps its device only until
  the idle read that proves its rest, which reaps it too. Direct3D 12 opens it
  only once nothing in the process holds the removed device; until then an open answers
  `Device`, and each later open tries again.
- **The stated limit.** A loss with work in flight, from a submission until its marker is read
  as reached, forgets the surface and poisons: drawing stays off until restart. That includes a
  marker reached but not yet read, a window of one wake. Separately, an `Open` whose configure
  meets the removal leaves the lost device with work handed, no proof and no surface: nothing
  is forgotten or poisoned, but the device is kept and every later open answers `Device`. No
  teardown tried in the process recovered a frame in flight; a renderer in a process of its own
  would (OSC-1344).
- **Another system's watch.** The contract is the platform module's: a wake when the device
  finished what it was handed or is gone, and one read that tells the two apart. Metal has a
  completed handler on the present's command buffer and a removal notification for the device.
  Vulkan has a fence for a marker but no removal notification, so a loss at rest would go unseen
  until the next call; that limit has to be stated before such a back end is enabled. Off Windows
  `Watch` has no value and no device opens.

Crashes out of runs in a standalone program that follows this crate's calls, on the software
adapter (`d3d10warp.dll` 10.0.26100.9818), the device removed through
`ID3D12Device5::RemoveDevice` after the first present:

| After the first present | 8 by 8 surface | 2048 by 2048 surface |
|---|---|---|
| Remove, then drop in the old order | 13 of 40 | 28 of 30 |
| Wait for the removal event, then drop | 13 of 40 | not run |
| Sleep 5 ms before dropping the surface | 0 of 40 | 27 of 30 |
| Commit the compositor and wait, then drop | 0 of 40 | 30 of 30 |
| Release a spare queue first | 2 of 40 | 27 of 30 |
| Forget everything, open a new device | 40 of 40 fail to open | not run |
| Marker queued, removed before it is read | not run | 20 of 20 |
| Marker read as reached, then removed (this design) | 0 of 40 | 0 of 60 |
| The same with no frame presented, or a write queued | not run | 0 of 60 |
| Removed after a blocking poll or a rest, no marker | 0 of 120 | 0 of 140 |

These are removals induced on one build of the software renderer, not driver resets. No teardown
tried after a removal with a frame in flight was clean at both sizes: the delays that were clean
on the small surface failed on the large one. Rest reached before the removal was clean at both,
whether a marker, a blocking poll or a timed rest showed it, and every such run that asked for a
new device got one and presented to it.

On a hardware adapter (an NVIDIA GeForce RTX 3090, driver 32.0.16.1088) the tests' own cases of a
loss at rest were run with their device opened on the default adapter: the three stage cases and
the `Gpu` case, five times each. All 20 gave the surface back, opened a new device and presented
to it. A loss with work in flight was not induced on hardware.

## The pictures a host shows

`Show` (`src/stage/show.rs`) is what the stage thread keeps for its one host: the shown list,
which the last presented image held, and the candidate composed for the next. Each is a stage
`FrameBuf` of 5 headers and 6,000 records, one header for each geometry slot
(`limits::UPLOADED`, `limits::STAGE_RECORDS`), reserved once; nothing in it allocates, reads a
clock or touches the GPU, so every rule takes `now` from its caller and runs on every system.

- **A header** names its scene, the geometry its records index, and its hold: a frozen
  picture's deadline, which `record` writes from the presenter's ticket. An entry is drawn only
  from its own geometry.
- **The swap.** A frame names the swap it waits on: the successor, the scenes it replaces and
  their deadline (`Swap`). `FrameBuf::clear` forgets it.
- **One rule removes shown entries.** An entry the swap names stays until the deadline, which
  it takes as its hold, named or not; another stays if it is named; none once its hold has run
  out, which is `now` at or past it. `Show::expire` names every entry, `Show::unlist` the
  frame's listing with the frame's swap, and `Show::keep`, a barrier, its keep-list with the
  swap the barrier carries.
- **Compose** fills the candidate in scene order. For a scene's first listing, the hold is the
  shown entry's or else the listing's; once it has run out nothing of the scene goes in and the
  listing answers `Dropped`. No later listing moves a hold. A built geometry goes in with the
  frame's records and earns `Presented`. A failed one answers its failure, and its scene's old
  entry leaves. An absent one answers `Dropped` and keeps the old entry, its geometry and
  records, under the hold. A shown entry the frame doesn't list stays only while the swap names
  it, its hold hasn't run out, and the successor hasn't arrived, which means its listing was
  built and placed; a successor that fails lets them go. An entry past 5 headers or 6,000
  records is skipped and answers `Dropped`, which a real presenter can't reach.
- **Adopt and clear.** `Show::adopt` makes a presented candidate the shown list and empties the
  candidate; `Show::clear` empties both when the host ends. `Show::geometries` names every
  geometry either list draws from, so a slot is given back only once neither uses it.
- **A hold lives with its entry.** After an entry expires, a raw frame listing its scene frozen
  with a later deadline puts it back; a real presenter freezes a scene once.

The stage thread's turn calls it in one order: `expire` at the top; `keep` at a
barrier, then the shown list presented; for a frame, `unlist`, the shown list presented first if
that removed something and a batch rides, the build, `compose` with a fresh `now`, the candidate
presented with exactly its geometries, then `adopt`, or `clear` and the host ends. After each
call the timer is set from `next_expiry`, whatever the call answered: an entry that only took a
hold answers false.

One difference from main shows: a retirement cancelled after its handoff, by a stop, a clear, a
second replacement before the first successor is drawn or a successor that fails, names no swap
in the next frame, so the old picture is cut before its
successor is drawn, a delay of at most one build. On main the swap has already happened then.

## What crosses to the stage thread

The owner and the stage thread share two queues and the leases in them, and a wake; the types
are in `stage/event.rs`. The handle that sends on the queues is the next section, and the
stage thread that reads them is "The stage thread" below.

- **Ids.** `HostId`, `RequestId`, `SubmissionId` and the renderer id every lease carries are
  drawn from one process-wide count. Every event carries the id of the renderer whose stage
  made it, stamped from that stage's `Inbox`, so an event from another renderer, a replacement
  included, is told apart by that id before its report is read, even a `Tick` or a `Stopped`,
  which name no request. An id spent on a refused send is never given back, and a later
  submission has a larger id.
- **Reports.** `Report` is plain data: a frame answered, with each picture's `Outcome`, the
  parts built when a batch rode and a tick if one was due; a barrier, open, restack, exclude,
  restore or retire receipt; a
  host that ended unasked (`Ended`); the thread ending (`Stopped`); and a tick. The stage
  answers each control it takes with exactly one report, one that changes nothing included.
- **Leases.** A `FrameLease` lends one of the three `FrameBuf`s and a `BatchLease` the one
  `BuildInput`. Neither can be made or cloned outside the crate, and a dropped one is lost to
  its renderer; a dropped batch lease wipes what it copied. Their `Debug` prints counts only.
- **Events.** An `Event` is a `Report` and the leases it brings home. The host shell's
  `EventSink` must carry events in order without blocking or, once warm, allocating, and hold
  twelve at once (`limits::SINK_EVENTS`): three frames, one each of barrier, open, retire, restack
  and tick, an `Ended`, a `Stopped`, and two kept for the capture cover's receipts.
- **A fake stage for shells' tests.** `fixture` (under `cfg(test)` or the `test-support` feature)
  pairs a real `Painter` with a `Stage` the test drives on its own thread: it lists the requests
  queued (`controls`) and makes the stage's answers (`opened`, `answer`, `cleared`, `tick`), so a
  host shell's pump is tested without a device.
- **The stage's end.** `Inbox` holds the receiving ends of two bounded queues: frames, one slot
  per frame buffer (`limits::FRAME_BUFFERS`), and control requests, one slot each for a
  barrier, an open, a retire, a restack and a tick, and two kept for the capture cover's exclude
  and restore (`limits::CONTROL_SLOTS`, 7). Both are read without waiting.
- **Where a host sits.** `Open { behind }` names the window the host sits directly behind, as
  an opaque value the presence owner chooses; none means topmost. `Stack` is the place read
  back: `Behind`, `Unanchored` or `Wrong`. `Open`'s `Debug` prints only whether it is
  anchored, never the window value, and so does a `Control::Restack` that carries it.
- **The capture cover.** `Open { lease }` keeps the host out of every capture under that lease
  before it shows, and `Opened::excluded` names the lease it was covered under. `Exclude` and
  `Restore` cover the held host under a lease, or put back what that lease's cover replaced,
  and `Excluded` and `Restored` answer `ok`. Receipts name the request, the host and the
  lease; no affinity value crosses, since the stage keeps the one a cover replaced.

## The owner's handle

`Renderer` (`handle.rs`) is the owner thread's end, and no call on it waits: every send is a
`try_send`. `Renderer::new(sink, family)` makes the queues, the leases and the wake, and starts
nothing; each renderer gets its own sink, so a replaced renderer's late events reach a route
nothing settles.

- **The start.** The first `open` spawns the stage thread, named `<object prefix>-stage` from
  `constants.rs`, running `run` with the stage's `Inbox`, the sink and the signal. A spawn that
  fails closes both queues and `open` answers none. A renderer whose wake can't be made comes
  back already closed. Starting late lets a replacement be built at once and opened only after
  the old thread's `Shutdown::is_finished`, so two devices never share the process.
- **Closed.** `closed()` says the queues are gone for good, so a none from `open` isn't read as
  waiting for a retire: after a failed start, a settled `Stopped`, a send that found a queue
  full or gone, and from `new` without a wake.
- **Shutdown.** `shutdown(self)` takes the thread's handle out and drops the renderer, which
  closes the queues and wakes the thread; it ends after every control already sent.
  `Shutdown::is_finished` never waits, and `wait` joins and answers `Exit::Ended` or
  `Exit::Panicked`, dropping a panic's payload unread. `wait` can block for as long as the
  guard's release, about 2 s on a slow GPU and without end on a hung one, so it is never called
  from the UI thread or from the sink, which runs on the stage thread. A `Shutdown` dropped
  unwaited detaches the thread, as a dropped `Renderer` does.
- **What a producer does with an outcome.** `taken` counts the batch's parts built, in order:
  each one moves its geometry's mark, to whole or to its cursor, and a part not taken, with
  every one after it, starts again from its first primitive. `Dropped` means not drawn, not
  "not built": it clears only a mark that says whole, since the stage gives back a built
  geometry whose picture it didn't draw, and an unfinished geometry keeps its cursor, so one
  that spans batches still finishes. A `Dropped` from an earlier host clears nothing on the
  new one. A part of a geometry already built is skipped. A `Failed(Budget)` from before the
  latest re-placement restarts from the first primitive, on a later frame; any other failure
  fails the picture. `Failed(Build)` is final for that geometry: sending it again fails again,
  so the producer doesn't retry it.
- **Leases.** It lends the three frame buffers and the batch (`buffer`, `input`) and takes them
  back cleared or wiped, from an event or through `restore_buffer` and `restore_input`. A lease
  from another renderer is refused and handed back, and never pooled.
- **Frames.** `submit` hands a frame and its batch to the stage. A refusal hands both leases
  back and names the first reason that applies, in order: the queues are closed, a lease is
  another renderer's, a barrier is out or waiting, or the host isn't the open one.
- **Barriers.** One is out at a time, sent even with every buffer in flight. Another waits, a
  newer one replaces it with its own keep list and swap, and the receipt for the one out sends
  the one waiting. While either exists no frame is admitted.
- **Hosts.** One window at a time: `open` gives a host only once the last is proved gone, by a
  `Retired { gone: true }` or a failed open that left no window, and while no retire is out.
  `retire` ends frame admission at once, and a settled `Ended` or failed open ends it too. A
  host not shown gone, `gone: false` from either, is final: `open` and `retire` answer none
  for the rest of the renderer's life. The stage takes controls in the order they were sent,
  never by kind, because a `Retire` can queue behind an `Open` for the same host.
- **Placement.** `open_with(open)` opens the host where `open` asks, and `open()` is
  `open_with(Open::default())`, topmost. `restack(host, behind)` needs the open host, so a
  retire ends it. One is out at a time: another waits, a newer one replaces it, and the receipt
  for the one out sends the one waiting, named in `Answer::restacked`. The painter passes
  `open_with` and `restack` through and changes nothing on a `Restacked`.
- **The cover.** `exclude(host, lease)` and `restore(host, lease)` need the host not yet proved
  gone, so a restore still reaches a host whose retire left a window; one of each is out at a
  time, and a second is refused, not held. `unproved()` names that host from the moment its
  open is sent until a report proves it gone, so a snapshot of the drawing surface never reads
  it as absent while an open is in flight. The painter passes all three through and changes
  nothing on `Excluded` or `Restored`.
- **Receipts.** `settle` takes events in the order the route delivered them. It reports nothing
  of one from another renderer and counts a receipt only for the exact request and host
  outstanding, so a stray, duplicated or late one changes nothing. An `Excluded` or `Restored`
  is matched on its request alone: request ids are unique, so the host it names isn't compared.
  One tick is outstanding until a report carries it.
- **Closing.** A `Stopped`, or a send that finds the stage's end gone or its queue full, closes
  the handle for good, and that send's leases come back. A dropped `Renderer` closes its
  queues before its last wake, so the stage finds them closed.
- **The wake.** Each send that queues something calls the wake once, after the item is in the
  queue; a refused send calls none.

## The text measure

`Measure` (`measure.rs`) is a `TextMeasure` on DirectWrite for the preparation worker. The
NativeShell shell's preparation threads each make one on themselves, and its text profile makes
one on its probe's thread ([shell-nsh.md](shell-nsh.md#the-drawing-owners-port)), so no COM object
crosses a thread. Its shaping is `Shaper` in
`stage/platform/windows/text.rs`; off Windows `Measure::new` is refused.

- **The family.** `new(family)` refuses a family the system's collection doesn't hold, since
  DirectWrite would otherwise substitute one without saying so.
- **The rule.** GPUI's: a line is the face's ascent plus descent at the size, with no line gap;
  the width is the widest line unwrapped, trailing spaces included, and at most the wrap; the
  height is the wrapped lines. The breaks are DirectWrite's, inside a word only when it can't fit
  a line, where GPUI's wrapper may break elsewhere. A recorded label that takes more lines here
  than the brain's charge is a stop, read in the text engine measurement.
- **Bounds.** As the GPUI measure's: a size or wrap that isn't finite, positive and at most
  `MAX_COORD` is refused, and so is a line past it.
- **Fit.** Text wider than `limits::LABEL_WIDTH`, the page's width less a cell's margin, wraps at
  it, and text taller than `LABEL_HEIGHT` keeps the whole lines that fit, the last ending in
  DirectWrite's ellipsis. The measure is that cut size, so each label fits the page on its own.
  The labels of one geometry together must still fit it, or the picture fails with `Label`. At
  15 px a line is (2,210 + 514) / 2,048 em, 19.95 px, so a full-width label of two lines takes a
  2,048 by 42 cell and seven fill the page's 320 rows; a 14 px label of about 100 by 19 pixels
  fits on the order of 300. Trimming turns off a plain wrap's breaks inside a word, so a wrapped
  layout uses emergency breaks, which keep them. The caps are the scene's `MAX_LABEL_WIDTH` and
  `MAX_LABEL_HEIGHT`, which the brain's measure wraps at and names in its result. A single line
  taller than `LABEL_HEIGHT`, at a size past about 240 px, is kept whole and clipped: the measure
  is 318 and the cell shows the line's top 318 rows. Past about 295 px its baseline falls below
  the cell, so the letters lose their lower part and the cell holds mostly the blank above them.
- **Breaks.** Only `\n` breaks a line, as in the brain's measure and GPUI. CR, VT, FF, NEL,
  U+2028 and U+2029, where DirectWrite would break, and the tab, which it would take to a stop
  past the brain's charge, are measured as spaces. The map is `stage::units`, the one copy the
  label raster uses too, so both lay out the same text. The coverage check in the text profile
  copies the text as written instead, since it asks about the real characters.
- **Label text.** The UTF-16 copy is reserved before it holds a label, so it never moves with
  text in it, and zeroed after each call; the layouts, which keep the text, are let go before
  the call answers. `Debug` prints only the copy's room, and the error is the content-free
  `MeasureError`.
- **Formats.** One text format per weight is kept, at the last size asked. Every format and
  the text source name one locale, `LOCALE` in `text.rs`.
- **One layout rule.** `Shaper::shaped` lays a label out as the measure sizes it and keeps the
  layout, for the label raster; the measure is its size. The unwrapped layout gives the width
  and goes before the wrapped one is made, so one layout holds the text at a time. The kept
  layout spaces every line uniformly at the face's line, with its baseline at the face's
  ascent, as the measure counts lines. On the fonts checked, emoji and Devanagari fallback in
  Segoe UI at 14 px, a fallback line is no taller than the face's anyway, so the call guards a
  fallback font whose line is taller. It costs the measure a `SetLineSpacing` and a
  `SetTextAlignment` call a label and, with no wrap, a `SetMaxWidth` and a second
  `GetMetrics`; the measure isn't on a live path yet. The kept
  layout's box is the wrap, or the text's own width when nothing wraps it, and the label's
  alignment moves its lines inside that box, as the scene defines it; `left` is where its
  leftmost ink starts in the box.
- **The text profile.** `Measure` is also shell-core's `text_profile::Shaper`, so a shell
  samples its profile with `text_profile::sample(&mut measure, deadline)`, at the caller's
  deadline. A shaped line is this measure's, unwrapped, so the profile bounds exactly what it
  answers: a line is the family's ascent plus descent, where GPUI's also counts taller fallback
  faces. A glyph is missing, and the sample ends with none, where the system's fallback maps no
  font to a character (`IDWriteFontFallback::MapCharacters`): the check that stands for GPUI's
  glyph id 0. Its COM text source (`stage/platform/windows/source.rs`) holds its own copy of the
  text, every pointer it answers borrows that copy, and the copy is zeroed when it goes. Nothing
  samples with it yet, and its duration against the GPUI shell's 250 ms budget isn't measured.

Not checked: agreement with GPUI's widths on real labels, which the measurement reads.

## The painter

`Painter` (`painter.rs`) is the owner's end of one renderer: it lists the presenter's frames for
the stage thread and hands each answer back to the presenter only while it still stands. It holds
ids, instants, tickets and counts, and no drawing. `Painter::new(sink, family)` takes its own
sink and the measure's family, and the host shell delivers an event only to the painter whose
sink posted it: an event settled on another renderer answers `Taken::report == None` and its
leases are lost to their own.

- **The host.** `open` and `retire` call the handle and stamp a deadline. From the presence
  owner's receipts, `shown(host)` confirms the show, and only then is anything submitted; a
  confirmed show owes a frame. `hidden(host)` revokes it, owes nothing and moves the fence, so no
  frame from before it counts after a later show. `Ended`, a `Stopped` naming the host, a failed
  open and a retire forget the host, its show and the debt, so the next host owes only on its own
  show.
- **A frame.** `paint(frames, now)` records every picture `Frames::paint_with` hands it, sets
  the waiting swap (`Frames::swap`) on the buffer and submits, keeping a flight: the submission,
  the connection, the host, a sequence number, the time, the placement count and the tickets.
  `Pass::failed` means call `paint_failed` once the borrow ends. It submits nothing before a
  confirmed show, on an uncertain host, while a barrier is out or once closed.
- **Geometry.** The painter marks what the host holds of each geometry: whole, or unfinished up
  to a cursor. `paint` copies what the host lacks into the batch when the batch is home, by
  `BuildInput::add` from the mark's cursor or the first primitive: the successor's geometry
  first while a swap waits, else an unfinished geometry's continuation, then the rest in scene
  order, and nothing after a part that stops unfinished. A copy that stored nothing adds no
  part, and a batch with no part stays home. Marks move only by the producer rule above, never
  on a `Presented` alone. A cut keeps only whole marks of scenes on screen, a submit keeps only
  the geometries its frame lists, and the host's end clears them all.
- **What is owed.** `owed()` says call `paint` at the next turn, changed sample or not: after a
  confirmed show, a sample skipped for want of a buffer, a barrier's receipt, a `Dropped`, a pose
  failure dropped as out of date, and a submit refused for anything but closed queues. A submit
  clears it, and so do `reconnect`, a hide and the host's end. It reads false while nothing can
  be submitted: no host shown, an uncertain one or a closed painter. `Painter::shown` and the
  presenter's `Frames::shown` are separate, and the owner sets both from the same receipt: a
  frame painted while `Frames::shown` is false is still copied and drawn, but counts nothing.
- **An answer.** `take(event, frames, now)` settles the event first, so its leases are home, and
  never submits. A frame's outcomes reach the presenter only for the current connection and host,
  confirmed shown and not uncertain, from a submission at or after the fence: `mark_failed` for
  each failure, then `presented` for each presentation. A `Failed(Budget)` from a submission made
  before the presenter's latest re-placement (`Frames::placements`) is dropped and owes a frame;
  a `Build` failure and a presentation from before one still apply.
- **The cut.** `cut(frames, now)` moves the fence to the next submission at once and sends a
  barrier that keeps `Frames::on_screen` and the waiting swap. With no buffer free, `paint` cuts
  by itself when a picture it last listed is no longer on screen and the swap doesn't name it.
- **Deadlines.** `overdue(now)` names the host to retire, refusing what it showed: an open, a
  retire, a barrier or a current host's frame past its deadline, or a barrier answered
  `cleared: false`. A barrier counts only for the host that was current when it was sent: the
  stage answers one taken with no host `cleared: false`, and that says nothing of a host opened
  since. The host named is uncertain from then until it is retired. Asked again, it answers again,
  except for a late retire, which it names once: the renderer refuses a second retire, so the
  owner acts on it once, failing what that window drew. `next_due()` names the earliest of
  those deadlines still out, or none, so an owner at rest arms one timer and asks `overdue` when
  it fires. It allocates nothing. A due may already be past, and it stays named until its
  receipt comes or the host is retired. An uncertain host has no deadline of its own, so the
  owner also asks `overdue` after every `take` that returns a barrier report. Once `closed()`
  is true, the owner stops arming.
- **Leases.** Each path returns every lease it took, and a flight leaves its slot in the same
  `take` that brings its buffer home. A refused buffer that can't be restored, a buffer home with
  no free flight, or no buffer home with none in flight means a lease was lost: a debug build
  asserts, and a release build fails closed by closing the renderer's queues, so
  `closed()` turns true, nothing more is drawn, and the stage thread ends with its `Stopped`.
- **No allocation.** `paint` and `take` allocate nothing once warm, with a batch riding in some
  rounds; the owner thread's counter shows it over 64 rounds. No lock is held across Kumochi's
  work: by reading, since nothing counts locks. `cargo xtask bench painter` measures the owner's
  time per frame against recording alone, with a fake stage answering on the owner thread so the
  time is the painter's and not the GPU's, and fails if a warm frame allocates.

The owner's deadlines are proposals in `limits.rs`, none of them measured. They replace RB-0's
250 ms barrier deadline, which the stage thread's unreported image wait of up to 1 s made
unsatisfiable, and its 1 s open, retire and present deadlines.

| Deadline | Value | Why |
|---|---|---|
| `OPEN_DEADLINE` | 3 s | an open can wait behind a release of about 2 s |
| `RETIRE_DEADLINE` | 3 s | the same release |
| `PRESENT_DEADLINE` | 1.5 s | the image wait and a draw; RB-4c sets it from a cold at-limit build |
| `BARRIER_DEADLINE` | 1.5 s | a barrier presents once, as a frame does |

## The stage thread's wait

The stage thread's side of the system is in `stage/platform`, and on Windows in
`platform/windows/host.rs`. The stage thread's turn calls it.
It is Win32, not GPUI, because the stage thread needs a message queue and a wait of its own.
GPUI's windows and their loop belong to the shell's UI thread, while the stage thread makes, uses
and destroys its compositor target and host window itself, on its own queue.

- **The wake and the wait.** `Signal` is an auto-reset event any thread may raise; one wait
  takes every raise made before it. `Timer` is one waitable timer, high-resolution where
  Windows has it (10, version 1803) and otherwise ticking at the system's rate, about 15 ms.
  `wait` sleeps until the signal, the timer, the event of the device's watch while the stage
  holds a device ("A device lost at rest") or a message in the thread's queue, seen or not. A
  timer wake forgets the timer's due, so a turn that reads its clock early and asks for the
  same due again sets the timer again. A cancel leaves a timer that already fired signaled, so
  one `Timer` wake can come with nothing due. A due the system refuses to set is kept as missed,
  and the wait waits for it by its own timeout, to the millisecond, answering `Timer`, so a
  refused set can't leave a due waiting forever. A `None` from `wait` means the wait itself failed
  (`WAIT_FAILED`): nothing it watches can be trusted after that, so the stage thread is to
  end on it.
- **Messages.** `dispatch` takes the messages waiting for the thread whether or not a window
  is open, at most 256 (`DISPATCH_CAP`) a call, so a flood can't hold the controls back. A wait
  returns at once for input already seen and not removed, so the next turn takes the rest, and
  a message left in a host-less queue would make the wait spin. What the host window's
  procedure notes, a display change or the window's end, comes back from the next dispatch as
  `Seen`. The procedure passes every message, a paint included, to the default, which validates
  a paint, so a window marked for painting can't keep the drain going: one dispatch leaves a
  shown host with no paint pending. A show leaves one paint for the next dispatch, so the first
  wait after an open returns at once.
- **Off Windows** the signal is a flag and a `Condvar`, and the wait sleeps on it until the
  timer's due, so the stage thread's loop is the same code.

## The host window

The window half of `platform/windows/host.rs` is the stage thread's one host, opened from the
stage thread's turn.

- **The window.** `Window::open` sets the thread's DPI context to per-monitor-v2 and answers
  `Dpi` when it doesn't hold. It registers the class, named from `OBJECT_PREFIX`, and accepts
  only "already exists" as a failure, which a second renderer meets. The window is a popup over
  the primary monitor's whole rectangle, not its work area, with no redirection bitmap, layered,
  transparent to input, never activated, topmost and a tool window. It is created hidden and
  made fully opaque with `SetLayeredWindowAttributes`, since a layered window shows nothing
  until its attributes are set. A new visual is bound to it as its compositor target, and
  `attach` and `blank` put that visual in the tree or take it out and commit.
- **Place and show.** `place` puts the window directly behind the anchor, or topmost with
  none, without activating it, and `stack` reads the place back: `Behind` needs the topmost
  style and the anchor directly above, past the windows the host owns (its thread's IME
  window sits between them when the anchor is another thread's), `Unanchored` the topmost
  style; anything else is `Wrong`, an anchor that names no window, 0 or one of
  `SetWindowPos`'s sentinels included, so nothing moves. Behind a window that isn't topmost the
  host loses topmost, so that reads `Wrong` too. `show` and `hide` change visibility only,
  without activating or moving it in the order, and read `IsWindowVisible` back. The anchor is
  a value the window is placed behind: the stage thread changes no window it didn't make.
- **Cover.** `exclude` reads the window's display affinity, sets `WDA_EXCLUDEFROMCAPTURE` and
  reads it back, answering the affinity it replaced. One that doesn't read back puts that
  affinity back and fails; when the put-back doesn't read back either, the failure carries the
  affinity, since the window may still be covered. `restore` sets the affinity it is given and
  reads it back; a destroyed window has nothing left on it.
- **Destroy.** `destroy` destroys the window, reads once whether the handle still names one,
  and answers gone. Gone is final: the handle is let go, and every later call answers true
  without touching it, so a window closed from outside, or destroyed twice, stays gone rather
  than reading as stuck. Not gone keeps the handle, and the thread's end frees the window. The
  end the destroy itself noted is cleared, and a display change it didn't note stays for the
  next dispatch.
- **Reads.** `Window::moved` reads the primary monitor again (three system calls), so it is
  for after a noted change or a wait that slept, not every turn. `refresh` reads the
  compositor's last vertical blank and answers the next refresh after now and the period.
- **Off Windows** `Window::open` answers `Window` with nothing left, no window is ever made
  and `refresh` answers none.

Not checked: whether a hidden window receives `WM_DPICHANGED` (the re-read is the backstop),
and the `Dpi` answer, which needs a thread whose context won't change. That the opaque layered
attributes make the shown host's frames visible, and that a show with nothing presented draws
nothing, need a look at the screen, which no test here takes. The cover is checked only by
reading the affinity back, which shows the system took the flag. No capture has been looked at
to see the host left out of it; that is S2 of the native session.

## The stage thread

`stage/thread.rs` holds what the stage thread owns, `Stage`, and one `turn` of it. `run` is the
body the first `open` spawns; tests drive a `Stage` built by hand, with the turn's clock passed
in.

- **One turn.** It dispatches the thread's messages, takes every control in the order sent,
  removes the holds that ran out and presents what is left, then takes at most one frame while
  the device has room for it, then posts a tick that is due with no frame to ride, then reads
  the device once (`Gpu::observe`). A turn that
  took a frame looks again before waiting; one that found nothing arms the timer for the earlier
  of the wanted tick and the next hold, or disarms it, and waits. The thread ends when the wait
  answers none, or when the control queue is closed, which std reports only after every control
  sent before the close.
- **In flight.** Before it takes a frame the turn reads the device's unretired submissions. At
  `limits::MAX_IN_FLIGHT`, 4 (the swap chain's two images, a present and the submit a short
  reservation makes), it polls once; still at the limit, it takes no frame, drops nothing and
  waits 1 ms. The owner runs out of frame buffers and stops submitting. Controls still run, so a
  barrier still drains the queue and a retire still ends the host.
- **Controls.** Each control taken gets exactly one report.
  - `Open` makes the window and its visual, opens the `Gpu` if there is none, on
    `limits::GPU_BUDGET` (64 MiB and a surface on a 7680 by 4320 display, the largest
    accepted), makes the surface at the display's size, then attaches and commits,
    then places the window, covers it under the lease if one is given, shows it and reads its
    place again, since a show may move a window in the order. A failure destroys what was made
    and answers whether a window is left, as `Stack` for a place it can't confirm and
    `Exclusion` for a cover; nothing was drawn to the window, and a window whose cover failed
    was never shown. One that isn't gone stays held, ended, like a retired one that isn't. It
    keeps no cover record, even when its cover was set before a later step failed, so a restore
    answers yes and touches nothing while that window may still be covered. That takes two
    faults, a failed open and a failed destroy, and errs toward covered. An `Open` while a host
    is held can't come, since the handle opens only once the last is proved gone; it would
    answer `Window` with `gone: false`, for the window that is left.
  - `Restack` places the held host again and answers `Restacked` with the place read back.
    Another host, or one that ended, answers `Wrong` and is not touched.
  - `Exclude` covers the held host under the lease and keeps the affinity the cover replaced.
    Covered already under that lease is a yes that keeps the first; that yes trusts the record
    and reads nothing back. Under another lease, or for a host not held or ended, it is a no
    that touches nothing. A cover that doesn't read back and whose affinity doesn't go back
    either is a no that keeps that affinity, so a restore can put it back.
  - `Restore` puts back exactly what the cover under that lease replaced and reads it back.
    With no cover under that lease, nothing of it is on the window, so it answers yes and
    touches nothing: an older lease's late restore never uncovers a newer one. One that doesn't
    read back keeps the cover, so it can be asked again. A window closed from outside answers
    `ok: false` until the stage takes its end, so a caller must not ask again in a loop.
  - `Retire` blanks, hides, gives the geometries and the surface back through the device,
    destroys the window and reads once that it is gone. A failed blank or hide destroys the
    window before the release, so nothing stays on screen through the release's wait of up to
    about 2 s. A window that isn't gone stays held, so no second one opens beside it. A retire
    for a host the stage holds no window for touches nothing and answers `gone: true`.
  - A barrier answers every queued frame `Dropped` before its receipt, drops any unfinished
    mesh and label sheet, cuts the shown list to what its keep-list and swap name (the rule a
    frame's unlisting uses) and presents the cut, an empty one too. `cleared` is true only when
    that present returned with nothing caught and no loss seen after it. With no host to draw to
    nothing is presented, so it is false: nothing of ours is on screen to cut, and false is the
    safe answer.
  - `Tick` wants a tick at the compositor's next refresh, or a sixtieth of a second on.
- **A frame.** For the host it can draw to, the shown list is cut to what the frame lists (the
  swap's frozen pictures stay until its deadline), and when something left and a batch rides, the
  cut is presented first, so a cleared picture never waits for a build. The batch's parts are
  built in order and the build stops at the first it can't take: a continuation the mesh isn't
  building, one with no free slot of `limits::UPLOADED`, or a part that fails, which cancels its
  build. `taken` is that exact prefix; a part of a geometry already built counts and is skipped.
  The candidate is composed with a fresh clock reading, so a hold that ran out during the build is
  left out, and presented with exactly the geometries it draws from. Only then is it adopted and
  `Presented` let stand.
- **What fails.** lyon's refusal or the mesh's reservation answers `Failed(Build)`, and an upload
  past the budget `Failed(Budget)`; each for that picture alone. The upload took the geometry's
  last part, so its geometry is built again only from its first primitive: that last part again
  is not taken.
  A failed present, or an upload that answers anything else, leaves nothing `Presented` and ends
  the host with `Ended { Device }` after the frame's answer. A loss while the surface is
  configured and a frame unproved then fails closed at the retire: the release forgets the
  surface and poisons.
- **A lost device.** The turn's read finds a removal with nothing sent and ends the host with
  `Ended { Device }`, once. When the device was at rest, the retire's release drops the surface,
  the stage drops the device, and the next open makes a new one; a healthy device goes the same
  way at the last host's retire, so none is left between hosts to lose. When it wasn't at rest,
  the release forgets the surface and poisons, and the device stays pinned.
- **Geometries go back.** After a barrier, an expiry, a redraw and a frame, every `Built` that
  neither list names is released, so a cut picture holds none of the five slots. A host's end
  and a retire give every one back, empty both lists and drop the unfinished mesh and label
  sheet. A frame that unlists a scene leaves its unfinished mesh in place: the mesh is fixed
  scratch, so it holds nothing more, and the next geometry's first part replaces it. Its labels
  stay on the page until then too: a build's beginning wipes them.
- **Allocations.** Once warm, a frame through the stage allocates exactly what part a's direct
  `Gpu::present` of the same list on the same surface does (74 allocations and 43 frees a frame
  on the software adapter with wgpu 29.0.4; recount on each wgpu upgrade), and a host-less
  hand-over allocates nothing. Neither count covers the wake and the wait (`Signal`, `wait`,
  `Timer::arm`), system calls on stack arguments by inspection. wgpu allocates inside every
  present, so the frame path isn't allocation-free: a known limit, marked `shortcut:` in
  `present`.
- **A dropped frame.** A frame for a host that ended or isn't held, and every frame a barrier
  drains: each listed picture is `Dropped`, a batch that rode is wiped and counted
  `taken: Some(0)`, and both leases come home on the frame's own report, the only report that
  carries leases.
- **The host's end.** A window that went, or a display that no longer reads as it opened, ends
  the host once: blank, hide, give every geometry back, then `Ended`. A failed blank or hide
  destroys the window; the surface stays for the retire. The display is read on a change the
  window noted and once after every wait.
  `HostEnd::Compositor` has no producer yet: the blank is the only commit after open, and a
  failed blank destroys the window instead.
- **The route.** A refused post is never tried again, and the stage stops acting: the turn takes
  no more controls or frames and ends the thread.
- **The guard.** Dropping the `Stage` retires the held host as a retire does, then posts
  `Stopped` with the host and whether its window is gone, stamped through the stage's own
  `Inbox`, unless the route is what failed. An unwind destroys the window only, since a panic
  may have left the device in doubt.
- **Not checked:** an attach that fails after the surface is made. The target is bound inside
  `Window::open`, so no test can make the attach refuse.
- **A forgotten surface.** `Retired { gone }` is about the window. A release that answers
  `Released::Forgotten` poisons the process, and from then on every open, on any renderer,
  answers `Device` until restart, so it needs no report of its own.

## The carried wgpu-core

wgpu-core 29.0.4 is carried in `vendor/wgpu-core/`, and `[patch.crates-io]` in `Cargo.toml`
builds wgpu from it. Upstream, the first queue write after a submission, or the unmap of a buffer
mapped at creation, whose unmap queues its staging copy, begins the queue's pending-writes command
list with an `unwrap`, so a device removed under an open write panicked inside wgpu. The copy
returns that failure instead and loses the device. Dropping the write's view returns nothing and
wgpu's wrapper swallows the lost-device error, so what the caller sees is the loss callback, and
the next write gets no view. `crates/render/tests/device_removal.rs` removes the device under an
open write and fails on the published crate. The whole change is `vendor/wgpu-core/patch.diff`,
a diff against the published crate. `cargo xtask check-vendor` checks that each recorded change
is still in the copy and that the copy carries its record; it doesn't compare the rest of the
copy with upstream. The copy keeps its published bytes on every checkout (`.gitattributes`),
so the diff always applies.
Upgrading wgpu means vendoring the matching wgpu-core again and carrying the change over, or
dropping the copy once upstream returns the error.

## The label sheet

`stage/label.rs` places one geometry's labels on the label page, `limits::PAGE`, 2,048 by 320
pixels. A `Sheet` mirrors the `Mesh`: `begin` starts a geometry in place of the last one,
`extend` takes a part, `finish` ends the build and `cancel` drops an unfinished build and the
labels it placed, keeping a finished one. The mesh's results drive it: a part reaches the sheet
only after the mesh took that part, so the sheet numbers every shape as the mesh does (a rect
takes a number too, and a continued part keeps counting) and never answers `Order` itself.
`Sheet::finish` follows `Mesh::finish` and can't fail.

Cells pack in rows, left to right, by the scene crate's `display::Shelf`, with each cell from
`display::label_cell`. `Measure::label_page` is true, so a preparation worker measuring with
it admits a picture by the same two, and a step whose labels don't fit is refused before it
activates (scene.md, "The label page"). A cell that doesn't fit
its row starts the next one, below that row's tallest cell. A cell wider or taller than the page, one past the bottom, or a label
past `limits::MAX_LABELS` (4,096) answers `Failure::Label`, and nothing is placed. 4,096 is
the list's reservation, not the usual capacity: the page fills first. A 14 px label takes a
cell of about 100 by 19 pixels, so the page holds on the order of 300.

Each `Placed` keeps its primitive's number, its cell with a pixel of margin on every side, its
baseline's row in the cell, its anchor and colour, and whether a record's colour override
recolours it. The anchor is where the leftmost ink, at the first line's baseline, sits in
primitive space, unrounded: the shape's origin moved by its alignment in the wrapping width
and down by its ascent. A consumer rounds it and subtracts the baseline row to find where the
cell's top goes.
`Debug` on the sheet and on `Placed` prints no place and no colour.

A page WIC won't lock for the upload fails the picture with `Label` too, with nothing uploaded.
The painter takes `Failed(Label)` as it takes every failure but a stale `Budget`: the picture
fails and isn't retried, since labels are shaped at their logical size and a new pose fails the
same way.

## The label raster

`stage/platform/windows/raster.rs` shapes and draws one geometry's labels into the label page, a
premultiplied BGRA WIC bitmap of `limits::PAGE`, through a Direct2D render target on it. The
stage thread makes it at the first label it meets, in the family `Renderer::new` was given, the
measure's. A family the system lacks, or a system without WIC or Direct2D, is remembered: from
then on every label fails its picture with `Failed(Label)` and no raster is tried again. Off
Windows there is no raster, so every label fails the same way.

- **COM.** The raster joins the thread's single-threaded apartment, as a thread that owns a
  window should, and gives its count back when it goes. A thread already in the multithreaded
  apartment keeps it; the raster owns no count there and still draws.
- **A part.** The labels of each part the mesh took are drawn in one Direct2D pass, which is
  closed however the part ends; a pass Direct2D won't close fails the picture with `Label`.
  Each label is copied through `stage::units` into the raster's UTF-16 copy, shaped by
  `Shaper::shaped`, placed and drawn, and the copy is zeroed on every path.
- **A cell.** The measure's size rounded up, with a pixel of margin on every side; the baseline
  row is the rounded ascent plus one. The layout is drawn so its leftmost ink starts one pixel
  in and its first baseline falls on that row, clipped to the cell. A label the shaper, the page
  or the sheet refuses answers `Label`.
- **Colour.** Text is drawn in its own colour at full alpha; the record's opacity is the
  consumer's. On a premultiplied target Direct2D draws text in grey coverage, never ClearType,
  so a recolour can scale the colour by alpha alone; a test pins it. A label holding a
  character a font draws in its own colours (`label::colour_glyphs`: Unicode's
  `Emoji_Presentation` ranges below U+1F000, the Miscellaneous Symbols and Dingbats blocks,
  U+1F000 to U+1FAFF and U+FE0F) is drawn in those colours and isn't recoloured. Symbols in
  those blocks that a font draws in one colour, such as ✓ ★ ❤ without U+FE0F, are flagged too,
  so a record's override misses them.
- **Wipe.** The sheet's placements are overwritten and forgotten, and the page is cleared if
  anything was drawn on it since its last clear: after every upload, success or failure, when a
  build is cancelled (a host's end, a barrier, a failed part) and when a build begins. So the
  page is clear whenever a build starts, and a build a frame stopped listing keeps its ink only
  until the next one begins. The upload reads the page in place, under a WIC read lock held for
  that one call, before the wipe that follows it.
  Dropping the raster clears the page once more.

Not checked: where the drawn ink falls against GPUI's text for the same label.

## Drawing labels

Each record draws its own labels right after its range, in the same pass, so a later record's
geometry covers an earlier record's labels, as the painter's order does. A record whose range
is empty, text alone, still draws its labels; reveal and dash don't apply to text, as in the
painter. Within a record the painter keeps primitive order, so the two differ only where a
paint item puts geometry after its text: a chart axis draws its baseline after its tick labels,
and a table header its rule after the column titles. Neither touches its text, so both draw the
same. A test checks that the three recorded drawings and the canvas graph fixture have no such
item. A second pipeline reads the record's group and the geometry's own atlas group, six
vertices a label:

- **Upright on whole pixels.** The anchor goes through the record's pose to pixels and is
  rounded half up, `floor(v + 0.5)`; the cell hangs from it upright, its baseline row on that
  pixel. No recorded label sat at an exact half, so half up is a choice, which a test pins at
  2.5 and 9.5. A turn or a mirror moves the label without turning or flipping it, and the
  pose's area scales it, `sqrt(|det|)`. Words 10 and 11 of each record carry the target's
  size for this.
- **Scale.** The atlas is rastered at 96 dpi, so at any other zoom, a display scale included,
  it is stretched bilinearly until that stretch is judged against GPUI's text at the same scale,
  marked `shortcut:` in the shader.
- **Colour.** The texel is premultiplied, so the label's and the record's opacity scale it once,
  clamped to 1, and blending is premultiplied. An override replaces the colour of a label
  without colour glyphs, `override × coverage`, and fades every label by its opacity.

At the caps the five slots request about 52.4 MB of the device's budget: meshes of 32-byte GPU
pieces, a full 2,621,440-byte atlas and 4,096 labels each, and the record buffer.

## What is charged and what is fixed

A `RenderCache` is charged with its scene like any paint cache: its `bytes()`, fixed when it
is staged, count the boxed cache and its source references. The primitive lists themselves
stay charged to the view's layout.

Everything else is reserved once, whether or not a drawing shows, and `Stager::fixed_bytes`
returns its sum, a constant (`limits::FIXED_BYTES`):

| Buffer | Sized for | Bytes |
|---|---|---|
| Three `FrameBuf`s | 4 pictures and 3,000 64-byte records: both passes of 1,500 objects | 3 × 192,312 |
| The stage's two lists | 5 pictures and 6,000 records each, for its one host | 2 × 384,352 |
| One `BuildInput` batch | 1,500 objects, 27,449 primitive headers, 42,048 points, 262,144 bytes of text | 2,038,156 |
| One `Mesh` | 165,120 28-byte vertices, 376,896 indices, 47,602 16-byte pieces | 7,008,928 |
| Five geometry slots' range tables | 27,450 primitive starts, 1,500 object starts and 4,096 label primitives each | 5 × 132,256 |
| lyon's working memory | an allowance, main's 2 MiB for the same tessellators | 2,097,152 |
| One label `Sheet` | 4,096 32-byte placements | 131,144 |
| The label page | 2,048 by 320 pixels, premultiplied BGRA | 2,621,440 |
| The label raster's copy of one label | 1,600 UTF-16 units, its longest UTF-8 length | 3,200 |
| Total | | 15,906,940 |

The range tables are reserved when a `Gpu` opens. The page and the label's copy are charged
ahead of the label raster that reserves them. What the GPU's buffers and textures request is
charged to that device's budget instead, and wgpu's own allocations, such as the staged copies of
a mesh or a frame's records, are the framework's. The handle's two queues allocate their slots,
three frames and four control requests, once when it is linked; that heap is outside the sum.

Objects, points and mesh sizes follow from the global caps in `kumochi_scene::limits`: the
object cap, the fill-vertex and outline-point caps, and the path-segment cap, which bounds
every line (a polyline of n points is charged at least n − 1 segments). `limits.rs` writes out
the arithmetic, including the most vertices and triangles lyon's stroke emits per segment,
read from its source. No global cap counts primitives, so that size is derived from what
layout's producers emit under the caps. Every primitive's points fit an empty batch, and so
does the longest label, 400 characters of at most 4 bytes. Label text has no fixed bound,
since a continued scene keeps labels from many calls, so the batch's text size is a tunable
(`limits::BATCH_TEXT_BYTES`, a proposal) and a view past it copies in several batches.

No useful vertex bound on lyon's fill follows from its source: it adds a vertex per event, and
the f32 points it splits crossing edges at can make further crossings, so a polygon of 7 points
and one crossing emits 9 vertices. So the scene charges a fill what it emits. Polygons and rect
bodies fill through the scene's `tessellate_fill`, which `limits` re-exports for the stage
side, on the points the batch copies bit for bit and the outline `rounded_point` samples, and
`fill_units` charges each at least its points, the vertices it emits and half its triangles.
So the fill cap's units hold every fill's vertices and two triangles each, and the mesh's
reservation is a bound. The `generated_self_crossing_fills_at_the_cap_build_beside_every_stroke_and_border`
test fills the cap with generated self-crossing polygons beside the stroke and border caps.
lyon's tessellators grow their own working memory, which the mesh can't cap; the
`record_allocations` test measures what they keep after builds at the fill cap against the
allowance.

The whole is held under a 16 MiB ceiling (`limits::FIXED_CEILING_BYTES`, a proposal, checked
when the crate compiles), which leaves 870,276 bytes. The label page is its largest single
term, and a second CPU copy of it doesn't fit, so the GPU upload reads the page where it is
rastered. The label list's 4,096 is a reservation, not a capacity: the page fills first.

## Measuring

Build the workloads with `cargo bench --locked -p kumochi-render --bench render-workloads
--no-run`. The command prints the executable's path. Run that executable with one workload
name (or `--list`), one at a time, on an otherwise idle machine:

- `mesh_at_limits` times the owner's copy and the mesh build of one view at the global paint
  caps.
- `draw_at_limits` times one `Gpu::draw` of `record_frame`'s frame into one image on the
  default adapter, paced a millisecond apart for at least 72 draws and three seconds.
- `copy_labels` times copying thirteen tables at the cell cap, whose labels take several
  batches.
- `record_frame` times writing one frame of four views at the global object cap, for at least
  1,024 writes and three seconds, and fails if it allocates or frees; the `record_allocations`
  test checks the same frame in every test run.
- `upload_at_limits` times uploading that mesh at the caps to the default adapter, and the
  submission that carries its writes, for at least three seconds. Its budget holds about
  forty of the mesh: when the GPU falls behind, an upload answers `Budget`, the loop waits a
  millisecond outside the timed spans, and the result line counts the waits. It needs a
  Direct3D 12 device.

The hand-over can't be reached from outside the crate, so its measurement is an ignored test,
`tests::bench::the_hand_over_against_a_direct_present`, which `cargo xtask bench render` builds
in release and runs on the default adapter with a hidden host. Run it under the measuring lock.
On the four views at the global object cap, paced at the refresh, it interleaves three arms in
1,440-frame blocks, ten seconds each after a 600-frame warm-up round, and rotates their order:
A presents directly with `Gpu::present`, B sends the same frame through a thread-less
`Stage::turn`, and C sends it through `Renderer::new`'s thread.

- Each block prints its start and end as UTC epoch milliseconds (`start_ms`, `end_ms`), p50 and
  p99 wall time, and cycles per frame on the calling thread and on the stage thread. For A and B
  it prints the allocations and frees per frame and `held`, the block's allocations minus its
  frees. The counter is the calling thread's, so C's three allocation columns read `uncounted`.
- Then it prints the stage thread's turns and cycles over 10 s with the host open and nothing
  wanted, the lateness of 200 holds spread across one refresh period, and the most submissions
  seen in flight with the turns that met `limits::MAX_IN_FLIGHT`.
- It fails when B allocates or frees other than A does, or when the idle stage takes a turn.
- The device's watch adds one wake of the stage thread for each burst of frames, when the
  burst's marker is reached; at this pace that is one more short turn a frame in C.

The device's memory across a host's life is measured by another ignored test,
`tests::bench::the_drawing_device_across_a_host_s_life`, which `cargo xtask bench memory` builds
in release and runs on the default adapter. It shows a click-through host for about two minutes,
so it runs with the owner away, under the measuring lock. It first opens a second device as
NativeShell's shader renderer opens its own (Direct3D 12, low power, its limits and memory hint)
and draws one pipeline once, so the runtime, driver and compiler state the shell already holds
is in the process before the drawing device. Then, twice, it opens a host through
`Renderer::new`'s thread, draws one view, then all four at the global object cap, clears them
with a barrier and retires the host, and finally shuts the renderer down. At each step it prints
the process's committed (private) bytes, working set, and the GPU bytes DXGI charges it on every
adapter, dedicated and shared, ten seconds after the step, and each round's time from the open
to the first picture's `Presented` answer.

## Memory across a host's life

What the process holds once the last host is gone, from that test on Rez (RTX 3090, 2560 by
1440 at 100%, owner away, two interleaved runs each, 5 December 2026). Committed memory is
against the shader device with a renderer handle and no stage thread; GPU memory is against the
shader device alone. "Shown" is the settled sample with the four views at the cap on screen. The
shader device stands in for NativeShell's shader Kumo, so these are not the integrated shell's
numbers, and the fixture draws no labels, so the label raster and its page are never made.

| Lifetime | Committed, shown | GPU dedicated, shown | Committed 10 s after the retire | GPU dedicated, shared then | First present, second open |
|---|---|---|---|---|---|
| Device kept, default descriptor heap (before) | +146 MiB | +134 MiB | +86 MiB | +44, +22 MiB | 23 ms |
| Device kept, 1,024-deep heap | +114 MiB | +102 MiB | +54 MiB | +12, +22 MiB | 14 ms |
| Device dropped once no host holds it | +115 MiB | +102 MiB | +19 to +21 MiB | +0.1, +2 MiB | 80 to 82 ms |
| Device dropped, mesh and label raster given back (now) | +112 to +113 MiB | +102 MiB | +12.6 to +12.7 MiB | +0.1, +2 MiB | 79 to 81 ms |
| Device dropped and stage thread ended (not shipped) | +114 MiB | +102 MiB | +11 to +13 MiB | +0.1, +2 MiB | 81 to 82 ms |

- GPU memory comes back at the retire itself; committed memory comes back over the next few
  seconds, as the driver releases what it deferred.
- Nothing more comes back between 10 and 30 seconds after the first retire: 30 seconds on it
  is +12.6 to +12.7 MiB, against 10 MiB for 1.0. After a second open and retire it is +9.1 to
  +9.2 MiB. A variant of the test that shut the whole renderer down at each retire, interleaved
  with these runs, read +11.7 to +12.3 MiB 30 seconds after the first retire: ending the stage
  thread takes back under 1 MiB more there, so what stays is not the stage's. After the second
  retire and the shutdown, +5.4 to +5.8 MiB stays. Process totals can't tell the driver's
  deferred releases from allocator retention.
- The first open of a process took 83 to 152 ms to its first present. "First present" is the
  stage's answer, not ink on the display; the first-ink bar is measured outside the process.
