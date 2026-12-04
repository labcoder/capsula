# Kumochi

A local-first desktop AI presence: a GPUI shell (`kumochi.exe`) and a headless brain
(`kumochid.exe`). Windows first. How it works inside: `docs/development/architecture.md`.

## Commands
- Build: `cargo build --workspace` (the toolchain is pinned in `rust-toolchain.toml`)
- Test: `cargo test --workspace`. Tests never touch the network. The one exception: a test may bind `127.0.0.1:0` and talk to that socket. No other address, port, host name or DNS.
- Lint: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings`
- Licenses, advisories, duplicates: `cargo deny check`
- Dev tasks: `cargo xtask help`
- CI (`.github/workflows/ci.yml`, Windows) runs fmt, clippy and tests; all must pass. Details: `CONTRIBUTING.md`.

## Layout
Every crate and folder: `CONTRIBUTING.md`. `shell-core` and `render` name no UI framework, `session` does
no I/O, dev tasks are Rust in `xtask` with no scripts in other languages, and every user-facing string lives in `locales/en/`.

## Code rules
- Names that change with the product live only in `crates/protocol/src/constants.rs`.
  Debug builds use the "Dev" names, so they never touch an installed Kumochi.
- `unsafe` only in a crate's `platform` module, one operation per block, each with `// SAFETY:`.
- No `unwrap()` outside tests. `thiserror` between modules; `anyhow` only in `xtask`.
- tokio runs in the brain only. Kumochi's shell code never uses it; a UI framework's own internal
  runtime is allowed. The shell's UI thread never blocks.
- Workspace lints live in `Cargo.toml`; silence one with `#[expect(..., reason = "...")]`.
- gpui-kit is pinned to a git revision in `[patch.crates-io]`; upgrading it is its own change.
- A module's `docs/development/` page changes in the same pull request as the module.
- A hot-path change (rendering, the pipe, stream parsing, audio) carries a before-and-after
  measurement from Rez.
- Wire: keep the control bootstrap readable for mismatch diagnosis and tags append-only by default;
  review a change to a recorded payload, its fields or nested tags, for old readers. More: `CONTRIBUTING.md`.

## Fixing a bug
- Start with a test that fails on the old code, at the lowest layer that shows the bug.
- Name the owner of the broken rule, grep its callers, and fix it there once. A guard at the
  symptom needs a reason in the PR and a `shortcut:` comment. More: `CONTRIBUTING.md`.

## Tests and harnesses
- Use what exists first: a unit test beside the code, a recorded fixture, the brain's `test_support`, the
  link fixture. A new harness or xtask task names who keeps using it and what no existing check can show.
- `#[ignore]` states what the test needs and the command that runs it.

## Commits
- Conventional Commits for commits and PR titles, `type(scope): summary`; types and style in `CONTRIBUTING.md`. PRs are squash-merged under their title.
- Commits are the owner's: no AI attribution, no `Co-authored-by` or "Generated with" lines.

## Rules that protect users
- No telemetry. Network calls are limited to the accounts the user sets up and model downloads they
  authorize. During those HTTPS handshakes, including setup, macOS trust services may fetch
  certificate status and missing chain certificates. An OS trust evaluation admitted before refusal
  or cancellation can still make those lookups; Kumochi sends no credentials or application data to them.
- Secrets live only in Windows Credential Manager: never in logs, command lines, files or the
  environment. Hold them in `Secret`, which prints `***`.
- A fresh profile's random ChatGPT host ID is not an authentication credential. It lives in the
  profile's SQLite authority and stays redacted; this does not move any secret out of the vault.
- The one exception: Claude Code's own credential file may exist only inside Kumochi's Claude
  Code folder, readable by the user and SYSTEM only. Kumochi never reads, copies or relays its
  contents, and Disconnect removes it (logout, then delete). Nothing else is exempt.
- Never log prompts, transcripts, screen text, images or tool arguments.
- Screenshots go only to the model the user chose.
- Use only the connections the user sets up inside Kumochi. Never read, copy or depend on credentials, tokens, sessions or config that other apps or the developer's machine hold (Claude Code, Codex, gh, browsers and the like).
- Clean room: nothing from HeyClicky's code, protocol, schemas, prompts, assets or identifiers.
- Kumochi is `AGPL-3.0-only`, but no one else's GPL, LGPL or AGPL code ships in it: new
  dependencies must pass `deny.toml`'s license list.
