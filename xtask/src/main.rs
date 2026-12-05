//! Kumochi's dev tasks, run as `cargo xtask <task>`. Dev tasks live here, in Rust, not in scripts.
#![expect(
    clippy::print_stdout,
    reason = "a command-line tool's output is its stdout"
)]

use std::fs::File;
use std::io::BufReader;

use anyhow::{Context as _, Result, bail};
use kumochi_protocol::constants::PIPE_TAP_ENV;
use kumochi_protocol::tap;

#[cfg(windows)]
mod bench;
mod check_core;
mod check_platform_cfg;
#[cfg(windows)]
mod gate;
#[cfg(windows)]
mod hermetic;
#[cfg(windows)]
mod live;
#[cfg(target_os = "macos")]
mod mac_bundle;
mod notices;
#[cfg(windows)]
mod package_windows;
#[cfg(windows)]
mod platform;
#[cfg(test)]
mod scratch;
#[cfg(windows)]
mod session;
#[cfg(windows)]
mod slice2;
#[cfg(windows)]
mod stage_nsh;
mod vendor;
#[cfg(windows)]
mod voice_assets;

// As the gate identity, a test would drive the real gate tools, their run lock and folders in the
// real Local AppData, so a test build with that feature doesn't compile.
#[cfg(test)]
const _: () = {
    let active = kumochi_protocol::constants::ProductIdentity::ACTIVE
        .instance_service
        .as_bytes();
    let gate = kumochi_protocol::constants::ProductIdentity::GATE
        .instance_service
        .as_bytes();
    let mut same = active.len() == gate.len();
    let mut at = 0;
    while same && at < active.len() {
        same = active[at] == gate[at];
        at += 1;
    }
    assert!(
        !same,
        "xtask's tests never run as the gate identity: drop kumochi-protocol/gate-identity"
    );
};

