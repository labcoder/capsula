# Contributing to Kumochi

Kumochi is a local-first desktop AI presence: a shell and a headless brain. `AGENTS.md` holds the short rules every change follows, including the rules that protect users. This page holds the detail: where things live, what CI runs, how to fix a bug, how to test, and how to change the wire. How Kumochi works inside is in `docs/development/`, starting with `architecture.md`.

## Our bar

Every design, change and review answers these seven questions, briefly:

1. **Built fresh today, would it look like this?** If not, name the better shape, then take it or file it.
2. **Cross-platform by default.** Shared code unless the OS truly requires otherwise, with OS code behind a narrow platform adapter, never in scattered `cfg` checks.
3. **Fixes change the design, not the symptom.** A fix changes the state, type, ownership or contract that allowed the bug; an `if` for the case you hit isn't one. See "Fixing a bug".
4. **Organized to pass a strict review:** clear ownership, small focused modules, and boundaries the compiler checks.
5. **The least code for the same behavior,** with no loss of function, performance, or visual and animation fidelity.
6. **Tests earn their place:** fast, behavioral, no bloat. A custom harness needs a reason the existing tools can't meet; see "Tests and harnesses".
7. **Dependencies are deliberate:** each is truly needed, and a foundational one is the best choice available. Parsers, crypto and rendering are never rewritten just to lower the count.

## Layout

```
crates/protocol/   shared data: Secret, and constants.rs (every product name)
crates/scene/      the drawing format, validator and layout
crates/brain/      bin kumochid: the headless process
crates/shell-core/ what the shell knows and decides; no UI framework in its tree
crates/render/     the drawing renderer: mesh, frame records, wgpu draw into an image; no UI crate
crates/shell/      bin kumochi: the GPUI app
crates/shell-nsh/  the NativeShell shell that will replace the GPUI one (package kumochi-shell-nsh)
crates/session/    the Mac shell-brain session: Noise handshake and records, no I/O
crates/audio/      shared signal processing for speech and capture: the streaming resampler
crates/storage/    protected filesystem operations: the application data roots and the folder check
xtask/             dev tasks in Rust; no scripts in other languages
docs/development/  how Kumochi works inside
docs/user/         how people use Kumochi
locales/en/        every user-facing string (Fluent)
THIRD-PARTY-NOTICES.md  notices for incorporated third-party source
```

## Checks and CI

