//! Claude Code's models and what each entry point gets on its command line and in its
//! environment. Pure data and functions: C2 and C5a start the processes, own the jobs and keep
//! [`LaunchData`] alive.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use kumochi_protocol::message::Effort;

use super::stream::MAX_NATIVE_TURNS;
use crate::platform::UserFolders;

/// One alias a run may name, with the name the picker shows. It takes text and pictures on every
/// version; a CLI that refuses a picture fails that question.
#[derive(Debug)]
pub(crate) struct ClaudeModel {
    pub(crate) alias: &'static str,
    pub(crate) name: &'static str,
    pub(crate) efforts: &'static [Effort],
}

const EFFORTS: &[Effort] = &[
    Effort::Low,
    Effort::Medium,
    Effort::High,
    Effort::XHigh,
    Effort::Max,
];

/// The owner's list (OSC-742), the same for every version, in the order the picker lists it. Only
/// these reach `--model`. P0's `default` alias is left out: it names no fixed model.
pub(crate) const MODELS: &[ClaudeModel] = &[
    ClaudeModel {
        alias: "sonnet",
        name: "Sonnet",
        efforts: EFFORTS,
    },
    ClaudeModel {
        alias: "opus",
        name: "Opus",
        efforts: EFFORTS,
    },
    ClaudeModel {
        alias: "haiku",
        name: "Haiku",
        efforts: EFFORTS,
    },
    ClaudeModel {
        alias: "fable",
        name: "Fable",
        efforts: EFFORTS,
    },
];

/// The alias a profile with only Claude Code starts on, at `Low`: the owner's default (OSC-742).
pub(crate) const DEFAULT_MODEL: &str = "haiku";

/// Kumochi's folders under its Claude Code folder; C2 creates them and Disconnect removes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnedFolders {
    pub(crate) config: PathBuf,
    pub(crate) profile: PathBuf,
    pub(crate) appdata: PathBuf,
    pub(crate) local_appdata: PathBuf,
    pub(crate) tmp: PathBuf,
    /// Every entry point's working folder.
    pub(crate) work: PathBuf,
}

/// What a launch is for.
#[derive(Clone, Copy, Debug)]
pub(crate) enum EntryPoint<'a> {
    /// `--version`.
    Version,
    /// `auth status --json`.
    Status,
    /// `auth login`; C2 runs it with a console, giving it the user's own folders.
    Login { user: &'a UserFolders },
    /// `auth logout`.
    Logout,
    /// One question.
    Question {
        /// The launch's `mcp.json`.
        mcp_config: &'a Path,
        /// C5b's frozen `mcp__kumochi__*` set for the launch.
        allowed_tools: &'a BTreeSet<String>,
        /// From C5b's snapshot.
        model: &'a str,
        /// From C5b's snapshot; `None` leaves Claude Code's default.
        effort: Option<&'a str>,
    },
}

/// A launch's arguments and whole environment, owned, so the caller can borrow them into
/// `platform::Launch` with the exe, `folders.work`, its stdio and its jobs.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LaunchData {
    pub(crate) args: Vec<OsString>,
    pub(crate) env: Vec<(OsString, OsString)>,
}

impl fmt::Debug for LaunchData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchData")
            .field("args", &self.args.len())
            .field("env", &self.env.len())
            .finish()
    }
}

/// The documented switches every entry point gets, with their values. Kumochi's server is the only
/// one Claude Code may offer, so a claude.ai sign-in's connectors are never fetched.
const SWITCHES: [(&str, &str); 10] = [
    ("DISABLE_AUTOUPDATER", "1"),
    ("DISABLE_TELEMETRY", "1"),
    ("DISABLE_ERROR_REPORTING", "1"),
    ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
    ("CLAUDE_CODE_SKIP_PROMPT_HISTORY", "1"),
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
    ("ENABLE_CLAUDEAI_MCP_SERVERS", "false"),
    // Above `MAX_LAUNCH`, which bounds every wait a call has, so no call times out while its
    // launch lives, and no idle check: a call waiting on the store sends no progress.
    ("MCP_TOOL_TIMEOUT", "300000"),
    ("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", "0"),
    // Above every MCP tool's description, which the seed no longer repeats. shortcut: versions
    // before 2.1.280 ignore it and cut `draw`'s at 4096, after its screen marking and
    // first example; a minimum version would stop running every version, so add one only if
    // those versions draw badly.
    ("CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH", "16384"),
];

/// The arguments and environment for `entry`. `system` is `platform::system_env()` and a
/// sign-in's user folders are `platform::user_folders()`: the only values not owned by Kumochi,
/// read from the OS and never from the brain's environment.
pub(crate) fn launch_data(
    folders: &OwnedFolders,
    system: &[(OsString, OsString)],
    entry: &EntryPoint<'_>,
) -> LaunchData {
    let words = |words: &[&str]| words.iter().map(OsString::from).collect::<Vec<_>>();
    let args = match *entry {
        EntryPoint::Version => words(&["--version"]),
        EntryPoint::Status => words(&["auth", "status", "--json"]),
        EntryPoint::Login { .. } => words(&["auth", "login"]),
        EntryPoint::Logout => words(&["auth", "logout"]),
        EntryPoint::Question {
            mcp_config,
            allowed_tools,
            model,
            effort,
        } => {
            // P0's order: `--allowedTools` takes every value up to the next switch.
            let mut args = words(&["-p", "--restricted", "--strict-mcp-config", "--mcp-config"]);
            args.push(mcp_config.into());
            args.extend(words(&[
                "--disable-slash-commands",
                "--tools",
                "",
                "--no-session-persistence",
            ]));
            if !allowed_tools.is_empty() {
                args.push("--allowedTools".into());
                args.extend(allowed_tools.iter().map(OsString::from));
            }
            args.extend(words(&[
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--max-turns",
            ]));
            args.push(MAX_NATIVE_TURNS.to_string().into());
            args.extend(words(&[
                "--exclude-dynamic-system-prompt-sections",
                "--model",
                model,
            ]));
            if let Some(effort) = effort {
                args.extend(words(&["--effort", effort]));
            }
            args
        }
    };
    // The browser sign-in opens inherits these, so it must find the user's real profile there.
    let (profile, appdata, local_appdata) = match *entry {
        EntryPoint::Login { user } => (&user.profile, &user.appdata, &user.local_appdata),
        _ => (&folders.profile, &folders.appdata, &folders.local_appdata),
    };
    let owned = [
        ("CLAUDE_CONFIG_DIR", &folders.config),
        ("USERPROFILE", profile),
        ("HOME", &folders.profile),
        ("APPDATA", appdata),
        ("LOCALAPPDATA", local_appdata),
        ("TEMP", &folders.tmp),
        ("TMP", &folders.tmp),
        ("CLAUDE_CODE_TMPDIR", &folders.tmp),
    ];
    let env = owned
        .into_iter()
        .map(|(name, path)| (name.into(), path.into()))
        .chain(
            SWITCHES
                .into_iter()
                .map(|(name, value)| (name.into(), value.into())),
        )
        .chain(system.iter().cloned())
        .collect();
    LaunchData { args, env }
}

#[cfg(test)]
mod tests;