#[expect(clippy::too_many_lines, reason = "the task list is one string")]
fn usage() -> String {
    #[cfg(target_os = "macos")]
    let mac = format!("{}\n", mac_bundle::USAGE);
    #[cfg(not(target_os = "macos"))]
    let mac = String::new();
    format!(
        "usage: cargo xtask <task>

The gate tasks (cold-start, gate-session, hover-gate, measure-gate, hold-gate, bench, slice2-gate) run only
as the gate identity, never as Kumochi or Kumochi Dev. Unless explicitly prebuilt,
they build the images they launch:
  cargo run --release --package xtask --features kumochi-protocol/gate-identity -- <task>
See docs/development/gate-identity.md.

tasks:
  cold-start <path-session.txt> [--prebuilt <shell-sha256> <brain-sha256>]
                    approved input-free ten-launch cold gate; create-new redirect
                    stdout and stderr to this file; separate from owner Ready session
  gate-session <path-session.txt>
                    approved final-main gate; stdout and stderr must already be
                    redirected create-new to this file; one real Ready click,
                    one persistent fixture, at most one hour, no input retries
  hover-gate <path-session.txt>
                    the hover phase alone, same redirect rule; injection opens only
                    after ten minutes with no input on Rez, then the quiet second
  measure-gate <path-session.txt>
                    gate-session's measured phases with hover-gate's opener;
                    no Ready and no feel verdicts
  hold-gate <path-session.txt> [--prebuilt <shell-sha256> <brain-sha256>] [--speech <models-dir> <natives-dir>]
                    hover-gate's opener; AltGr row, --speech adds Listening with the microphone
  draw-timing <path-session.txt> [--narrated <fps> <models-dir>] [--prebuilt] <shell-sha256> <brain-sha256>
                    one offline paint timing trial (90 s plus teardown); --narrated speaks it at a
                    frame cap into skew.txt, and draw-timing summarize <skew.txt>... adds trials up;
                    --prebuilt: release Gate replay builds, else Debug Gate; pinned same-build pair;
                    create-new redirection; no input, PresentMon, Cargo, sign-in, or service requests
  input-fixture     internal bounded separate-process EDIT/Ready fixture
  input-quiet <seconds>
                    observe raw input on a hidden window for 1..120 seconds;
                    class, motion and marker only; no keys/text or injected input
  bench idle [--duration 1..60] [--baseline <checkout> | --prebuilt <shell-sha256> <brain-sha256>]
             [--panel | --onboarding] [--paint-check]
                    release idle CPU/private bytes on Rez (default 60s)
                    refuses existing product processes; normal-priority launch,
                    30s settle, GetProcessTimes + private bytes, bounded autoquit;
                    --paint-check runs a separate instrumented dock check, current shell only;
                    CPU is percent of one core, not the whole machine;
                    three 2s saturated-thread trials calibrate the highest cycle rate
                    before launch; cycles CPU is the gate, GetProcessTimes stays beside it
                    baseline builds that checkout's images and closes its own shell window
                    prebuilt verifies sibling release Gate images and never starts Cargo
                    panel opens the current shell's panel before settling, without input
                    the current shell must paint no dock frame from the settle to Quit
  bench render      the renderer's hand-over measurement in release on the default adapter:
                    direct present, thread-less turn and stage thread, paced at the refresh
  bench painter     the painter's owner-thread measurement in release: recording alone
                    against paint and take with a fake stage, paced at the refresh
  bench memory      the drawing device's memory in release on the default adapter beside a
                    shader device: committed, working set and GPU bytes across a host's life
  live account      print only the dev brain's non-secret account state; never signs in
                    or sends a model request; refuses while any product process runs
  live signin       sign the dev brain in to its account: the brain opens the browser,
                    and only the account's state is printed; refuses while any
                    product process runs; needs the owner at the desk
  live claude-signin [--disconnect]
                    sign the dev brain's Claude Code in: its own sign-in runs in a
                    console the owner answers; --disconnect signs it out and deletes
                    Kumochi's folder for it; only the view's state is printed; refuses
                    while any product process runs; needs the owner at the desk
  live claude-question
                    three Claude Code questions on the dev brain's own Claude Code sign-in,
                    capped in code; no ChatGPT or Anthropic key model request; prints
                    counts, lengths and yes or no only; refuses while any product
                    process runs; run only when the Captain starts it
  live anthropic-key
                    the Anthropic API key end to end on the owner's two keys, as the gate
                    identity: the owner pastes both keys and types the printed prompts; at most
                    three model-list GETs and three Messages POSTs in fixed per-launch slices
                    that are never refunded; stops at the first unexpected state; run only on
                    the Captain's go with the owner present (cargo run --release --package xtask
                    --features kumochi-protocol/gate-identity -- live anthropic-key)
  live anthropic-key quiet
                    only that check's last launch: the gate shell and brain with no key and
                    both key budgets at zero, quiet for 30 seconds, then quit; sends nothing
                    and leaves the ledger alone; opens the gate shell's window for about a
                    minute, so run it only when the desktop is free and its owner has agreed
  live catalog-provenance
                    one model-list request with the dev account's saved session, never
                    renewing it; writes target\\live\\<time>\\catalog-provenance.json with
                    only approved keys and closed words; exits 10-19 having sent nothing;
                    refuses while any product process runs
  live screen-focus [--budget N]
                    compare seven synthetic screen questions on the Dev ChatGPT connection;
                    dry by default, at most 30 requests with explicit approval and budget;
                    metrics only, no captured screen; refuses while any product process runs
  slice2-gate       the slice 2 gate: the real brain with fixture scripts, driven
                    over its real pipes by a scripted client; no input; refuses while
                    any product process runs
  stage-nsh <folder>
                    as the gate identity (the command above): build a debug Gate
                    kumochi-nsh and brain and copy them into the new folder as kumochi.exe
                    and kumochid.exe, the names a later link needs; launches neither and
                    removes nothing: a failed copy leaves the folder and says so
  check-core        fail if kumochi-shell-core has a dependency off its list, a UI framework in
                    its tree, test support in a shipped binary or a test gate the shell's tests
                    could miss, and lint kumochi-render's stage side; CI runs it
  check-platform-cfg [--list | --base <commit>]
                    refuse new plain OS cfg gates outside product platform modules
  check-vendor      fail unless every crate in vendor/ is what Cargo.lock builds;
                    CI runs it so a GPUI bump can't silently drop a vendored patch
  notices [--check] generate or check the third-party notices for the shipped Windows build
  package-windows <new-output-dir>
                    build the Windows x64 release pair and unsigned installer with NSIS
  voice-assets link <models-dir> <natives-dir>
                    verify the voice models and native runtime already on this machine
                    against the manifest, then hardlink them into the dev models folder
                    and beside target\\{{debug,release}}\\kumochid.exe; never copies or downloads
{mac}  pipe-dump <file>  decode a pipe recording; a debug brain writes one when
                    {PIPE_TAP_ENV} names a file
  help              show this message"
    )
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        None | Some("help") => {
            println!("{}", usage());
            Ok(())
        }
        Some("check-core") => check_core::run(),
        Some("check-platform-cfg") => check_platform_cfg::run(args),
        Some("check-vendor") => vendor::run(),
        Some("notices") => notices::run(args),
        #[cfg(windows)]
        Some("package-windows") => package_windows::run(args),
        #[cfg(not(windows))]
        Some("package-windows") => bail!("package-windows requires Windows"),
        Some("pipe-dump") => pipe_dump(
            &args
                .next()
                .with_context(|| format!("pipe-dump needs a file\n\n{}", usage()))?,
        ),
        #[cfg(target_os = "macos")]
        Some("mac-bundle") => mac_bundle::run(args),
        #[cfg(windows)]
        Some("bench") => bench::run(args),
        #[cfg(windows)]
        Some("gate-session") => gate::run(args),
        #[cfg(windows)]
        Some("hover-gate") => gate::hover(args),
        #[cfg(windows)]
        Some("measure-gate") => gate::measure(args),
        #[cfg(windows)]
        Some("hold-gate") => gate::hold(args),
        #[cfg(windows)]
        Some("draw-timing") => gate::draw_timing(args),
        #[cfg(windows)]
        Some("live") => live::run(args),
        #[cfg(windows)]
        Some("slice2-gate") => slice2::run(args),
        #[cfg(windows)]
        Some("stage-nsh") => stage_nsh::run(args),
        #[cfg(windows)]
        Some("cold-start") => gate::cold(args),
        #[cfg(windows)]
        Some("voice-assets") => voice_assets::run(args),
        #[cfg(windows)]
        Some("input-fixture") => platform::input_session::fixture(),
        #[cfg(windows)]
        Some("input-quiet") => platform::input_session::quiet(quiet_seconds(args)?),
        #[cfg(not(windows))]
        Some("bench") => bail!("idle benchmarking requires Windows on Rez"),
        Some(other) => bail!("unknown task {other:?}\n\n{}", usage()),
    }
}

