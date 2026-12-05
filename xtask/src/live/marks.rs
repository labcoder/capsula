//! Runs the copied dev brain in a bounded kill-on-close job for marks, draw and screen-focus.

use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use kumochi_protocol::constants::BRAIN_EXE;

use super::{brain_command, drained, refuse_running};
use crate::platform;

/// How long the check may run [guess: 37 requests at well under 45 s each].
const LIMIT: Duration = Duration::from_mins(30);
/// The brain's lines kept; anything else it printed is dropped.
const KEPT: [&str; 6] = [
    "marks-check ",
    "request=",
    "mark=",
    "screen-focus ",
    "case=",
    "summary ",
];

/// Runs the brain in `folder`'s `bin` with `flag`, reported as `name`. Any exit but 0 fails.
pub(super) fn run(folder: &Path, flag: &str, name: &str, budget: Option<u32>) -> Result<()> {
    platform::Job::kill_on_close()
        .and_then(platform::Job::hold_self)
        .context("putting the run in a job")?;
    refuse_running(&platform::processes()?, std::process::id())?;
    let mut command = brain_command(&folder.join("bin").join(BRAIN_EXE));
    command.arg(flag);
    if let Some(budget) = budget {
        command.arg("screen-focus").arg(budget.to_string());
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("starting the {name} (requests: 0)"))?;
    let (status, text, read) = drained(child, LIMIT, &format!("the {name}"))?;
    let lines = kept(&text);
    for line in &lines {
        println!("{line}");
    }
    if budget.is_none() {
        println!(
            "{}",
            summary(
                name,
                status.as_ref().ok().and_then(ExitStatus::code),
                &lines
            )
        );
    }
    read.context("reading the check's lines")?;
    let status = status?;
    ensure!(status.success(), "the {name} stopped ({status})");
    Ok(())
}

fn kept(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|line| KEPT.iter().any(|start| line.starts_with(start)))
        .collect()
}

/// The run's line. Requests that went out are the request lines with a status, less those the
/// budget left unsent; a run that stopped may have sent one more whose line never printed.
fn summary(name: &str, code: Option<i32>, lines: &[&str]) -> String {
    let sent = lines
        .iter()
        .filter(|line| {
            line.starts_with("request=")
                && line.contains(" status=")
                && !line.contains(" result=spent")
        })
        .count();
    match code {
        Some(0) => format!("{name}: done (requests: {sent})"),
        Some(code @ 10..=19) => format!("{name}: nothing sent, exit {code} (requests: 0)"),
        Some(code) => format!(
            "{name}: stopped, exit {code} (requests: at most {})",
            sent + 1
        ),
        None => format!("{name}: no exit code (requests: at most {})", sent + 1),
    }
}

#[cfg(test)]
mod tests {
    use super::{kept, summary};

    #[test]
    fn only_the_check_s_lines_are_kept() {
        assert_eq!(
            kept(
                "noise\nmarks-check model=m\nrequest=1 x\n mark=1.1\nmark=1.1 y\nsummary sent=1\nsummary\n"
            ),
            [
                "marks-check model=m",
                "request=1 x",
                "mark=1.1 y",
                "summary sent=1"
            ]
        );
        assert_eq!(kept("").len(), 0);
    }

    #[test]
    fn each_line_counts_only_requests_that_went_out() {
        let lines = [
            "request=1 layout=L1 status=2xx",
            "mark=1.1 thing=button",
            "request=2 layout=L1 result=skipped reason=size-refused",
            "request=3 layout=L1 result=dry",
            "request=4 layout=L2 status=400",
        ];
        for (code, line) in [
            (Some(0), "marks check: done (requests: 2)"),
            (Some(10), "marks check: nothing sent, exit 10 (requests: 0)"),
            (Some(19), "marks check: nothing sent, exit 19 (requests: 0)"),
            (
                Some(20),
                "marks check: stopped, exit 20 (requests: at most 3)",
            ),
            (None, "marks check: no exit code (requests: at most 3)"),
        ] {
            assert_eq!(summary("marks check", code, &lines), line);
        }
        assert_eq!(
            summary("draw check", Some(0), &[]),
            "draw check: done (requests: 0)"
        );
    }

    #[test]
    fn a_request_the_budget_left_unsent_is_not_counted() {
        let lines = [
            "request=1 prompt=water-cycle body_bytes=9 status=2xx code=- param=- result=completed",
            "request=2 prompt=y-squared body_bytes=9 status=- code=- param=- result=spent",
        ];
        assert_eq!(
            summary("draw check", Some(0), &lines),
            "draw check: done (requests: 1)"
        );
    }
}
