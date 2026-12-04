use std::collections::BTreeSet;
use std::ffi::OsString;
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;

use super::*;

#[test]
fn claude_code_never_times_out_a_call_while_its_launch_lives() {
    let switch = |name| {
        SWITCHES
            .iter()
            .find(|(switch, _)| *switch == name)
            .map(|(_, value)| *value)
    };
    let timeout: u128 = switch("MCP_TOOL_TIMEOUT")
        .expect("pinned")
        .parse()
        .expect("milliseconds");
    assert!(timeout > super::super::supervisor::MAX_LAUNCH.as_millis());
    assert_eq!(switch("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT"), Some("0"));
}

/// The seed doesn't repeat the tools, so each MCP description must reach the model whole; Claude
/// Code counts the cap in UTF-16 units.
#[test]
fn every_mcp_description_reaches_the_model_whole() {
    let cap: usize = SWITCHES
        .iter()
        .find(|(name, _)| *name == "CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH")
        .map(|(_, value)| *value)
        .expect("pinned")
        .parse()
        .expect("a count");
    let tools = crate::dispatch::mcp_schemas(crate::context::Origin::Kumo);
    assert!(tools.iter().any(|tool| tool.name == "draw"));
    for tool in &tools {
        let units = tool.description.encode_utf16().count();
        assert!(units <= cap, "{} is {units} units", tool.name);
    }
}

fn folders() -> OwnedFolders {
    let at = |name: &str| PathBuf::from(format!(r"C:\k\claude-code\{name}"));
    OwnedFolders {
        config: at("config"),
        profile: at("profile"),
        appdata: at("appdata"),
        local_appdata: at("local"),
        tmp: at("tmp"),
        work: at("work"),
    }
}

fn system() -> Vec<(OsString, OsString)> {
    [
        ("SystemRoot", r"C:\Windows"),
        ("SystemDrive", "C:"),
        ("PATH", r"C:\Windows\System32;C:\Windows"),
    ]
    .map(|(name, value)| (name.into(), value.into()))
    .to_vec()
}

fn strings(values: &[OsString]) -> Vec<&str> {
    values
        .iter()
        .map(|value| value.to_str().expect("ascii"))
        .collect()
}

#[test]
fn each_entry_point_gets_exactly_its_arguments() {
    let tools: BTreeSet<String> = ["mcp__kumochi__see", "mcp__kumochi__draw"]
        .map(String::from)
        .into();
    let mcp = PathBuf::from(r"C:\k\engine\0a\work\mcp.json");
    let question = |effort| EntryPoint::Question {
        mcp_config: &mcp,
        allowed_tools: &tools,
        model: "sonnet",
        effort,
    };
    let head = [
        "-p",
        "--restricted",
        "--strict-mcp-config",
        "--mcp-config",
        r"C:\k\engine\0a\work\mcp.json",
        "--disable-slash-commands",
        "--tools",
        "",
        "--no-session-persistence",
        "--allowedTools",
        "mcp__kumochi__draw",
        "mcp__kumochi__see",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--max-turns",
        "8",
        "--exclude-dynamic-system-prompt-sections",
        "--model",
        "sonnet",
    ];
    let args = |entry| launch_data(&folders(), &system(), &entry).args;
    assert_eq!(strings(&args(question(None))), head);
    assert_eq!(
        strings(&args(question(Some("high")))),
        [&head[..], &["--effort", "high"]].concat()
    );
    assert_eq!(strings(&args(EntryPoint::Version)), ["--version"]);
    assert_eq!(
        strings(&args(EntryPoint::Status)),
        ["auth", "status", "--json"]
    );
    let user = UserFolders {
        profile: PathBuf::from(r"C:\Users\someone"),
        appdata: PathBuf::from(r"C:\Users\someone\AppData\Roaming"),
        local_appdata: PathBuf::from(r"C:\Users\someone\AppData\Local"),
    };
    assert_eq!(
        strings(&args(EntryPoint::Login { user: &user })),
        ["auth", "login"]
    );
    assert_eq!(strings(&args(EntryPoint::Logout)), ["auth", "logout"]);

    let none = BTreeSet::new();
    let bare = launch_data(
        &folders(),
        &system(),
        &EntryPoint::Question {
            mcp_config: &mcp,
            allowed_tools: &none,
            model: "haiku",
            effort: None,
        },
    );
    let without_tools: Vec<&str> = head
        .iter()
        .copied()
        .filter(|word| {
            !["--allowedTools", "mcp__kumochi__draw", "mcp__kumochi__see"].contains(word)
        })
        .map(|word| if word == "sonnet" { "haiku" } else { word })
        .collect();
    assert_eq!(
        strings(&bare.args),
        without_tools,
        "no tools, no switch to swallow the next one, and the built-in tools still off"
    );
}

/// The exact environment a launch gets, with `profile`, `appdata` and `local` as its user's
/// folders.
fn environment<'a>(profile: &'a str, appdata: &'a str, local: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![
        ("CLAUDE_CONFIG_DIR", r"C:\k\claude-code\config"),
        ("USERPROFILE", profile),
        ("HOME", r"C:\k\claude-code\profile"),
        ("APPDATA", appdata),
        ("LOCALAPPDATA", local),
        ("TEMP", r"C:\k\claude-code\tmp"),
        ("TMP", r"C:\k\claude-code\tmp"),
        ("CLAUDE_CODE_TMPDIR", r"C:\k\claude-code\tmp"),
        ("DISABLE_AUTOUPDATER", "1"),
        ("DISABLE_TELEMETRY", "1"),
        ("DISABLE_ERROR_REPORTING", "1"),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
        ("CLAUDE_CODE_SKIP_PROMPT_HISTORY", "1"),
        ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
        ("ENABLE_CLAUDEAI_MCP_SERVERS", "false"),
        ("MCP_TOOL_TIMEOUT", "300000"),
        ("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", "0"),
        ("CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH", "16384"),
        ("SystemRoot", r"C:\Windows"),
        ("SystemDrive", "C:"),
        ("PATH", r"C:\Windows\System32;C:\Windows"),
    ]
}

