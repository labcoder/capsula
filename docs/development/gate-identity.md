# The gate identity

The gate tools (`cold-start`, `gate-session`, `hover-gate`, `measure-gate`, `hold-gate`,
`draw-timing`, `bench idle`, `slice2-gate` and `live anthropic-key`) start real
Kumochi processes on the developer's machine. Separate folders isolate files only: anything named
by the product identity (the pipes, the instance capability and Credential Manager names) follows
the build, not the environment.
So these tools run a third identity, `Kumochi Gate`, chosen when the binaries are built, and
never the installed `Kumochi` or the developer's `Kumochi Dev`.

A Gate build takes its profile folders from the override pair, `KUMOCHI_GATE_LOCALAPPDATA` and
`KUMOCHI_GATE_APPDATA`, both set to existing folders below the real Local AppData, or else from
the Known Folders. Its Claude Code base and staging folder follow the same local root, so an
overridden run writes nothing to the real `Kumochi Gate` folder. It refuses one variable alone,
and a `LOCALAPPDATA` or `APPDATA` redirected without the pair, which is how a launcher from before
the override would isolate it. Debug builds honour the same pair; release builds without the
gate identity never read it. The resolver is described in [architecture](architecture.md).
Fresh Windows authorities use a nonsecret host anchor in `Kumochi Gate Host Anchor` under the
real Local AppData Known Folder. This stable, edition-specific sibling is outside all launch
overrides and is never removed by gate cleanup.

## The three identities

| | Release build | Debug build | Gate build |
|---|---|---|---|
| Data and settings folder | `Kumochi` | `Kumochi Dev` | `Kumochi Gate` |
| Credential service | `Kumochi` | `Kumochi Dev` | `Kumochi Gate` |
| Instance service | `Kumochi instance` | `Kumochi Dev instance` | `Kumochi Gate instance` |
| Pipe and mutex prefix | `kumochi` | `kumochi-dev` | `kumochi-gate` |

- `kumochi-protocol`'s `gate-identity` feature selects `ProductIdentity::GATE` as `ACTIVE` in either
  profile. With it off, every constant is what it was, so nothing a user runs changes.
- The feature is enabled on the command line only: never in a manifest, as a default, or by another
  crate. If a manifest enabled it, feature unification would turn it on for every workspace build,
  and a plain `cargo build --release` would ship the gate names, moving users' data, credentials
  and pipes. `identities_preserve_stored_names_and_profile_aliases` asserts that `ACTIVE` is Dev or
  Release with no feature check, so CI's `cargo test --workspace` fails if a manifest or
  `--all-features` turns it on.