The commands are in `AGENTS.md`. CI (`.github/workflows/ci.yml`, Windows) runs fmt, clippy and tests; all must pass.
- Windows release pair and installer: `cargo xtask package-windows <new-output-dir>` ([prerequisites and outputs](docs/development/release.md#windows-installer)).
- Cloud runs: `cloud-ci` PRs into main, `batch/**` pushes, manual dispatch, daily main checks.
- For a labelled PR, changes confined to `crates/shell/{src,tests}/` or `crates/shell-nsh/{src,tests}/` (including NativeShell's `theme.json` and `docs/development/shell-nsh.md`) run clippy and tests for the affected shell(s). GPUI runs its Windows vsync test too. Formatting and the workspace policy checks still run.
- CI checks both the PR's diff from the merge base and what the tested merge changes on main. Both old and new paths count on a rename. Shared code, manifests, the lockfile, workflow edits and any other path select the full suite, as do batches, scheduled and manual runs. A failed comparison fails CI rather than skipping checks.
- The full suite checks NativeShell and first light in parallel with the workspace and GPUI vsync tests. Runs on `main` execute the same tests in one job to warm the shared test cache; other refs only restore it. Deny runs for dependency, toolchain, Cargo and CI configuration changes, and on every scheduled or manual run.

## Commits and pull requests

- Commits and PR titles follow Conventional Commits: `type(scope): summary`. The type is feat, fix, docs, refactor, perf, test, build, ci or chore. The scope is a crate or area. The summary is short, lowercase and imperative.
- PRs are squash-merged under their title.

## Fixing a bug

A fix is finished when the bug cannot come back in a neighbouring form, not when the reported case passes.

1. **Reproduce it as a test** that fails on the old code, at the lowest layer that shows the bug: a parser test before a runtime test, a runtime test before a session with the app. In the pull request, say what the user or the other process saw and what should have happened. If you cannot reproduce it on your machine, say so and name the platform check that covers it. A passing mock is not proof of the native outcome.
2. **Find the owner**: the one type or function whose rule was broken. Grep every caller before you edit, and check how each shell consumes its decision. If two places enforce the same rule, say which one stays.
3. **Fix the owner, once.** Prefer, in this order: delete the special case; make the bad state unrepresentable (an enum for a boolean with a third meaning, a type for a raw value); check where the data enters (the wire, a provider stream, a file). Refusing locally is right when the input is invalid at that point.
4. **A guard at the symptom is the last resort.** The pull request says why the owner could not be fixed, and the guard carries a `shortcut: <the limit>, <when to replace it>` comment.
5. **Six shapes need a sentence of explanation in the pull request.** They are allowed; each has been a repeat bug here. A new OR-term in a condition that decides state. A tolerance constant. A sleep, a retry or a longer timeout. A raw OS error number or message outside a platform module. Sniffing bytes or a prefix of input in place of parsing it. One more call to a cleanup that every exit path has to remember.
6. **A stateful fix tests the nearest competing transition**: cancel then completion, reconnect then late credit, failed storage then retry, a destroyed host then a late paint. A refusal stays refused: send valid input after it and show that nothing changes.
7. **If this is the second fix for one symptom**, link the first and say why it did not hold.
8. **If the change adds a decision a second shell would have to repeat**, name its owner in `shell-core` and the effect the host applies. The brain, the protocol and the store keep their own decisions.
9. **A hot path** (rendering, the pipe, stream parsing, audio) carries the same workload measured before and after on Rez, the project's reference machine. Logs and errors carry kinds, lengths and counts, never content.

## Tests and harnesses

| When you need to | Use | Where |
|---|---|---|
| Check a decision | A unit test beside the code | a `#[cfg(test)]` module or `*_tests.rs` |
| Drive the brain through its loop | The brain's test support | `crates/brain/src/test_support.rs` |
| Drive the shell side of the link | The link fixture | `crates/shell-core/src/link_fixture.rs` |
| Replay what a provider or a drawing sent | A recorded fixture, secrets removed | `crates/brain/fixtures/`, `crates/scene/tests/fixtures/` |
| Run a real brain over real pipes | The `slice2-gate` task | `docs/development/slice2-gate.md` |

1. **Pick the witness first.** Name the output that matters and the bug that would fool the existing check. Use a row of the table. Another layer earns its place only by seeing a different failure: framing, persistence, real OS behavior or real timing.
2. **A new harness, fixture format, receipt format or xtask task** names in its pull request its owner, who will keep using it (or the one privacy or native contract that requires it), and why no existing check can show the failure. It bounds its time, its input, its files and its cleanup, interrupted runs included.
3. **To retire a harness**, show that the last failure only it could see still goes red at its new owner, or name the product behavior that was retired. Then remove it and its hooks.
4. **Tests are offline.** The only network fixture is a listener on `127.0.0.1:0` and its own client. No real account, credential or private capture is a fixture.
5. **Assert behavior.** Typed values, exact where the value is known. Compare Debug text only where the printed form is the contract, as in the privacy tests. An expected value is never computed by the code under test. A fake may supply input or a failure; it never produces the receipt, the stored row or the ordering the test claims to prove.
6. **One witness for each way a thing can fail on its own.** Related variants are rows of a table where the table still shows which row failed; a mode is a parameter, not a copied body. Setup that repeats becomes a shared builder.
7. **Bounds, parsers and deadlines** get the exact limit and one over, empty and truncated input, and the deadline firing.
8. **No wall-clock sleep in a unit test** when the clock can be injected. Where the timing itself is under test, say so in the test.
9. **`#[ignore]`** states the technical need and the command that runs the test.
10. **One-off drivers, timing receipts, captures and machine paths** stay out of the repository.

## The wire

Brain and shell work only as a matched pair: a session starts only when both carry the same `BUILD_ID`, which is the package version plus the commit. Four facts decide what a wire change can break.

- **The control bootstrap is read across builds.** Before the brain compares build ids on the control pipe, it decodes one of `Hello` (tag 0), `QueuedHello` (37) or `QueuedAudioReconnect` (38). It authenticates the shell, and then answers a different build with `BuildMismatch` (control-to-shell tag 1). A shell and a brain from different builds must stay able to tell each other so, including through the shell's second try with the older `Hello` after a refused queued greeting.
- **`Welcome` is not part of that promise.** `Welcome` (control-to-shell tag 0) answers a pair that matched and is never sent to a mismatched peer. Its shape has changed before. The data pipe opens after `Welcome` and checks its own greeting (`Hello` 0 or `QueuedHello` 9, then `TextMetrics` 10). Nothing promises data traffic between different builds.
- **Pipe recordings are a second reader.** A debug brain can record the pipe (`crates/protocol/src/tap.rs`, format `KTAP` version 2). The file keeps the payloads of a listed set of content-free control messages and no build id, and `cargo xtask pipe-dump <file>` decodes it with today's types.
- **A build id does not see everything.** It does not change for uncommitted edits or feature switches. Build the two programs together.

The rules:

1. Tags are append-only by default, as `docs/development/ipc.md` says.
2. A deliberate incompatible change needs the maintainer's explicit decision on the pull request. The same pull request updates the IPC page and its tests, and shows that a mixed pair is still refused with a readable mismatch.
3. An incompatible change to a recorded payload, including one of its fields or nested tags, either keeps a decoder for the old shape or raises the recording's version so that an older file is refused before it is decoded. A recording format the change does not touch is not raised.
4. No tag test is deleted to make a change pass.
