//! Narrated trial evidence: each speech step's predicted onset beside its first accepted paint,
//! and the signed-skew summary over one trial or several.

use std::fmt::{self, Write as _};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use anyhow::{Context as _, Result, bail, ensure};

use crate::gate::observation::{DRAW_STEPS, DrawKey, DrawStep, fields, number};

/// The narrated replay's speech steps: every step after the recorded plot.
pub(super) const SPOKEN_STEPS: usize = DRAW_STEPS - 1;
/// Each trial's machine-readable rows, beside its readable report.
pub(super) const FILE: &str = "skew.txt";
/// The acceptance target the summary checks: p95 absolute skew at most 50 ms.
const TARGET_US: i64 = 50_000;
/// One trial's skew file holds three rows and its summary, well under this.
const FILE_CAP: u64 = 4096;
const ROW: [&str; 12] = [
    "run",
    "scene",
    "index",
    "state",
    "refresh_hz",
    "max_frame_rate",
    "onset_us",
    "paint_us",
    "skew_us",
    "narrate_to_allow_us",
    "allow_to_onset_us",
    "derived_gap_us",
];

/// One spoken segment's end as the brain sent it: its total samples at the output rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Spoken {
    pub(super) samples: u32,
    pub(super) rate: u32,
}

/// The display refresh the run measured and the frame cap the trial set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Display {
    pub(super) refresh_hz: u32,
    pub(super) max_frame_rate: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// A conducted onset and a paint.
    Measured,
    /// The step activated on its authored clock: narration fell back to silence.
    Silent,
    /// No mapped onset for the step: none was recorded, or the shell couldn't map it.
    Missing,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            Self::Measured => "measured",
            Self::Silent => "silent",
            Self::Missing => "missing",
        }
    }
}

struct Row {
    key: DrawKey,
    state: State,
    display: Display,
    /// Micros from the drawing call, or signed spans.
    onset: Option<i64>,
    paint: i64,
    skew: Option<i64>,
    narrate_to_allow: Option<i64>,
    allow_to_onset: Option<i64>,
    derived_gap: Option<i64>,
}

impl fmt::Display for Row {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let optional =
            |value: Option<i64>| value.map_or_else(|| "NA".to_owned(), |v| v.to_string());
        write!(
            f,
            "skew run={} scene={} index={} state={} refresh_hz={} max_frame_rate={} onset_us={} \
             paint_us={} skew_us={} narrate_to_allow_us={} allow_to_onset_us={} derived_gap_us={}",
            self.key.run,
            self.key.scene,
            self.key.index,
            self.state.name(),
            self.display.refresh_hz,
            self.display.max_frame_rate,
            optional(self.onset),
            self.paint,
            optional(self.skew),
            optional(self.narrate_to_allow),
            optional(self.allow_to_onset),
            optional(self.derived_gap),
        )
    }
}

/// What the summary reads from a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sample {
    state: State,
    display: Display,
    skew: Option<i64>,
}

/// Joins each speech step's predicted onset with its accepted paint, writes the trial's
/// [`FILE`] and returns its text after an explanation. `call` is the brain's drawing call on
/// the same clock.
pub(super) fn trial(
    output: &Path,
    call: i64,
    steps: &[DrawStep; DRAW_STEPS],
    spoken: &[Spoken],
    frequency: i64,
    display: Display,
) -> Result<String> {
    ensure!(frequency > 0, "invalid skew clock");
    let micros = |ticks: i128| {
        i64::try_from(ticks * 1_000_000 / i128::from(frequency)).context("skew clock overflow")
    };
    let span = |from: Option<i64>, to: Option<i64>| {
        from.zip(to)
            .map(|(from, to)| micros(i128::from(to) - i128::from(from)))
            .transpose()
    };
    let mut text = String::new();
    let mut samples = Vec::with_capacity(SPOKEN_STEPS);
    let mut previous: Option<(i64, Option<Spoken>)> = None;
    for (segment, step) in steps[1..].iter().enumerate() {
        let key = step.key.context("missing speech step key")?;
        let paint = step.paint.context("missing draw paint stamp")?;
        if let Some((narrated, _)) = step.narrate {
            ensure!(
                usize::try_from(narrated)? == segment,
                "a narrated segment differs from its step"
            );
        }
        let state = match step.onset {
            None => State::Missing,
            Some(onset) if !onset.conducted => State::Silent,
            Some(_) => State::Measured,
        };
        let onset = step
            .onset
            .filter(|onset| onset.conducted)
            .map(|onset| onset.qpc);
        let narrate = step.narrate.map(|(_, at)| at);
        // Derived, not observed: the predecessor's onset plus its synthesized length.
        let derived_gap = match (previous, onset) {
            (Some((prior, Some(end))), Some(onset)) => Some(micros(
                i128::from(onset)
                    - i128::from(prior)
                    - i128::from(end.samples) * i128::from(frequency) / i128::from(end.rate),
            )?),
            _ => None,
        };
        let row = Row {
            key,
            state,
            display,
            onset: span(Some(call), onset)?,
            paint: micros(i128::from(paint) - i128::from(call))?,
            skew: span(onset, Some(paint))?,
            narrate_to_allow: span(narrate, step.allow)?,
            allow_to_onset: span(step.allow, onset)?,
            derived_gap,
        };
        writeln!(text, "{row}")?;
        samples.push(Sample {
            state,
            display,
            skew: row.skew,
        });
        previous = onset.map(|onset| (onset, spoken.get(segment).copied()));
    }
    writeln!(text, "{}", summary(&samples, 1)?)?;
    fs::write(output.join(FILE), &text)?;
    Ok(format!("{EXPLANATION}{text}"))
}