#[cfg(windows)]
fn quiet_seconds(mut args: impl Iterator<Item = String>) -> Result<u64> {
    let seconds = args
        .next()
        .context("input-quiet needs 1..120 seconds")?
        .parse()?;
    anyhow::ensure!(
        (1..=120).contains(&seconds),
        "input-quiet needs 1..120 seconds"
    );
    anyhow::ensure!(args.next().is_none(), "input-quiet accepts only seconds");
    Ok(seconds)
}

#[cfg(all(test, windows))]
mod tests {
    use super::quiet_seconds;

    #[test]
    fn quiet_duration_is_explicit_bounded_and_has_no_extra_arguments() {
        for seconds in [1, 120] {
            assert_eq!(
                quiet_seconds([seconds.to_string()].into_iter()).unwrap(),
                seconds
            );
        }
        for args in [
            vec![],
            vec!["0"],
            vec!["121"],
            vec!["-1"],
            vec!["abc"],
            vec!["1", "2"],
        ] {
            assert!(quiet_seconds(args.into_iter().map(str::to_owned)).is_err());
        }
    }
}

/// Prints one line per recorded frame: its number, pipe, direction, op and length, and the
/// fields of content-free ops.
fn pipe_dump(path: &str) -> Result<()> {
    let mut reader = BufReader::new(File::open(path).with_context(|| format!("opening {path}"))?);
    tap::dump(&mut reader, &mut std::io::stdout().lock())?;
    Ok(())
}
