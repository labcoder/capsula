use std::fs;

use super::{
    Display, EXPLANATION, FILE, FILE_CAP, Sample, Spoken, State, ms, parse, pool, rank, read,
    refresh_hz, summary, trial,
};
use crate::gate::observation::{DRAW_STEPS, DrawKey, DrawStep, Onset};
use crate::scratch;

const DISPLAY: Display = Display {
    refresh_hz: 144,
    max_frame_rate: 144,
};

fn key(index: usize) -> DrawKey {
    DrawKey {
        run: 9,
        scene: 11,
        index,
    }
}

fn steps() -> [DrawStep; DRAW_STEPS] {
    let onset = |qpc, conducted| Some(Onset { qpc, conducted });
    [
        DrawStep {
            key: Some(key(0)),
            paint: Some(2_000),
            ..DrawStep::default()
        },
        DrawStep {
            key: Some(key(1)),
            paint: Some(20_000),
            onset: onset(15_000, true),
            narrate: Some((0, 5_000)),
            allow: Some(6_000),
            ..DrawStep::default()
        },
        DrawStep {
            key: Some(key(2)),
            paint: Some(40_000),
            onset: onset(38_000, true),
            narrate: Some((1, 21_000)),
            allow: Some(22_000),
            ..DrawStep::default()
        },
        DrawStep {
            key: Some(key(3)),
            paint: Some(52_000),
            onset: onset(50_000, false),
            narrate: Some((2, 41_000)),
            ..DrawStep::default()
        },
    ]
}

const SPOKEN: [Spoken; 3] = [
    Spoken {
        samples: 480,
        rate: 24_000,
    },
    Spoken {
        samples: 0,
        rate: 48_000,
    },
    Spoken {
        samples: 4_800,
        rate: 48_000,
    },
];

#[test]
fn a_trial_joins_each_speech_onset_with_its_paint_and_derives_the_gap() {
    let dir = scratch::dir("draw-skew-trial");
    let text = trial(&dir, 1_000, &steps(), &SPOKEN, 1_000_000, DISPLAY).unwrap();
    let expected: &str = concat!(
        "skew run=9 scene=11 index=1 state=measured refresh_hz=144 max_frame_rate=144 onset_us=14000 paint_us=19000 skew_us=5000 narrate_to_allow_us=1000 allow_to_onset_us=9000 derived_gap_us=NA\n",
        "skew run=9 scene=11 index=2 state=measured refresh_hz=144 max_frame_rate=144 onset_us=37000 paint_us=39000 skew_us=2000 narrate_to_allow_us=1000 allow_to_onset_us=16000 derived_gap_us=3000\n",
        "skew run=9 scene=11 index=3 state=silent refresh_hz=144 max_frame_rate=144 onset_us=NA paint_us=51000 skew_us=NA narrate_to_allow_us=NA allow_to_onset_us=NA derived_gap_us=NA\n",
        "summary trials=1 steps=3 measured=2 silent=1 missing=0 refresh_hz=144 max_frame_rate=144 signed_skew_ms_p50=2.000 signed_skew_ms_p95=5.000 signed_skew_ms_max=5.000 abs_skew_ms_p50=2.000 abs_skew_ms_p95=5.000 abs_skew_ms_max=5.000 target_abs_p95_ms=50 met=inconclusive\n",
    );
    assert_eq!(text, format!("{EXPLANATION}{expected}"));
    assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), expected);
    assert_eq!(parse(expected).unwrap().len(), 3);
}

