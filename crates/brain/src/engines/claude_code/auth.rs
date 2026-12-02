//! `claude auth status --json`: whether Claude Code is signed in, and that it chose Kumochi's
//! folder when it says which. Nothing else it prints is kept.

use std::path::Path;

use kumochi_protocol::message::ClaudeVersion;
use serde::Deserialize;

/// Why a status couldn't be used. It carries nothing Claude Code printed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusFailure {
    /// An exit code other than 0 or 1.
    Exit,
    /// Not the JSON object expected.
    Malformed,
    /// `configDirectory` isn't Kumochi's folder.
    OtherFolder,
}

/// The first version that prints `configDirectory`.
const PRINTS_FOLDER: ClaudeVersion = ClaudeVersion {
    major: 2,
    minor: 1,
    patch: 268,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fields {
    logged_in: bool,
    #[serde(default, deserialize_with = "present")]
    config_directory: Option<String>,
}

/// A `configDirectory` that's there must be text: `null` is malformed, not absent.
fn present<'de, D: serde::Deserializer<'de>>(field: D) -> Result<Option<String>, D::Error> {
    String::deserialize(field).map(Some)
}

/// Whether the status says signed in. `config` is the `CLAUDE_CONFIG_DIR` it was given, which
/// `configDirectory` must equal exactly, or the route fails closed. `version` is the one found:
/// only a version before [`PRINTS_FOLDER`] may leave `configDirectory` out. Whatever sign-in the
/// user chose in Claude Code's own window counts; `authMethod` and `apiProvider` aren't judged.
pub(crate) fn parse_status(
    stdout: &[u8],
    exit: u32,
    config: &Path,
    version: ClaudeVersion,
) -> Result<bool, StatusFailure> {
    if exit > 1 {
        return Err(StatusFailure::Exit);
    }
    let fields: Fields = serde_json::from_slice(stdout).map_err(|_| StatusFailure::Malformed)?;
    match fields.config_directory {
        Some(dir) if Path::new(&dir) != config || dir.as_str() != config.as_os_str() => {
            Err(StatusFailure::OtherFolder)
        }
        None if version >= PRINTS_FOLDER => Err(StatusFailure::Malformed),
        _ => Ok(fields.logged_in),
    }
}

#[cfg(test)]
mod tests;
