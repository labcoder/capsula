//! Keyed draw timing rows in the ordinary native observer.

use anyhow::{Context as _, Result, bail, ensure};

use super::{Observation, fields, number, positive};

pub(in crate::gate) const DRAW_STEPS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::gate) struct DrawKey {
    pub(in crate::gate) run: u64,
    pub(in crate::gate) scene: u64,
    pub(in crate::gate) index: usize,
}

#[derive(Debug, Default, Clone, Copy)]
pub(in crate::gate) struct DrawStep {
    pub(in crate::gate) key: Option<DrawKey>,
    pub(in crate::gate) ready: Option<i64>,
    pub(in crate::gate) active: Option<Active>,
    pub(in crate::gate) paint: Option<i64>,
    pub(in crate::gate) onset: Option<Onset>,
    /// A conducted onset the shell's counter couldn't map; the step has no measured onset.
    pub(in crate::gate) unmapped: bool,
    /// The speech segment and the stamp of the link's narrated-head handoff.
    pub(in crate::gate) narrate: Option<(u32, i64)>,
    pub(in crate::gate) allow: Option<i64>,
    /// Whether the step's allowed speech was heard to the end, once the speaker reported it over.
    pub(in crate::gate) spoken: Option<bool>,
}

/// A conducted activation: the predicted onset, or the activation stamp when it fell back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::gate) struct Onset {
    pub(in crate::gate) qpc: i64,
    pub(in crate::gate) conducted: bool,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::gate) struct Active {
    pub(in crate::gate) qpc: i64,
    pub(in crate::gate) segment_ms: u64,
    pub(in crate::gate) entrance_ms: u64,
    pub(in crate::gate) narrated: bool,
}

impl Observation {
    pub(in crate::gate) fn all_painted(&self) -> bool {
        self.draw_steps.iter().all(|step| step.paint.is_some())
    }

    /// The last step's speech reached a terminal outcome: the speaker reported it over, so its
    /// final audio is in, or the step activated on its authored clock and has no speech.
    pub(in crate::gate) fn last_speech_settled(&self) -> bool {
        self.draw_steps[DRAW_STEPS - 1].spoken.is_some()
            || self.draw_steps[DRAW_STEPS - 1]
                .onset
                .is_some_and(|onset| !onset.conducted)
    }

    pub(super) fn accept_draw_timing(&mut self, kind: &str, text: &str) -> Result<()> {
        match kind {
            "draw_ready" => {
                let [run, scene, index, qpc] = fields(text, ["run", "scene", "index", "qpc"])?;
                let step = self.draw_step(key(run, scene, index)?)?;
                ensure!(step.ready.is_none(), "duplicate draw ready stamp");
                step.ready = Some(positive(qpc)?);
            }
            "draw_active" => {
                let [run, scene, index, qpc, segment, entrance, narrated] = fields(
                    text,
                    [
                        "run",
                        "scene",
                        "index",
                        "qpc",
                        "segment_ms",
                        "entrance_ms",
                        "narrated",
                    ],
                )?;
                let qpc = positive(qpc)?;
                let step = self.draw_step(key(run, scene, index)?)?;
                ensure!(
                    step.active.is_none() && step.ready.is_some_and(|ready| ready <= qpc),
                    "duplicate or unordered draw active stamp"
                );
                step.active = Some(Active {
                    qpc,
                    segment_ms: number(segment)?,
                    entrance_ms: number(entrance)?,
                    narrated: bit(narrated, "narration")?,
                });
            }
            "draw_paint" => {
                let [run, scene, index, qpc] = fields(text, ["run", "scene", "index", "qpc"])?;
                let qpc = positive(qpc)?;
                let step = self.draw_step(key(run, scene, index)?)?;
                ensure!(
                    step.paint.is_none() && step.active.is_some_and(|active| active.qpc <= qpc),
                    "duplicate or unordered draw paint stamp"
                );
                step.paint = Some(qpc);
            }
            "draw_onset" => {
                let [run, scene, index, qpc, conducted] =
                    fields(text, ["run", "scene", "index", "qpc", "conducted"])?;
                let onset = Onset {
                    qpc: positive(qpc)?,
                    conducted: bit(conducted, "conducted")?,
                };
                let step = self.draw_step(key(run, scene, index)?)?;
                ensure!(
                    step.onset.is_none() && !step.unmapped,
                    "duplicate draw onset stamp"
                );
                step.onset = Some(onset);
            }
            "draw_unmapped" => {
                let [run, scene, index, qpc] = fields(text, ["run", "scene", "index", "qpc"])?;
                positive(qpc)?;
                let step = self.draw_step(key(run, scene, index)?)?;
                ensure!(
                    step.onset.is_none() && !step.unmapped,
                    "duplicate draw onset stamp"
                );
                step.unmapped = true;
            }
            "draw_narrate" => {
                let [run, scene, index, qpc, segment] =
                    fields(text, ["run", "scene", "index", "qpc", "segment"])?;
                let narrate = (number(segment)?, positive(qpc)?);
                let step = self.draw_step(key(run, scene, index)?)?;
                ensure!(step.narrate.is_none(), "duplicate draw narrate stamp");
                step.narrate = Some(narrate);
            }
            "draw_allow" => {
                let [run, scene, index, qpc] = fields(text, ["run", "scene", "index", "qpc"])?;
                let qpc = positive(qpc)?;
                let step = self.draw_step(key(run, scene, index)?)?;
                ensure!(
                    step.allow.is_none() && step.narrate.is_some_and(|(_, at)| at <= qpc),
                    "duplicate or unordered draw allow stamp"
                );
                step.allow = Some(qpc);
            }
            "draw_spoken" => {
                let [run, scene, index, qpc, played] =
                    fields(text, ["run", "scene", "index", "qpc", "played"])?;
                let qpc = positive(qpc)?;
                let played = bit(played, "played")?;
                let step = self.draw_step(key(run, scene, index)?)?;
                ensure!(
                    step.spoken.is_none() && step.allow.is_some_and(|allow| allow <= qpc),
                    "duplicate or unordered draw spoken stamp"
                );
                step.spoken = Some(played);
            }
            _ => bail!("unknown draw timing stamp"),
        }
        Ok(())
    }

    fn draw_step(&mut self, key: DrawKey) -> Result<&mut DrawStep> {
        ensure!(
            self.draw_steps
                .iter()
                .filter_map(|step| step.key)
                .all(|previous| previous.run == key.run && previous.scene == key.scene),
            "shell draw rows changed run or scene"
        );
        let step = self
            .draw_steps
            .get_mut(key.index)
            .context("unexpected shell draw index")?;
        step.key = Some(key);
        Ok(step)
    }
}

fn bit(text: &str, name: &str) -> Result<bool> {
    match text {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => bail!("invalid draw {name} bit"),
    }
}

fn key(run: &str, scene: &str, index: &str) -> Result<DrawKey> {
    let (run, scene, index) = (number(run)?, number(scene)?, number(index)?);
    ensure!(run > 0 && scene > 0, "zero shell draw identifier");
    Ok(DrawKey { run, scene, index })
}