#[test]
fn only_a_trial_that_measured_every_speech_step_can_meet_the_target() {
    let dir = scratch::dir("draw-skew-complete");
    let mut complete = steps();
    complete[3].onset = Some(Onset {
        qpc: 50_000,
        conducted: true,
    });
    trial(&dir, 1_000, &complete, &SPOKEN, 1_000_000, DISPLAY).unwrap();
    let full = fs::read_to_string(dir.join(FILE)).unwrap();
    assert!(full.ends_with(" measured=3 silent=0 missing=0 refresh_hz=144 max_frame_rate=144 signed_skew_ms_p50=2.000 signed_skew_ms_p95=5.000 signed_skew_ms_max=5.000 abs_skew_ms_p50=2.000 abs_skew_ms_p95=5.000 abs_skew_ms_max=5.000 target_abs_p95_ms=50 met=1\n"), "{full}");
    trial(&dir, 1_000, &steps(), &SPOKEN, 1_000_000, DISPLAY).unwrap();
    let partial = fs::read_to_string(dir.join(FILE)).unwrap();
    assert!(partial.ends_with(" target_abs_p95_ms=50 met=inconclusive\n"));
    let pooled = |files: &[&String]| {
        let files: Vec<_> = files
            .iter()
            .enumerate()
            .map(|(at, text)| ((*text).clone(), format!("trial{at}")))
            .collect();
        pool(&files).unwrap()
    };
    let second = full.replace("paint_us=39000 skew_us=2000", "paint_us=39001 skew_us=2001");
    assert!(pooled(&[&full, &second]).starts_with("summary trials=2 steps=6 measured=6 "));
    assert!(pooled(&[&full, &second]).ends_with(" met=1"));
    assert_eq!(
        pooled(&[&full, &partial]),
        "summary trials=2 steps=6 measured=5 silent=1 missing=0 refresh_hz=144 max_frame_rate=144 signed_skew_ms_p50=2.000 signed_skew_ms_p95=5.000 signed_skew_ms_max=5.000 abs_skew_ms_p50=2.000 abs_skew_ms_p95=5.000 abs_skew_ms_max=5.000 target_abs_p95_ms=50 met=inconclusive"
    );
}

#[test]
fn a_trial_counts_a_missing_onset_and_refuses_a_crossed_segment() {
    let dir = scratch::dir("draw-skew-missing");
    let mut missing = steps();
    missing[2].onset = None;
    trial(&dir, 1_000, &missing, &SPOKEN[..1], 1_000_000, DISPLAY).unwrap();
    let text = fs::read_to_string(dir.join(FILE)).unwrap();
    let rows: Vec<_> = text.lines().collect();
    assert_eq!(
        rows[1],
        "skew run=9 scene=11 index=2 state=missing refresh_hz=144 max_frame_rate=144 onset_us=NA paint_us=39000 skew_us=NA narrate_to_allow_us=1000 allow_to_onset_us=NA derived_gap_us=NA"
    );
    assert!(rows[3].contains(" measured=1 silent=1 missing=1 "));
    let mut crossed = steps();
    crossed[1].narrate = Some((1, 5_000));
    assert_eq!(
        trial(&dir, 1_000, &crossed, &SPOKEN, 1_000_000, DISPLAY)
            .unwrap_err()
            .to_string(),
        "a narrated segment differs from its step"
    );
}

fn sample(skew: i64) -> Sample {
    Sample {
        state: State::Measured,
        display: DISPLAY,
        skew: Some(skew),
    }
}

#[test]
fn nearest_rank_percentiles_and_signed_milliseconds() {
    assert_eq!(rank(&[], 50), None);
    assert_eq!(rank(&[7], 95), Some(7));
    let twenty: Vec<i64> = (1..=20).collect();
    assert_eq!(rank(&twenty, 50), Some(10));
    assert_eq!(rank(&twenty, 95), Some(19));
    let twenty_one: Vec<i64> = (1..=21).collect();
    assert_eq!(rank(&twenty_one, 95), Some(20));
    assert_eq!(ms(-1_500), "-1.500");
    assert_eq!(ms(-999), "-0.999");
    assert_eq!(ms(0), "0.000");
    assert_eq!(ms(50_001), "50.001");
}

#[test]
fn the_target_holds_at_exactly_fifty_milliseconds_and_fails_one_microsecond_over() {
    let at = |skew| {
        let mut samples: Vec<_> = (0..20).map(|_| sample(-1_000)).collect();
        samples.push(sample(skew));
        summary(&samples, 7).unwrap()
    };
    assert!(
        at(-50_000)
            .ends_with("abs_skew_ms_p95=1.000 abs_skew_ms_max=50.000 target_abs_p95_ms=50 met=1")
    );
    let mut samples: Vec<_> = (0..19).map(|_| sample(-1_000)).collect();
    samples.extend([sample(50_000), sample(-50_001)]);
    let line = summary(&samples, 7).unwrap();
    assert!(line.starts_with("summary trials=7 steps=21 measured=21 silent=0 missing=0 "));
    assert!(line.contains(
        " signed_skew_ms_p50=-1.000 signed_skew_ms_p95=-1.000 signed_skew_ms_max=50.000 "
    ));
    assert!(
        line.ends_with("abs_skew_ms_p95=50.000 abs_skew_ms_max=50.001 target_abs_p95_ms=50 met=1")
    );
    samples[18] = sample(50_001);
    assert!(
        summary(&samples, 7)
            .unwrap()
            .ends_with("abs_skew_ms_p95=50.001 abs_skew_ms_max=50.001 target_abs_p95_ms=50 met=0")
    );
}

