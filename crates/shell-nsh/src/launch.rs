//! The shell's launch flags: `--quit-after-ms=<1..=120000>`, and in a Gate build
//! `--open-typing-after-ms=<1..=120000>` and `--kumo-preset=<state>[:<option>]...`, each at most
//! once, and nothing else.

use std::ffi::OsString;
use std::time::Duration;

use kumochi_protocol::constants::GATE_IDENTITY;
use kumochi_shell_core::startup::quit_after_ms;

use crate::ui::kumo::Preset;

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Launch {
    /// When the shell quits on its own, if it is given a deadline.
    pub(crate) quit_after: Option<Duration>,
    /// When the shell opens its typing panel, the way a later explicit request will; Gate only.
    pub(crate) open_typing_after: Option<Duration>,
    /// The Kumo the peek shows, held open, in place of the live one; Gate only.
    pub(crate) kumo: Option<Preset>,
}

/// Why the flags were refused. Unit variants only, so no argument value is kept or shown.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum LaunchError {
    #[error("--quit-after-ms must be between 1 and 120000")]
    QuitDelay,
    #[error("--quit-after-ms comes at most once")]
    Repeated,
    #[error("--open-typing-after-ms must be between 1 and 120000")]
    OpenDelay,
    #[error("--open-typing-after-ms comes at most once")]
    OpenRepeated,
    #[error("--kumo-preset names a state and its options")]
    Kumo,
    #[error("--kumo-preset comes at most once")]
    KumoRepeated,
    #[error("unknown launch flag")]
    Unknown,
}

impl Launch {
    /// The flags in `args`, the program name left out.
    pub(crate) fn parse(args: impl Iterator<Item = OsString>) -> Result<Self, LaunchError> {
        Self::parse_in::<GATE_IDENTITY>(args)
    }

