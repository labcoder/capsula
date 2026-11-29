//! Local stamps for the fixed offline Responses drawing replay.

use std::io::{self, Write};
use std::sync::atomic::Ordering;

use kumochi_protocol::message::{RunId, SceneId, SegmentId};

use super::Observation;

pub(crate) const REPLAY_CALL: &str = "draw-timing";
pub(crate) const REPLAY_STEPS: [&str; 4] =
    ["plot", "timing-first", "timing-second", "timing-third"];
/// The spoken segments a narrated replay makes: one for each timing step.
const SPOKEN: usize = REPLAY_STEPS.len() - 1;

#[derive(Clone, Copy)]
pub(crate) enum DrawStage<'a> {
    Call,
    First(usize),
    Close {
        record: usize,
        bytes: usize,
    },
    Durable {
        scene: SceneId,
        step: &'a str,
    },
    Pipe {
        scene: SceneId,
        index: u32,
        step: &'a str,
    },
}

#[derive(Default)]
pub(super) struct DrawReceipt {
    call: Option<(RunId, u64)>,
    steps: [Step; REPLAY_STEPS.len()],
    /// Each segment's total samples and output rate, as its final chunk carried them.
    speech: [Option<(u32, u32)>; SPOKEN],
    invalid: bool,
}

#[derive(Default)]
struct Step {
    first: Option<u64>,
    closed: Option<(u64, usize)>,
    durable: Option<(SceneId, u64)>,
    pipe: Option<u64>,
}

impl Observation {
    pub(crate) fn mark_draw(&self, run: RunId, at: Option<u64>, stage: DrawStage<'_>) {
        if let Some(draw) = &self.draw
            && let Ok(mut draw) = draw.lock()
            && !at.is_some_and(|at| draw.mark(run, at, stage))
        {
            draw.invalid = true;
        }
    }

    /// The run's spoken `segment` ended with `samples` at the output `rate`. It runs beside the
    /// final audio's send, so a busy receipt counts the mark lost instead of waiting.
    pub(crate) fn mark_speech(&self, run: RunId, segment: SegmentId, samples: u32, rate: u32) {
        let Some(draw) = &self.draw else {
            return;
        };
        let Ok(mut draw) = draw.try_lock() else {
            self.speech_lost.fetch_add(1, Ordering::AcqRel);
            return;
        };
        if !draw.speech(run, segment, samples, rate) {
            draw.invalid = true;
        }
    }
}

impl DrawReceipt {
    fn mark(&mut self, run: RunId, at: u64, stage: DrawStage<'_>) -> bool {
        if matches!(stage, DrawStage::Call) {
            return self.call.replace((run, at)).is_none();
        }
        if self.call.is_none_or(|(owner, _)| owner != run) {
            return false;
        }
        match stage {
            DrawStage::Call => false,
            DrawStage::First(record) => self
                .steps
                .get_mut(record)
                .is_some_and(|step| step.first.replace(at).is_none()),
            DrawStage::Close { record, bytes } => self
                .steps
                .get_mut(record)
                .is_some_and(|step| bytes > 0 && step.closed.replace((at, bytes)).is_none()),
            DrawStage::Durable { scene, step } => REPLAY_STEPS
                .iter()
                .position(|id| *id == step)
                .is_some_and(|index| self.steps[index].durable.replace((scene, at)).is_none()),
            DrawStage::Pipe { scene, index, step } => usize::try_from(index).is_ok_and(|index| {
                REPLAY_STEPS.get(index) == Some(&step)
                    && self.steps[index]
                        .durable
                        .is_some_and(|(stored, _)| scene == stored)
                    && self.steps[index].pipe.replace(at).is_none()
            }),
        }
    }

    fn speech(&mut self, run: RunId, segment: SegmentId, samples: u32, rate: u32) -> bool {
        self.call.is_some_and(|(owner, _)| owner == run)
            && rate > 0
            && usize::try_from(segment.0)
                .ok()
                .and_then(|at| self.speech.get_mut(at))
                .is_some_and(|slot| slot.replace((samples, rate)).is_none())
    }