fn env_of(entry: &EntryPoint<'_>) -> Vec<(String, String)> {
    launch_data(&folders(), &system(), entry)
        .env
        .into_iter()
        .map(|(name, value)| {
            (
                name.into_string().expect("ascii"),
                value.into_string().expect("ascii"),
            )
        })
        .collect()
}

fn owned(env: Vec<(&str, &str)>) -> Vec<(String, String)> {
    env.into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

#[test]
fn every_entry_point_but_sign_in_gets_only_kumochis_folders() {
    let expected = owned(environment(
        r"C:\k\claude-code\profile",
        r"C:\k\claude-code\appdata",
        r"C:\k\claude-code\local",
    ));
    let tools = BTreeSet::new();
    let mcp = PathBuf::from("mcp.json");
    for entry in [
        EntryPoint::Version,
        EntryPoint::Status,
        EntryPoint::Logout,
        EntryPoint::Question {
            mcp_config: &mcp,
            allowed_tools: &tools,
            model: "opus",
            effort: None,
        },
    ] {
        assert_eq!(env_of(&entry), expected, "{entry:?}");
    }
}

#[test]
fn sign_in_gets_the_users_own_folders_and_kumochis_config() {
    let user = UserFolders {
        profile: PathBuf::from(r"C:\Users\someone"),
        appdata: PathBuf::from(r"C:\Users\someone\AppData\Roaming"),
        local_appdata: PathBuf::from(r"D:\Local"),
    };
    assert_eq!(
        env_of(&EntryPoint::Login { user: &user }),
        owned(environment(
            r"C:\Users\someone",
            r"C:\Users\someone\AppData\Roaming",
            r"D:\Local",
        ))
    );
}

#[cfg(windows)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "the test owns the child and holds the spawn lock"
)]
fn the_system_values_come_from_the_os_and_no_parent_path_entry_reaches_the_child() {
    const PROBE: &str = "KUMOCHI_TEST_CLAUDE_PARENT_PATH";
    let exe = std::env::current_exe().expect("test binary");
    let folded = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
    let planted = folded(exe.parent().expect("its folder"));
    let respelled = planted.to_string_lossy().replace('\\', "/").to_uppercase();
    if std::env::var_os(PROBE).is_none() {
        let child = {
            let _spawning = crate::platform::spawn_lock();
            std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "engines::claude_code::policy::tests::the_system_values_come_from_the_os_and_no_parent_path_entry_reaches_the_child",
                ])
                .env_clear()
                .env(PROBE, "1")
                .env("PATH", &respelled)
                .stdout(std::process::Stdio::piped())
                .spawn()
                .expect("spawn the isolated PATH probe")
        };
        let output = child.wait_with_output().expect("reap the PATH probe");
        assert!(output.status.success(), "the isolated PATH probe failed");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed;"));
        return;
    }

    let system = crate::platform::system_env().expect("system folders");
    let names: Vec<&str> = system
        .iter()
        .map(|(name, _)| name.to_str().expect("ascii"))
        .collect();
    assert_eq!(names, ["SystemRoot", "SystemDrive", "PATH"]);
    let root = system[0].1.to_str().expect("ascii").to_owned();
    assert_eq!(
        system[1].1,
        OsString::from(&root[..2]),
        "the drive of SystemRoot"
    );
    let path = system[2].1.to_str().expect("ascii");
    let (first, second) = path.split_once(';').expect("two folders");
    assert_eq!(second, root, "then the Windows folder");
    assert_eq!(
        first.to_lowercase(),
        format!(r"{}\system32", root.to_lowercase()),
        "the system folder first"
    );

    let on_path = |entry: &Path| folded(entry) == planted;
    assert!(
        on_path(Path::new(&respelled)),
        "a forward-slash, upper-case spelling is the same folder"
    );
    let parent = std::env::var_os("PATH").expect("a parent PATH");
    assert!(
        std::env::split_paths(&parent).any(|entry| on_path(&entry)),
        "the probe planted the test binary's folder on PATH"
    );
    let tools = BTreeSet::new();
    let mcp = PathBuf::from("mcp.json");
    let data = launch_data(
        &folders(),
        &system,
        &EntryPoint::Question {
            mcp_config: &mcp,
            allowed_tools: &tools,
            model: "opus",
            effort: None,
        },
    );
    let planted = planted.to_string_lossy().replace('/', "\\");
    for (name, value) in &data.env {
        let value = value.to_string_lossy().to_lowercase().replace('/', "\\");
        assert!(
            !value.contains(&planted),
            "{name:?} carries a parent PATH entry"
        );
    }
}

#[test]
fn launch_data_debug_prints_counts_only() {
    let tools: BTreeSet<String> = ["mcp__kumochi__planted"].map(String::from).into();
    let mcp = PathBuf::from(r"C:\planted\mcp.json");
    let data = launch_data(
        &folders(),
        &system(),
        &EntryPoint::Question {
            mcp_config: &mcp,
            allowed_tools: &tools,
            model: "planted",
            effort: None,
        },
    );
    let printed = format!("{data:?}");
    assert_eq!(
        printed,
        format!("LaunchData {{ args: {}, env: 21 }}", data.args.len())
    );
}