#[test]
fn a_summary_needs_rows_of_one_display_and_has_no_target_without_measurements() {
    assert_eq!(summary(&[], 1).unwrap_err().to_string(), "no skew rows");
    let mut capped = sample(1);
    capped.display.max_frame_rate = 60;
    assert_eq!(
        summary(&[sample(1), capped], 2).unwrap_err().to_string(),
        "skew rows mix refresh rates or frame caps"
    );
    let silent = Sample {
        state: State::Silent,
        display: DISPLAY,
        skew: None,
    };
    assert_eq!(
        summary(&[silent; 3], 1).unwrap(),
        "summary trials=1 steps=3 measured=0 silent=3 missing=0 refresh_hz=144 max_frame_rate=144 signed_skew_ms_p50=NA signed_skew_ms_p95=NA signed_skew_ms_max=NA abs_skew_ms_p50=NA abs_skew_ms_p95=NA abs_skew_ms_max=NA target_abs_p95_ms=50 met=inconclusive"
    );
    assert!(
        summary(&[sample(1); 3], 2)
            .unwrap()
            .ends_with(" met=inconclusive"),
        "a trial's rows are missing from the pool"
    );
}

const ROW: &str = "skew run=9 scene=11 index=1 state=measured refresh_hz=60 max_frame_rate=60 onset_us=5 paint_us=2 skew_us=-3 narrate_to_allow_us=NA allow_to_onset_us=NA derived_gap_us=NA\n";

/// `row` as speech steps 1 to `count` of one trial.
fn rows(row: &str, count: usize) -> String {
    (1..=count)
        .map(|index| row.replace("index=1", &format!("index={index}")))
        .collect()
}

#[test]
fn a_skew_file_holds_exactly_three_complete_rows() {
    let three = rows(ROW, 3);
    let parsed = parse(&format!("{three}summary trials=1\n")).unwrap();
    assert_eq!(
        parsed,
        [Sample {
            state: State::Measured,
            display: Display {
                refresh_hz: 60,
                max_frame_rate: 60
            },
            skew: Some(-3),
        }; 3]
    );
    for (text, expected) in [
        (String::new(), "truncated skew file"),
        (three.trim_end().to_owned(), "truncated skew file"),
        ("\n".to_owned(), "unknown skew row"),
        (rows(ROW, 2), "a skew file holds three speech steps"),
        (rows(ROW, 4), "a skew file holds three speech steps"),
        (
            rows(&ROW.replace("skew_us=-3", "skew_us=NA"), 3),
            "invalid skew row",
        ),
        (
            rows(&ROW.replace("onset_us=5", "onset_us=NA"), 3),
            "invalid skew row",
        ),
        (
            rows(&ROW.replace("state=measured", "state=silent"), 3),
            "invalid skew row",
        ),
        (
            rows(
                &ROW.replace("state=measured", "state=silent")
                    .replace("onset_us=5", "onset_us=NA")
                    .replace("skew_us=-3", "skew_us=NA")
                    .replace("derived_gap_us=NA", "derived_gap_us=4"),
                3,
            ),
            "invalid skew row",
        ),
        (
            rows(&ROW.replace("skew_us=-3", "skew_us=-5"), 3),
            "skew_us differs from paint_us minus onset_us",
        ),
        (
            rows(&ROW.replace("paint_us=2", "paint_us=NA"), 3),
            "invalid observer integer",
        ),
        (
            rows(&ROW.replace("onset_us=5", "onset_us=5x"), 3),
            "invalid observer integer",
        ),
        (
            rows(
                &ROW.replace("narrate_to_allow_us=NA", "narrate_to_allow_us="),
                3,
            ),
            "invalid observer integer",
        ),
        (
            rows(&ROW.replace("state=measured", "state=late"), 3),
            "invalid skew state",
        ),
        (
            rows(&ROW.replace("refresh_hz=60", "refresh_hz=0"), 3),
            "invalid skew row",
        ),
        (
            rows(&ROW.replace("max_frame_rate=60", "max_frame_rate=61"), 3),
            "61 isn't a frame rate cap",
        ),
        (
            rows(&ROW.replace("max_frame_rate=60", "max_frame_rate=0"), 3),
            "0 isn't a frame rate cap",
        ),
        (
            rows(&ROW.replace(" derived_gap_us=NA", ""), 3),
            "missing observer field",
        ),
    ] {
        assert_eq!(parse(&text).unwrap_err().to_string(), expected, "{text:?}");
    }
}

