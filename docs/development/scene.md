# Scene v1

`kumochi-scene` is the shared, synchronous drawing format. It depends on neither
GPUI nor tokio. The brain parses model JSON; the shell decodes the same validated
types from postcard. The brain's drawing reducer owns canonical scene state; in this source, the shell presenter
mirrors committed scenes, prepares layouts on workers and paints activated 2D views on the
overlay window, while live/native/performance validation and final acceptance remain separate
gates.

```mermaid
flowchart LR
    Bytes[Drawing bytes] --> Tokenizer[Bounded tokenizer]
    Tokenizer --> Record[Typed record]
    Record --> Admit[Admission and bounded Mermaid compilation]
    Admit --> Commit[Commit original typed history]
    Commit --> Prepare[Text measurement and layout]
    Prepare --> View[Activation and frame sampling]
    Commit --> Replay[Retained prefix for recovery]
    Replay --> Admit
```

## Records

The brain reserves speech when a prepared step enters the store queue. If the step has
nonblank `say` and no reservation, its successful write receipt adds a line to the current
attempt's reply even if the scene frame is suppressed. History reads the saved reply;
recovery doesn't turn restored drawing records into Chat text or promise live speech. The
live commit only promises narration for a speech-start step whose segment was actually
announced. That metadata doesn't change presentation timing.

On narrated links, a commit without a promise remains distinguishable from an
unresolved promise while its scene can still use it. The Presenter acknowledges
a wire removal, replacement, or durable cut to zero only when it applies or
discards that frame at its lifecycle boundary. Reading it off the pipe doesn't
reclaim older keys: earlier commits may still need them. Removal and replacement
can apply during recovery while a cut waits for its commits, so those two orders
are acknowledged separately.

The brain's provider path uses the existing cursor tokenizer and public 2D `parse_draw_record`
gate for each closed record, then the drawing reducer's order/semantic admission and store FIFO.
Complete-call/MCP typed preflight stays whole-envelope. A committed provider prefix can outlive
a malformed tail or interrupted owner; it is not evidence of whole-call success. Interrupted
submitted steps retain their own acknowledgement/scene-state owner, distinct from deletion's
discard fence. If a clear races an in-flight replacement, the store reply still settles every
reserved victim. The reply publishes retirement only for victims not already fenced.
See `tools.md` for argument identity, result delivery and completion ordering.

A drawing call is `{"records":[begin, step, ..., end]}`. Each record is externally
tagged, for example:

```json
{"begin":{"v":1,"scene":"demo","surface":"overlay","alt":"Two connected nodes"}}
```

```json
{"step":{"id":"first","put":[{"diagram":{"id":"d","box":[40,60,880,420]}},{"node":{"id":"a","in":"d","label":"First"}}]}}
```

```json
{"end":{}}
```

The version, scene id, surface and alternative text are required in generic records.
The draw tool leaves `v` and `surface` optional: `parse_draw_record` supplies `"v":1`
and `"surface":"overlay"` only when omitted, since these are its only supported values.
Explicit invalid values are still refused; stored headers keep both fields explicit. A
strict, single-begin envelope check runs before defaulting, so an early missing header field
cannot hide duplicate outer keys during the JSON value round-trip. Steps have a
required id, optional `say`, empty-by-default `put`, `set` and `remove` lists, and
`start` defaulting to `"speech"`. `put` is bounded to 856 operations (600 objects
plus 256 tracks); `set` and `remove` each allow at most 600 entries. Other starts are `"now"` and
`{"after":"earlier-step","ms":200}`. Ordering and reference checks belong to
the scene-state validator, not the typed parser.

`put` accepts `line`, `arrow`, `path`, `shape`, `text`, `callout`, `highlight`,
`diagram`, `node`, `edge`, `table`, `row`, `chart`, `series`, `anim`, `mermaid`,
`view3d` and `solid`.
Wire objects require model ids: there are no generated `_1` aliases. Mermaid
compilation preserves source node and named-group ids and privately generates the
root, anonymous-group and edge ids.
Ids contain 1–40 ASCII letters, digits, underscores, dots or hyphens. Host handles
are a separate, opaque `u32` identity.

Points are logical pixels of the drawing's canvas, not of the overlay display.
Anchors are `[x,y]` or `{"ref":"object-id"}`. Coordinates must be finite and
within ±20,000. Chart data uses finite f64 values instead of coordinate-bounded
numbers. Composed transforms and domain-specific ranges are admission checks.
Screen/capture anchors are absent, not ignored; a `highlight` or `callout` may also target a
`{"box":[x,y,w,h]}`, as used by the screen surface below.

Line, arrow and path stroke widths must be above 0. A shape's `width` is its outline,
2 by default; 0 draws the shape without an outline, and negative widths are refused. A
rect's `radius` of 0 gives square corners, as when it is left out. The offered schema
states these minimums and the positive bounds of circle `r`, path `scale`, text `size`,
`max_width` and highlight `pad`; box and size components are checked only at
admission. `set` cannot change a width. `set color` on a shape or path with a fill recolours
the fill as well as the outline, as an `anim` colour track paints those two, so "make it red"
reaches a filled shape. Unlike a colour track, it leaves a shape's label at the theme
foreground. A `set` therefore can't give a filled shape an outline colour unlike its fill; that
takes a remove and a new put (`shortcut:` in `layout::prepare::patch`). Drawings saved before
this rule recover with it too: an old `set color` on a filled shape now recolours its fill. The
layout version stays 2, because a bump would make recovery skip and clear every stored scene.

### Canvas and overlay placement

Overlay preparation uses `begin.size`, or a 960×600 default canvas. Inline preparation
keeps its host-width default. Diagram fitting, charts, tables and callouts use that canvas;
the display size and the free stage are not preparation inputs.

`LayoutState` retains a growing union of prepared primitive bounds in scene-world space,
including ancestor transforms and final track values. A declared canvas is the fit extent,
grown by content that overflows it. Without a declared canvas, the content has 24 logical
pixels of padding on each side. Empty or zero-sized content falls back to the canvas.
Stop rebuilds the extent from survivors; recovery replays the same preparation and cuts.

The shell reserves the dock, a minimum status peek and whichever typing, Threads or Settings
panel is visible. It chooses the largest-area usable band below, above, left or right, in
that tie order, in the primary display's work area, inset by 32 logical pixels. Usable bands
retain at least 240×160 logical pixels; the small-display fallback is described in
[presence.md](presence.md). Physical work-area, dock and accepted panel bounds use the window
scale. Panel open/close,
dock placement (after re-anchoring panels) and GPUI display-change events refresh the
stage before repaint; a drawing already on screen keeps a stage that still fits, as
[presence.md](presence.md) describes. Activation, step installation, Stop and recovery also read the work area
fresh before placing their views; ordinary animation frames do not poll it.
Work-area-only changes wait for the next placement; add a work-area notification through
the presence adapter. Per-display overlays are not implemented.

`layout::place` centers the fit extent in the host-supplied stage with a uniform scale,
at most 2× and with no lower fit floor. The remaining 64× composed-scale envelope can
lower that cap. `SceneView` retains the placement independently of its animation clock;
activation, step installation, Stop, recovery and stage changes all install it before
sampling. Stage changes and growing steps snap, without preparing again. Only final 2D
frame-item transforms receive the placement, never ancestor accumulators or 3D/input
coordinates. Sampling adds one affine composition per painted item and no allocation or lock.
Translation preserves shaped labels; a scale change invalidates their shaping key once,
as bounded transition work rather than recurring animation work.
A placement change re-samples the kept pose but preserves its frame epoch, paint observation
and pending-start timestamp. A drawing waiting for its first paint is already placed, and
moving it does not advance or restart that entrance.

For two independent 2D drawings, a newer `others:"keep"` drawing can use a free band
inside that stage without moving the older drawing or shrinking the new one. The
presenter uses the older drawing's fitted extent and the same band geometry as the
dock and panels. If no band fits the new drawing at its normal scale, it stays centered
as before. Step installation, recovery and stage changes account for both extents. An
older drawing's edit can move the newer one if its band no longer fits. A Stop cut
keeps the cut drawing's current box. Screen marks keep their own coordinates and do
not reserve a band. Placement does not pack three or more drawings.

The stored layout version is **2**. Version-1 visible scenes are skipped and durably cleared
by the existing recovery path after upgrading, rather than reinterpreted with new coordinates.
The drawing record version remains 1; this does not migrate or delete conversation history.

### The 2D tool contract

`draw_schema()` exports the JSON Schema for a closed `records` envelope from
the scene types. This schema describes the 2D tool surface, not every record
the internal format can decode: `view3d`, `solid`, `pos3`, `rot3`, three-component
animation keys and `set[].info` are excluded. The general JSON and postcard
decoders keep their existing 3D forms and enum positions.
The tool contract is not a schema for arbitrary stored scene JSON, which can
include null 3D-only fields even when a particular step changes only 2D data.

The custom JSON forms for colours, anchors, start dependencies, cells, chart
points and animation keys have explicit schemas. Their agreement with the
typed decoder is checked with fixtures and an independent schema validator;
generation alone does not prove that hand-written schemas cannot drift.
Source's UTF-8 byte ceiling, record order, minimum record count, reference ordering,
header equality, composed scale and scene/global budgets remain runtime checks. A
schema-valid drawing is not necessarily admissible. Optional fields and defaults remain
optional.

The brain advertises this schema through its draw tool. Its complete-call adapter
enforces the same 2D restrictions before admitting any scene record; the drawing
reducer remains authoritative for semantic and resource admission.

### The screen surface

A scene with `"surface":"screen"` draws on the picture of the user's screen the model was
sent: one canvas unit per picture pixel, origin top-left. The brain offers overlay and screen
surfaces through `screen_draw_schema()` and preflights complete and streamed calls with
`parse_screen_draw_record`. Inline and 3D remain refused. Permission still comes from the
current run's own sent picture; a schema-valid screen call without that canvas is refused.
The tool retains the ordinary schema's line and arrow forms for overlay drawings; screen
semantic admission still refuses them.

- **Box targets.** A `highlight`'s or `callout`'s `target` may be `{"box":[x,y,w,h]}` in
  canvas units, with a positive width and height (`OutOfRange` otherwise). Only the screen
  parser accepts one. The overlay-only parser and complete-call admission without a screen
  canvas both use the same typed check to refuse it at `put[i].target`.