/// How the readable report introduces the narrated rows.
const EXPLANATION: &str = "Narrated: steps 1–3 start with their speech. Skew is accepted paint minus the conductor's predicted onset, both on the shell's counter; onset_us and paint_us count from the drawing call.\n\
     narrate is the speech link handing the announced step to the speaker, so narrate_to_allow excludes the announcement's own wait behind earlier speech.\n\
     derived_gap is derived, not observed: this onset minus the previous onset and the previous segment's synthesized length.\n";

/// `draw-timing summarize <skew.txt>...`: one summary over every trial's rows.
pub(super) fn summarize(paths: impl Iterator<Item = String>) -> Result<()> {
    let mut files = Vec::new();
    for path in paths {
        let file = File::open(&path).with_context(|| format!("opening {path}"))?;
        files.push((read(file)?, path));
    }
    println!("{}", pool(&files)?);
    Ok(())
}

/// One summary over each `(text, path)` trial. A fresh profile numbers its runs from one, so
/// two launches may share a run and scene; only a byte-identical file repeats a trial.
fn pool(files: &[(String, String)]) -> Result<String> {
    ensure!(!files.is_empty(), "summarize needs at least one skew file");
    let mut samples = Vec::with_capacity(files.len() * SPOKEN_STEPS);
    for (at, (text, path)) in files.iter().enumerate() {
        ensure!(
            files[..at].iter().all(|(earlier, _)| earlier != text),
            "{path} repeats an earlier skew file"
        );
        samples.extend(parse(text).with_context(|| format!("reading {path}"))?);
    }
    summary(&samples, files.len())
}

fn read(file: impl Read) -> Result<String> {
    let text = std::io::read_to_string(file.take(FILE_CAP + 1))?;
    ensure!(
        u64::try_from(text.len())? <= FILE_CAP,
        "skew file exceeds bound"
    );
    Ok(text)
}

fn parse(text: &str) -> Result<Vec<Sample>> {
    ensure!(text.ends_with('\n'), "truncated skew file");
    let mut samples = Vec::with_capacity(SPOKEN_STEPS);
    let mut owner = None;
    for line in text.lines() {
        if line.starts_with("summary ") {
            continue;
        }
        let row = line.strip_prefix("skew ").context("unknown skew row")?;
        let [
            run,
            scene,
            index,
            state,
            refresh,
            cap,
            onset,
            paint,
            skew,
            narrate_to_allow,
            allow_to_onset,
            derived_gap,
        ] = fields(row, ROW)?;
        let state = match state {
            "measured" => State::Measured,
            "silent" => State::Silent,
            "missing" => State::Missing,
            _ => bail!("invalid skew state"),
        };
        ensure!(
            samples.len() < SPOKEN_STEPS,
            "a skew file holds three speech steps"
        );
        let key: (u64, u64) = (number(run)?, number(scene)?);
        ensure!(key.0 > 0 && key.1 > 0, "invalid skew run or scene");
        ensure!(
            *owner.get_or_insert(key) == key,
            "a skew file mixes runs or scenes"
        );
        ensure!(
            number::<usize>(index)? == samples.len() + 1,
            "a skew file holds indices 1 to 3 in order"
        );
        let paint: i64 = number(paint)?;
        let [onset, skew, narrate_to_allow, allow_to_onset, derived_gap] =
            [onset, skew, narrate_to_allow, allow_to_onset, derived_gap].map(optional);
        let (onset, skew, allow_to_onset, derived_gap) =
            (onset?, skew?, allow_to_onset?, derived_gap?);
        narrate_to_allow?;
        let measured = state == State::Measured;
        ensure!(
            onset.is_some() == measured
                && skew.is_some() == measured
                && (measured || allow_to_onset.is_none() && derived_gap.is_none()),
            "invalid skew row"
        );
        // Each span truncates to whole micros on its own, so the difference may be off by one.
        if let Some((onset, skew)) = onset.zip(skew) {
            ensure!(
                (i128::from(paint) - i128::from(onset) - i128::from(skew)).abs() <= 1,
                "skew_us differs from paint_us minus onset_us"
            );
        }
        let display = Display {
            refresh_hz: number(refresh)?,
            max_frame_rate: super::frame_cap(cap)?,
        };
        ensure!(display.refresh_hz > 0, "invalid skew row");
        samples.push(Sample {
            state,
            display,
            skew,
        });
    }
    ensure!(
        samples.len() == SPOKEN_STEPS,
        "a skew file holds three speech steps"
    );
    Ok(samples)
}