    /// The flags in `args`, taking the typing opener and Kumo's preset only in a `GATE` build: any
    /// other build refuses them as unknown.
    fn parse_in<const GATE: bool>(
        args: impl Iterator<Item = OsString>,
    ) -> Result<Self, LaunchError> {
        let (mut quit_after, mut open_typing_after, mut kumo) = (None, None, None);
        for arg in args {
            let arg = arg.to_str().ok_or(LaunchError::Unknown)?;
            if GATE && let Some(value) = arg.strip_prefix("--open-typing-after-ms=") {
                let delay = quit_after_ms(value).ok_or(LaunchError::OpenDelay)?;
                if open_typing_after.replace(delay).is_some() {
                    return Err(LaunchError::OpenRepeated);
                }
                continue;
            }
            if GATE && let Some(value) = arg.strip_prefix("--kumo-preset=") {
                let preset = Preset::parse(value).ok_or(LaunchError::Kumo)?;
                if kumo.replace(preset).is_some() {
                    return Err(LaunchError::KumoRepeated);
                }
                continue;
            }
            let value = arg
                .strip_prefix("--quit-after-ms=")
                .ok_or(LaunchError::Unknown)?;
            let delay = quit_after_ms(value).ok_or(LaunchError::QuitDelay)?;
            if quit_after.replace(delay).is_some() {
                return Err(LaunchError::Repeated);
            }
        }
        Ok(Self {
            quit_after,
            open_typing_after,
            kumo,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Launch, LaunchError> {
        Launch::parse(args.iter().map(OsString::from))
    }

    fn after(millis: u64) -> Launch {
        Launch {
            quit_after: Some(Duration::from_millis(millis)),
            open_typing_after: None,
            kumo: None,
        }
    }

    #[test]
    fn launch_parses_only_its_flag() {
        for (args, expected) in [
            (&["--quit-after-ms=2000"][..], Ok(after(2000))),
            (
                &["--quit-after-ms=2000", "--quit-after-ms=3000"],
                Err(LaunchError::Repeated),
            ),
            (
                &["--quit-after-ms=2000", "--other"],
                Err(LaunchError::Unknown),
            ),
            (&["--other"], Err(LaunchError::Unknown)),
            (&["--quit-after-ms"], Err(LaunchError::Unknown)),
            // The brain relaunches a shell with no flags.
            (
                &[],
                Ok(Launch {
                    quit_after: None,
                    open_typing_after: None,
                    kumo: None,
                }),
            ),
        ] {
            assert_eq!(parse(args), expected, "{args:?}");
        }
    }

    #[test]
    fn only_a_gate_build_takes_the_typing_opener() {
        let gate = |args: &[&str]| Launch::parse_in::<true>(args.iter().map(OsString::from));
        let opens = |millis| Launch {
            open_typing_after: Some(Duration::from_millis(millis)),
            ..after(500)
        };
        for (args, expected) in [
            (
                &["--quit-after-ms=500", "--open-typing-after-ms=1"][..],
                Ok(opens(1)),
            ),
            (
                &["--open-typing-after-ms=120000", "--quit-after-ms=500"],
                Ok(opens(120_000)),
            ),
            (&["--open-typing-after-ms=0"], Err(LaunchError::OpenDelay)),
            (
                &["--open-typing-after-ms=120001"],
                Err(LaunchError::OpenDelay),
            ),
            (
                &["--open-typing-after-ms=1", "--open-typing-after-ms=2"],
                Err(LaunchError::OpenRepeated),
            ),
            (&["--open-typing-after-ms"], Err(LaunchError::Unknown)),
        ] {
            assert_eq!(gate(args), expected, "{args:?}");
        }
        const { assert!(!GATE_IDENTITY, "the tests build without the Gate identity") };
        for args in [
            &["--open-typing-after-ms=1"][..],
            &["--quit-after-ms=500", "--open-typing-after-ms=1"],
        ] {
            assert_eq!(parse(args), Err(LaunchError::Unknown), "{args:?}");
        }
    }

    #[test]
    fn only_a_gate_build_takes_kumos_preset() {
        let gate = |args: &[&str]| Launch::parse_in::<true>(args.iter().map(OsString::from));
        let preset = Preset::parse("working:48:day").expect("a state and two options");
        for (args, expected) in [
            (
                &["--kumo-preset=working:48:day", "--quit-after-ms=500"][..],
                Ok(Launch {
                    kumo: Some(preset),
                    ..after(500)
                }),
            ),
            (&["--kumo-preset=sleepy"], Err(LaunchError::Kumo)),
            (&["--kumo-preset="], Err(LaunchError::Kumo)),
            (
                &["--kumo-preset=ready", "--kumo-preset=done"],
                Err(LaunchError::KumoRepeated),
            ),
            (&["--kumo-preset"], Err(LaunchError::Unknown)),
        ] {
            assert_eq!(gate(args), expected, "{args:?}");
        }
        assert_eq!(
            parse(&["--kumo-preset=ready"]),
            Err(LaunchError::Unknown),
            "the tests build without the Gate identity"
        );
    }

    #[test]
    fn the_quit_delay_takes_one_to_120000() {
        for (value, expected) in [
            ("1", Ok(after(1))),
            ("120000", Ok(after(120_000))),
            ("0", Err(LaunchError::QuitDelay)),
            ("120001", Err(LaunchError::QuitDelay)),
            ("", Err(LaunchError::QuitDelay)),
        ] {
            assert_eq!(
                parse(&[&format!("--quit-after-ms={value}")]),
                expected,
                "--quit-after-ms={value}"
            );
        }
    }

    #[test]
    fn launch_errors_show_only_fixed_text() {
        const MARKER: &str = "private-fixture-value";
        for (args, debug, display) in [
            (
                vec![format!("--quit-after-ms={MARKER}")],
                "QuitDelay",
                "--quit-after-ms must be between 1 and 120000",
            ),
            (
                vec![format!("--{MARKER}")],
                "Unknown",
                "unknown launch flag",
            ),
            (
                vec![
                    "--quit-after-ms=1".to_owned(),
                    "--quit-after-ms=2".to_owned(),
                ],
                "Repeated",
                "--quit-after-ms comes at most once",
            ),
        ] {
            let error =
                Launch::parse(args.iter().map(OsString::from)).expect_err("the flags are refused");
            assert_eq!(format!("{error:?}"), debug, "{args:?}");
            assert_eq!(error.to_string(), display, "{args:?}");
        }
    }
}