- **The stamp.** `begin.display` (the display's physical origin and size and its DPI) is
  written only by the brain, after the parse: a model-written one is `Unsupported` in both
  parsers. `screen::stamp` sets `size` to the picture's and refuses a written size that
  differs (`SizeNotPicture`). `SceneState::begin` refuses a screen header without a usable
  stamp and any other header with one. `Begin::continues` compares the stamp, so a
  continuation is stamped before it is compared. The drawings digest the model reads leaves
  `display` out and lists screen scenes only for their picture's model and sign-in, while
  that model is known to take pictures. A header's JSON has no `display` key when it has no stamp, so every other
  surface's stored header keeps its form; the binary frames always carry the field.
- **What it admits** (`screen::admit`, at admission): `highlight` and `callout` with a box or
  `ref` target. Everything else, `line` and `arrow` included, a point target, a callout `at`,
  `in` and `set` are `Unsupported`, and `screen_draw_schema` doesn't offer lines or arrows: a
  line between two marks would end at their centres, over both targets. A box outside the
  picture is `OutOfRange`. A label is one line of at most `MAX_SCREEN_LABEL_CHARS` (24).
  `LabelTooLong` at `put[i].text` also refuses control characters, U+2028 and U+2029,
  Unicode 17.0.0 default-ignorable characters and a few other invisible layout controls
  (U+FFF9–U+FFFB and U+13430–U+13442). Variation selectors remain allowed. The refusal includes
  direction controls, joiners and emoji tags, so some joined words and emoji need different
  labels. Ordinary writing marks such as combining accents and Arabic or Hebrew vowel marks
  still work. The whole offending step is refused, not rewritten; earlier steps stay.
  Ordinary overlays and stored record formats are unchanged. An old screen step still
  decodes but must meet this rule if admitted again. The restriction does not make a label
  trustworthy. A box target is the only position a screen scene holds.
- **Dressing** (`layout::screen`). Chrome is sized in logical pixels: the stamp gives
  logical pixels per canvas unit, at most `MAX_SCREEN_SCALE` (4). A box, ring or spotlight
  is a two-tone rounded outline (a 2 px `#6B5CF0` stroke with a 1 px white edge each side)
  wholly outside the target's padded box. Its inner edge is grown by `r(1 − 1/√2)` for a
  corner radius `r`, so the corner arc clears the padded corner. A ring round a small thing
  and a box round a wide, short one get round ends. An underline is a bar a pad below the
  box. A marker is a wash at most `MAX_MARKER_OPACITY` (30%) opaque, and a spotlight dims
  the rest with `#0B0B10` at most `MAX_SPOTLIGHT_DIM` (35%) opaque; a scene holds one spotlight, and a second is
  `Unsupported` at its `style`. A label sits off every other object, every box a mark points
  at, and its own target's marked box grown to cover any object around that target: first on
  the named side, then on the others. Labels are laid out after the other marks of their
  step, and every step lays the earlier labels out again: a label stays where it is until a
  new mark lands on it, and then moves. A label of the step with no side inside the canvas
  fails the step with `NoRoom` at `put[i].callout` in that step; an earlier label left with no
  side sits out of the frame for that step and is tried again on each later one, and takes no
  room while it sits out. Every drawn object's bounds count as taken, so a
  label never sits inside a larger mark's bounds: a label on a button inside a highlighted
  panel goes outside the panel. The constants live in `screen` and
  `limits` for the designer to change.
- **Placement.** `screen::placement` is a pure function from the stamped display, the canvas
  size and the overlay's display to the canvas-to-overlay transform, in logical pixels. It
  returns `None` when the overlay's display isn't the stamped one, or the scale is over
  `MAX_SCREEN_SCALE` (4). `SceneView::set_screen` places a screen scene's view with it; from
  then on the view ignores `set_stage`, and while it can't be placed it paints nothing. A
  begun screen scene with no step paints nothing either way.
- **Stored form.** `screen::without_boxes` returns a step with every box target replaced by
  `PLACEHOLDER_BOX` (`[0,0,1,1]`), keeping ids, labels and styles. No `Debug` prints a box
  or the stamp. The brain stores both forms of a screen call through it
  ([tools](tools.md), screen scenes).

### 3D records

Scene admission validates and charges the following records (see 3D admission). Until the brain
can run the world check off its coordinator, its one drawing ingress calls
`refuse_three_dimensional`, which refuses the first `view3d`, `solid`, `pos3` track or `rot3`
track as `Unsupported` at `put[i]` (`shortcut:`, removed by slice 5 PR 7's admission lane).
`pos3` and `rot3` use three-component keys; existing tracks retain their existing key types.

| Record | Fields and decode bounds |
|---|---|
| `view3d` | Required `id`; optional `box`, `camera`, `light`, `spin`; `orbit` defaults to true. |
| `camera` | Optional `yaw`, `pitch` (−85..=85°), `dist` (0.001..=20,000), `fov` (10..=120°), `target` (three coordinates). No camera defaults are applied here. |
| `light` | Optional `dir` (three coordinates, not all zero), `ambient` (0..=1). |
| `solid` | Required `in`, `id`, `shape`; shape fields below; optional `pos`, `rot`, `scale`, `segments`, `attach`, `label`, `info`, `color`, `opacity`. Sizes and scale are 0.001..=20,000; `r2` also allows zero on decode; integer `segments` is 3..=48; `opacity` is 0..=1; `label` and `info` allow 400 Unicode scalars. |

`spin` is −360..=360°/s. Every numeric input must be finite; free coordinates,
including rotations, targets, directions, outlines and paths, use the existing
±20,000 coordinate bound. Decode bounds apply in JSON and postcard, regardless of shape.

`rot` uses degrees about x, then y, then z: `Rz·Ry·Rx` on column vectors,
followed by uniform `scale`, then `pos`. An attached child's transform is applied
before its parent's. This does not change the 2D `rotate` convention. Three-dimensional
space is right-handed with y up. A lathe's `[radius,y]` profile runs from lower y
towards higher y for outward winding; reversing the profile reverses the surface.
Lathe ends are open, without caps; with back-face culling the inside is invisible.

A decoded solid is not yet valid geometry. `Solid::geometry()` checks required
fields first, then rejects unused shape fields (including `segments` on a box or an extrusion),
then checks counts and radius relations:

| Shape | Used geometry fields |
|---|---|
| `box` | Required three-component `size`. |
| `sphere` | Required `r`. |
| `cylinder` | Required `r`, `h`. |
| `cone` | Required `r`, `h`; optional `r2` defaults to zero. |
| `torus` | Required `r`, `r2`, with 0.001 ≤ `r2` < `r`. |
| `extrude` | Required `points` (3..=64), `depth`. |
| `lathe` | Required `points` (2..=512), with nonnegative radii in the first component. |
| `tube` | Required `path` (2..=512), `r2` ≥ 0.001. |

Empty and omitted lists are equivalent: a required empty list is `MissingField`,
and an unused empty list is accepted. Non-empty unused lists are `UnknownField`.
All lists decode at most 512 points; extrude counts above 64 are
`OverBudget(PathPoints)`. Degeneracy checks belong to tessellation sizing.
The new enum tags are append-only; changing these positional postcard structs
later requires an explicit wire-version decision, not rewritten goldens.

### 3D tessellation sizing

`three::size::triangles` validates one decoded solid and returns its candidate
triangle capacity without allocating. This count does not depend on world transforms.
Triangle generation is a separate module; sizing alone does not establish world-space
representability. Admission charges this count (see 3D admission).

Let n be `segments` (default 24), k the retained outline count, p the retained
profile count and q the retained path count:

| Shape | Candidate triangles | At n = 3 / n = 48 |
|---|---|---|
| box | 12 | 12 / 12 |
| sphere | 20·4ᴸ | 20 / 1,280 |
| cylinder | 4n − 4 | 8 / 188 |
| cone, top zero | 2n − 2 | 4 / 94 |
| cone, top positive | 4n − 4 | 8 / 188 |
| torus | 2n² | 18 / 4,608 |
| extrude | 4k − 4 | 252 at k = 64 |
| lathe, open | 2n(p − 1) | 24,000 at n = 48, p = 251; 49,056 at p = 512 |
| tube, capped | 2n(q − 1) + 2(n − 2) | 49,148 at n = 48, q = 512 |

Sphere levels are L = 0 at n = 3–5, 1 at 6–11, 2 at 12–23 and 3 at 24–48.
Capacity counts use saturating u32 arithmetic; decoded bounds keep the largest
count at 49,148. Sizing allows counts over the triangle budget; admission refuses them.
Lathe axis bands include candidates with coincident vertices, not just nonzero triangles.

The shared numeric policy is `three::REL = 1e-6` and
`dist_eps(radius) = REL × max(radius, 0.001)`. The local radius is half the diagonal
of the shape's AABB, not a distance from the origin. Tube bounds include the tube
thickness; lathe bounds include the revolved radii. Calculations use f64; the shared
source-area cutoff is `dist_eps²`. Transforms compose f64 affine matrices and check
finiteness after narrowing points to f32. Sub-ulp distortion is accepted because the
camera's near-plane precision floor bounds its screen size.
Consecutive points strictly closer than `dist_eps` merge against the last retained
point. Closing outline duplicates merge by the same rule. An origin offset in an
outline or path does not alter the radius or tolerance.

Sizing refuses a merged outline with fewer than three points, absolute twice-area
below `dist_eps²`, self-intersections, nonadjacent touches or overlapping edges.
A redundant collinear outline vertex is accepted. Profiles and paths need two
retained points; a lathe needs a retained off-axis point. A tube turn with unit
tangent dot product strictly below `−1 + REL` is refused. These failures are typed
`MeshError::Degenerate` at `points` or `path`; shape validation errors keep their
original typed field and code. Scene admission converts these errors into
`ErrorCode::Degenerate` at sanitized paths.

### 3D admission

A `view3d` is a root object and at most one lives in a scene, a pending removal included;
its `box`, like a 2D box, needs a positive width and height.
A `solid` names its view with `in`, and `attach` names an earlier solid (lower revision, or
the same revision and a lower slot) in the same view; attachment counts toward depth 16 and a
removal that would orphan an attached solid fails with `Orphans`. Only solids own `info`,
`pos3` and `rot3`; a view owns no `color`; 2D tracks and `ref` anchors to 3D objects are
refused. Admission sizes each solid with `three::size::triangles` and `three::size::reach`
(the farthest local vertex from the solid's origin). Outline checks do run here, and they grow with the square of the point
count, so an extrude outline holds at most 64 points (`MAX_EXTRUDE_POINTS`); draw a smoother
profile with a lathe, or split a detailed shape into several extrudes. A step holds at most
2,304 outline points in all (36 full outlines), so the outline checks of one step stay under
1 ms on Rez; 42 full outlines reached 1 ms p99 there.

| Budget | Limit | Error |
|---|---|---|
| Views | 1 per scene | `OverBudget(Views)` |
| Solids | 160 per scene | `OverBudget(Solids)` |
| Triangles | 24,000 per scene and across visible scenes | `OverBudget(Triangles)` |
| Moving view | 6,000 triangles in a view with any `pos3` or `rot3` track | `OverBudget(MovingTriangles)` |
| Outline points | 2,304 extrude outline points per step (36 full outlines) | `OverBudget(OutlinePoints)` |

Like 2D charges, the scene charges (solids, triangles and the moving view) recompute from the
after, pending and changed versions, so a removed solid releases its triangles only at
retirement and a refusal moves no counter. The outline budget is not a retained charge: it
counts only the extrude outlines in the step being admitted.

**Coordinate bound.** 3D admission refuses a solid unless the sum of its chain's translation
lengths, plus its scaled reach, is at most 20,000. Each link adds its `pos` length and its
`pos3` envelope, both multiplied by the ancestors' composed scale; summing lengths ignores
cancellation, so a parent at x = 15,000 with a child at local x = −15,000 is refused. The
`pos3` envelope is the largest length of any key and, for `spring`, of each key pair's
overshoot endpoint `b + (b − a) × SPRING_OVERSHOOT` (and `a + (a − b) × SPRING_OVERSHOOT`
with `yoyo`), where the first pair starts at rest. It is taken over every charged version of
the solid, so a replacement cannot hide an earlier envelope before it retires.

**World check.** `admit_checked`, the brain's drawing ingress, also tessellates each view a
step puts or removes in, or moves with a `pos3` or `rot3` track, at its candidate rest with the
shell's own `tessellate_view`. Plain `admit` (recovery replay) and the shell mirror's detached
admission skip it: they only see steps the brain already checked. Its cost is over the
coordinator's 1 ms budget at the caps, so it stays behind the gate until PR 7's lane runs it. Each solid's
settled offsets (`SolidWork::end`, the latest track's final key) compose into its rest, so a
face that collapses only under a parent's scale or only at a track's end is refused as
`Degenerate` at the solid's `put[i]`, or the first 3D track's, before commit: no counter moves and
nothing is stored. The shell's typed `Failed` stays as the rendering safety net.
Rotation preserves lengths and adds nothing. Non-finite compositions fail with
`TransformOverflow`, the bound with `OutOfRange`.

**Stop.** A 3D object never re-roots: after a cut it survives only when its view and its whole
attachment chain survive.

### 3D tessellation

`three::Transform` composes f64 affine transforms. Each canonical local vertex has
one expression and one narrowing path to world-space f32. Periodic indices wrap
before trigonometry; cap and seam vertices reuse those expressions. Sphere midpoint
endpoints have a canonical order on their f32 bits. Spheres subdivide an icosahedron;
extrudes ear-clip CCW outlines; tubes use bisected path tangents and parallel-transported
frames, initially using the axis least aligned with the first tangent. Where both segment
directions at a joint are bit-identical, the tangent and frame carry over unchanged instead of
renormalizing their sum, so a straight run's rings are exact translations that group into planar
faces. That moved some straight tubes' world vertices by about one f32 ulp against the earlier
builder, without changing any outcome; the local and world builds share it.

Generation refuses non-finite world vertices, distinct local vertices that narrow
to the same world point, and retained triangles whose narrowed points have zero
area. It never rebases coordinates. Any source triangle with area below `dist_eps²`
is refused too, except coincident-vertex candidates at lathe axis bands, which are
dropped and counted. A successful result satisfies `written + dropped == triangles`.
A thin solid can therefore be refused rather than rendered with missing caps.
Representability does not guarantee analytic area accuracy: the world f32 lattice
can change lengths substantially near large translations. Sub-ulp distortion is accepted
because the camera's near-plane precision floor bounds its screen size.

The caller owns the output and cancellation flag. `Full` means the candidate count
does not fit beyond the existing prefix and appends nothing. `Cancelled` and
`Degenerate` can leave appended triangles; callers save the original length and
truncate back after failure. Cancellation is checked at entry, throughout vertex
checks, during ear clipping, per emitted triangle and before success.

Large scratch buffers belong to the caller's `MeshScratch`. `MeshScratch::new()` allocates
collision keys (384 KiB), tube frames and tangents (36 KiB), and sphere vertices/faces
(about 23 KiB) once. `build` borrows that scratch and never grows its private boxed buffers.
Only small retained-index and ear-clipping arrays remain on the stack. No build allocates
once the caller has constructed scratch and reserved its output.

### 3D raster

`three::raster` fills one view's straight-alpha BGRA texels and a u8 solid id per texel from
convex screen polygons. It has no GPUI: the shell wraps the colour as an image.

```mermaid
flowchart LR
  F["Fragment<br/>(snapped points, 1/z plane,<br/>colour, opacity, solid)"] -->|push: dedupe, CCW, convex| S["FrameScratch"]
  S --> O["opaque pass<br/>input order, depth write"]
  O --> T["translucent pass<br/>centroid back to front, no depth write"]
  T --> R["resolve: box filter,<br/>majority id, straight alpha"]
  R --> BL["bleed clear texels"]
```

- **Coverage.** Vertices are in 1/256 texel. `FrameScratch::push` removes duplicate and collinear
  vertices, makes the loop counter-clockwise in y-down space and keeps it only if strictly convex;
  a collapsed or reflex loop is discarded and counted. Edge functions are exact i64 with the
  top-left rule, so polygons with identical shared endpoints cover each sample exactly once.
  Coordinates stay within ±2^21 (4,096 texels plus a 4,096-texel guard band), keeping every
  edge function under 2^45.
- **Depth.** The plane gives 1/z over texel coordinates, evaluated in f64 and narrowed to f32; it
  must be finite and positive at every vertex. Keys clear the 3 lowest mantissa bits and compare
  strictly, so depths in one 8-ulp bin (about 1e-6 wide) tie and the earlier input wins. That is
  a bin, not a tolerance: depths one ulp apart across a bin boundary don't tie, so coplanar
  stability rests on PR 4 building shared planes identically.
- **Translucency.** Polygons under opacity 1 are sorted farthest first by their centroid's camera
  depth (ties by input order) with an in-place sort, depth-tested against opaque samples and
  blended source-over in premultiplied 8-bit as `(s·α + d·(255 − α) + 127) / 255`. They never
  write depth or split. One at authored opacity 0.5 or more writes its solid id, so the id is
  the last qualifying layer in that order, not necessarily the nearest surface. Interpenetrating
  translucent solids can blend in the wrong order (`shortcut:`, OSC-242).
- **Samples.** Motion frames take one sample at the texel centre; rest frames take four on a
  rotated grid at (−1/8, −3/8), (3/8, −1/8), (−3/8, 1/8) and (1/8, 3/8) from the centre and
  box-resolve them. A texel's id is the most frequent sample id, background included, with ties
  to the id whose first sample is lowest.
- **Bands and work.** A frame renders in 32-row bands, so only a band's depth, colour and id
  samples are resident: `BandScratch::new(width)` reserves 1,152 bytes per column once. A
  `ScreenPoly` is 84 bytes, plus an 8-byte sort key. Cancellation is polled per polygon, every
  65,536 sample tests and per resolved and bled row, because a band doesn't bound work.
- **Bleed.** Each clear texel takes the colour of its first covered neighbour (left, right, up,
  down), keeping alpha 0, so a scaled image doesn't fringe under straight-alpha filtering.

Nothing allocates once the caller holds the scratch, band and target. Targets are 1 to 4,096
texels per axis; anything else, or a band narrower than the target, is `RasterError::Size`.

### 3D camera and frames

`three::camera` owns validated numeric camera and light state. The camera defaults to yaw 30°,
pitch 20°, vertical fov 40°, distance three bounding radii and the centre of the **world-space 3D
bounds**, not the layout rectangle. Authored distance is retained, including inside geometry.
Orbit applies −0.4° per horizontal logical pixel and +0.4° per vertical pixel, clamps pitch to
±85° and distance to 1.2–6 radii. These feel values are provisional. Camera inputs must be finite,
distance positive and fov 10–120°. Eye and angle-derived basis stay in f64, so a tiny camera
distance at a translated target never relies on subtracting a rounded f32 eye.

`three::frame::frame` takes borrowed indexed `Solid`s, each with a prepared mesh's unscaled local
f64 vertices, its triangles, its `FaceRange`s (plane anchors and a checked `triangles[start..start +
len]` run), a theme-resolved colour/opacity and a composed sampled `Transform`. Each vertex and
anchor is transformed once by the pose, narrowed to world f32 with the same `point64` that
`mesh::narrowed` certified at rest, then widened for camera-space work; it is never narrowed in
local space or posed twice, so at rest the frame sees exactly the checked points.
`ViewGeometry::solids_at` fills a caller-owned `[Solid; 160]` from a `ViewFrame`'s poses with no
allocation. Preparation must
preserve original vertex indices and one stable three-vertex plane anchor per source face across
its tessellations; triangle soup alone cannot satisfy those contracts. A face's triangles tessellate
one source plane before f32 vertex rounding. The caller composes attachments before the call;
the frame transforms vertices at the sampled pose rather than rebuilding geometry. This input is
the seam for later preparation, not a live shell host or a new admission path.

```mermaid
flowchart LR
  P["indexed source faces + composed pose"] --> C["f64 camera transform<br/>face plane + backface cull"]
  C --> N["near, left, right, top, bottom clips"]
  N --> S["project + snap once to 1/256 texel"]
  S --> R["flat shade + Fragment → FrameScratch"]
```

The near distance is `max(0.05·distance, 1e-4·radius, 8·ulp(largest world coordinate)·focal_px)`.
Focal length uses the exact internal raster height; the floor itself is a world-space distance. It
keeps one f32 world-coordinate ulp below 1/8 texel at the nearest drawn depth. It also prevents
approaching translated content arbitrarily closely: at coordinate 20,000 and height 1,440 with
40° fov, it is about 30.9 world units. Nothing closer is drawn or writes an id.

Clipping uses camera-space halfspaces, including the homogeneous equivalents of the four
projected guard edges. That is perspective-equivalent to projecting then clipping, but keeps
all intersections in f64 camera coordinates. Planes always apply near, left, right, top, bottom.
An edge's endpoint order is the original solid vertex index, then lexicographic coordinates for
equal indices; generated endpoints inherit the lower index. Intersections clamp the f64 parameter
to [0,1], and on-plane endpoints are included once without an extra intersection. Consecutive and
closing exact duplicates are removed before projection; raster push removes snapped duplicates
and collinearity. Eight inline vertices suffice: three plus at most one per plane. No clip or
output write grows a buffer.

The reciprocal-depth plane is derived **once per source face**, in f64, then narrowed once and
shared by every triangle. This makes a source face's depth independent of its triangulation,
including across the raster's 8-ulp key boundaries. It is not a general tolerance between
unrelated nearly coplanar faces. Flat shading uses
`ambient + (1 − ambient)·max(0, normal·−light_dir)`, default direction (−1,−2,−1), ambient 0.35.
The translucent key is the clipped polygon vertices' mean camera z, not a per-solid key.

The frame refuses more than 160 solids or 24,000 triangles, invalid indices, non-finite geometry,
invalid opacity or sizes outside 1–4,096 per axis. Numeric failures include unrepresentable depth
planes; raster push checks positive finite depth at the snapped vertices. Cancellation polls at
each face and every 1,024 vertex/index/triangle visits. Any error clears the whole output; the
host must retain its previous displayed frame. Frame construction allocates nothing with reserved
`FrameScratch`. Shell integration and publication remain staged.

### 3D picking

`three::pick::DisplayedFrame` owns the completed raster's ids and `FrameState`: geometry revision,
camera, composed sampled pose per solid, frozen `Mapping` and solid-index-to-`Handle` map. Parts
carry existing host handles, not user labels; handles retain their original commit identities.
Construction checks the exact width × height id length, at most 160 matching poses/parts and
every one-based solid id. That scan visits every id, so the raster worker builds the frame, not
the UI thread. Background is 0. There are no mutable accessors; retirement consumes
the frame with `into_parts` to return the id allocation for reuse.

`Mapping` snapshots the logical destination origin/extent, effective DPI (physical pixels per
logical pixel) and exact integer raster dimensions, each 1–4,096. Rectangle ends must be finite
and greater than their origins; extents and DPI must be finite and positive. `pick(&frame, at)`
takes a pointer in that same logical coordinate space. It rejects non-finite pointers and points
outside the half-open rectangle, then uses `(at - origin) / extent × texels` **per axis**.
DPI is not applied twice. Integer rounding can make the two ratios different, including in
scaled and half-resolution motion frames. A labelled id returns `Part(handle)`, an unlabelled id
returns `Blocked` and background returns `Miss`. A pick performs no allocation or ray traversal.

Ids already encode raster coverage and opacity: an opaque unlabelled solid blocks, material
below authored opacity 0.5 passes, and 0.5 blocks. Near-clipped geometry has no id. Rest chooses
the most frequent of four sample ids, background included, with ties won by the lowest first
sample index. Translucent ids follow the last qualifying polygon in the approximate painted
centroid order, **not necessarily the nearest geometric surface** (OSC-242). A pick within one
**internal texel** of an edge, mapped separately through both frozen axis ratios and including
bilinear filtering, can differ from an exact ray. This is not a one-display-pixel tolerance.
The scaled pointer/oracle fixtures reuse the frame's independent f64 ray oracle and omit only
that edge neighbourhood and the declared 1e-6 relative depth ambiguity.

The host must publish the same image and `DisplayedFrame` together at accepted paint, not on
worker completion. Until then picks read the old pair, even if the desired camera, pose, DPI,
rectangle or geometry revision changed. A skipped, failed, stale or superseded paint cannot
advance picking. Unique ownership keeps the displayed ids unavailable for worker writes; the
other buffer can belong to the running job or ready candidate, never both. Host job admission,
image lifetime and the actual paint transaction belong to PR 6/10, not this scene primitive.

JSON decoding enables exact float round trips: a stored and reloaded typed step must retain
the original f64 chart values, rather than changing a final bit during recovery.

All relative timing fields, including delays, entrances, edge flow, after-step
offsets and animation key times, are milliseconds in 0–60,000. `Ms` validates on
both routes and `checked_add` returns none if a sum exceeds that cap. `at_word` is a
proportional offset within a narration segment. Without timed narration it adds no
delay. Optional style values are left to preparation;
for example, an omitted diagram direction can use the inline surface's downwards
default instead of imposing the overlay's direction at parse time.

## Strict decoding and errors

`parse_record` consumes exactly one JSON record of at most 32 KiB. Unknown fields,
unknown operations, duplicate fields, invalid ids, unsupported versions, non-finite
numbers and excess text/list lengths fail. Text counts Unicode scalar values, not
UTF-8 bytes; overlong content is never truncated. Bounded lists reject the excess
element before decoding or storing it.

Path data (`d`) and Mermaid source (`src`) use `Source`, not display `Text`.
Each is capped at 8 KiB of UTF-8 bytes (`MAX_SOURCE_BYTES`); the path figure comes
from S1, while the Mermaid figure is a starting cap. Admission's shared SVG preflight
enforces the 512-command path limit. Source Debug exposes byte length only.

The mixed-syntax types (`Start`, `Anchor`, `Color`, cells, chart points and key
values) use JSON visitors only when `is_human_readable()` is true. Their binary
branches use declaration-order enum tags and the same validated payload types and
constructors. RGB payloads are restricted to 24 bits in both formats. There are no
untagged enums, flattened fields or omitted binary struct fields.

Postcard enum declaration order is **append only**: never reorder variants or
insert a new variant before an existing one. Golden-byte tests pin every enum's
tags, including the private mixed-syntax representations, because steps will be
persisted and replayed. Version is the literal integer 1, not an enum index.

Decode paths come from `serde_path_to_error`, filtered through known schema field
names and array indices. Unknown model keys never become diagnostic path text.
Only fixed custom-error tokens and serde diagnostic prefixes are inspected to
choose an `ErrorCode`; the parser's original message is discarded. `StepError`
uses `MissingField` for absent required fields and appends only an allowlisted
field name to its path. `UnknownOp` denotes only an unknown record/op tag;
unknown vocabulary values and invalid numeric values are `OutOfRange`.
`StepError`'s `Display` and `Debug` contain only the path and code. `tool_text` may include a
known step id and a repair hint, but never the rejected field value. Dimension admission
attaches a positive or nonnegative range using the shared coordinate cap. A nonpositive path
scale instead names the cap on the composed transform, since parent and animation scales affect
what is allowed. Decoder and other geometry errors do not guess a range. A refused
continuation explains how to keep the current canvas.
`Text`, `Source` and `WireId` expose lengths only; `Finite`, `Number`, `Rgb`, `Ms`, `Cell` and
`Point` redact values, while `Step`, `Frame` and `FrameItem` summarize counts, hiding
timings, repeat counts and word offsets along with drawing values. Do not trace records,
serialize drawing content into logs, or trace a model-facing tool reply.

## Admission and identity

`SceneState::begin` validates positive optional canvas dimensions. `CallState`
guards one call's begin/step/end order; a new call gets a fresh guard and must repeat the
stored header's `v`, `scene` and `surface` (`Begin::continues`). It may leave out `size`,
which keeps the stored canvas, but a size it gives must match. Its `others` is ignored,
since only a new scene applies it. Its `title` and `alt` may be restated differently: they
describe the drawing, and the stored header keeps its first text, so the description can go
stale after an edit (`shortcut:`).
Racing calls that begin one new name use the same comparison. Ending a call does not end
its scene.

`begin.others` is the closed vocabulary `clear` (default) or `keep`. Old stored headers
decode to `clear`, and serialization always includes it. Only a new scene applies this
policy: a continuation of a stored header never clears another scene.

`ReplacementAdmission` owns a newcomer, its checked candidate and at most four deduplicated
victims with their original identities, revisions, mutations and charges. All early and
final caps use current global usage minus victims plus the candidate, without changing the
victims. The existing single pending-write seal prevents other budget mutations. After the
durable reply, consuming settlement validates every original stamp before mutation, marks
victims terminal and installs one combined global-budget transition. A suppressed newcomer
never acquires a charge. Later clear/sweep calls cannot release a victim twice. The projected
logical charge does not eliminate transient physical ownership of the old set and candidate.

`admit` resolves references against earlier surviving objects plus every object
declared in the same step, independent of put order. `start.after` must name an
earlier kept step, never one dropped by a cut. Admission rejects cycles, missing
or wrongly typed parents/endpoints, properties the target does not own, invalid
track values/times, and removals that orphan a surviving dependant. Only `draw`
has kind-specific track ownership checks so far; a `set` or `anim` targeting an object
removed by that same step fails as `RemovedInStep`. The motion layer defines the
remaining property rules. Admission expands bounded Mermaid sources before checking
the executable candidate; callers still submit and persist the original typed step.

Ids, including dropped or removed ids, stay reserved for the scene's lifetime.
An identical typed step id is a no-op even after its step was dropped; a conflicting
payload is an error. The 64-step cap counts all lifetime commits, not just kept
steps. Rejecting admission consumes neither ids, revisions nor global generations.

`Admission::New` owns a checked candidate. The caller persists it before calling
`commit` and serializes all scene/global mutations across that boundary. Commit
checks scene identity, global-context identity, scene revision, its own mutation
stamp and global generation in O(1); `StaleAdmission` is its only error and changes
nothing. Admission computes charges without mutating either state; commit installs
them. A scene bound to one budget rejects mutations through a different instance.

A handle encodes `(original_revision << 10) | expanded_put_slot`: revisions are
one-based, slots are zero-based, and animation slots are not compacted away.
Neither Stop nor append renumbers old handles. The returned commit index is
zero-based over lifetime commits. Handle decoding rejects zero/unused revisions
and slots beyond the 856-operation bound.

### Paint order and `set.behind`

Objects paint in handle order, so a new object lands on top. `{"target":"sun","behind":"c1"}`
in a step's `set` links the target to `c1`, whether the target is new in that step or already
drawn; a later link for the same target replaces the earlier one. Each prepared object keeps its
latest link as an anchor handle (`Placed.behind`).

Paint order follows the live links, not the order they were written. An object with a live link
paints immediately below its anchor. Everything behind `c1`, directly or through a chain (moon
behind sun behind `c1`), paints as one group just before `c1`, and `c1`'s direct dependants keep
handle order among themselves, so the newer one paints higher. Objects with no live link paint in
handle order. The same links give the same picture whatever order they were set in, within one
step or across steps.

- **Refusals**, all at `set[i].behind`:
  - the target is a container (diagram, table or chart, whose children would stay on top) or a 3D
    object: `KindChanged`;
  - the anchor is unknown (`UnknownRef`), removed by the same step (`RemovedInStep`) or 3D
    (`Unsupported`);
  - the target and the anchor have different parents: both must be top-level, or siblings in one
    container (`KindChanged`);
  - the link would close a cycle, directly, through a chain, through a removed anchor or within one
    step's `set` list (`ReferenceCycle`, at the link that closes it), so an earlier link can't be
    reversed;
  - the link would make a chain longer than `MAX_OBJECT_DEPTH` (16) links (`TooDeep`).

  Admission rebuilds each target's latest anchor from the kept steps only when a step names
  `behind`, so no admission state is stored. A removed object keeps its link in that map while
  something live is behind it, the same rule the layout holds it by, so the cycle walk passes
  through it the way its dependants do and it counts towards their chain's length. A removed
  object with nothing live behind it is left out and counts for nothing, from the step after
  the one that removes it: within that step it still counts, so removing a 16-deep stack and
  linking its base in one step is refused `TooDeep` where two steps are admitted. That only
  refuses more, and replay refuses the same step.
- **A removed or cut anchor.** It keeps its place in the walk without painting, so nothing that
  survives changes order: its dependants paint where they did, and if the anchor was behind
  something, they stay behind that too. `LayoutState` holds every removed or cut anchor that a
  live link still reaches, directly or through another held anchor, with its own last link, and
  lets it go once nothing reaches it; `prepare` and `LayoutState::cut` rebuild that set the same
  way, and admission's map keeps the same removed objects' links. Replay and recovery
  prepare the same steps and cuts in the same order, so the live view, replay and `recover` agree.
  A cut that drops the step that named `behind` drops its links with it, because a dropped step
  never reaches the layout or admission's map.
- **Stored records.** `behind` is an appended optional field of `Change`. Stored steps are JSON,
  where an absent field decodes as none, so every step stored before it still decodes
  (`a_stored_step_written_before_behind_existed_still_decodes`). Postcard only crosses the
  brain–shell pipe between one build's two processes and is never stored. The other way round
  doesn't hold: this build writes `"behind":null` into every `set` entry and `Change` denies
  unknown fields, so an older build can't decode a stored step with a non-empty `set` written by
  this one, and its recovery leaves that scene out and clears it.
- **Cost.** Nothing is added per frame: sampling and paint read the order `SceneView` builds when
  it activates a step or installs a rest view. With no link in the scene that order is the
  in-place handle sort, with no added allocation or lookup. With links it is built once, with four
  allocations bounded by the node count plus the held anchors (the places by handle, the sorted
  links, the walk stack and the order). Each held anchor is one entry in the layout's held map,
  counted in its index bytes; the map stays empty, and costs nothing, in a scene with no links.
  Each prepare and each cut rebuilds the map, so with links cut and recovery allocate it once
  each; every held anchor lies on a live chain of at most 16 links, so it holds at most 16 per
  live object with a link.
  Admission's walk up from an anchor stops at 16 links. It reads the depth below a target from
  counts of the objects at each distance below every linked object, built once per step that
  names `behind` and updated along at most 16 anchors for each link, so a step that re-points a
  target with many objects behind it costs no walk over them.

`behind` can't bring an object forward: moving an existing object in front of a newer one, or
undoing a link, needs a remove and a new put (`shortcut:`, until someone asks for "in front").

### Bounded Mermaid flowcharts

`{"mermaid":{"in":"d","src":"flowchart LR\nA[Start] --> B[Done]"}}`
adds a self-contained flowchart inside diagram `d`. The target may be declared later
in the same step, but it must be a diagram, not another container. The parser consumes
the complete source, including its suffix; it never commits a valid prefix.

The D1 subset accepts `flowchart` and `graph`, TB/TD/BT/LR/RL directions, box,
round, pill, diamond, circle and cylinder nodes, chains and spaced `&` fan-out,
normal/open/dotted/thick labelled links with no, end or both arrowheads, nested
subgraphs and whole-line `%%` comments. Subgraphs may set their own direction;
otherwise it inherits from the nearest diagram. Source order determines node
first-mention order and edge fan-out order.

The first closing subgraph that references a node owns it, including edge-only
references. A later declaration does not move it. Repeated declarations in the same
scope update its label and shape; explicitly shaped or labelled declarations in
different scopes are refused. Bare membership mentions are references, not
redefinitions. A quoted multiword header creates a fresh anonymous group; a quoted
one-word header keeps its valid source id. Reopening a named group is unsupported.

Symbolic directions and BR, minimum-length links, edge ids, group endpoints,
other shapes or heads, configuration, styling, interactions, HTML, entity codes,
Mermaid Markdown strings and non-WireId identifiers return `Unsupported` rather
than disappearing. Unknown header words, including misspellings, and refused
statement-leading id bytes also return `Unsupported`; D1 does not distinguish
an unknown diagram kind from a typo. Malformed or truncated D1 syntax returns `Malformed`, including
an `import` after an otherwise valid graph. Text and source limits remain enforced;
labels such as `click style direction end` and `1<2` are ordinary text. `<br>` stays
unsupported rather than becoming a line break.

Each source expands in place into a boxless root, parent-first groups, first-mentioned
nodes and source-ordered edges. A bounded deterministic allocator skips every id
reserved by the scene or declared or referenced anywhere in the step, including
source group ids, parents, anchors, edge endpoints and animation, set and remove
targets. A generated object cannot satisfy an otherwise dangling reference.
All expanded objects and operations count once against the ordinary scene and step
caps before handles are constructed. The 48-node and 96-edge caps apply to each
diagram after membership and edge ownership are resolved, not to the whole source.

A header-only chart is accepted and costs its one empty boxless root; it draws nothing.
An explicitly blank node label, quoted or unquoted, stays empty rather than falling
back to its id. The node still occupies its normal shape and counts against the budget.

Nodes without `in` belong to the scene root, which lays them out as one diagram.
Edges without `in` take their endpoints' nearest common diagram, or the scene root
when there is no common diagram. Admission resolves this after Mermaid expansion,
using existing objects and every new endpoint regardless of put order; explicit
parents must still match. Both compiled operations and object metadata use the
resolved parent. New root node or edge growth checks the entire root group against
the same 48-node and 96-edge caps as an explicit diagram, including continued scenes
and pending versions. Stop can detach already admitted survivors from several
containers into a larger root group; these remain chargeable, replayable and editable
without new root growth. Further root growth still checks the whole group against
both diagram caps. Detached rows and series do not acquire a new root container cap.
Rows, series and Mermaid
still require their table, chart and diagram parents respectively. Root fitting and
placement do not change.

The original `Step` remains authoritative for duplicate identity, `SceneState::step`,
`PreparedStep::step` and recovery. A private executable step and slot-origin map drive
admission, preparation and motion. Syntax errors name the original
`put[i].mermaid.src`; generated-slot errors map there too, while root-target errors
name `.mermaid.in` and shifted plain-operation errors retain their original indices.
Whole-scene budget failures can still name the root. Replaying original records
recompiles the same handles, derived parents and private drawing facts without a wire-format change.

Private group titles, reversed direction and link paint travel beside the executable
step, not in new wire fields. A title is text on its group's own handle, so it is
not another child or object and survives ordinary updates and retained-handle cuts.
Its measured width is capped at 180 logical pixels. For content bounds C and title
size L, the title band has width `max(C.width, L.width)` and reserves
`L.height + 16` pixels above C. A rounded, unfilled frame encloses the band and
contents with 8 pixels of padding, using the theme's line color at 1 pixel width.
The title is centred inside its top inset. The final bounds pass resizes both the
frame and title placement when members change. Untitled structural diagrams stay
frameless, so anonymous layout wrappers do not introduce unexplained boundaries.

This parser is a reduced port of Pele's flowchart lexer/parser, with its MIT notice
and pinned revision in `THIRD-PARTY-NOTICES.md`. Unsupported families are deliberate
differences, not claims of full Mermaid or upstream-suite compatibility.

The `measure_whole_scene_removal_admit` benchmark measures the complete
admission call for 600 existing text objects and 600 removals, including the
metadata-map clone and semantic checks. It uses five warm-ups and 128 samples;
fixture construction and candidate destruction are outside the timed interval.
Run it as a [standalone timing workload](#standalone-timing-workloads).
This is an admission measurement, not a frame or end-to-end latency.

## Stop and recovery

`StopCut.activated` is the revision activated **through**, not a count of kept
steps. Zero returns `Cleared` without resetting revision only before anything was
shown; afterward it is rejected, and a user clear uses `clear`. Stop first undoes all
unactivated steps' removals, then drops their objects and retains exactly the
revealed handles in the activated prefix. A retained object whose dependency was
discarded becomes detached. This can leave a node, row or series without its parent,
or an edge without an endpoint. Its live placed geometry stays frozen; A5 must
prepare incrementally through the log so recovery obtains that pre-cut placement.
Dropped steps keep their ids and original revisions; their future sets/removals
are no longer replayed as active work.

The recovery log contains **every original committed step**, interleaved in commit
order with **every effective StopCut**. A Stop keeping everything adds no entry.
There is at most one effective cut per newly committed revision, so there are at
most 64 steps and 64 cuts. This is not a normalized checkpoint or a final cut
applied to a filtered step list: after Stop drops an unfinished dependant, an
append may legally remove its old target. Replaying the dependant without its
intervening cut would wrongly reject that removal.

`SceneState::replay` uses the same admission, commit and Stop transitions and
requires each original revision in order, including dropped steps. Recovery's
kept prefix is considered activated; its removals are retired. The selected global
budget strategy is **validate the combined final replayed result once**, rather
than replay independent scenes against unrelated historical peaks. The budget
layer implements this through `SceneState::replay_all`, returning the restored
scenes and their shared budget atomically. The shell's layout-aware counterpart,
`layout::recover_all`, returns an outcome per scene instead (see Preparation).
Standalone `replay` returns an unbound scene; its next mutation must install its
entire remaining charge. During replay,
each commit releases removal/replacement charges without advancing the activated
bound, so a later `Stop(1)` still works after replaying steps 1 and 2. Undo metadata
stays available until actual activation or a cut.

At runtime the shell retires removals at activation; the brain calls `retire`
only on StepShown or retires the kept prefix on Stop. The presenter sends StepReady when a
prepared step enters its ready queue. Repeated retirement is a
no-op. Preparation failure stops the scene with the same cut: it keeps activated
objects, drops the failed step and every queued successor, and restores their
removals. A first-step failure cuts at zero and clears. The host accepts no further
steps for that scene in the current call, persists the cut, and activates no later
queued segment. A later call can continue the kept scene after that cut. This needs
no separate failed-step event and leaves the 64-step/64-cut bound unchanged.

An already-cut scene is left alone on a later Esc; a user clear goes through
`clear`, not a second effective cut. `clear` is terminal and idempotent; its
separate host clear event removes the scene from the visible recovery set.
Prepared display residency is not an admission input.

The presenter conductor binds only a step whose picture waits for speech.
It chooses one Speech-start head at a time in stable scene order, after the authored
time and replacement guard allow it. Of a run's promised steps, only the lowest announced one
that hasn't settled resolves, so a later step that becomes eligible first can't take the
binding. An ended step stays readable until the presenter releases its binding. Now and After
never create a presenter binding; they use their authored visual timing whether they have
narration or not. The conductor doesn't scan past an uninstalled authored head to reach a later
Speech step.
Presence attaches the authenticated pair's bridge after resetting its presenter on Connect.
The bridge supplies the pair clock and assignment lookup; unresolved isn't the same as
unassigned. Only a queued pair prepared as `Conducted` owns the bridge, and the Windows connected
launcher prepares its queued pair that way.

The presenter schedules the keyed onset once, acknowledges only an accepted paint of the
installed epoch and fences locally on Stop, cut, replacement or session loss. An older stamped
owner loss can't override a newer route; keyed unstamped loss still can. Retirement cancels
the old onset. Silent timing alone does not end a binding. A keyed end or owner loss releases it;
an unshown step keeps its authored start permission without another worker message. There is
no presenter timeout. A coalesced event from the current pair and run brings already-ready
scenes out of rest on new audio evidence, reusing the same scene update and its one-shot
watchdog. An interrupted scene pass waits for the contended owners off the UI thread before
rechecking the current pair. After paint, this layer uses the authored clock, not speech motion.
An authored successor can replace an unpainted Speech picture on time. That visual
replacement doesn't end the installed Speech binding or credit the successor's paint to it.

## Caps

The brain reads `[tuning.drawing]` at startup. It can lower the per-run limits of
16 draw calls and eight rejected records. The first call past the call limit reports
exhaustion; later calls are stale. The record that spends the rejection budget still
reports its own error; the budget blocks further records even in already-open calls. The single
repair round, per-call record cap, and compile-time queue capacity are unchanged.

A finished call awaiting the shell gets a ready-wait tick every second by default.
A tick with no new answer releases the result; tuning can shorten the interval.
Owed clears, kept selections, and cuts share one retry schedule. The first delay
and the cap are tunable; by default the delay starts at 500 ms and doubles to
30 s. Successful clears and kept selections reset it to the first delay.

Admission enforces the logical caps below, independently of prepared residency.
`SceneState::usage` and `GlobalBudget::usage` report the installed charges. A pending
removal still counts until the shell activates it or the brain receives StepShown.
Pending replacements reserve each object's maximum expanded cost and the union of
its property owners, rather than charging the same identity twice. Retirement,
Stop and terminal `clear` return charges exactly once.

Table rows charge padded cells. Charts charge every data point and reject invalid log
domains and non-finite stacked sums. Only explicit tracks consume track/key budgets;
entrances, edge flow and generated glides are bounded structurally by the live objects,
at most two generated effects per object. Chart data changes instantly at activation.
Repeated finite animations, including delay, must fit 60 seconds; infinite repeat must
fit its first play and remains bounded by the scene deadline. Zero-period repetition,
zero-period flow and duplicate same-step (target, property) tracks fail with `OutOfRange`.

The private SVG walker accepts M/L/H/V/Q/T/C/S/Z, absolute or relative, including implicit
repetitions. `S` and `T` become ordinary cubic and quadratic segments: their first control
point reflects the previous segment's last control point through the pen when that segment was
a cubic (for `S`) or a quadratic (for `T`), and is the pen otherwise. A reflected point outside
±20,000 is `OutOfRange`. Arcs (`A`) remain `Unsupported`. It validates coordinates and counts commands before vertices exist.
Quadratic and cubic second differences determine power-of-two subdivision counts at
0.25 logical-pixel tolerance after conservative composed scale bounds. SVG admission and
preparation reserve up to a further 2× presentation scale for overlays, capped at composed scale 64;
the extra subdivisions count against segment, dash and prepared paint-work budgets.
Preparation uses the same walker and subdivision function when producing vertices. Procedural curves,
rounded rectangles, ellipses, cylinder caps, pie arcs and chart axes have shared
segment reservations in `path.rs`; generated output must stay within them.

Dashed strokes whose geometry the record fixes charge `dash_pieces` at admission:
floor(length / 10) + 2 per segment + 1, with 6-unit dashes and 4-unit gaps in prim units
(`display::DASH`), so the count never depends on pose or display. The length bound is a
path's control polygon times its `scale`, a line's from, vias or bend control and to, a rect's
or ellipse's box perimeter 2(w + h), and a polygon's own closed point sequence, never its box.
The extra piece covers f32 rounding of prepared points and applies only when there is an edge,
so an op without one, such as a path of only moves or a shape of `width` 0, charges 0. A line with
a `ref` end and a diagram edge charge 0, because their geometry needs fonts; preparation counts
them exactly (Paint work below). Past the global cap, admission fails with `OverBudget(DashPieces)`.

Transform checks compose conservative scale, translation and rotation envelopes down
the parent graph, including spring overshoot, and reject overflow or scale underflow.
Composed scales must be normal positive floats and at most 64, even when layout has
not measured the object's dimensions yet. Preparation must still check measured bounds.
These envelopes can reject near-cap combinations whose extrema never coincide.
Detaching an object preserves its inherited bounds so later admissions cannot forget
its path cost or transform basis. This is budget metadata, not placed geometry: layout
still prepares stepwise through the ordered log and validates measured output.
Prepared residency remains the preparation layer's separate limit.

| Resource | Per object/scene | Global across visible scenes |
|---|---|---|
| Encoded input | 32 KiB/record, 512 KiB/call, JSON depth 16 | — |
| Text and ids | 400 Unicode scalars/text, 40 ASCII characters/id | — |
| Path/Mermaid source | 8 KiB UTF-8/source | — |
| Steps | 64 | — |
| Step lists | 856 puts, 600 changes, 600 removals | — |
| Live objects, including pending removals | 600 | 1,500 |
| Diagram | 48 nodes, 96 edges | — |
| Table | 8 columns × 40 rows | 4,000 cells |
| Chart | 8 series × 500 points, 40 categories | 20,000 marks |
| Path | 512 points, 4,096 flattened segments | 20,000 segments |
| Dash pieces | Explicit geometry preflighted; generated geometry counted at preparation | 512 |
| Fill vertices | Points, or the vertices and half the triangles lyon's fill emits when more; at most 21,845 per build | 2,048 |
| Bordered-rect outline points | Rounded fallback at the object's charged scale | 768 |
| Motion | 256 tracks, 32 keys/track, 60 s/track and after last activation | — |
| Object graph | Depth 16 | — |
| Coordinates | Finite, absolute value ≤20,000 after composition | — |
| Prepared residency | Charged at preparation, independent of admission | 64 MiB |
| Decoded images | Reserved for capture/image support | 64 MiB |
| Visible scenes | — | 4 |
| 3D | 1 view, 160 solids, 24,000 triangles; 6,000 in a moving view | 24,000 triangles |

`limits.rs` also reserves architecture §4.4's slice-5 constants: 160 solids,
24,000 triangles per scene/globally and 48 curved segments. Views are drawn by
the depth-buffered raster (3D raster above), so there are no ordering budgets. 3D admission
charges them (see 3D admission).

## Preparation

`geom` provides logical-pixel points and rectangles, including finite, capped-corner
checks. The structs themselves are plain geometry, not a validated input boundary.
`theme` resolves typed palette tokens and RGB colors using the owned rendering spike's
palette. Host foreground/accent overrides do not change fixed named colors.

`display` defines immutable prepared primitives and handle-tagged items. Polygon and
polyline vertices use shared slices; painters can share prepared primitives instead
of cloning text or path storage. Debug output summarizes counts, not drawing content
or vertex arrays. `motion` supplies sampled frames. `SceneView::shared_sources` lends a
painter each object's shared primitive list with the scale its rects were charged at, for
paint state that outlives a borrow ([render.md](render.md)). `TextMeasure` supplies the same shaping sizes
used by the host painter. It is fallible and must return deterministic finite,
nonnegative dimensions for the same text/style/wrapping inputs. Preparation calls it
in deterministic order and rejects failed or invalid measurements atomically. No
painter is implemented here.

### Paint work

Preparation counts each new or replaced item's `display::PaintWork` once, when its primitives
or its charged scale change, and `LayoutState::paint_work` sums them in O(objects) for the
shell's guard. None of the counts depends on display, pose or reveal, and sums saturate.

- Dashed lines count `dash_pieces`: an edge of length l meets at most floor(l / 10) + 2 dashes
  at any flow phase or reveal.
- Fills count `fill_units`: what lyon's nonzero fill emits for the fill's prim-space points,
  counted by running it, at least the points. A unit holds a point, an emitted vertex and two
  triangles, so the count is the most of the points, the vertices and half the triangles
  rounded up. Counting crossings can't bound it: lyon splits crossing edges at f32 points, and
  the pieces can cross again, so a polygon of 7 points and one crossing emits 9 vertices.
  `tessellate_fill` is the one fill: the renderer's mesh fills through it too, on the same
  points, so a fill never builds more than it was charged. The sweep stops one vertex past
  the room left, and non-finite points or a polygon lyon refuses force an over-budget count.
  The painter tessellates in prim coordinates before transforming the completed triangles, so
  f32 world-coordinate rounding cannot introduce uncounted tessellation work; any build error
  fails loudly rather than dropping a primitive.
- Every `Prim::Rect` is charged as the painter's path fallback, which rotation and partial
  reveals trigger: `corner_segments(radius · c)` pieces per corner and 4(n + 1) + 1 points.
  The radius is the declared one, not the half-side clamp the painter draws with, so a rect
  that wider text squeezes never costs less; the painter's own count can only be lower.
  c is its object's charged scale: the composed-scale envelope of the object and its
  ancestors, with a diagram's shrink-to-fit taken as 1, times the surface limit (2 on an overlay, 1 inline, 4 on the screen), times 1 + 2⁻¹⁶, then capped
  at 64. The 2⁻¹⁶ is a conservative allowance for f32 drift between that envelope and a
  frame's composed matrix along an admitted chain, not a proof. Preparation recomputes c for
  every retained object after the step's motion updates and keeps a count only when both its
  primitives and c are unchanged, so a later track on an ancestor recounts its descendants.
  Filled rects add the points to the fill counts, or what lyon emits for the outline the
  renderer fills (`rect_corners` and `rounded_outline`) when that is more; bordered rects
  add the points to the outline counts. Frame
  items carry c, and the painter's fallback refuses with `OverCharge` a pose that needs more
  pieces than c buys.

lyon_tessellation's debug tessellator prints every point it fills to stdout when
`LYON_FORCE_LOGGING` is set (`fill.rs:77-95`, `:563-566`), and `set_logging(false)` can't turn
that off. So the workspace builds lyon_tessellation without debug assertions in dev/test
and release/bench:
`[profile.dev.package.lyon_tessellation]` and `[profile.release.package.lyon_tessellation]` set
`debug-assertions = false`, test inherits dev and bench inherits release. The application keeps
its own debug assertions; lyon's internal `debug_assert!` checks go, as in release.
`lyon_logging_is_compiled_out` runs the static fill, the paint cache's staging of it and the rect
fallbacks in a debug child with the variable set, and accepts only libtest's own framing on
stdout and nothing on stderr.

D1 uses GPUI's native source-over blending per triangle, not isolated item opacity. A translucent
item draws darker where its own triangles overlap, including self-crossing strokes, some sharp
joins and merged chunks. Merging chunks gives one path and draw order; it does not isolate their
alpha. The visual fixture includes a translucent self-crossing stroke for design review. Isolated
opacity is a post-D1 follow-up (OSC-234), to revisit before D1 ships if that review marks the
overlaps as weak. There is no union pass or extra paint charge for isolation.

A fill over `FILL_VERTEX_LIMIT` (21,845, a third of the u16 index space) or a rect outline over
`OUTLINE_POINT_LIMIT` (5,460) can't be one tessellation build, so preparation fails with
`OverPaintWork`. `PaintWork::within_limits` also checks the global dash, fill-vertex and
outline budgets, which are measured on Rez. Solid strokes carry no paint charge because
construction bounds every generated line: a flattened path has at most 4,096 segments and
every other line at most 513 points including a closed outline's repeated first point, so
the longest run, closed, costs 4 × 4,098 + 4 = 16,396 of a build's 21,845 vertices.
The painter still refuses a longer run loudly.

The global limits are 512 dash pieces, 2,048 fill vertices and 768 outline points, shared
across all visible scenes and reserved ready/rest states. Fills get four times the dash budget
because they are the cheapest to paint: on Rez at 144 Hz, about 2,000 fill vertices cost a
paint p99 of 0.21 ms against 1.07 ms for as many outline points. A filled circle or ellipse
costs 48 fill vertices at any size or canvas, so 42 fit. A diagram is shrunk to fit its canvas
by a factor between 0.8 and 1, which follows its measured text, so preparation divides each
fit out and charges a diagram's contents as if unshrunk. A node a cut takes out of its diagram
keeps that fit in its own transform, and `LayoutState` keeps the fit beside it, so the node
stays charged unshrunk in every later step and after recovery. The fit then no longer changes
the charge, but pill and circle radii, label chip sizes and dash lengths still follow measured
text; the brain's count below bounds the first two. On an
overlay a plain box costs 21 fill vertices and 21 outline points, and a labelled arrow adds 24
fill vertices for its head and label chip. So the outline budget bounds diagrams: 36 boxes fit
at 756 outline points and 37 are refused at 777. The draw prompt and the refusal say about 40
circles or about 30 boxes, leaving room for the rest of the screen. Labels remain subject to
the existing text and object limits. A
drawing beyond the limits fails explicitly through the scene's `PaintWork` failure or recovery
clear, without simplifying its geometry. Before counting a fill, preparation refuses any one
generated fill with more than 2,048 points, which cannot fit even without a crossing. Given a paint cap
(`PrepareInput::with_paint_cap`, and the `paint_cap` of `recover` and `recover_all`; the
shell's worker and recovery pass `PaintWork::LIMITS`), it also keeps a running total of the
scene's own paint work and refuses with `OverPaintWork` once that passes the cap, which no
admission could accept. Each fill's sweep, a polygon's or a filled rect's, then emits at most
the fill budget left (or the single-build limit, if lower) before it stops, and a rect whose
fallback points alone pass that room isn't swept. That bounds the sweep's output, not the work
lyon does ordering a fill's points before its first vertex, which the 2,048-point preflight
bounds. It runs on a preparation worker under the 250 ms step deadline, never on the UI thread.
Without a cap the charge stays exact. `measure_fill_charge` times the count (see Measuring).

#### The brain's count

The brain lays out a step itself before writing it and counts its paint work at admission.
The shell samples its drawing font off the UI thread and sends a bounded profile
[when the pipes pair](ipc.md#the-handshake). What the sample measures is shell-core's
`presenter::text_profile`: the regular and bold weights at three sizes, each printable ASCII
character alone and four times over, a few wide characters per range, the floors and the padding
up by a tenth. It measures through a `Shaper`, the font resolved at a weight, its line height
and a shaped line's width and height. The GPUI shell's `presenter/text_profile.rs` is that
shaper on GPUI's text system, and keeps the 250 ms budget and the per-family cache. The
renderer's DirectWrite `Measure` is another, for the NativeShell shell
([render.md](render.md#the-text-measure)). The
estimate uses that pair's regular/bold advance and height bounds; an absent or invalid profile
uses the complete built-in `WideMeasure` table. The shell's paint guard stays. The estimate
bounds a shell layout that keeps three promises (the numbers below are the built-in fallback):

- No character is wider than the measure allows. Each printable ASCII character is charged the
  wider of its regular and bold Segoe UI advance plus a tenth, rounded up to a hundredth of an
  em, and at most 1 em unless the font's own advance is wider (bold `W` is 1.005 em, charged
  1.01). To regenerate that table, read the advances of U+0020 to U+007E from the `hmtx`
  tables of `segoeui.ttf` and `segoeuib.ttf`, divide by the units per em and apply the rule.
  CJK ideographs, kana, hangul and full-width forms are charged 1 em; private use, everything
  past the Basic Multilingual Plane and nine measured wider characters 2 em; the rest 1.5 em.
  Measured on Windows 11 in Segoe UI and its bold and the fallback fonts Rez carries, where
  emoji are 1.37 em and the widest BMP glyph 1.99 em.
- Lines are no taller than 1.5 em. Segoe UI's ascent and descent come to 1.33 em.
- Lines break wherever this rule may, and only once a line is full: a line may break before a
  word character that follows a space, or before any other character but a space, once it holds
  something besides spaces; a line that passes the width breaks at its last such place since the
  previous break, or else before the character that passed it; `\n` always breaks. Word
  characters are the letters and digits of Latin, Cyrillic, Vietnamese and Bengali text and the
  punctuation that joins or closes a word. This is the pinned GPUI's `compute_wrap_boundaries`,
  which shapes labels; its `LineWrapper::wrap_line` breaks differently and would not keep the
  bound. A shell has to break exactly where this rule may: one that breaks in fewer places, or in
  a few more (after a hyphen, say), or before a line is full, can show more lines.

With no narrower max width, a label wraps at `limits::MAX_LABEL_WIDTH`, the shell's label page
less a cell's margin, as the shell's does. A label the estimate makes taller than
`MAX_LABEL_HEIGHT` is one the shell may cut at its last whole line with an ellipsis, and the
call's result names its step. Preparation decides that (`PreparedStep::labels_cut`, asked for with
`PrepareInput::reporting_cuts`) from the labels a step draws anew, each measured at the width it's
drawn at. A label its item drew the same before belongs to the earlier step, so a callout a screen
step lays out again isn't charged to it, and a label measured but never drawn, such as a chart's
axis name with no room for the plot, counts for nothing. The estimate's lines are at least the
shell's, so it never misses one, but it may name a label the shell keeps whole.

Under those promises, greedy breaking ends each of the brain's lines no later than the shell's,
so every label's lines, width (the narrower of the widest line and the max width, as GPUI
reports it) and height are at least the shell's, and so is every node, chip and callout. Outline points
are then at least what the shell charges, and so are fills that lie where text doesn't move
them. A fill lyon counts can differ, though: an anchored path's points take its anchor in f32,
and a different anchor rounds them differently, which can change the vertices lyon emits either
way. So, as for dashes, a fill near the cap can pass the brain's estimate and be refused by the
shell, which charges its own prepared points, the ones the renderer fills. The scene crate's `wide_measure` tests check
that against seeded shell measures on generated labels and scenes, and the shell's
`the_brain_measure_bounds_the_shipped_font` checks it against the real font on a corpus of
Latin, Cyrillic, Arabic, CJK and emoji labels and on a run of each printable ASCII character.

The bound stops where the promises do. The fallback width table comes from one machine's
fonts; the negotiated table samples, rather than exhausts, Unicode. Cuneiform, which Segoe UI
Historic draws at up to 4.6 em, a break that one glyph hides (a ligature or an emoji sequence)
and a character the font draws as several glyphs (the split vowels of Tamil, Malayalam or
Bengali), which gives the shell a break inside it, can exceed it, and so can a theme font with
lines taller than 1.5 em. Dashes sit outside the bound too, because a
dashed edge's length follows the layout instead of growing with it: a long edge label that
widens a rightward flow's rank gap, a link that skips ranks, and a fan-out to wide nodes all
change it. The wide measure is the side that under-counts least on the measured fixtures, and
the fan-out one still comes out at 110 pieces against a shell's 112. In each case a scene near
a limit can pass the brain's count and still be refused by the shell while it prepares the
step; the call's result waits for that answer within the limits in [tools](tools.md), "`draw`",
and the picture stays at its last shown step. Paint work and geometry overflow detected from
valid negotiated metrics refuse before commit. Other uncounted preparation paths still carry
no charge and aren't counted against the other scenes.
While any scene is uncounted, the shell's guard is the final check for every scene, since the
brain doesn't know what that scene paints.

The shell pins the shaping font for preparation and paint through the connection; changed
fonts are picked up at a natural reconnect, not by disconnecting or changing an active drawing.
On a changed profile, the brain replays the settled visible scenes, installing matching
state, layout and global budget together when the replay succeeds. A stale result can't undo a
clear or cross into a different connection. If replay fails or runs past the startup deadline,
the brain serves the already-settled scenes without their outdated paint charges. An expired
replay cannot restore charges, and the connection still ends as unavailable if required scene
state did not settle by the deadline. Without a retained paint layout, a proposed continuation
under a negotiated profile must pass a fresh geometry check before it can be written; it does
not borrow the old profile or rely on shell-only validation.

The brain charges each scene what the shell may hold for it. It keeps the scene's last shown
layout and the layout of every committed step not shown yet, and charges their field-by-field
maximum, as the shell folds its resting layout with its ready steps; `StepShown` makes that
step's layout the shown one. The scenes' charges add up against the global caps. Admission
then works like this:

1. The step is admitted, and its preparation ticket is built without installing it
   (`SceneState::preview`, or `ReplacementAdmission::preview` for a new scene).
2. A `drawing-prepare` thread lays it out from the scene's latest layout. Meanwhile the reducer
   is sealed exactly as by a pending write, so nothing else changes a scene or the budget.
   Closing the run, a Stop, a clear or a thread deletion cancels it, and nothing is written.
3. If the scene's charge with the new layout, plus every other scene's, fits the caps, the
   step is written and the scene keeps the prepared layout. A new scene's replacement victims
   aren't counted, since they leave in the same write. If it doesn't fit, the call ends with
   `drawing.TooMuchToPaint` and nothing is written: a refused first step writes no `begin`,
   fires no replacement and keeps the earlier drawings.

A cut changes the charge only when its `SceneCutApplied` goes out, since the shell keeps its
stopped picture until then; the cut's own write seals the reducer meanwhile, so no other step
is charged against the released room early. The cut layout is laid out and its bytes counted
on the coordinator thread at that moment. Recovery lays the kept scenes out with the wide
measure on the coordinator before intake opens, and it can't be cancelled. If any of them
doesn't lay out, none is counted until it's cleared.

The kept layouts are capped at `MAX_RETAINED_BYTES` (16 MiB, a guess) across scenes. A step
that would pass it is written uncounted: its scene drops its layouts and stays uncounted, and
the shell's guard is then the final check for every scene and may refuse a step late. With no
shell showing steps, up to that cap stays kept until the scene is cut or ends.

D1's Rez admission target at the cap is p95 ≤1 ms and p99 ≤1.1 ms, with the sampled maximum
reported separately; clear, cut and eviction retain their ≤2 ms target, global clear included.
The diagnostic painter measurements alone do not establish full preparation or text-shaping
latency. The final locked native preparation fixture measures real admission, preparation
with host font shaping, and installation separately and together, with unique text and
content-free count/timing output. It excludes queue delay and compositor presentation.

The shell's `presence::paint_paths` builds bounded prim-space geometry, then transforms its
finished triangles. `presence::overlay` paints every sampled scene in stable scene/item order,
using native quads for upright complete rectangles and paths for rotated or revealed geometry.
Labels use the preparation font and stay upright at their transformed anchors (OSC-217).
Fills use the nonzero rule, as SVG and Canvas do, so a self-crossing polygon such as a
pentagram fills its centre; a border ring fills its two nested outlines even-odd, so the inner
one is its hole. Overlay drawings are fitted and centered in the free stage as described
above; the primary-display overlay window remains the final clip. Model-world coordinates
remain bounded to ±20,000 before presentation.
Geometry builds before any of its item's primitives paint; a geometry or label failure clears
the scene instead of silently skipping it. The overlay is transparent and click-through, covers
only the primary display from logical origin, and holds Esc only while shown. Its real drawing
window binds to the shared input adapter before showing: all pixels pass mouse input through,
and native placement is followed by restacking below panels, the dock and regional input,
above dormant selection. Every host a later show opens follows the same path; drawings never take focus.

Fills paint from a cache. When the presenter commits a view, `presence::paint_cache` stages its
`PaintScene`: each `Prim::Fill` of the view's objects is tessellated once in prim space by the
`fill()` the per-paint build used, and kept as triangle corners, or as the refusal lyon or
`FILL_VERTEX_LIMIT` gave. A paint only places those corners by the item's transform into one
exactly sized path, with the vertices and bounds the per-paint build gave; rects, lines and
labels still build per paint. The cache sits in the view's frame slot beside the frame and holds
the view's generation. It paints only a frame bound to that generation: any other pairing fails
as `Stale` through the terminal paint-failure path, and paint never restages. Its charge (the
boxed cache, its entries and its corners) is fixed when it's staged and counted in the scene's
residency; the boxed stage owns no bytes.

| Transition | Stages from | Checked by | Outgoing cache |
|---|---|---|---|
| Begin | the new view | the precheck, cache included | over the cap: deferred with the candidate |
| Recovery | each adopted view | the after-adoption walk | an evicted scene's goes with its slot |
| Kept cut | the replacement view | the post-replacement check | deferred with the old rest and view |
| Consumption | the candidate view | `outgoing` and `after` | deferred; refused: the candidate's |
| Release, disconnect | — | — | deferred with its slot |

Presenter samples outside paint into its four reserved frames. The paint callback borrows the
cache and frames immutably, records observations/failure flags through UI-thread cells, and
defers any failure back to Presenter
after releasing the borrow. Replacement invalidates old observations; removal/disconnect
retires frame ownership with its scene and hides an empty overlay. Resting views request no
animation frames. Live steps activate and acknowledge their first paint as "Serialized
activation and first-paint acknowledgement" describes.

The overlay lifecycle keeps native visibility separate from paint eligibility. A successful
hide repaints the frames empty and closes the GPUI window. No hidden host waits: the next show
opens a fresh one that never presented the old drawing. A refused hide keeps
an empty, click-through host without Esc, paint acknowledgement or retry demand. The next
show retires that uncertain host before opening another. A refused show is also uncertain,
never trusted as a hidden window, and the next show retires it the same way. Close/open
failures fail the visible update closed; an open that fails leaves no host, and the next show
opens its own.
If configuration or capture affinity fails after creation, the new hidden host is removed
before the error returns.
Each window has its own revocable painting gate: an old queued canvas cannot read another
host's frames. Hiding advances paint epochs and forgets paint/ack observations while keeping
sampled geometry. Notifications are repaint requests, not evidence that a blank frame was
presented; the composed-frame proof is a separate guarded native run.

The paint cache implements the approved B6 paint-cache boundary.
After warm-up it separates three lines: exactly zero application-internal allocations;
exactly one application handoff allocation per `paint_path`, of exactly 32 bytes per
vertex; and GPUI-internal allocations, which are reported rather than asserted. Draw,
flow, transforms and text-scale tests keep off-grid values without rounding, quantizing
or precomputing frames. GPUI consumes the handoff Vec, so the callback as a whole is not
allocation-free. Rect fallbacks reuse the locked lyon_tessellation 1.0.23 sweep and output buffers;
GPUI's PathBuilder would create both on every call.

The 64 MiB allowance remains application-owned bytes only. GPUI-owned allocations are
reported even when the application retains them: one shaped result per label within
scene limits, including every WrappedLine (one per hard line) and its full payload,
sized from public capacities in TestAppContext and on Rez. Exact-size glyph atlas
growth remains a GPUI gap, with no quantization or
vendor change: repeated text-scale and hide/re-show runs must report private/GPU memory
growth per second, whether it plateaus, and whether recreating the window releases it.

A kept cut that changes nothing, because its Stop adds no log entry and keeps the activated bound,
isn't a replacement when the view was `at_rest` at the Stop: the presenter keeps that scene's
rest, view and frame, so the next sample reports no change. The Stop latches the scene time of the
view's last sample (`stopped_ms`) when it sends the cut, and the acknowledgement uses that value,
never its own arrival. With no sample yet, or a moving, delayed or spinning view, the cut rebuilds
the rest and view (a new frame epoch) at the tracks' end values, and `carry_spin` keeps the yaw
the latched sample showed as a still angle when the cut view is the same view.

### The label page

The shell's renderer rasters every label of one picture into one label page,
`limits::LABEL_PAGE`, 2,048 by 320 pixels, at most `MAX_PAGE_LABELS` (4,096) labels.
`display::label_cell` gives a label's cell, its measured size rounded up with a pixel of margin on
every side, and `display::Shelf` packs cells in rows, left to right, starting a row below when a
cell doesn't fit its row. The renderer's sheet and preparation use these two, so they can't
disagree on how a page fills.

`LayoutState::fit_label_page` measures every label of the picture a layout shows and places its
cell in the renderer's order: objects by handle, then primitives in order. When the worker's
measure shapes for a renderer with a label page (`TextMeasure::label_page`, true only for
`render::Measure`, the stage's own shaper), the shell's worker calls it after each step's
preparation, with that measure, and refuses the step with `OverLabelPage` at the first label the
page can't take. In the stage's family it shapes labels as the stage does, so the answer is the
stage's own, and the refusal comes while preparing, before `StepReady`, not as a blank picture.
The fit is exact only with that measure, which is why the measure, not the presenter, carries
the flag. The GPUI shell paints each label on its own and has no page, so its measure says no
and it admits as before; it also doesn't cut a tall label as DirectWrite does, so packing its
sizes would refuse labels the renderer keeps.

```mermaid
flowchart LR
  P["prepare(step)"] --> F["after.fit_label_page(measure)"]
  F -->|fits| R["StepReady"]
  F -->|OverLabelPage| X["StepFailed(LabelPage)"]
  X --> B["brain: drawing.TooMuchLabelText"]
```

The brain doesn't pack labels: its profile measure is conservative, so its own packing would
refuse pictures the shell draws. It only reports the shell's refusal (tools.md, "`draw`"). An
empty label still takes a margin cell, as the renderer places one. Fitting re-measures the whole
picture's labels on each step, at most one call per label before the first refusal, on the
worker, never the UI thread; its cost joins the renderer's label-fit measurement when the
renderer's drawing path is switched on. A cut keeps a subset of a fitted picture; shelf packing
isn't strictly monotone, so a cut picture that no longer packs fails at the renderer, as before.

### 3D preparation

A 3D `put` clones its `view3d` or `solid` record once into an `Arc` on the state object.
Admission builds the sources and, in its candidate, one `three::view::ViewInput` per view a 3D
put or removal changes: each solid's source, handle and attach parent, in attach order. Commit
moves them into `Preparation`, so that cost lands in admission, not commit. Sets change no
input and keep no undo copy: preparation reads 3D colour sets from the step, and `label` and
`info` sets reach no view.

`prepare` routes 3D sets, removals and tracks away from the 2D loops, then runs
`tessellate_view` per changed view, including removals of objects the same step put. It composes
each solid's rest transform down its attach chain there, on the worker. A view that only a colour
set touches is reshaded from the predecessor's geometry, sharing every mesh and source; a solid
keeps its latest authored colour across later rebuilds of its view while its record is unchanged.
`mesh::build_local` writes the canonical, unscaled local f64 points of each triangle and one
triangle run per source face, after running `build`'s world checks at the rest transform, so
authored scale reaches the world once, through the rest transform. `SolidMesh` stores those f64
points, and `Transform::apply` at rest gives exactly the value `build` narrows and checks, so
every mesh `build` accepts prepares with the same triangles; f32 offsets from one origin can't
promise that far from it. This doubles vertex bytes over f32. Before publishing `Built`,
preparation checks the stored mesh at rest: three distinct indices per triangle, then
`mesh::narrowed`, the very check `build` applies to each triangle's narrowed f32 world points.
Collinear f64 points can narrow to a real triangle, so an unrounded f64 check would refuse meshes
`build` accepts. A failure is a typed `Mesh::Failed`. The frame stage (6b) must take its face
normals from those same narrowed rest points. Two triangles share a face only where their four
vertices are coplanar by construction: box and extrude sides, revolved and torus bands, and tube
bands between rings that are exact translations. A bent tube band is two one-triangle faces. A solid whose
record is unchanged reuses its mesh `Arc`, so a colour set only resolves the theme RGB again.
A solid that fails at rest keeps a typed `Mesh::Failed` while its record is unchanged, and its
view is published as an explicit `failed` replacement that draws nothing; removing the solid
rebuilds a good view from the shared meshes. Cancellation and `Full` publish nothing. A cut
keeps each surviving view's surviving solids and recomputes `failed`; recovery replays prepare.

`PreparedStep::resident_bytes` charges `ViewGeometry::marginal_bytes`, leaving out meshes and
sources the predecessor holds; `LayoutState::resident_bytes` charges `full_bytes`, every mesh
and source once, so a colour-only revision still carries its full mesh charge once its
predecessor retires. `PreparedStep::scratch_bytes` reports only the fixed `MeshScratch`, which
is allocated once per preparation that builds a view, never for a reshade, and never retained; it isn't the peak, which also holds the output
triangles, face groups and the indexing map. An emptied view map is replaced, like the 2D maps,
and the consumed view inputs leave no buffer behind.

**Settled track ends.** `prepare` takes each 3D track's `final_key` into its solid's
`PreparedSolid::{pos3, rot3}` and composes `local` from `pos + pos3`, `rot + rot3` and `scale`, so a
cut view and recovery land at the end values. A rebuilt view carries these offsets by handle; a
track-only step emits no `ViewInput` and `restyled` recomposes rests and the camera from the
predecessor, sharing every mesh and source. Admission's world check has already refused a final
offset that collapses a face.

### Motion and the host clock

`motion::SceneView` owns the activated layout and live property owners. Construct an
at-rest view with the layout and `SceneState::activated()`, not the layout's committed
revision: a cut can leave a higher dropped revision in that layout. Live Stop and
recovery use this same at-rest construction. `activate` accepts only the matching
prepared predecessor, clears its caller-owned frame outside paint, applies removals,
and rebuilds parent-first sampling order. Pass that frame into `activate`.
`activate` is two steps a host can also call apart. `prepare_activation(&self, &PreparedStep,
now, segment_ms)` builds a `PreparedActivation` (the candidate view, its exact
`resident_bytes` and the superseded candidates) without changing the view or the step, or
returns `Stale`. Running and delayed tracks carry into the candidate as clones that share
their immutable key arrays; each holder charges a shared array's whole allocation, its Arc
header and alignment padding included. `install` then clears the frame while the outgoing
view still owns the geometry, swaps the candidate
in and sends the outgoing view and superseded candidates to the dropper. `install` refuses with
`Stale`, leaving the view and frame untouched, unless the stage came from the view's current
generation. Queue attribution includes the full shared layout geometry per holder and the
source-generation Arc, even if the host drops the borrowed step before the stage. That geometry
charge is cached, not recomputed at staging or install: preparation computes the full `after`
layout once on its worker as `PreparedStep::retained_bytes()`, which the shell also uses as the
rest's charge, and `SceneView::new` computes its at-rest layout once. A candidate dropped
uninstalled goes to the dropper whole, so a refused host transition frees nothing on UI.
The owned `activate` wrapper queues its step with `PreparedStep::owner_bytes()`: the cached
full layout, marginal/private state and original input record, even after the semantic log
is gone. Admission caches the original record's bytes once, so neither this wrapper nor
the shell's worker attribution walks that record on UI.
Activation may allocate or free; `frame` does neither and takes no locks. A `Frame` reserves
space for the per-scene object cap and reuses it. Its items share immutable primitive
Arcs, so the host must clear the frame outside paint when clearing its scene or
constructing a replacement view after a cut. A frame binds to one activated view
generation; sampling with a stale binding returns `Stale` without releasing its data.

The host supplies monotonic `u64` milliseconds. Absolute additions saturate; `Ms`
remains a bounded duration, never an absolute timestamp. Every activation establishes
a 60-second motion deadline, independent of narration length. Delays, entrances,
glides and repeats are clipped to that deadline. A stopped view returns only handles
whose own entrance and every ancestor's entrance have finished, each clipped to the
deadline; the host passes those handles into the authoritative `StopCut`.
Each child's entrance starts no earlier than its parent's start, retaining its own
duration, so delayed diagrams do not hide their children's entrances.
An object that names no `enter` gets a default entrance over its kind's default length:
lines, arrows, paths, edges and series draw in, and everything else fades in. An explicit
`"enter":"none"` appears at once. When no object in the step names a `delay` or an
`at_word`, each starts 60% of the way through the previous object's entrance, in `put`
order; if the last would end after 4 s, every gap and default length shrinks by one ratio
to fit, while an authored `dur` keeps its exact length; one that would shrink the gaps and
default lengths below a quarter ends late instead (`motion::pace`). An object with
`"enter":"none"` keeps its turn in that order but adds no time, so the next one starts
as it appears.
`entrance_end()` is when the last object the step put finishes entering, after parent
gating and clipped to the deadline. With zero narration time the next `speech` step
waits only for the drawing's entrance.
Explicit tracks retain their step-relative clocks, so a track may finish while a
delayed parent still hides its target; only entrances are shifted.
`delay_entrance(by)` starts what the view's own step put `by` ms later: its objects'
appearances and entrances, its tracks and glides, a newly put view's spin, and the
deadline. Carried tracks and earlier objects keep their times. A host calls it once, when
it observes the activation's first paint. `first_appearance()` is the earliest instant an
object the view's own step put appears with something to paint, clipped to the deadline, or
`None` when it put none.

After painting at `t`, request another frame when `animating(t)` is true, otherwise
wake at `next_wake(t)`. This paints the final frame without continuously polling
holds. A delayed track is not animating until its moving interval starts; the next
wake reports its future start. With no pending motion it returns `None`.

Newest activated owners replace older owners of the same property. Delayed tracks
hold their first key; finite yoyo tracks rest on the first key after an even number
of plays and the last key otherwise. Explicit opacity, draw and color override their
own base rather than multiplying it. Optional resting values preserve that ownership
across cuts and recovery. Own opacity multiplies a separate inherited factor, ancestor
opacity and entrance alpha; no division by a previous zero opacity occurs. A later
`set color` clears the previous color owner. Draw progress also multiplies a draw entrance.

The spring is the standard underdamped response with damping ratio 0.3 and natural
frequency 20, normalized by its response at 1. Its endpoint is exactly 1 without a
snap; the conservative overshoot bound is 0.3759. Positive scales interpolate in
logarithmic space using f64, so shrinking springs stay positive. Opacity, draw and
color samples clamp to their valid ranges. Pop and grow scale about the object's
centre; slide and fly translate vertically. Admission and measured preparation use
the same entrance envelope, including pivot translation inherited by descendants.
Generated position glides capture the sampled live start when activated and run for
450 ms with InOut easing; a newer explicit position owner wins over a glide.

The current presenter supplies zero narration time for every step, even if the brain
reserved a speech segment. `at_word` adds no delay; authored delays and entrances
keep their timing. The normal shell doesn't open a speaker. Don't enable step
narration before the conductor can align the picture to playback.

Esc during an explicit opacity fade-in on an object with `"enter":"none"` reveals its final
opacity.
Exact interrupted recovery needs timestamps in the log; use entrances for reveals.

```mermaid
flowchart LR
    P[Prepared step] --> A[Activate and clear Frame]
    A --> F[Sample and paint Frame]
    F --> M{Animating?}
    M -->|yes| F
    M -->|no| W[Wake at next_wake]
    W --> F
    F --> S[Stop and semantic cut]
    S --> C[Clear Frame and construct at-rest view]
    C --> P
```

The `frame_four_views_max` and `activation_at_caps` benchmarks measure CPU sampling
and activation with deterministic text measurement, not a painter or real fonts.
The ignored `prepare_four_views_at_caps` test measures four-scene initial preparation at the global
object cap, with a common local-edge control and a separate cross-group-edge workload.
Run their release binaries at normal priority on a quiet machine with no other
builds running, and record the machine, workload, priority and sample counts.
The original frame numbers are after-only because main then had no sampler; follow-up
comparisons retain that original workload and label the wider glide/property variant.

#### Standalone timing workloads

Build with `cargo bench --locked -p kumochi-scene --bench <target> --no-run` below
normal priority. The command prints the executable path. Under the Rez measurement
lock, wait for 30 seconds without Cargo or rustc and run that executable at normal
priority with one workload name (or `--list` to see the names without timing).
Use the same workload before and after and keep the sample logs with the report.

| Target | Workload arguments |
| --- | --- |
| `scene-workloads` | `measure_fill_charge`, `measure_mermaid_admission_and_prepare`, `measure_whole_scene_removal_admit` |
| `scene-counted-workloads` | `frame_four_views_max`, `activation_at_caps`, `measure_raster_and_tessellation`, `measure_admit`, `measure_pick`, `measure_frame_pose_cull_clip_project_shade`, `measure_tokenizer` |

The targets keep the original allocator configurations separate. These workloads
don't register as tests or run in the behavioral suite.

`layout::diagram::layout` is the owned S1 layered-layout port: insertion-order DFS breaks
cycles, longest paths determine ranks, and four barycenter sweeps order each rank.
It returns rectangles in input order and has no scene, clock, activation or rendering
dependency. A batch is initial when no member of the group already has a rank;
cutting away all members lets the next batch start fresh. Unboxed, originally top-level
diagrams fit that batch inside 16-pixel margins, between scale 0.8 and 1.0, keeping default
15-pixel labels at least 12 pixels. Wider content stays at the floor and starts at the
leading margin; fitting does not promise that every diagram fits. The fit is an item
transform, separate from model tracks, and stays fixed during incremental growth.
Boxed, nested, detached and diagram-less batches remain unscaled. Fit and model poses
still compose under the existing transform guards, including minimum-normal scale.
Later additions use free slots without moving existing node-local rectangles. Their
slot viewport follows the fit and resting translation/glide, preserving the prior
placement units for model scale and rotation. A detached ancestor's absorbed pose
never acts as an automatic fit camera; new detached nodes can remain off-screen.
The fit composes outside model tracks, so 100 model pixels move 80 screen pixels at scale 0.8.
Initial fitting suppresses glides on
axes where the fitted focus remains oversized, preserving its leading margin.
Inline defaults to downwards flow at the host's narrow width (360 logical pixels by
default); overlay defaults to rightwards flow. Explicit diagram direction and bounds
win. Inline `begin.size` overrides host dimensions when present.

A boxless diagram directly inside another diagram is a ranked cluster. Preparation
measures its nodes, edges, child clusters and preplaced containers before placing it
among its parent's nodes and other clusters;
boxed nested diagrams keep their explicit placement. Unspecified directions inherit
from the nearest diagram ancestor. An edge joins nodes in its exact least common
diagram, which ranks their containing clusters and routes the edge in that diagram's
coordinate space. Tables and charts are not implicit graph clusters.
An edge's `in` must be exactly that least common diagram, or admission returns
`OutOfRange` at `from` or `to`; that endpoint blame is a deterministic heuristic.
Preparation indexes children once and caches group depths for bottom-up placement;
content unions retain identifier order and ranked members retain handle order.

The 48-node and 96-edge limits apply per diagram, not per nested drawing. Clusters
consume the scene's existing object and depth budgets rather than its direct-node
budget. Incremental additions keep earlier node rectangles and cluster placements
stable; a cluster can grow into its siblings or off-screen on a later step because
it neither moves nor glides to bring new contents into view. Moving siblings would
also require rebuilding their cached edge anchors and cross-object references.
Groups have no frame or label in the plain diagram vocabulary.
New text, shapes, lines, paths, highlights and callouts inside a cluster contribute
to its ranked size in a step that places the cluster or adds a node to it, when all
their anchors are absolute or refer to placed objects strictly inside its subtree.
Source-order readiness passes resolve local dependency chains before ranking.
An already placed reference outside the cluster is classified once and sent late,
rather than walking its ancestry again after every local item is built. References
not yet placed still wait in source order; this does not change placement semantics.
Anchors to or across a boxed diagram draw late because its glide applies after
placement. References to the cluster itself, its ancestors, siblings or outside
objects are also drawn late, so they do not contribute to its ranked size. Keep
cached cross-group anchors until a motion-owned reflow policy can replace them.
Changed objects retain the later-growth behavior above.
Private Mermaid group titles reserve the band described above before parent ranking;
their text belongs to the group handle, not a synthetic child.

RL and BT mirror the initial rank coordinates along the inherited right/down axis.
A nested group that declares its own direction replaces both the axis and its reversal;
one without a direction inherits both. Later nodes retain the existing members' positions
and take free slots toward decreasing x for RL or decreasing y for BT. Recovery derives
the same direction and slots from the original Mermaid source.

Prepared-result residency charges newly compiled private facts and the owned compiled
record, including its operation array and cloned step fields. Plain tickets share the
original log record and add no compiled-record charge. Retained-prefix
residency counts every private fact still held by its surviving handles, including
the title text copy kept separately from the painted text. Both use the same
compiled metadata retained across cuts and recovery.

Port mapping: S1's `geom::{Vec2, Rect}`, `Theme::color` and diagram `layout` become
`geom::{Vec2, Rect}`, `Theme::resolve` and `layout::diagram::layout`. The two S1 diagram
tests retain their names (`chain_ranks_left_to_right_and_survives_cycles` and
`siblings_stack_across_the_flow`). Invalid edge indices and self-loops are still ignored
by this pure algorithm; admission rejects invalid references before preparation.
Deliberate differences are typed colors instead of string parsing and a fallible layout
result for excess node/edge counts, unsafe measured dimensions or generated coordinates
outside the scene cap. Empty input, singleton placement, deterministic exact-cap output
and those failure boundaries have additional tests.
Outside that pure port, labels wrap at 180 pixels and nodes reserve 24 horizontal and 20
vertical pixels around their text, with an 80-by-40 minimum. Circles use the larger
dimension; diamonds enlarge to contain the text rectangle. The minimum 72-pixel rank
gap widens once per group for its longest along-flow edge label plus 24 pixels. This
can spread unrelated rank pairs; per-pair gaps wait for a render showing the need.
Quadratic routes follow the inherited flow axis. A narrow visible-link pass offsets
the control point perpendicular to that axis: labelled, straight skipped-rank links
crossing an intermediate sibling node bow over the chain, and parallel links between
the same node pair (including opposite directions) alternate on opposite sides when
at least one has a label. The midpoint offset starts at half the node's perpendicular
extent plus 12 pixels; further parallel lanes use multiples of that offset, in wire-id
order. Endpoints stay anchored and arrowheads follow the bowed tangent. The former
144-pixel skipped-link gap is unnecessary and removed; existing nodes still never reflow.
Self-links use a right-to-bottom quadratic outside their own node rather than a
degenerate point under its text. The control point starts one node-size beyond
its maximum corner and 24 pixels downward, widening further when needed to keep
the midpoint chip at least 12 local pixels right of the node. Thus even a wrapped
label cannot cover its own node. Self-links on the same node use separate downward
lanes in wire-id order, spacing their midpoint chips by the tallest chip's height
plus 12 pixels. Adding or removing a lower-id loop renumbers the lanes. Added lane
displacement caps the lane index at eight and saturates before the local coordinate
limit, reserving the tallest chip's height; loops sharing the final lane may use
the midpoint fallback. Stacked loops near the canvas edge can still fail with
OutOfRange under peak scale, rotation, translation or motion; upgrade to the
validator's peak envelope if a real scene hits this limit.
This is not general routing around other nodes. The node-only fit can leave top-arc
chips above the host margin and long self-loop labels past the inline host's right
edge; check clipping with the native painter before expanding routing or the fit.
Every edge whose endpoints still exist is recomputed, even after its last labelled
partner is removed, so a formerly bowed singleton straightens. Its prepared flow
axis is retained beside its endpoint anchors rather than read again from the host
default. The Presenter keeps the canvas geometry and diagram flow fixed; a changed
presentation stage only re-places the prepared drawing. Cut-detached edges with
a nonidentity absorbed transform keep their frozen curves even when both endpoints
survive; an identity-transform cut can still renumber surviving self-loop lanes.
Arrowhead primitives are regenerated from the current head style and final tangent,
without assuming the old head count. Unchanged curves and heads retain shared geometry.
General routing around nodes or group title bands waits until after D1;
cycles and cross-group links can still cross them. Diamond and circle ports intersect
their inscribed outlines in the resolved axis-aligned bounds; other shapes retain
rectangular ports. Fully rotated-outline routing is not implemented. Text primitive
origins name the wrapping box, while item bounds continue to describe aligned ink.
Edge labels use rounded theme-background chips with 4-pixel horizontal and 2-pixel
vertical padding. After all edges are prepared and bowed, group frames and title
origins settle using canonical midpoint-chip bounds, not the previous pass's nudges.
Then a wire-id-ordered pass places each
chip at the curve midpoint, then tries alternating earlier/later quarter-segment samples
of its own curve until its world-space bounds avoid node bounds, group-title ink,
the four border strips of titled frames and the chips already placed. Occupied
rectangles grow by 4 world pixels, so adjacent chips have a visible gap. The frame
interior is not an obstacle. This placement moves labels, not the underlying routes.
This includes parent and resting model transforms, and runs again after updates
or removals without retaining a second label cache. The quarter-segment table's
array length is tied to its subdivision count at compile time, and the procedural
piece count must be positive and even. If all 63 interior samples
are occupied, the label stays at the midpoint rather than disappearing; continuous
placement and making extra routing room are deferred until after D1. Collision
avoidance is for resting geometry, not crossings introduced by later animation.
The pass revisits every label, so its cost grows quadratically with label count; add a spatial index when any legal scene's measured preparation exceeds 50 ms or preparation appears on the critical path in the M2 or B9 gates.
The host paints `Frame::paint_items()` batches in order: ordinary geometry first,
then edge-label chips and text. This allocation-free iterator keeps a later edge
from striking through an earlier edge's label. `Frame::items()` still exposes
one object per handle for inspection, not the foreground paint sequence.
At the 0.8 floor, default edge labels are 11.2px and subtitles 10.4px, not 12px.
Routing beyond those two narrow bow cases remains after D1. The owner accepted floor clipping, later
cluster overlap and frozen detached table grids for D1. Those limits are unchanged;
frames and chips do not promise that every reference gate is free of collisions.

The ignored `cluster_inputs::prepare_many_clusters` test times initial preparation
with deterministic text measurement: flat 16/32/64/128-cluster growth, a successful
600-object nested drawing (301 diagrams), and preparation's `OutOfRange` rejection
of flat 299-cluster drawings in both directions after successful 600-object admission.
An additional 400-text workload interleaves 40 reversed ten-link anchor chains,
exercising local readiness dependencies within the admitted graph-depth limit.
It excludes parsing, admission, commit, input construction, inspection and successful
output destruction; rejection includes cleanup inside `prepare`. Run the release
test executable at normal priority on quiet Rez under the shared measurement lock,
not through Cargo. The fixture is not a worst-case bound or a real-font/GPU measurement.

#### 3D motion

`motion/three.rs` samples the scene's one view. At activation, `own` aligns each `pos3`/`rot3`
owner by `Handle` into `ViewMotion::owners`, one pair per solid in `ViewGeometry::solids` order, so a
removal that compacts the solids can't move a track to the wrong solid. A later track takes a
property only at its activation, as in 2D.

`SceneView::frame` writes one `ViewFrame` (shared geometry, camera, poses). Pose selection is
separate from scheduling: a property whose owner hasn't ended, before the scene deadline, takes
`Live::sample(now)`, first-key hold included; otherwise it takes its settled offset. Each pose is
`posed(offsets)` composed through its parent's pose, so an unowned solid sits at its `rest` bit for
bit. The frame owns one pose `Vec` reserved at 160 that survives `Frame::clear`, so the first sample
after any revision, a removed view or a re-added one allocates and frees nothing.

A `view3d` `spin` starts at the activation that first puts the view and continues across later
activations of the same view: yaw = authored yaw + `degrees_per_s × (min(now, start + 15 s, deadline,
hold) − start) / 1000`, with saturating subtraction. `hold_spin` (a drag) stops it at its angle.
`SceneView::new`, the cut and recovery path, installs no spin.

- `view_motion(now)`: a spin or a 3D track is running. A track still to start is a hold, not motion.
- `animating(now)`: the 2D predicate or `view_motion`. `next_wake` adds the spin's stop.
- `at_rest(now)`: before the deadline, no track ends after `now`, no object's timing still runs or
  flows, and no spin is still to stop. A delayed owner keeps it false. The presenter's kept-cut fast
  path requires it at the Stop's latched sample.

### Inputs, publication and cuts

Each `Committed` carries an opaque `Preparation` ticket. Its sizing facts contain
only the composed scales of new paths and paths whose segment count changed;
there is no cloned scene, budget snapshot or pending-charge input. Commit captures
these facts before preparation can lag behind a later ancestor track. That later
step retessellates affected paths without changing an older prepared result.
The admitted input, recovery-log event and ticket share an `Arc<Step>`; its JSON and
postcard representations remain the original step payload, without another wrapper.

```mermaid
flowchart LR
    C[Persist and commit] --> T[Opaque ticket]
    T --> P[Prepare with preceding layout]
    P --> V[Validate against current scene and base]
    V --> A[Activate and retain after-state]
    A --> S[Stop using last activated after-state]
    S --> C
    L[Original commit and cut log] --> R[Recover kept preparations]
    R --> P
```

`PrepareInput::new` joins the ticket with the immediately preceding `LayoutState`,
host surface and theme. A rejected join returns `(PrepareError, Preparation)`, handing
the ticket back: `Stale` for a foreign, nonconsecutive or pre-cut predecessor, or a
layout error for invalid host dimensions, so the same ticket can join the right
predecessor. `prepare` resolves primitives, text, callouts, highlights,
nodes, edges, tables, rows, charts and series, then validates measured/generated bounds and conservative motion
envelopes against ±20,000 before publishing. It checks cancellation before publication.
`PreparedStep` contains owned display changes,
activation-time removals, generated glides and an immutable `after` layout. Nothing
mutates an earlier picture. The host calls `PreparedStep::validate` against the current
scene and predecessor immediately before accepting the result.

`Stale` only ever means the inputs moved on: a join or result superseded by a commit
or cut, a layout from another scene, or a frame from another view generation. Inside
`prepare`, a placement that admission guarantees but the prefix lacks, or holds as
another kind, is an internal invariant failure. It fails the step as
`Layout(UnknownRef)`, so the host cuts instead of retrying it as stale.

A diagram gets at most one generated position glide per step, targeting its last
resting position plus the shift. Motion captures the sampled start at activation and
compiles at most two keys. An explicit same-step position track wins; nodes without
a diagram parent never receive a group glide. All shifted output remains coordinate-
checked, including motion extrema rather than only the final resting rectangle.

The live host retains the last activated `after` layout. On Stop it discards queued
preparations and calls `LayoutState::cut` on that retained state, using SceneState's
authoritative survivor handles and parents after semantic reference pruning. A detached survivor absorbs
its ancestor's static and final activated transforms, including generated glides and
opacity. No per-revision layout undo deltas or persisted geometry are needed.
A cut fences both old results and old predecessor states, even when a result's
objects survive the cut. `cut` rejects a layout prepared past the kept prefix (a
revision above both its own last cut and `SceneState::activated()`) with
`Layout(OutOfRange)`, because it would keep a dropped step's edits.
Resting and sampled transforms scale, rotate, then translate by `pos + (x, y)`.

`layout::recover` shares semantic replay's ordered traversal. Every original step
and effective cut is semantically validated, but layout skips any step dropped by
its first following cut. Thus a deterministically failing dropped preparation cannot
block recovery. A failing kept preparation returns its revision in `RecoveryError`;
revision zero rejects the whole scene (an invalid header or log, or the batch caps
below). Recovered steps carry no run, so the shell clears a failed scene through its
ordinary clear path, keeping its history, instead of cutting it.

`layout::recover_all` recovers a visible batch for the shell: one result per source,
in input order, and one new `GlobalBudget`. Each scene recovers alone. Scenes that
recover are charged in input order and bound to that budget privately, so `stop`,
`clear` and `admit` accept only it. The shell's consuming `SceneBinding::bind` adopts
that already-charged state without charging it twice or advancing the budget. A failed
scene charges nothing, and neither does a recovered scene that would take the batch
past a global cap with the scenes before it: it fails whole, with revision zero and
`OverBudget`. Once `cancel` is set, the scenes still preparing fail with `Cancelled`.
The shell's recovery deadline is sized from the measurement below.

`PreparedStep::resident_bytes` charges what a result adds to its predecessor: new
primitive and vertex arrays, chart bases and plots, and the layout's own `Op` source
copies, plus the result's full index, because every result holds its own copy of the
maps, the display/removal/glide vectors at capacity, and the ticket's compiled record
and private facts. Motion maps are shared between prefixes and copied only when an
explicit track or generated glide changes them. `LayoutState::resident_bytes()` charges everything a retained layout holds,
counting each shared allocation once by pointer. So the resting layout, its view and reserved
frame, and the queued results make up the scene's residency, and a recovered layout charges exactly
what the live one did. Source copies are counted field by field for each record
type: each string's bytes and each sequence's elements at their own size, which
matches what they allocate because cloned records have exact capacities. The index
charge covers all three B-trees with a conservative node allowance pinned to Rust 1.98,
plus both heap copies of each id and the version allocation. Shared source copies,
motion maps, geometry, chart storage and private facts include their Arc headers
and are counted once by allocation identity. Empty indexes release retained root
leaves, and preparation discards sizing facts before publishing its result. These
are requested-byte allowances, not RSS or allocator bookkeeping bounds. When the oldest
ready result becomes the rest, charge its layout in full (`retained_bytes`, measured by the
worker) and keep only later ready deltas.
The returned step also carries its full attribution inside the same allowance until its
owner releases it, even after another consumption, clear, removal or disconnect. This
includes the original record even when the compiled run aliases the semantic log: the
returned owner can outlive that log. The worker caches this full attribution in `Deferred`,
so consumption reads it without walking the source on UI. Counting
shared geometry in both rest and the returned owner is deliberately conservative; neither
the charge nor the owner is replaced by the next consumption. The handoff preserves the
layout's version identity, so a successor already preparing against it remains valid.
Preparation rejects a single estimate over 64 MiB. The shell rejects adoption or a
consumption handoff that would exceed the unchanged 64 MiB total, without waiting for
bytes that consumption might not free. Rejected consumption changes no scene or charge.
An empty scene whose rest cannot fit is cleared before adoption, without charging the
semantic budget or forgetting returned owners that still consume the allowance.

The ignored `measure_prepare_six_hundred_text_updates` test prepares a color update
to 600 existing text objects, using fixed deterministic measurement rather than GPUI.
Five warm-ups precede 64 timed preparations; fixture construction, admission, input
assembly and result destruction are outside the timer. Build the release `layout`
test below normal priority, then run its executable at normal priority under the
exclusive Rez lock after 30 seconds without cargo/rustc. Main had no preparation
pipeline, so there is no before speedup baseline. Results are not painter, frame,
real-font or end-to-end timings.

The ignored `recover_at_the_caps` test in `tests/compound.rs` sizes recovery. It
recovers the 14-diagram chain fixture grown one batch per step through a 64-step
history, in its control and cross-group forms; a 600-object scene of 306 clusters
(17 clusters of 17 single-node clusters); the chain plus that scene as one
`recover_all` batch; and four scenes with the chain, clusters and two 150-object
local/cross views at the shared 1,500-object cap. Three warm-ups precede 16 timed recoveries per workload; building
the histories, resident-byte totals and result destruction are outside the timer, and
text measurement is the fixed fake. Run it like the preparation measurement above.

### Deferred destruction

`deferred::Deferred<T>` hands a discarded value to one long-lived `scene-dropper`
thread, so freeing a large prefix or semantic state never runs on the thread that
discarded it, above all the shell's UI thread. Dropping one costs a `Box` and an
unbounded channel send, and never waits.

```mermaid
flowchart LR
    D[Discard on the UI or a worker] -->|Box and send| Q[Unbounded queue, metered]
    Q --> T[scene-dropper runs the destructor]
    T -->|thread dies| F[running is false: stop intake, leak later values]
```

The host must call `deferred::start()` once before intake, and refuse intake when it
fails. The brain starts the dropper before its runtime and intake; the shell starts it
before the link. Startup fails closed if it cannot start.
Until startup, and on the dropper itself,
values drop in place, so tests and nested
values behave as before. `running()` turns false once the dropper thread has died,
which only a panicking destructor in an unwinding build can cause; `start()` then
fails too. Later values are leaked rather than destroyed on the caller, because a dead
dropper is a failure, not a shutdown path. There is no shutdown call: at exit, whatever
is queued goes with the process.

`pending()` reports the values queued or still being destroyed and the bytes their
owners attributed; `take_peak()` returns the attributed high water since its last
call. Attributions are owner estimates, not heap measurements, and nested values
aren't counted again. The queue has no byte bound and sits outside the 64 MiB
presenter cap: it is metered, not limited, which is a known shortcut.

Admission caches each preparation ticket's own source, compiled record, view-update and
sizing-fact attribution on the worker. The UI reads that cache, not the whole semantic
scene's size.
A dispatched preparation input adds only its preceding layout's cached full charge.
Halting meters each queue's buffer and its protected payloads. Releasing a scene meters
its rest/view/frame separately from the binding's semantic owner; disconnecting queues
both inside one container, so that outer attribution includes the semantic owner once.
Shared allocations remain conservatively counted per holder; this is not deduplicated
physical memory. An isolated queue-meter test checks halt, release and disconnect without
other tests adding to the process-wide counters.

**Known limits before v1.** The historical unbounded maximal-content probe, measured on
Rez with real font shaping across four scenes and 256 prepared prefixes, charged
200,009,012 B; that history does not fit the presenter allowance. The presenter instead
limits each scene to eight unconsumed ready or running positions and supports private
head-only consumption. The worst valid eight-position peak, including returned owners,
must measure below 64 MiB before v1; if it does not, revisit bounded waiting with a real
release condition rather than raising the cap. These are requested Rust allocation bytes,
not RSS or a font-cache ceiling. Inputs and outputs held by up to eight workers sit outside
the presenter allowance, as does the dropper queue; returned consumption owners do not.
v1 still needs admission at most 1 ms, clear/cut/eviction/timeout tails
at most 2 ms, and concurrent worker/dropper churn measurements with throttling if the
backlog grows. Final churn measurements must use the payload-specific queue attribution above.

Activation retires the tracks it drops with the outgoing view: settled tracks, color tracks
a `set` recolors, and candidates a newer owner supersedes. Admission keeps its object-map
copy and the predecessor copies attributed as it builds them, from cached owned bytes,
so a rejection at any point queues them at their `map_bytes` estimate. Each object
insert, motion-map growth and removal updates that cache.
`SceneState::attributed_bytes()` is constant time. Commit, Stop, undo release and clear
keep the owned bytes of its objects, ids, undo records and log cached, and only node
and log capacity are added when it is read. A unit test checks the cache against the
full walk after each transition and after replay. Admission freezes series data into its
own allocation, which later object and undo copies share; the estimate counts its header
and points once per holder, from `usage.marks`, so it is not additive across holders.

The allocation regressions exercise clear with track undo records, successful and stale
commit, rejection of a late invalid track, a reused id after many inserts, an unknown
removal after motion growth, and Stop both at rest and when dropping a step with
removals and cell changes. While a gate holds the dropper, the rejections check that
queued attributions cover what the caller still holds, short only of payload boxes,
channel blocks and the error. Activation is measured over 256 untracked rectangles, and
over 16 shapes whose settled, recolored and superseded tracks have 32 or 2 keys: both
key counts must free the same bytes on the caller. The paint frame is created outside
those measurements. Each fixture waits for the live dropper's pending values and bytes
to drain after its assertions. These are caller-side allocation checks, not latency
measurements.

They do not prove every admission error, compiled-candidate rejection, stale activation,
layout-cut error or undo-release path. `SceneState::attributed_bytes()` estimates
whole-state ownership for the host's queue meter, not a heap bound. Stop meters its
working copy the same way as records are restored and dropped-step objects leave it.
The host must protect its own held values and clear a paint frame before retiring the
view whose geometry it shares.

### Tables

`layout::table` ports S1's fitted column widths and number formatting into preparation.
Only rows present in this prepared prefix participate. Natural widths shrink text
columns first, then numeric columns; wrapped measurement determines header and row
heights. Explicit alignments win, otherwise a column containing only numeric cells
aligns right. Text, booleans and padded blank cells align left. Missing cells are
rendered blank; excess cells and alignments are rejected by admission, never truncated.
Numbers have grouped thousands and at most two decimal places; an extreme finite
number uses scientific notation if grouped output would exceed the display-text cap.

A table's explicit box supplies its origin and available width; content determines
its height, as in S1. Without a box it uses the host viewport's origin and width.
Its content-sized height must still fit the ±20,000 canvas: an over-tall table fails
the step with `OutOfRange` in preparation's final bounds check, so the model can
send a smaller table.
Empty tables still prepare their header and background. Adding, updating or removing
a row rebuilds that table's current geometry at the new step's activation, without
changing an earlier prepared picture. A detached row keeps its placed columns and
absorbed ancestor transform, including when later cell/color/emphasis updates arrive.
Emphasis changes rebuild both the text weight and the colored background band.
Inherited opacity is stored independently from own opacity and survives table and
row rebuilds, including explicit own-opacity overrides from zero.
Width fitting tolerates at most 0.01 px of residual excess, so summed columns can
be that much wider than the supplied box.

Chart series use the same frozen-detachment rule: an immutable shared basis retains
the plot rectangle, linear/log domains, categories, palette slot, bar group position,
signed stack baselines and the series' allocated pie span. A cut carries the existing
Arc; attached preparation replaces it and charges each new plot once and each new
series basis once. Detached updates reuse it without charging its payload again.
One drawing path serves attached and detached series. Values outside a retained
domain map to its boundary, so a detached update cannot refit the discarded chart.
Pie updates redistribute their retained span; a formerly zero-total series that
becomes positive gets a full-circle fallback because it had no allocated span.
These are placement facts only, never wire/persisted fields; ordered recovery
rebuilds them from the original kept chart preparations and cuts.
Series updates preserve their inherited opacity. Explicit opacity changes
use an `anim` opacity track, not `set.opacity`, which the strict schema rejects.

Charts prepare bar, line, area, scatter and pie geometry with measured nice-axis
labels. Numeric point pairs retain their x coordinates; scalar points use indices.
Function graphs use line charts with sampled `[x,y]` values in mathematical coordinates
and explicit `x.min/max` and `y.min/max`: preparation maps positive y upward. The drawing
prompt asks for radians, endpoints, zeros and extrema, not canvas-space Bézier controls.
Line segments connect samples in order; separate series represent discontinuous branches
such as 1/x across zero. Samples outside the domains map to their boundaries, so the model
must choose in-range samples and correct values; Kumochi does not evaluate expressions.
Series draw in by default, without an explicit `enter`.
Log ticks use whole decades. Automatic log domains round out to decades; an explicit
window containing no whole decade has no tick labels.
Stacks accumulate positive and negative bar values separately. Pie normalization
includes every attached series, not only the first. Empty/zero-range/zero-total
data is valid; admission rejects nonpositive log values and negative pie values.
Series and pie slices take theme colors in order and repeat after eight; an explicit
pie series color affects its first slice. Grouped bars with numeric x coordinates
assume evenly spaced values, so uneven gaps can produce overlapping bars.
Area fill and its open top stroke are both reserved; native dots need no flattened
segments. The explicit chart box wins, otherwise the viewport supplies the origin
and width with height capped at 300. Chart data changes apply instantly at activation;
animating them is later work.
Explicit titled charts reserve their 12 px label-origin inset at admission, including
at the positive canvas edge; measured text still receives preparation's bounds check.
The ignored `measure_prepare_charts_at_mark_and_pie_segment_caps` fixture updates
five eight-series scatter charts at 20,000 marks and an eight-series pie at 19,886
segments (163 slices); another pie slice would exceed the shared 20,000 segment cap.
Those equal-sized slices are below the label threshold, so that pie fixture times
no slice-label measurement and is not a worst-case label-shaping claim.
It uses the same deterministic, exclusive-lock timing method as the table fixture.

The S1 tests `numbers_are_grouped_rounded_and_trimmed` and
`alignment_defaults_and_explicit_override` retain their names. Preparation replaces
S1's draw-time measurement; `motion` owns entrance and property sampling. No source data is
silently clipped to a table cap. The ignored
`measure_prepare_table_at_column_and_row_caps` fixture rebuilds one table with eight
columns, forty rows and 400 characters per cell using deterministic measurement.
It follows the exclusive-lock release timing method above, not a real-font/frame test.

## Shell mirror and preparation

`shell-core`'s `presenter` owns one canonical budget and revalidates each durable typed step
at its exact lifetime index. Live suffixes wait behind the complete recovery batch; fenced
steps still enter the semantic mirror but never prepare. The snapshot assembler checks
membership, ordinals, full log and retained counts, and every received frame byte including
its header. It returns credit per consumed chunk so recovery can exceed the data window;
only pre-membership chunks and the waiting live suffix withhold bounded credit.

One ordered admission lane holds a read-only `SceneRead` on a worker. It builds a protected
`DetachedCandidate` without a global budget; only the non-cloneable `SceneBinding` can
install it. Application checks the snapshot's owner, context, revision and mutation,
all current global caps, and unique mutable ownership before changing either the scene
or its charge. Rejected candidates leave both unchanged. There is no deep-copy fallback
when a read is still alive. The brain keeps its ordinary admit/commit API.

Later mutating scene frames remain FIFO behind admission, including removal and cut
acknowledgements. The lane's frame and held frames share the 512 KiB data window, with
credit withheld until the frame is applied or the current session abandons it; the lane's
credit returns when its candidate installs or the lane expires, not when the step is shown. Credit never crosses
into a replacement connection. Admission, preparation and recovery share the same eight
worker/answer leases, including cancelled workers and answers awaiting delivery.

The lane's one 250 ms deadline begins when its frame reaches the head, including worker-slot
waiting. Tick and completion reject at the same exact boundary. An admission timeout clears
only the affected scene, including any recovered rest, and releases only its previously
mirrored semantic usage. The shell immediately sends `SceneFailed`. The tombstone
survives failed delivery; if the scene is still in the next connection's membership,
the shell sends `ClearDrawing` then. Late answers, commits and cut acknowledgements
cannot restore that scene or release its charge twice. A timely current validation or
apply error still ends the connection; it is not converted into this timeout policy.

```mermaid
flowchart LR
    Pipe[Typed pipe frames] -->|snapshots| Assembly[Bounded log assembly]
    Assembly --> Recovery[Scene-local batch recovery]
    Recovery --> Mirror[Canonical mirror and shared budget]
    Pipe -->|live commits| Lane[Ordered admission lane]
    Lane --> Candidate[Read-only worker admission]
    Candidate --> Apply[Validate stamps, current caps and uniqueness]
    Apply --> Mirror
    Mirror --> Worker[Serial immutable preparation jobs]
    Worker --> Publish[Validate job, cut, index and residency]
    Watchdog[Independent deadline timer] --> Mirror
    Watchdog --> Lane
```

GPUI's shared text system crosses to the background executor; each worker constructs its
own `WindowTextSystem` and uses the shell theme's font family. No window crosses threads.
A host with no resolvable UI or fallback font aborts the shell under the release panic
policy; drawings cannot select fonts, and ordinary shaping errors fail only their scene.

Live preparation targets 50 ms and fails at 250 ms from one eligibility timestamp, stamped
only once its exact predecessor is ready and the scene's eight-position window has room.
Waiting for a worker slot spends that same budget; dispatch does not restart it. A ticket
blocked behind its predecessor or a full window is untimed. Dispatch, completion and the
independent watchdog all reject at or after the same deadline. The window counts actual
unconsumed ready successors plus a running position, not the gap between lifetime revisions.

At most eight jobs or undelivered answers retain worker slots; dropping an unspawned job
releases its slot too. Recovered layouts, ready deltas and returned consumption owners
share the unchanged 64 MiB allowance. An over-cap answer fails with `Residency` rather than
waiting indefinitely for bytes; one whose paint work, with the other scenes', passes
`PaintWork::LIMITS` fails with `PaintWork`. With the renderer's measure, a step whose picture's
labels don't fit its label page fails with `LabelPage` ("The label page"). Clearing, removal and disconnect release the presenter's
ownership but cannot release a result still held by its caller. Each mirrored scene also
reserves a resting view and a frame inside this allowance: the view's cloned layout index,
node/paint/track storage and generation, plus both frame buffers, and the frame's paint cache
as staged. The paint cache also reserves its largest item's pending primitive descriptors;
geometry is assembled completely before that item's paths or quads are submitted. A geometry
refusal clears the pending handoffs without painting any of that item. A later label failure
keeps the earlier-painted behavior, but drains and frees all remaining handoffs.

One presence-owned paint scratch survives overlay-host recreation and is shared serially
across scenes. Its stroke vertex and run capacities, fixed Rect fill allowance and stage holder
are charged once alongside returned owners, not once per scene. Strokes count and replay the same
dash/reveal walk into one exactly sized path handoff. Static fills still use staged triangles.
Changing rect backgrounds, rings and reveal sectors use the same intersection-aware Lyon
options as the transient path. Between eligible builds the tessellator clears its buffers
without freeing them.
The existing radius clamp at half the short side only reduces the corner count. At the
0.25 flattening tolerance, the scene's 2,048 fill and 768 outline charges are tighter than
the largest radius and scale: after the closing point, one filled outline has at most
2,044 segments, and a two-outline border or reveal sector has at most
`2 × 764 + 2 = 1,530`. Only Rects reuse this scratch. The owner keeps it only after a successful
build of at most 2,045 path events (including the close), 4,096 output vertices and 12,288
output indices. A larger build can still paint and then drops its scratch; a failed build
drops it immediately. The 2 MiB accounting allowance is checked by measuring allocation
and release on fixtures. It isn't a proven bound on Lyon's internal allocations.
Text is copied once into sorted,
generation-bound label entries at staging. Short shared strings stay inline; longer strings
share an owned Arc except for the pinned string type's static whitespace optimization.
Staging records whether the supplied Arc is retained, so static whitespace is not charged
as heap storage. The cache charges the boxed entries and retained string payloads
alongside its unchanged fill/pending storage. The shared scratch also retains normal/bold
font slots and one shared features payload, charged once through the fixed seed.

Each label retains GPUI's returned SmallVec of WrappedLine values. Its geometry key is the
font-slot generation, transformed size/wrap width and host scale. A family change resets the
two font IDs and advances both generations; size/wrap/scale changes replace only affected
label layouts. A new committed view restages its immutable text/bold choices. Color, opacity,
alignment and origin use the retained geometry without copying text or reshaping it. Host
recreation within the same app keeps the shared scratch and valid layouts; a stale view
cannot borrow another generation's cache.

Hard lines paint the public LineLayout with a stack decoration run. Soft rows traverse the
pinned public glyph/wrap data in one path, retaining GPUI alignment, content masking, emoji
and opacity behavior. Wrapped-text native pixel parity is still a required validation gate.
GPUI-built line/layout/decorations, wrapping spills, glyph/run buffers and the sprite atlas
are framework ownership, disclosed separately rather than added to or subtracted from the
fixed scene charge. That charge is not a whole-heap/RSS or retained-peak claim. Allocation
recording must include invalidation and retirement; shape/atlas scopes do not waive the
ordinary steady-state application limits or bounded one-off recovery policy.

The drawing element holds handles inline rather
than boxing canvas callbacks. These storage changes do not change Stop, frame generations,
input or the terminal paint-failure policy.

Test-only bounded traces record allocation and free identities across render, layout,
prepaint, paint and the deferred owner callback as App work. Narrow GPUI and fill-scratch
scopes restore that phase; application arguments stay in App. Geometry assertions match
each actual handoff to its allocation lifetime and track scratch growth across builds.

In this source, the live-owner terminal callback (`paint_observed`, checkpoints `160..161`)
records retirement (`Case::A`..`Case::E`), control refusal (`Case::B`, `Case::D`), host
closure with no replacement opened (`Case::A`, `Case::B`, `Case::D`) and panel/typing entity state plus `cx.notify()`
updates (`Case::A`, `Case::B`, `Case::D`, `Case::E`) as one-off `App` recovery work while
post-recovery steady-state draws (`166..167`) remain zero-extra-App-allocation. However, the
existing headless fixture does not render or paint a mounted visible status or typing panel
inside `160..161`, deferred frees occur later on the `scene-dropper` thread after the hold
gate releases (`241..242`), and process-wide heap/RSS, real-font/atlas retention,
real Win32 HWND/DWM/capture-exclusion behavior and native Rez before-and-after
measurements remain unmeasured; a `160..161` count alone does not close the recovery or
acceptance gates.

The five episodes run in plain `cargo test`: `the_recovery_episodes_pass_in_fresh_processes`
reruns each alone in a child process of the test binary, because the deferred dropper's pending
counts and the recorder's start order are process-wide. In the steady-state draws, an allocation
outside Kumochi's own `App` paint scopes is GPUI's: it is counted and held to its measured
ceiling of 91 allocations and 23,137 bytes, while Kumochi's own scopes still add none. The whole
interval from the first draw (`162`) through the terminal apply (`161`) counts as `App` and is
held to measured per-case bounds, at most 395 allocations and 130,961 bytes, of which at most
172 allocations and 65,598 bytes outlive the interval. The real typing panel's gpui-kit text
input keeps the text system alive after teardown, so the episodes expect two holders of it; this
is an accepted exception to raise with gpui-kit.

Recovery completes inside the failing update. The one terminal apply runs before that update
returns; the episodes then run what it queued to rest and assert that no timer is left and
that nothing applies a second time (the observer fails on a second entry). That structural
bound is the asserted one. Wall-clock latency is measured and documented, not asserted, because
a time limit in a test would depend on the machine running it.

The latency was measured in a release-profile build of the shell test binary
(`cargo test --release -p kumochi-shell --bin kumochi --no-run`) with a temporary print added
around the failing update, on the same GPUI headless test-platform fixture. The clock is
`std::time::Instant` (QueryPerformanceCounter on Windows), from just before the armed draw
(`162`) to the return of the update that ends at `163`, before its queued work runs; for
`Case::C` and `Case::E`, which draw their kept host again (C's survivor scene, E's disabled
host), the later redraw (`166..167`) is timed separately. Each episode
ran in 20 fresh processes, A to E round-robin, 100 in total, on a quiet Windows 11 desktop
(i9-10900K, 100% display scale; whole-machine CPU median 17% and peak 25%, 14% attributable to other work during the run).

| Episode | Recover median | Min | Peak | Redraw median | Redraw peak |
|---|---|---|---|---|---|
| A | 410 µs | 395 µs | 446 µs | — | — |
| B | 415 µs | 396 µs | 437 µs | — | — |
| C | 498 µs | 474 µs | 561 µs | 46 µs | 52 µs |
| D | 420 µs | 398 µs | 545 µs | — | — |
| E | 427 µs | 405 µs | 659 µs | 45 µs | 68 µs |

The documented budget is 1 ms for the two measured headless intervals together, recovery plus
redraw, in a release test build. It is not the elapsed time until drawing resumes: the gap
between them (the queued work and the episode's checks) isn't timed, and A, B and D close their
host without a next draw to time. The slowest single run (E, 659 µs recover plus at most 68 µs
redraw) leaves about 1.4x headroom, and the widest median-to-peak spread seen (E, 1.54x) applied
to the slowest median (C, 498 µs, plus its 52 µs redraw peak) gives about 820 µs. Beyond that
gap, native host recreation (a real Win32 window and DWM), GPU present of the first recovered
frame and the brain round trip (learning of the failure and sending the next scene) stay
unmeasured.

Fixed four-slot cache
metadata is conservatively charged in full to each scene, rather than adding an unmetered
index allocation. Begin, recovery and acknowledged-cut adoption check the combined charge.
Replacement clears a frame only while its old view still owns the geometry; release and
disconnect defer the frame with its rest and view; serialized activation and first-paint
acknowledgement are wired below. Cancelled workers keep their slots until their answer is
applied or dropped. Cancellation never claims to kill a thread.

The ignored native eight-window residency fixture replaces each consumed rest with a fresh
resting view and includes the reserved frames. It retains the previous consumption owner
until the next handoff, with four scenes and eight prepared positions each. This exercises
the storage allowance on native shaping, not production activation, paint latency or RSS.
It runs at the paint and object caps. Since the shell worker applies `PaintWork::LIMITS`,
maximal content never reaches the window whole: a lone maximal scene's step 21, its first
500-point scatter series, is refused with `PaintWork`, and with four scenes the fourth is
refused at step 0. A separate ignored native test checks the lone-scene refusal. The
maximal-content peaks below predate that cap. On Rez at 100% scale (96 DPI,
2560×1440/144 Hz), the 2026-11-05 run charged peaks of 54,823,602 bytes for the Unicode
fixture and 52,430,246 for ASCII, below 67,108,864.
That binary was built before the final main merge; these are not exact-final-head native results.
These are allowance checks, not before/after performance comparisons or heap bounds.

Private `consume_ready(scene, expected_index, now, scene_time, segment_ms)` accepts only the
ready head and activates it in one transaction. It checks the scene, index and Busy first,
then validates the head against the semantic state and rest, stages the activated view from
the current view and the borrowed step, and its paint cache, and checks the whole
post-transition charge: the other scenes, returned owners, the head's full rest, the candidate
view and cache, and the new owner.
Exactly 64 MiB fits. Only then does it retire the step semantically, install the rest and the
view, start a new frame epoch so no earlier paint counts, update every charge and free one
window position, before scheduling successors. It returns the protected charged owner plus
scheduler effects. Unknown scenes, consumed indices, out-of-order requests, missing ready
results, stale heads and insufficient residency leave every bound, epoch and charge unchanged,
and the staged candidate goes to the dropper. While the scene's admission is in the lane,
including its worker-slot wait, a valid request returns Busy and records one pending request;
a different index is out of order and never replaces it. Returning the read offers a
wake/retry point before the next admission for that scene. Presence handles the exact
`ConsumptionReady` notification before subsequent admission effects and consumes through
the activation owner; Busy is not polled.
Both fresh arrivals and already-held commits wait behind the pending request, even when
the lane and held queue were empty at arrival.
A Residency refusal instead fails without waiting for bytes; the activation caller must
handle it explicitly, since a ready head has no watchdog or guaranteed owner-release wake.
A step that fails while its scene waits for a consumption halts the scene, which drops the
pending request, and the frames held behind it drain in the same call, whichever path failed
the step. A wake whose retry finds the head no longer due, or behind a successor's first paint,
also drops the request and drains: the head goes back to ordinary activation and may meet
Busy again.

Recovery waits for a free worker slot under one unchanged two-second deadline for the batch,
a conservative margin over the measured core recovery fixtures (below 86 ms on Rez with
fixed text measurement). Full cap recovery
with real fonts remains a B9 measurement, not a claim made by the fixed-measurement fixture.
A failed recovered scene is refused through `SceneFailed`, which the brain clears without
treating it as a user clear, retaining its typed history and
allowing successful scenes to install. If the whole batch misses its deadline, its pending
scenes clear and late answers cannot restore them. Stop clears incomplete recovery first,
then cuts every known v1 scene at its activated bound. Cuts remain held until the data-pipe
acknowledgement reaches the exact final committed revision. One new commit permits one new
effective cut; stale acknowledgements for removed scenes do nothing.
Stop also covers scenes whose begins are held behind admission. It projects existing FIFO
membership, removals and zero-cut acknowledgements into four fixed slots, then names those
scenes with zero-activation cuts in its original covering-token `StopScenes`. This includes
older runs: the brain's unnamed-scene sweep covers only the named run and cannot substitute
for these explicit cuts. Four fixed pending identities mark eventual FIFO adoptions as
Outstanding/skipping, without another cut. Clear, removal and disconnect revoke the intent.
The preceding covering-token behavior is ordinary Stop. A captured voice receipt instead
uses `stop_owned` without clearing recovery or broadening its run id. Installed activation,
running/ready/queued work, the lane and received run-bearing commits identify owned scenes;
a bare begin or recovered snapshot does not. Other scenes and unrelated or unbound replacement
retirement survive. The first tagged successor commit binds retirement before discarding only
that matching bank. A scene remains the atomic cut unit, not a per-run partition.
The automatic stop for a hold cancelled before its first naming state uses this same exact
scene ownership, even with newer Presenter work present. With no owned cut it retains the
original exact Stop rather than making a global or promoted scene-stop decision.

Received commits retain Live/Stopped disposition in the existing held queue and admission
lane, through recovery and FIFO drain, even after Runs retires its pending input record.
Stopped admission checks structure, halts the scene and latches its sample time, but still
validates/applies the detached candidate and returns credit exactly once. Direct consumption
and retries reject cut/skipping work. Sampling freezes throughout skipping, including the
interval before admission issues a cut. A stopped candidate from Open or Applied requests
one exact Cancelled StepFailed cut; Outstanding candidates mirror without duplicating it.
Acknowledgement still requires the final mirrored revision, and a later unowned commit may
reopen after acknowledgement. No permanent scene or Presenter run history is added.

The brain durably wrote the first step before sending `SceneBegin`; no recovered run is
guessed. Repeated Stops preserve the greatest covering token, and later work stays after
the original cuts rather than being cut by a delayed follow-up Stop.
Clear intent made while scenes are mirrored survives brain restarts because scene ids are
durable event ids; membership
that still names a locally cleared scene causes its idempotent clear to be sent again.

### A shell that can't draw

A shell with no drawing surface still receives scene traffic, because an empty text profile
doesn't stop the brain drawing. `presenter::Refuser` is the contract such a shell follows in
place of a `Presenter`; `kumochi-nsh` follows it
([shell-nsh.md](shell-nsh.md#the-link-and-the-pump)). The caller passes every delivered `Data` and
`SceneData` frame once. The link's `scene_naming` names exactly the kinds the data reader
tags as `SceneData`, and the caller uses `Naming::Other` when it returns `None`:

| Frame | `scene_naming` | Refuser returns |
|---|---|---|
| `SceneBegin`, `SceneStepCommit` | `Draws` | the credit, and the scene to refuse the first time |
| `SceneSnapshotV1` chunk | `Retained` | the credit |
| zero-activated `SceneCutApplied`, `ScenesRemoved`, `ScenesReplaced` victims | `Retires` | the credit; the scenes are forgotten |
| `SceneEnd`, a nonzero cut | `Other` | the credit |
| any other data frame, legacy `SceneSnapshot` and `StepCommit` included | `None`, passed as `Other` | the credit |

For the open connection each frame's wire bytes come back once, for the caller to grant; a
stale generation or a closed connection gets nothing. `ScenesV1` and legacy `Scenes` are
control lists: they owe nothing and never reach the refuser, so connecting alone makes it
clear no stored drawing. `SceneFailed` ends the brain's whole scene, so a call that draws onto a
retained scene clears it; only Dev and Gate data can see that, because `kumochi-nsh` refuses
the release identity. Refusals are remembered until retirement, at most 64 (the presenter's
tombstone count); a late repeat for a forgotten scene is inert, since the brain ignores
`SceneFailed` for a scene it no longer holds. `SceneFailed` takes no outbox lock on either
audio mode, so a UI thread can send it. `true` from `send_control` means the mailbox took the
refusal, not that it was delivered: a pipe that ends first can still drop it, and the
connection is ending then anyway. Route B's real presenter replaces the refuser.

### Screen scenes in the shell

A screen scene's marks point at the screen as it was when a hold was released, so the
presenter shows one only while its input watch remains valid, and clears it on a qualifying
input or lifecycle event. Nothing follows a window or detects changed pixels. Windows builds
install the existing native sources; a platform without sources refuses the watch and skips
marks, rather than pretending the screen stayed unchanged. The shell makes every report
([The shell's reports](#the-shells-reports)). The sixty-second post-answer limit belongs only
to desktop annotations, never ordinary contained drawings.

- **The watch** (`presenter/watch.rs`) is plain state with no clock and no system call. The
  presenter owns it, feeds it events and does the clearing it answers.
- **The sources** (`platform/screen_watch.rs`) are the platform's; the Windows ones are in
  [presence.md](presence.md#the-screen-watchs-sources-evidence-builds-only). `Sources::start` receives
  one bit, `Changed`, and between `start` and `stop` a source does nothing but set it: for a
  key going down in another process's window, a mouse button going down, the wheel turning,
  another process's window coming to the front, a lock, a desktop switch, a suspend, or a
  display change. Never for a pointer move. Which key, where and which window never reach
  the core, and the watch keeps nothing but the bit. `Changed::set` says whether it changed
  the bit, so a source wakes the UI once for a change and not for each event after it. The
  presenter reads the bit on every data frame, on every `tick` and in `source_woke`, which
  the UI calls when a source wakes it. While the sources listen it also reads the bit, and
  applies the limits, at the start of `advance`, `sample_at` and `completed`: a frame is
  never activated or sampled, and a job's answer never used, with marks that a change or a
  limit has already taken, even when the wake or the watchdog is still queued behind it.
  With no sources listening that check is one read. A wake carries nothing and only has the
  bit read. `screen_changed` is for an event the shell itself knows of, the next hold's
  recognition and a press of Esc, and is the only call of the presenter's that sets the bit. Sources run only
  while a change still matters.

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Expecting: screen_released
    Expecting --> Expecting: a change (kept, the first mark will be skipped)
    Expecting --> Showing: first mark of the named run, nothing changed
    Expecting --> Idle: screen_dropped, the hold's run ended, 30 s with no run named, screen_off, session lost
    Showing --> Idle: a change, 60 s after its run ended, screen_off, the scene left, session lost
    Showing --> Expecting: screen_released
    Showing --> Passing: the brain replaced it while its run goes on
    Passing --> Showing: the successor's first mark, from the same run
    Passing --> Idle: a change, the run ended, the successor left or is no screen scene, screen_off, session lost
    Passing --> Expecting: screen_released
```

- **Release.** The shell calls `screen_released(after, held, now)` only if the release
  still owns its input and exclusion lease, before it writes that hold's `ScreenRelease`
  to the pipe. The watch receives the newest run named so far and the physical talk
  modifiers still down. That order is what makes the watch whole. The brain
  takes the hold's picture only after it reads `ScreenRelease`: a recognized screen hold is
  only armed, and `hold_release` (`crates/brain/src/runtime/hold/screen.rs`) starts the one
  capture, in a session of its own. So the sources listen before the picture exists. An
  event between the start and the picture sets the bit and at worst skips a mark; one before
  the start is older than the picture, and the watch guards only the time after it. No
  event is dated. If the shell arms a watch but doesn't send `ScreenRelease`, only that
  hold's watch and exclusion lease are dropped.
- **What a release starts.** Any screen scene still up is cleared, and the sources are
  stopped if they were listening and started again on a new bit. A hold's recognition has
  already called `screen_changed`, which stops them, so a release starts them from stopped;
  only a release with no recognition before it, as in tests, finds them listening. Each
  watch has a bit of its own: a wake still queued from the watch before, or a handler of it
  still running, reads or sets a bit nothing uses.
  `held` carries up to two opaque physical modifier slots and prints no identities.
  A hold ends at its first key-up, so the other modifier may still repeat. Only that
  continuously held physical key is exempt; its break clears the exemption before the
  foreground lookup. A re-press or the same modifier from a different device isn't
  exempt. Without sources, or when `start`
  says no, the watch counts as changed at once: nothing could say the screen stayed as it
  was.
- **The first mark** is a screen scene's first `SceneStepCommit`. It is judged as its frame
  arrives, in the pipe's order, so a change counts even while the scene's frames wait behind
  an admission. It is shown only while a release is waiting with nothing changed, and only
  from the run `screen_run` named. Until a run is named no first mark is shown: control and
  data come down separate pipes, so an earlier hold's queued scene can arrive under a new
  release before either hold's first `RunState`, and a run that is only newer than `after`
  is not known to be the hold's. The hold's own scene is skipped too if it comes before its
  run's first state (`shortcut:`). A scene skipped for the missing name doesn't end the
  watch: the hold's own marks still show once its state names its run. Anything
  else is skipped: the scene never installs a step or paints, and the brain gets
  `SceneSkipped`, which tells the model the screen may have changed. `SceneFailed` would
  read as a preparation it could try again. A begin that was still held never installs; one
  already applied left an empty scene, which goes with the skip. When a change or a missing name was the reason, `marks_skipped` names the run until the
  next release, for the dock's line. A change before the first mark stays: no later name or
  event undoes it.
- **Placement.** `set_display(display, now)` gives the presenter the display the overlay
  covers, in physical pixels, or none while it isn't known. A screen scene's view is placed
  on it with `SceneView::set_screen` whenever the view is made and again at each
  `set_display`, and no stage moves it. A scene that can't be placed, because its picture is
  of another display or of this one before it changed, or because no display is known,
  counts as a changed screen: its first mark is skipped like any other, and once shown it
  is cleared, each under the log word `display`. The first mark is judged from the header
  with `screen::placement`, the function `set_screen` places with, since the scene's begin
  may still be held and have no view yet.
- **One at a time.** A second screen scene from the shown run takes the first one's place
  and the first is cleared. One from any other run is skipped. The brain's own replacement
  says so first: `ScenesReplaced` names the successor before its begin and first commit.
  While the shown scene's run goes on, the watch passes to that successor with the same
  bit, and the shown scene's picture is not kept. The successor takes the place only by
  showing that run's first mark. The watch ends if it is another run's, is no screen scene,
  leaves first, or the run ends without it. A scene whose run has ended passes nothing on.
- **Clears** use the shell's own `ClearDrawing`: a change while a scene is shown; the time
  limit, `MARKS_KEPT` (60 seconds) from `run_ended` for the shown run, carried by
  `deadline` and `tick`; `screen_off`, when the setting goes off; and the next release.
  A cleared or skipped scene takes its own admission with it: the admission is cancelled,
  its credit goes back once, its late answer is dropped, and the frames held behind it go
  on.
  A watch that expects a scene ends without one at `screen_dropped` (the screenshot wasn't
  sent, or the hold ended with no run) and at `run_ended` for the named run. The shell
  calls `run_ended` when the run's terminal `RunState` and its `RunEnd` are both in. It
  reports the run `Runs` tracks as live and the newest hold's run a newer run replaced as
  the live one. So marks whose answer is still coming when a newer run is named get their
  limit at that answer's own end, and a watch that still expects that run's marks ends
  there.
- **The hard bound.** A release whose run `screen_run` hasn't named within `UNNAMED_KEPT`
  (30 seconds) ends by itself, through `deadline` and `tick`: the sources stop and a screen
  scene that arrives later is skipped. So no road the shell misses leaves a hook or a mouse
  registration behind. Once the run is named no timer applies; `run_ended` bounds the watch.
  Both limits are applied before a data frame is judged, and while the sources listen at the
  start of `advance`, `sample_at` and `completed`, not only by the watchdog. Naming checks
  the 30-second limit alone, in `screen_run`: a first mark or a name that comes at 30 seconds
  is too late even when it is handled before the due `tick`. While no run is named, no run's end
  ends the watch: a newer run that ends first can be an earlier hold's. Its scene is not
  shown, the release's limit stays where it was, and the hold's own run can still be named
  and shown.
- **Leaving any other way** (the user's clear, the brain's removal or replacement, a
  failure) ends the watch too. A replaced screen scene leaves no frozen picture for the
  [visual bridge](#bounded-visual-replacement).
- **Session loss.** `disconnected` drops every scene and ends the watch. Recovery never
  restores a screen scene: one in the batch is cleared, as a scene of another layout
  version is.
- **Logs** carry one fixed word per clear and one line per skip, with no ids: `release`,
  `changed`, `limit`, `off`, and `left` for shown marks that go any other way (a successor,
  the user's clear, the brain's removal, a failure, a lost session).

#### The shell's reports

The presence makes each call from one file, `presence/marks.rs`, and keeps one thing of its
own for it: `voice.watched`, the hold whose release the watch was last told of, with its run
once named. It is apart from `voice.pending`, which is gone by `Answering` while the brain's
word on the screenshot can still come. Every report but the release can come twice and
changes nothing the second time; the release is made once, immediately before its
`ScreenRelease` is written. A lost session forgets the watched hold.

| Call | From | When |
|---|---|---|
| `screen_changed` | `recognize_voice` (`voice.rs`); `escape` (`escape.rs`) | Every recognized hold, once the brain was told of it; every press of Esc, before anything else that press does. When the marks it takes are a running answer's, the same press stops that answer too, after it cancels a pull or ends a selection. The hotkey's press (`native_escape`) goes through `escape` whenever marks are up, so a hold that is still pending when its first mark shows loses its marks at the press that cancels it |
| `set_display` | `show_display`, at each release and from `display_changed` (`stage.rs`) | The primary display's origin, size and DPI in physical pixels, as a hold's line reads them |
| `screen_released` | `release_screen` (`voice.rs`) | Only when sources are installed and the release still owns its input and lease. Before that hold's `ScreenRelease` is written, with `Runs::newest_run` and the physical talk modifiers still down at key-up (`gesture.rs`) |
| `screen_dropped` | `release_screen`; `HoldScreen` in `link.rs`; `end_voice`; `run_state` | The `ScreenRelease` couldn't be written; the brain's outcome is anything but `Screen`; the hold ended with no run; a state of the hold's run arrives fenced off by Esc or a delete |
| `screen_run` | `run_state` (`link.rs`) | The first `RunState` whose origin is the watched hold |
| `run_ended` | After `run_state` and after `RunEnd` | Once, when `Runs::take_ended` gives the run whose terminal state and `RunEnd` are both in |
| `screen_off` | `save_show_screen(false)`; `ScreenHolds::Off(TurnedOff)` | The box is unchecked, saved or not; the brain says the setting is off |
| `marks_skipped` | The dock's screen line | "Marks skipped: your screen changed", only while the answer on screen is the skipped run's and no "Screen not included" line shows |

After a report the scene watchdog is set to the presenter's deadline again, since a release, a
name, a drop and an end each move the watch's limit. A report that cleared nothing leaves the
drawing as it is.

**The order at a release** is tested as one sequence of what the sources and the brain were
told: the sources' start, then `ScreenRelease`. An input before the start is older than the
picture and isn't seen. What it set off can still reach the screen after the picture (a click
whose page lands late), with no later event to see, and the order can't close that.

### Bounded visual replacement

`ScenesReplaced` ends old semantic bindings and tombstones their ids immediately. The UI-owned
shared `Frames` bank moves up to four sampled frames, their caches and required layout/view
owners into one retirement attempt. Those pictures never resample, animate, accept input or
acknowledge old steps. Survivors plus outgoing pictures retain scene order; the incoming target
does not paint beside them. Its first current sample with items atomically replaces the outgoing
set, including a zero-alpha or zero-length entrance pose. Waiting for positive ink would prevent
the first paint from starting that entrance's clock.

The frozen owners remain charged against combined logical object/work caps and the unchanged
64 MiB presenter residency allowance, including fixed staging and returned owners. If a new
admission, preparation or activation would fit only without retirement, the bank relinquishes
its frozen owners through the existing dropper and continues the ordinary replacement. It never
adds a new capacity refusal. A refused activation does not release another replacement's frozen
picture. A stage change releases the frozen pictures too: they keep their poses on the old stage,
so they go rather than show displaced. Worker answers and physical dropper retention remain
separate from that presenter allowance. At most four frames are selected, never outgoing plus
incoming.

One watchdog deadline, 250 ms from marker processing, releases the visual hold without failing
the newcomer. Continuations do not reset it. After handoff the successor epoch is guarded only
until first paint or that original expiry; structurally empty prefixes can advance. While that
epoch is guarded, its ready head is excluded from activation wakes; future view wakes and the
absolute expiry still schedule normally. A second replacement disposes the first attempt.
Stop includes an unbegun successor in the existing
pending zero-cut membership; clear remembers its id before disposing the bank. Either can drain
late commits without recreating old ink. Any successful thread deletion flushes retirement,
including an unrelated deletion, and immediately synchronizes visibility and the watchdog;
ordinary successor removal, terminal failure and disconnect
also dispose it. Retiring paint failure is local disposal, not an old-scene failure. No retiring
owner is persisted or recovered, and genuine empty/failure host recreation remains unchanged.
Header, admission-expiry, sample, paint and host-show refusals use the content-free `SceneFailed`
clear instead of an explicit user clear. The brain derives replacement-loss feedback from the
committed scene, so neither an unbegun successor nor a recovered owner needs the shell to guess
its original run. That run then owns the loss until it can no longer repair it (runs.md).
Whole-scene refusals ignore unknown or gone ids and clear only their live target; they never
cancel unrelated newcomers as an explicit user clear does.
Esc without a known run disposes the visual hold without inventing a run id; pending typed
cancellation and later named runs still use ordinary fencing.

### Serialized activation and first-paint acknowledgement

Each scene owns one adoption clock, 64 fixed lifetime segment-end slots and its installed
generation/run/index/once-state. Recovery seeds only kept activated anchors at zero and
does not invent a live run. Continuations preserve the origin and surviving anchors. Now
still follows predecessor activation; Speech waits for its predecessor's end; After
uses the named kept step's end plus its offset. Actual late activation sets the end,
with saturating `u64` arithmetic rather than wire-duration or frame-delta limits.

Presence advances ready heads before sampling. The consume transaction records the actual
committer, and the charged returned guard drops before effect dispatch, even on a
post-install pump error. Residency failure is terminal. Both numeric and Instant sampling
use the same reserved frames; Outstanding cuts freeze each scene at its last sampled time.
The drawing's frame loop, on the dock's window, supplies motion demand (a dock that fails
closed stalls it; see frame-rate.md), and one existing
watchdog tracks preparation, recovery and future scene wakes. Static rest has no polling
timer or animation callback.
Advance, sample, demand and resting-wake selection share the same Instant, including
nested effect dispatch. The frame callback retains that sampled demand until its rest
decision, so a crossed endpoint or delayed appearance receives its catch-up sample even
if registration happens after the boundary. Absolute origin-based wake identity and checked
overflow handling remain unchanged.

Paint records only fixed scene/epoch/bound numbers, after successful shown/nonempty painting.
A persistent owner-held pending flag coalesces one weak-owner `App::defer`, kept through
hide, cut and reconnect until that callback clears it. No step or content is captured.
Outside paint and the Frames borrow, the callback processes failures first, verifies the
current host and connection, then `take_shown` revalidates the current epoch, activated bound
and installed once-state. A refused control ends the connection. Hidden, empty, failed,
revoked or superseded observations cannot acknowledge; visibility-only epoch changes never
reset an already acknowledged activation. Skipped semantic retirement fabricates no paint.

`Frames::paint` and `Frames::paint_with` walk the same frames in the same order. `paint` is the
overlay's: it records each painted bound inside the call and logs a frame that fails to paint.
`paint_with` is for a painter that finishes on another thread. It hands that painter a
`PaintTicket` per frame: the scene, its frame epoch and sampled bound, whether the paint can
count (live, on a shown overlay, with something to paint) and, for a frozen picture, the
retirement's expiry as `hold_until`. `Drawn::Now` records the bound inside the call, as `paint`
does; `Drawn::Later` records nothing until the owner hands the ticket back. `paint_with`,
`presented` and `mark_failed` log nothing, because the log's writer takes a lock, so their
caller logs a failure outside its paint. `presented` records the bound only for a counting
ticket whose scene still has a live, unfailed slot at that epoch, so a frozen picture's ticket
never counts. `mark_failed` marks the live slot with that scene and epoch, or else the frozen
picture with them, and `paint_failed` clears it as usual: a late failure for a picture frozen
since it was painted retires only that picture. A view replacement, a slot reset and a hide each
start a new epoch from one counter that a reconnect doesn't reset, so the epoch fences an answer
about an older view, showing or connection. It doesn't change on a Stop or a re-placement, nor
on a cut that keeps the drawing, adds no cut to its history, leaves the same steps activated and
finds the view at rest at the time its Stop froze it; any other cut either rebuilds the view
under a new epoch or removes the scene. A hide leaves frozen pictures alone. So a caller checks
its own connection, host and submission fence before it hands an answer back, and the epoch is
the last check, not the only one. A re-placement moves a live picture under the same epoch, and
it can come from the overlay's placement call or from an activation or cut that moves a kept
peer. So a caller also drops a failure that depended on where the picture was placed, such as a
label that would be clamped or a pose over budget, when the picture was re-placed since the
paint, by any path. A failure that doesn't depend on placement still applies, and a presentation
earned before a move still counts. `Frames::placements` counts those re-placements, one per
pose placed again in place, so the caller notes the count with each paint. A sample or an
adoption doesn't move it, and an activation or a cut moves it only when it places a kept peer
again.

A painter reads two more things from the frames it already borrows. `Frames::on_screen` names
the scenes a shown overlay paints now. `Frames::swap` answers the waiting replacement as plain
data: the successor, the scenes whose pictures were frozen and the retirement's expiry. It
answers from the replacement through the handoff, which drops the frozen pictures but not their
names, until the successor's first paint, the expiry or a discard. A scene replaced with nothing
sampled, an empty or failed frame, or a screen scene froze no picture and isn't named, a frozen
picture that fails leaves it, and with none named there is no swap.

With [drawing timing enabled](input.md#offline-drawing-timing), the shell saves a QPC
stamp at the first successful paint for that scene, epoch and bound. It reports the
stamp only when the presenter accepts the same sample for the live step. A paint
receipt does not establish when the display presents that sample.

An entrance starts at its first paint, not at consumption. A newly activated frame keeps its
first sample with something to paint until a shown overlay paints it, and later samples leave it
unchanged. While that frame is still empty after its first sample, it is sampled no later than
`SceneView::first_appearance`, so a late wake for a delayed, word-timed or delayed-parent object
keeps that object's initial pose rather than a pose part-way in. The callback then calls
`begin_painted` with its observation instant: the step's objects, tracks, spin, deadline and
segment end move by the time since the kept sample, so the entrance runs its authored duration
from the observed paint. Other scenes, carried tracks and the scene clock keep their times. The
callback samples at that instant and rearms the drawing's frames if anything moves, since the
staged clock may have run out first. Stop latches the kept sample's time, so Esc before the
first paint reveals only what that sample finished; a cut, clear, newer activation or disconnect
drops the pending start with its frame epoch. A step activated before its predecessor's first
paint begins only its own entrance.

The callback does not poll or rearm from unchanged paints. Its Box, effect-deque growth,
control serialization/outbox work and retained owner state remain application costs requiring
explicit measurement and bounds, not framework/cold exclusions. This CPU paint observation
does not prove native visibility or presentation under occlusion.

Live current-connection preparation and motion retain their actual Stop token
after provider Done and paint acknowledgement. Esc keeps selection and pull cancellation
precedence, but invokes Presenter Stop even if the placeholder `Runs::stop` returns None;
the next focused Esc clears through the existing scene path. Halting revokes live identity,
not physical worker ownership: late answers must still release their real slots and payloads.

## Incremental drawing input

`Tokenizer::next(&mut rest)` consumes a delta through at most one closed record
and leaves the exact unconsumed suffix in `rest`. Parse its borrowed bytes into
an owned `Record` before awaiting persistence; the next call clears and reuses
the same buffer. There is no callback, record queue or accumulated-text reparse.
Drain each supplied delta until `None`, then provide the next delta. At EOF call
`finish`: a missing record close or envelope tail is `Truncated`.

The outer object must contain exactly one `records` key and an array of record
objects. Escaped spellings of that key work; a repeated or additional key is text
after the records, below. A leading byte-order mark (BOM) is rejected, and so is invalid UTF-8
outside strings before the records array closes; after it, that is text after the records.
Whitespace, nested objects/arrays, JSON number/literal syntax, split UTF-8,
escapes and paired UTF-16 surrogate escapes are handled incrementally. Duplicate
fields inside a record remain the typed parser's responsibility.

The tokenizer counts bytes before buffering: at most 512 KiB for the whole
envelope and 32 KiB from each record's opening brace through its closing brace.
Surrounding array whitespace is charged only to the drawing. Container depth is
at most 16, including the envelope object and records array. One 32 KiB buffer is
allocated at construction; scanning and record delivery allocate nothing further.
`Malformed { at }` reports the zero-based drawing byte offset of the first invalid byte.
Every syntax, size, depth or truncation error is terminal. There is no newline
resynchronization. Earlier records may already have been emitted, so callers retain
their committed prefix. Once the records array has closed, any byte but whitespace or the
envelope's one closing brace is `AfterRecords` rather than `Malformed`: every record before
it was whole, and the bytes after it are never buffered or read as records.
Tokenizer and closed-record Debug formatting never prints buffered bytes.

`parse_draw_record` adds the tool's closed 2D ingress to `parse_record`: it rejects
non-overlay `begin` surfaces, uses the shared runtime 3D refusal predicate, and rejects a
present `set[].info`, even null. The general scene decoder remains capable of reading
inline and stored 3D records. Complete draw-tool calls preflight every record before
sending any of them to admission; the tokenizer's general streamed-prefix behavior above is
unchanged.

### Tokenizer measurement method

The `measure_tokenizer` benchmark uses a 512 KiB drawing with 21 typed-valid
records: a begin, a step creating 64 text objects, 18 steps updating their
400-character text, and an end. Trailing whitespace fills the exact drawing cap.
It runs five warm-ups and 64 timed drawings for each of 40-byte and 4 KiB deltas.
Reported MB/s uses decimal megabytes; ns/delta includes draining emitted records.
Fixture construction and initial buffer allocation are outside the timed region.
A separate thread-local counter checks allocation, zeroed allocation and
reallocation, including an instrumentation sanity test; it observes only the
calling test thread. Main had no drawing tokenizer, so the before baseline is
“none,” not an invented speedup.

The [offline drawing timing gate](input.md#offline-drawing-timing) measures a
separate path through the presenter. Its opt-in observer can see when prep enters
the ready window, when the activated view and cache are installed, and which
scene epoch the presenter accepted as shown. It also reports the narration and
entrance lengths separately; those observations do not change which clock wins.

Build the release tests below normal priority before acquiring the shared
measurement lock. On Rez, after 30 seconds without cargo/rustc, run at normal
priority with the lock held:

```text
nice -n 10 cargo test -p kumochi-scene --release --no-run
cargo test -p kumochi-scene --release -- --ignored --nocapture --test-threads=1
```