#[test]
fn a_skew_file_holds_steps_one_to_three_of_one_nonzero_run_and_scene() {
    for (text, expected) in [
        (ROW.repeat(3), "a skew file holds indices 1 to 3 in order"),
        (
            rows(ROW, 3).replace("index=3", "index=4"),
            "a skew file holds indices 1 to 3 in order",
        ),
        (
            rows(ROW, 3).replacen("run=9", "run=8", 1),
            "a skew file mixes runs or scenes",
        ),
        (
            rows(ROW, 3).replacen("scene=11 index=2", "scene=12 index=2", 1),
            "a skew file mixes runs or scenes",
        ),
        (
            rows(&ROW.replace("run=9", "run=0"), 3),
            "invalid skew run or scene",
        ),
        (
            rows(&ROW.replace("scene=11", "scene=0"), 3),
            "invalid skew run or scene",
        ),
    ] {
        assert_eq!(parse(&text).unwrap_err().to_string(), expected, "{text:?}");
    }
}

#[test]
fn a_pool_refuses_a_repeated_file_and_names_the_file_it_cannot_read() {
    let trial = |paint: &str| (rows(&ROW.replace("paint_us=2", paint), 3), paint.to_owned());
    let (first, second) = (trial("paint_us=2"), trial("paint_us=3"));
    let second = (second.0.replace("skew_us=-3", "skew_us=-2"), second.1);
    assert!(
        pool(&[first.clone(), second.clone()])
            .unwrap()
            .starts_with("summary trials=2 steps=6 measured=6 "),
        "two launches may share a run and scene"
    );
    let copy = (first.0.clone(), "copy".to_owned());
    assert_eq!(
        pool(&[first.clone(), second, copy])
            .unwrap_err()
            .to_string(),
        "copy repeats an earlier skew file"
    );
    let crossed = (first.0.replacen("run=9", "run=8", 1), "crossed".to_owned());
    assert_eq!(
        format!("{:#}", pool(&[first.clone(), crossed]).unwrap_err()),
        "reading crossed: a skew file mixes runs or scenes"
    );
    let malformed = (
        first.0.replacen("refresh_hz=60", "refresh_hz=6O", 1),
        "malformed".to_owned(),
    );
    assert_eq!(
        format!("{:#}", pool(&[first, malformed]).unwrap_err()),
        "reading malformed: invalid observer integer"
    );
    assert_eq!(
        pool(&[]).unwrap_err().to_string(),
        "summarize needs at least one skew file"
    );
}

#[test]
fn a_skew_file_is_read_up_to_its_bound() {
    let cap = usize::try_from(FILE_CAP).unwrap();
    assert_eq!(read("x".repeat(cap).as_bytes()).unwrap().len(), cap);
    assert_eq!(
        read("x".repeat(cap + 1).as_bytes())
            .unwrap_err()
            .to_string(),
        "skew file exceeds bound"
    );
}

#[test]
fn the_refresh_rate_is_read_once_from_each_environment_and_must_not_change() {
    let environment = |hz: &str| {
        format!("primary_width_px=2560 monitors=1 refresh_hz={hz}\nprocess_snapshot_exit=0\n")
    };
    assert_eq!(
        refresh_hz(&environment("144"), &environment("144")).unwrap(),
        144
    );
    assert_eq!(
        refresh_hz(&environment("144"), &environment("60"))
            .unwrap_err()
            .to_string(),
        "display refresh changed during the trial (144 Hz, then 60 Hz)"
    );
    for (bad, expected) in [
        (
            "monitors=1\n".to_owned(),
            "the environment records no refresh_hz",
        ),
        (String::new(), "the environment records no refresh_hz"),
        (
            format!("{}refresh_hz=144\n", environment("144")),
            "the environment records refresh_hz twice",
        ),
        (environment("0"), "invalid refresh_hz"),
        (environment(""), "invalid observer integer"),
        (environment("1x4"), "invalid observer integer"),
    ] {
        assert_eq!(
            refresh_hz(&bad, &environment("144"))
                .unwrap_err()
                .to_string(),
            expected,
            "{bad:?}"
        );
    }
}