    /// `lost` final-audio marks were dropped; the rows after the first missing segment go with
    /// them, and a `speech_lost` row counts them.
    pub(super) fn write(&self, pid: u32, lost: u32, out: &mut impl Write) -> io::Result<()> {
        let invalid = || io::Error::other("incomplete drawing timing receipt");
        let (run, call) = self.call.filter(|_| !self.invalid).ok_or_else(invalid)?;
        let scene = self.steps[0].durable.ok_or_else(invalid)?.0;
        for (index, step) in self.steps.iter().enumerate() {
            let first = step.first.ok_or_else(invalid)?;
            let (close, bytes) = step.closed.ok_or_else(invalid)?;
            let (stored, ack) = step.durable.ok_or_else(invalid)?;
            let pipe = step.pipe.ok_or_else(invalid)?;
            if scene != stored || ![call, first, close, ack, pipe].is_sorted() {
                return Err(invalid());
            }
            writeln!(
                out,
                "draw {pid} {} {} {index} {bytes} {call} {first} {close} {ack} {pipe}",
                run.0, scene.0
            )?;
        }
        let spoken = self.speech.iter().take_while(|slot| slot.is_some()).count();
        if lost == 0 && self.speech[spoken..].iter().any(Option::is_some) {
            return Err(invalid());
        }
        for (segment, (samples, rate)) in self.speech[..spoken].iter().flatten().enumerate() {
            writeln!(out, "speech {pid} {} {segment} {samples} {rate}", run.0)?;
        }
        if lost > 0 {
            writeln!(out, "speech_lost {pid} {lost}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use kumochi_protocol::message::{RunId, SceneId, SegmentId};

    use super::{DrawReceipt, DrawStage, REPLAY_STEPS};

    /// Marks `speech` as (run, segment, samples, rate) on an otherwise complete receipt.
    fn spoken(speech: &[(u64, u32, u32, u32)]) -> Vec<String> {
        spoken_with(speech, None)
    }

    /// As [`spoken`], with the receipt held elsewhere while mark `busy` is made.
    fn spoken_with(speech: &[(u64, u32, u32, u32)], busy: Option<usize>) -> Vec<String> {
        let (run, scene) = (RunId(9), SceneId(11));
        let out = Arc::new(Mutex::new(Vec::new()));
        let capture = Arc::clone(&out);
        let observation =
            super::super::fixture_mode(1, Some(DrawReceipt::default()), move |line| {
                capture.lock().unwrap().push(line.to_owned());
            });
        observation.mark_draw(run, Some(100), DrawStage::Call);
        for (index, step) in REPLAY_STEPS.into_iter().enumerate() {
            observation.mark_draw(run, Some(120), DrawStage::First(index));
            observation.mark_draw(
                run,
                Some(130),
                DrawStage::Close {
                    record: index,
                    bytes: 15,
                },
            );
            observation.mark_draw(run, Some(140), DrawStage::Durable { scene, step });
            let index = u32::try_from(index).unwrap();
            observation.mark_draw(run, Some(155), DrawStage::Pipe { scene, index, step });
        }
        for (at, &(owner, segment, samples, rate)) in speech.iter().enumerate() {
            let held =
                (busy == Some(at)).then(|| observation.draw.as_ref().unwrap().lock().unwrap());
            observation.mark_speech(RunId(owner), SegmentId(segment), samples, rate);
            drop(held);
        }
        observation.finish();
        let rows = out.lock().unwrap();
        rows.iter().skip(5).cloned().collect()
    }

    #[test]
    fn speech_rows_follow_the_steps_once_per_segment_in_order() {
        let pid = std::process::id();
        let none = spoken(&[]);
        assert_eq!(none.len(), 1);
        assert!(none[0].starts_with(&format!("final {pid} 0 0 ")));
        let three = spoken(&[
            (9, 0, 1_200, 48_000),
            (9, 1, 0, 48_000),
            (9, 2, 96_000, 44_100),
        ]);
        assert_eq!(three.len(), 4);
        assert_eq!(
            three[..3],
            [
                format!("speech {pid} 9 0 1200 48000"),
                format!("speech {pid} 9 1 0 48000"),
                format!("speech {pid} 9 2 96000 44100"),
            ]
        );
        assert!(three[3].starts_with(&format!("final {pid} 0 0 ")));
        for invalid in [
            &[(9, 0, 1, 48_000), (9, 0, 1, 48_000)][..],
            &[(9, 3, 1, 48_000)],
            &[(9, 1, 1, 48_000)],
            &[(8, 0, 1, 48_000)],
            &[(9, 0, 1, 0)],
        ] {
            assert_eq!(spoken(invalid), Vec::<String>::new(), "{invalid:?}");
        }
    }

    #[test]
    fn a_busy_receipt_counts_the_final_audio_mark_lost_instead_of_waiting() {
        let pid = std::process::id();
        let three = [
            (9, 0, 1_200, 48_000),
            (9, 1, 0, 48_000),
            (9, 2, 96_000, 44_100),
        ];
        let first = format!("speech {pid} 9 0 1200 48000");
        let second = format!("speech {pid} 9 1 0 48000");
        let lost = format!("speech_lost {pid} 1");
        for (busy, expected) in [
            (0, vec![lost.clone()]),
            (1, vec![first.clone(), lost.clone()]),
            (2, vec![first, second, lost]),
        ] {
            let rows = spoken_with(&three, Some(busy));
            assert_eq!(rows[..rows.len() - 1], expected, "busy at {busy}");
            assert!(rows[rows.len() - 1].starts_with(&format!("final {pid} 0 0 ")));
        }
    }

    #[test]
    fn receipt_contains_only_key_size_and_ordered_clocks() {
        let (run, scene) = (RunId(9), SceneId(11));
        let pid = std::process::id();
        for pipe_missing in [false, true] {
            let out = Arc::new(Mutex::new(Vec::new()));
            let capture = Arc::clone(&out);
            let observation =
                super::super::fixture_mode(1, Some(DrawReceipt::default()), move |line| {
                    capture.lock().unwrap().push(line.to_owned());
                });
            observation.mark_draw(run, Some(100), DrawStage::Call);
            for (index, step) in REPLAY_STEPS.into_iter().enumerate() {
                observation.mark_draw(run, Some(120), DrawStage::First(index));
                observation.mark_draw(
                    run,
                    Some(130),
                    DrawStage::Close {
                        record: index,
                        bytes: 15,
                    },
                );
                observation.mark_draw(run, Some(140), DrawStage::Durable { scene, step });
                if !pipe_missing || index != 2 {
                    observation.mark_draw(
                        run,
                        Some(155),
                        DrawStage::Pipe {
                            scene,
                            index: u32::try_from(index).unwrap(),
                            step,
                        },
                    );
                }
            }
            observation.finish();
            let rows = out.lock().unwrap();
            assert!(rows[0].starts_with(&format!("ready {pid} 1 ")));
            if pipe_missing {
                assert!(!rows.iter().any(|line| line.starts_with("final ")));
            } else {
                assert_eq!(rows.len(), 6);
                assert!(rows[5].starts_with(&format!("final {pid} 0 0 ")));
                assert_eq!(
                    rows[1..5],
                    [
                        format!("draw {pid} 9 11 0 15 100 120 130 140 155"),
                        format!("draw {pid} 9 11 1 15 100 120 130 140 155"),
                        format!("draw {pid} 9 11 2 15 100 120 130 140 155"),
                        format!("draw {pid} 9 11 3 15 100 120 130 140 155"),
                    ]
                );
            }
        }
    }
}