fn optional(text: &str) -> Result<Option<i64>> {
    if text == "NA" {
        Ok(None)
    } else {
        number(text).map(Some)
    }
}

/// The target holds only when every expected speech step of every trial was measured; the
/// percentiles still describe the measured rows alone.
fn summary(samples: &[Sample], trials: usize) -> Result<String> {
    let display = samples.first().context("no skew rows")?.display;
    ensure!(
        samples.iter().all(|sample| sample.display == display),
        "skew rows mix refresh rates or frame caps"
    );
    let count = |state| {
        samples
            .iter()
            .filter(|sample| sample.state == state)
            .count()
    };
    let mut signed: Vec<i64> = samples.iter().filter_map(|sample| sample.skew).collect();
    let mut absolute: Vec<i64> = signed.iter().map(|skew| skew.saturating_abs()).collect();
    signed.sort_unstable();
    absolute.sort_unstable();
    let mut line = format!(
        "summary trials={trials} steps={} measured={} silent={} missing={} refresh_hz={} max_frame_rate={}",
        samples.len(),
        count(State::Measured),
        count(State::Silent),
        count(State::Missing),
        display.refresh_hz,
        display.max_frame_rate,
    );
    for (name, values) in [("signed", &signed), ("abs", &absolute)] {
        for (stat, value) in [
            ("p50", rank(values, 50)),
            ("p95", rank(values, 95)),
            ("max", values.last().copied()),
        ] {
            write!(
                line,
                " {name}_skew_ms_{stat}={}",
                value.map_or_else(|| "NA".to_owned(), ms)
            )?;
        }
    }
    let complete =
        samples.len() == trials * SPOKEN_STEPS && count(State::Measured) == samples.len();
    let met = match rank(&absolute, 95) {
        Some(p95) if complete && p95 <= TARGET_US => "1",
        Some(_) if complete => "0",
        _ => "inconclusive",
    };
    write!(line, " target_abs_p95_ms=50 met={met}")?;
    Ok(line)
}

/// The nearest-rank percentile of sorted `values`.
fn rank(values: &[i64], percentile: usize) -> Option<i64> {
    let at = (values.len() * percentile).div_ceil(100).checked_sub(1)?;
    values.get(at).copied()
}

fn ms(micros: i64) -> String {
    let sign = if micros < 0 { "-" } else { "" };
    let magnitude = micros.unsigned_abs();
    format!("{sign}{}.{:03}", magnitude / 1000, magnitude % 1000)
}

/// The display refresh both environment files record; a change during the trial fails it.
pub(super) fn refresh_hz(before: &str, after: &str) -> Result<u32> {
    let (before, after) = (recorded_refresh(before)?, recorded_refresh(after)?);
    ensure!(
        before == after,
        "display refresh changed during the trial ({before} Hz, then {after} Hz)"
    );
    Ok(before)
}

fn recorded_refresh(environment: &str) -> Result<u32> {
    let mut values = environment
        .split_whitespace()
        .filter_map(|token| token.strip_prefix("refresh_hz="));
    let value = values
        .next()
        .context("the environment records no refresh_hz")?;
    ensure!(
        values.next().is_none(),
        "the environment records refresh_hz twice"
    );
    let hz: u32 = number(value)?;
    ensure!(hz > 0, "invalid refresh_hz");
    Ok(hz)
}

#[cfg(test)]
mod tests;