- A gate build is never shipped. There's no packaging task yet; the one that comes must refuse the
  gate identity. The brain and the shell log their identity (the data folder's name) at start, and
  `cold-start` and `gate-session` write it into `identity.txt`.

## Starting a gate tool

Each tool refuses unless it was itself built with the feature:

```bash
cargo run --release --package xtask --features kumochi-protocol/gate-identity -- <task> [<arguments>]
```

`slice2-gate` builds a debug brain whatever xtask's profile, since only a debug brain plays
fixture scripts.

Without `--prebuilt`, a tool builds its own images in `<target>/gate/{debug,release}`.
`bench idle --baseline <checkout>` builds older Gate source in `<target>/gate-baseline`.
Every image a gate tool launches, built or prebuilt, must carry its startup marker, the Gate
edition and both override names, `KUMOCHI_GATE_LOCALAPPDATA` and `KUMOCHI_GATE_APPDATA`. The
edition, `kumochi-edition-gate`, is a field of the line the shell and the brain log at start, and
only a Gate-identity build carries it: every build compiles the Gate service name for comparison,
so that name can't tell a Gate image from an ordinary debug one. An image that names the Release
service is refused too.
An image from before the override would follow `LOCALAPPDATA`, which the tools no longer set, so
it is refused before launch: a `--baseline` checkout can't predate the override. `slice2-gate`
checks its brain this way, and its xtask copy by the gate identity it refuses to run without.
These forms can start Cargo even on a warm cache; don't use them in a no-build timing hold.

### Prebuilt idle and cold-start

Build the driver and both images with the Gate features together, from the final checkout.
The shell's `gate-recorder` feature keeps `--input-diagnostics` and `--gate-observer` in it.
Do this outside the timing hold, in the admitted owned target directory. Record the source
and SHA-256s of those three files; do not use or hash-pin installed or Dev binaries here.

```bash
cargo build --release --locked --offline --target-dir "$target"   --package xtask --package kumochi-shell --package kumochi-brain   --features kumochi-protocol/gate-identity,kumochi-shell/gate-recorder
sha256sum "$target/release/xtask.exe" "$target/release/kumochi.exe" "$target/release/kumochid.exe"
```

After verifying the driver hash, run it directly in the assigned quiet window. For cold-start,
retain stdout and stderr in a new absolute `*-session.txt` as usual. Use the recorded shell and
brain pins in that order, not hashes taken from a different build for this invocation.

```bash
"$target/release/xtask.exe" bench idle --prebuilt "$shell_sha" "$brain_sha"
"$target/release/xtask.exe" cold-start "$transcript" --prebuilt "$shell_sha" "$brain_sha"
"$target/release/xtask.exe" hold-gate "$transcript" --prebuilt "$shell_sha" "$brain_sha" [--speech ...]
```

For `hold-gate --speech`, add `kumochi-brain/gate-fixture` to the build's features. It reads
`ChatGPT` ready with no account, so a hold is admitted and its microphone opens, and it fails
every run at once without sending anything ([runs](runs.md#the-fixture-engine)). The brain doesn't
compile it without the gate identity, so no Dev or release build can carry it, and `hold-gate
--speech` refuses a prebuilt brain that doesn't log `gate fixture engine active`. Build it into a
separate target from the images other gate tools measure. The fixture itself sends nothing, but it replaces only `ChatGPT`'s engine: the rest of the brain is as online as any Gate build's, so a Gate profile with a saved key or sign-in still reaches those accounts. The Listening row is offline only because its run has a fresh profile with no account.

The release Gate driver verifies both sibling executables before admitting the run. It then
copies them into the run's own folder, verifies the copies, and launches only those copies
with the same job and isolated app data as the built forms. At both points it checks the
SHA-256 pins and looks for each app's startup marker, the Gate edition and both override names
in the image, rejecting the Release service name. Those strings catch accidental mix-ups,
but don't prove the build profile or attest an arbitrary binary. A debug Gate image may pass;
use the recorded hashes from the intended release build. Missing, changed or mismatched images
fail without a fallback build or launch. The receipt records `build_seconds=0.0`.
This mode can't also build a `--baseline` checkout. Copying the images doesn't make the
cold-start result a cold executable-cache measurement.

### Prebuilt offline drawing

Build the replay fixture outside the assigned quiet hold. Enable Gate identity only on
the command line; the two replay features have no default and don't enable Gate identity.
The shell's replay feature turns on its `gate-recorder` feature too.

```bash
cargo build --release --locked --offline -p xtask -p kumochi-shell -p kumochi-brain   --features kumochi-protocol/gate-identity,kumochi-shell/gate-draw-replay,kumochi-brain/gate-draw-replay
"$target/release/xtask.exe" draw-timing "$transcript" --prebuilt "$shell_sha" "$brain_sha"
```

For a narrated trial, add `--narrated <fps> <models-dir>` before `--prebuilt`, where
`<models-dir>` holds an installed `spoken-replies` folder. Run it at 144 and at 60, then
summarize each cap's trials on their own, as
[narrated drawing timing](input.md#narrated-drawing-timing) describes. The 60 cap leaves a
144 Hz display at 144 Hz and draws at 48 fps:

```bash
"$target/release/xtask.exe" draw-timing "$transcript" --narrated 144 "$models" --prebuilt "$shell_sha" "$brain_sha"
"$target/release/xtask.exe" draw-timing summarize "$run144a/skew.txt" "$run144b/skew.txt"
"$target/release/xtask.exe" draw-timing summarize "$run60a/skew.txt" "$run60b/skew.txt"
```

Record and verify the three same-build image hashes as above, including the driver.
The result still ends at [accepted overlay paint](input.md#offline-drawing-timing);
the replay uses no provider and this command doesn't match presents.

Gate commands that build their own images strip `CARGO_MANIFEST_*`
and `CARGO_PKG_*` so the parent's `cargo run` environment doesn't invalidate ring's cache.
Real input changes still rebuild: in particular, the build ID follows HEAD's reflog.

## What a run does

```mermaid
flowchart TD
  A[gate xtask] -->|refuse unless the gate identity| B[take the gate-run lock]
  B -->|refuse while any kumochi.exe or kumochid.exe runs| C[hold a kill-on-close job]
  C --> D[build Gate images or stage verified prebuilt copies]
  D --> E[launch with the run's own folders, Claude Code off]
  E --> F[clean up, on success and failure]
```

1. **One at a time, in a new folder.** A run holds an exclusive lock on
   `kumochi-gate-run.lock` in the system's Local AppData (beside, never inside, `Kumochi Gate`)
   until it ends. It holds every folder from the volume root down to Local AppData first, and
   opens the lock without following a link: a link or a hard-linked file there is refused and left
   as it is. The lock is two bytes far past the file's line, so a process the run starts can still
   read the line: one the run holds from start to end, and one it takes only once it has written
   its own line, after any recovery. A process the run starts is admitted only while that second
   byte is held and the line names its root and run id. It checks the byte with a shared lock, so
   two checks at once can't mistake each other for a published run. It refuses while any `kumochi.exe` or `kumochid.exe` runs, of any identity. Two gate runs
   would share the gate pipes, and the shell's hotkey, raw input and tray icon belong to the
   Windows session, not the identity.
2. **Nothing outlives it.** The run puts itself in a kill-on-close job that forbids breakaway, so a
   shell a brain relaunches, or a brain a shell starts, ends with the run.
3. **Its own folders.** Every launch gets its own `local` and `roaming` folders under the run's
   root, passed as `KUMOCHI_GATE_LOCALAPPDATA` and `KUMOCHI_GATE_APPDATA`. The tools leave
   `LOCALAPPDATA` and `APPDATA` as xtask got them, and a Gate image ignores them once the pair is
   set. A launch's profile files land there, its session lock, Claude Code lock, shell instance
   lock and logs included, and `roaming\Kumochi Gate\config.toml` says `[claude_code] enabled = false`, so the
   brain runs no `claude.exe` and reads no Claude Code policy. It also says `onboarded = true`: a
   gate launch isn't a first-run test, and onboarding's window would take the foreground. The brain logs `Claude Code
   setting enabled=false` at start, so the run's own brain log shows it.
4. **Cleanup.** At the end, success or failure, the run first ends every process still in its job,
   by the job's own list of process ids, whichever process started it, and waits up to 10 s for
   them to exit. A product process outside the job, such as the owner's own Kumochi, is never
   touched. If one of the run's processes still runs after that, the run deletes nothing and says
   so, naming the processes; they end with the job when xtask exits, and the next gate run deletes
   what they left. Otherwise the run:
   - deletes the gate's staged and saved Anthropic key names, `anthropic-key-staged.Kumochi Gate`
     and `anthropic-key.Kumochi Gate`. A failure on one doesn't skip the other; it's named, and
     the run's folder stays so the next run tries again;
   - reads each launch's own `credentials.db`. For a legacy authority it deletes the recorded
     `Kumochi Gate/gen/<kind>/<generation>/<n>` names (chunks 0 to 63), never by prefix or wildcard.
     For a v6 authority it deletes no generation targets: this tool can't prove the original
     authority's custody. An unreadable authority or a v6 authority with cleanup still owed keeps
     its files and generation inventory, and the run fails naming the launch. A fresh v6 launch
     or one with only settled records can be removed normally. A failed run keeps its folders
     with the product logs for recovery;
   - deletes `capability-<session>.Kumochi Gate instance` by its exact name.

   No files outside the run's root are deleted. Claude Code's lock and the speech staging folder
   land in each launch's `local` folder, so a run makes no `Kumochi Gate` profile folder in the
   system's Local AppData and leaves one it finds there alone, along with the separate host anchor.

A run creates its root folder, `<task>-<time>`, in `kumochi-gate-runs` in the system's Local
AppData, beside the lock. It first holds every folder from the volume root down to Local AppData
and admits `kumochi-gate-runs` under them: it is created owner-only when missing, and an existing
one that is a link or that someone else may change is refused, never followed. The root itself is
created owner-only and exclusively, so a folder already there is refused. The run keeps these
handles until it ends, and its per-run files are under that root. A run that keeps a
transcript (`cold-start`, `gate-session`, `hover-gate`, `measure-gate`, `hold-gate`, `draw-timing`) keeps its evidence in the
transcript's own new folder, and only the launches' data under the root. The run writes a new
random run id into the root's
`gate-run` file, and names both in the lock file, as one line ending in a newline, until it has
cleaned up. If a run is interrupted (Ctrl-C, a killed xtask, a panic, or one of its processes
still running after cleanup ended it), the next gate run attempts the same cleanup before it starts.
If custody can't be proved, the kept launch still needs attention. The instance entry goes at the end of that next
run. Recovery starts only when the lock's line is whole, the folder it names sits directly in
`kumochi-gate-runs` and passes the same checks, opened without following a link, and only then
the folder's `gate-run` holds the same id; nothing is read at a folder before it passes. Anything else, such as a lock cut short, a folder without that id, or one
outside `kumochi-gate-runs` or behind a link, is refused with a message naming the lock and the folder, and then nothing is deleted. A
recovery that starts and then keeps a launch (for example, its authority is unreadable or has
unproved custody) still cleans up other launches that pass the same checks and names what it kept.
Keep the refused launch's inventory. Only the original authority can prove which v6 entries it
owns; do not delete entries based on the shared `Kumochi Gate/gen/...` prefix. Delete the lock only after a
refusal that names a folder no gate run made, or one outside `kumochi-gate-runs` or behind a link;
that folder is kept for you to check.

The gate identity never signs in: the `live` checks refuse anything but the dev identity, and no
gate tool has a path that stores a credential.

## What it still shares

- The pipes and the instance capability are named by identity and Windows session and ignore the
  environment. A gate brain can't meet a dev or release brain there, but two gate runs would, which
  is why one runs at a time.
- `kumochi-gate-runs` and the run lock in the system's Local AppData, which hold only gate runs.
- The Gate host anchor in non-roaming Local AppData, independently of each launch's profile.
- Credential Manager as a store, under the gate's own names only.
- The installed `claude.exe` and the Claude Code policy reads, only if Claude Code were on; gate
  runs turn it off.
- The per-session hotkey, raw input and tray icon.

## What a gate result speaks for

A gate image is the shipped code apart from its names: the same profile, configuration and
`BUILD_ID`. But a gate run fixes three things that earlier measurements didn't:

- Claude Code is off. With no settings file, a brain runs `claude --version` and its sign-in
  status at start, so earlier numbers taken with fresh folders included that work, and `bench idle`'s
  process tree no longer holds `claude.exe`.
- The data is fresh. All launches of one run share one data folder, so `cold-start`'s first launch
  is the first start of a profile already marked onboarded (a new store and authority, the
  inline host ID), not a first-ever run, and the other nine start on warm
  data. Onboarding's own start cost is unmeasured. With ten launches, p95 is the maximum, so the first launch can
  decide it.
- `--baseline` builds that checkout's source with the current toolchain and this workspace's cargo
  configuration. It compares code under identical tooling, not the binary that shipped, and it
  can't build a commit from before the gate identity existed.

## Other systems

The gate tools are Windows-only today. On macOS, changing `HOME` cannot isolate a gate run:
folder discovery still uses the OS account's Application Support candidate. A macOS gate needs
a separately admitted per-launch fixture root, without changing the ordinary folder lookup.
It also needs the stored names (the product folder, Keychain services, socket and lock names)
from `ProductIdentity::ACTIVE`, and, for the run itself, a Keychain delete by service and
account, a process check, a kill-on-exit process group and the lock.
