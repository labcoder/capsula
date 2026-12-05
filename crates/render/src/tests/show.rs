//! The pictures a host shows, composed frame by frame on raw frames: pure rules, no GPU, no
//! clock but the instants each test passes.

use std::time::{Duration, Instant};

use kumochi_protocol::message::SceneId;
use kumochi_scene::GlobalBudget;
use kumochi_shell_core::presenter::Stage;

use super::{filler, fixture, labelled};
use crate::{
    Failure, FrameBuf, GeometryId, Outcome, Picture, Record, Stager, Swap,
    limits::{PICTURES, STAGE_RECORDS},
    record,
    stage::{Geometry, Show},
};

/// One listing: scene, geometry, hold and how many records.
type Listing = (u64, u64, Option<Instant>, usize);

/// A record that names its scene and geometry, so a test can tell whose records it reads.
fn marked(scene: u64, geometry: u64, at: usize) -> Record {
    let [scene, geometry] = [scene, geometry].map(|n| u32::try_from(n).expect("a small id"));
    filler(scene, geometry, u32::try_from(at).expect("a small place"))
}

fn frame(listings: &[Listing], swap: Option<Swap>) -> FrameBuf {
    let mut buf = FrameBuf::new();
    for &(scene, geometry, hold, records) in listings {
        let listed = buf.picture(SceneId(scene), GeometryId(geometry), hold, |list| {
            (0..records).try_for_each(|at| list.push(marked(scene, geometry, at)))
        });
        assert_eq!(listed, Ok(true), "the listing fits");
    }
    buf.set_swap(swap);
    buf
}

fn swap(successor: u64, replaced: &[u64], until: Instant) -> Swap {
    let mut names = [None; PICTURES];
    for (name, scene) in names.iter_mut().zip(replaced) {
        *name = Some(SceneId(*scene));
    }
    Swap {
        successor: SceneId(successor),
        replaced: names,
        until,
    }
}

/// What the stage thread holds: `built` geometries are built, `failed` failed, the rest absent.
fn holds(built: &[u64], failed: &[u64]) -> impl Fn(GeometryId) -> Geometry {
    let [built, failed] = [built.to_vec(), failed.to_vec()];
    move |GeometryId(id)| {
        if failed.contains(&id) {
            Geometry::Failed(Failure::Build)
        } else if built.contains(&id) {
            Geometry::Built
        } else {
            Geometry::Absent
        }
    }
}

fn scenes(buf: &FrameBuf) -> Vec<u64> {
    buf.pictures()
        .iter()
        .map(|picture| picture.scene.0)
        .collect()
}

fn entry(buf: &FrameBuf, scene: u64) -> Picture {
    *buf.pictures()
        .iter()
        .find(|picture| picture.scene == SceneId(scene))
        .expect("an entry for the scene")
}

fn geometries(show: &Show) -> Vec<u64> {
    let mut ids: Vec<u64> = show.geometries().map(|GeometryId(id)| id).collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// A show whose shown list is `listings`, every geometry built, composed and adopted at `now`.
fn showing(listings: &[Listing], now: Instant) -> Show {
    let mut show = Show::new();
    let built: Vec<u64> = listings.iter().map(|listing| listing.1).collect();
    show.compose(&frame(listings, None), now, holds(&built, &[]));
    show.adopt();
    show
}

fn ms(start: Instant, n: u64) -> Instant {
    start + Duration::from_millis(n)
}

/// A nanosecond before `until`.
fn before(until: Instant) -> Instant {
    until
        .checked_sub(Duration::from_nanos(1))
        .expect("an earlier instant")
}

#[test]
fn an_unlisted_entry_with_no_hold_leaves_at_once() {
    let now = Instant::now();
    let mut show = showing(&[(1, 1, None, 1), (2, 2, None, 1)], now);
    assert!(show.unlist(&frame(&[(2, 2, None, 1)], None), now));
    assert_eq!(scenes(show.shown()), [2]);
}

#[test]
fn a_hold_ends_at_its_instant_and_not_a_nanosecond_before() {
    let now = Instant::now();
    let until = ms(now, 10);
    let mut show = showing(&[(1, 1, Some(until), 1)], now);
    assert!(!show.expire(before(until)), "a nanosecond before, it stays");
    assert_eq!(scenes(show.shown()), [1]);
    assert!(show.expire(until), "at the instant, it leaves");
    assert_eq!(show.shown().pictures().len(), 0);
    let mut show = showing(&[(1, 1, Some(until), 1)], now);
    let listed = frame(&[(1, 1, Some(until), 1)], None);
    let answers = show.compose(&listed, before(until), holds(&[1], &[]));
    assert_eq!(answers[0], Some(Outcome::Presented));
    let answers = show.compose(&listed, until, holds(&[1], &[]));
    assert_eq!(answers[0], Some(Outcome::Dropped));
    assert_eq!(show.candidate().pictures().len(), 0);
}

#[test]
fn a_later_listing_cannot_move_a_hold() {
    let now = Instant::now();
    let until = ms(now, 10);
    let mut show = showing(&[(1, 1, Some(until), 1)], now);
    let later = frame(&[(1, 2, Some(ms(now, 50)), 2)], None);
    assert_eq!(
        show.compose(&later, now, holds(&[2], &[]))[0],
        Some(Outcome::Presented)
    );
    show.adopt();
    let held = entry(show.shown(), 1);
    assert_eq!(
        (held.geometry, held.hold),
        (GeometryId(2), Some(until)),
        "new records, first hold"
    );
    assert!(show.expire(until));
    assert_eq!(show.shown().pictures().len(), 0);
}

#[test]
fn a_frame_listing_an_expired_picture_again_does_not_put_it_back() {
    let now = Instant::now();
    let until = ms(now, 10);
    let mut show = showing(&[(1, 1, Some(until), 1)], now);
    assert!(show.expire(until));
    let again = frame(&[(1, 1, Some(until), 1)], None);
    assert_eq!(
        show.compose(&again, ms(now, 11), holds(&[1], &[]))[0],
        Some(Outcome::Dropped)
    );
    assert_eq!(show.candidate().pictures().len(), 0);
}

#[test]
fn a_live_entry_listed_frozen_past_its_deadline_leaves_built_or_not() {
    let now = Instant::now();
    let until = ms(now, 10);
    for built in [&[][..], &[2]] {
        let mut show = showing(&[(1, 1, None, 1)], now);
        let late = frame(&[(1, 2, Some(until), 1)], None);
        assert_eq!(
            show.compose(&late, until, holds(built, &[]))[0],
            Some(Outcome::Dropped)
        );
        assert!(
            show.candidate().pictures().is_empty(),
            "built {built:?}: nothing of it"
        );
    }
}

#[test]
fn a_hold_that_runs_out_before_compose_is_not_in_the_candidate() {
    let now = Instant::now();
    let until = ms(now, 10);
    let mut show = showing(&[(1, 1, Some(until), 1)], now);
    assert!(!show.expire(before(until)));
    show.compose(
        &frame(&[(1, 1, Some(until), 1)], None),
        until,
        holds(&[1], &[]),
    );
    assert!(show.candidate().pictures().is_empty(), "listed frozen");
    let waiting = frame(&[(9, 9, None, 1)], Some(swap(9, &[1], ms(now, 50))));
    show.compose(&waiting, until, holds(&[], &[]));
    assert!(show.candidate().pictures().is_empty(), "kept by the swap");
}

#[test]
fn an_unbuilt_views_scene_keeps_its_old_geometry_and_records_and_answers_dropped() {
    let now = Instant::now();
    let mut show = showing(&[(1, 1, None, 3)], now);
    let answers = show.compose(&frame(&[(1, 2, None, 2)], None), now, holds(&[], &[]));
    assert_eq!(answers[0], Some(Outcome::Dropped));
    let kept = entry(show.candidate(), 1);
    assert_eq!(kept.geometry, GeometryId(1));
    let old: Vec<Record> = (0..3).map(|at| marked(1, 1, at)).collect();
    assert_eq!(show.candidate().records(&kept), old.as_slice());
}

#[test]
fn a_live_entry_listed_frozen_with_its_geometry_absent_takes_the_hold_and_leaves_on_time() {
    let now = Instant::now();
    let until = ms(now, 10);
    let mut show = showing(&[(1, 1, None, 1)], now);
    let frozen = frame(&[(1, 2, Some(until), 1)], None);
    assert_eq!(
        show.compose(&frozen, now, holds(&[], &[]))[0],
        Some(Outcome::Dropped)
    );
    show.adopt();
    assert_eq!(entry(show.shown(), 1).geometry, GeometryId(1));
    assert_eq!(show.next_expiry(), Some(until));
    assert!(show.expire(until), "it leaves with no further frame");
    assert_eq!(show.shown().pictures().len(), 0);
}

#[test]
fn a_frozen_picture_waits_for_its_successor_and_leaves_when_it_is_drawn() {
    let now = Instant::now();
    let until = ms(now, 10);
    let mut show = showing(&[(1, 1, Some(until), 1), (2, 2, None, 1)], now);
    let handoff = frame(
        &[(2, 2, None, 1), (3, 3, None, 1)],
        Some(swap(3, &[1], until)),
    );
    assert!(!show.unlist(&handoff, now), "the swap keeps A");
    let answers = show.compose(&handoff, now, holds(&[2], &[]));
    assert_eq!(
        answers[..2],
        [Some(Outcome::Presented), Some(Outcome::Dropped)]
    );
    assert_eq!(scenes(show.candidate()), [1, 2], "S absent: A stays");
    let answers = show.compose(&handoff, now, holds(&[2, 3], &[]));
    assert_eq!(answers[..2], [Some(Outcome::Presented); 2]);
    assert_eq!(scenes(show.candidate()), [2, 3], "S drawn: A leaves");
}

#[test]
fn a_successor_arrives_while_another_listed_picture_is_still_building() {
    let now = Instant::now();
    let until = ms(now, 10);
    let mut show = showing(&[(1, 1, Some(until), 1), (2, 2, None, 1)], now);
    let handoff = frame(
        &[(2, 4, None, 1), (3, 3, None, 1)],
        Some(swap(3, &[1], until)),
    );
    show.compose(&handoff, now, holds(&[3], &[]));
    assert_eq!(scenes(show.candidate()), [2, 3]);
    assert_eq!(
        entry(show.candidate(), 2).geometry,
        GeometryId(2),
        "B's old entry"
    );
}

#[test]
fn a_freeze_never_delivered_still_keeps_the_replaced_picture_until_its_deadline() {
    let now = Instant::now();
    let until = ms(now, 10);
    let mut show = showing(&[(1, 1, None, 1)], now);
    let handoff = frame(&[(3, 3, None, 1)], Some(swap(3, &[1], until)));
    assert!(!show.unlist(&handoff, now));
    assert_eq!(
        entry(show.shown(), 1).hold,
        Some(until),
        "the swap's deadline"
    );
    show.compose(&handoff, now, holds(&[], &[]));
    assert_eq!(entry(show.candidate(), 1).hold, Some(until));
    let mut composed = showing(&[(1, 1, None, 1)], now);
    composed.compose(&handoff, now, holds(&[], &[]));
    assert_eq!(
        entry(composed.candidate(), 1).hold,
        Some(until),
        "compose takes the deadline with no unlist first"
    );
    show.adopt();
    assert_eq!(show.next_expiry(), Some(until));
    assert!(show.expire(until), "it leaves with no further frame");
    assert_eq!(show.shown().pictures().len(), 0);
}

#[test]
fn a_second_swap_with_no_frame_between_lets_the_first_group_go() {
    let now = Instant::now();
    let until = ms(now, 10);
    let mut show = showing(&[(1, 1, Some(until), 1), (2, 2, None, 1)], now);
    let second = frame(&[(8, 8, None, 1)], Some(swap(8, &[2], until)));
    assert!(show.unlist(&second, now));
    assert_eq!(scenes(show.shown()), [2]);
}

#[test]
fn a_frozen_picture_no_frame_lists_or_swaps_leaves_at_once() {
    let now = Instant::now();
    let mut show = showing(&[(1, 1, Some(ms(now, 10)), 1)], now);
    assert!(show.unlist(&frame(&[(2, 2, None, 1)], None), now));
    assert_eq!(show.shown().pictures().len(), 0);
}

#[test]
fn a_swap_whose_deadline_has_passed_keeps_nothing() {
    let now = Instant::now();
    let until = ms(now, 10);
    let mut show = showing(&[(1, 1, None, 1), (2, 2, Some(ms(now, 50)), 1)], now);
    assert!(show.unlist(
        &frame(&[(3, 3, None, 1)], Some(swap(3, &[1, 2], until))),
        until
    ));
    assert!(
        show.shown().pictures().is_empty(),
        "one frozen past the deadline leaves too"
    );
}

#[test]
fn a_successor_that_fails_lets_the_replaced_pictures_go() {
    let now = Instant::now();
    let until = ms(now, 10);
    let mut show = showing(&[(1, 1, Some(until), 1)], now);
    let handoff = frame(&[(3, 3, None, 1)], Some(swap(3, &[1], until)));
    let answers = show.compose(&handoff, now, holds(&[], &[3]));
    assert_eq!(answers[0], Some(Outcome::Failed(Failure::Build)));
    assert_eq!(show.candidate().pictures().len(), 0);
}

#[test]
fn a_swap_naming_an_unlisted_successor_keeps_the_replaced_pictures() {
    let now = Instant::now();
    let until = ms(now, 10);
    let mut show = showing(&[(1, 1, Some(until), 1), (2, 2, None, 1)], now);
    let handoff = frame(&[(2, 2, None, 1)], Some(swap(3, &[1], until)));
    show.compose(&handoff, now, holds(&[2], &[]));
    assert_eq!(scenes(show.candidate()), [1, 2]);
}

#[test]
fn a_failed_geometry_answers_its_failure_and_takes_only_its_scenes_entry() {
    let now = Instant::now();
    let mut show = showing(&[(1, 1, None, 2), (2, 2, None, 3)], now);
    let failing = frame(&[(1, 4, None, 1), (2, 5, None, 1)], None);
    let answers = show.compose(&failing, now, holds(&[], &[4]));
    assert_eq!(
        answers[..2],
        [
            Some(Outcome::Failed(Failure::Build)),
            Some(Outcome::Dropped)
        ]
    );
    assert_eq!(scenes(show.candidate()), [2]);
    let kept = entry(show.candidate(), 2);
    let old: Vec<Record> = (0..3).map(|at| marked(2, 2, at)).collect();
    assert_eq!(
        (kept.geometry, show.candidate().records(&kept)),
        (GeometryId(2), old.as_slice())
    );
}

#[test]
fn three_replaced_pictures_leave_as_their_successor_arrives_and_geometries_follow_adopt() {
    let now = Instant::now();
    let until = ms(now, 10);
    let frozen = Some(until);
    let mut show = showing(
        &[
            (1, 1, frozen, 1),
            (2, 2, frozen, 1),
            (3, 3, frozen, 1),
            (4, 4, None, 1),
        ],
        now,
    );
    let handoff = frame(
        &[(4, 4, None, 1), (5, 5, None, 1)],
        Some(swap(5, &[1, 2, 3], until)),
    );
    show.compose(&handoff, now, holds(&[4, 5], &[]));
    assert_eq!(scenes(show.candidate()), [4, 5]);
    assert_eq!(
        geometries(&show),
        [1, 2, 3, 4, 5],
        "before adopt, both lists count"
    );
    show.adopt();
    assert_eq!(geometries(&show), [4, 5]);
}

#[test]
fn geometries_names_a_geometry_while_either_list_uses_it() {
    let now = Instant::now();
    let mut show = Show::new();
    show.compose(&frame(&[(1, 1, None, 1)], None), now, holds(&[1], &[]));
    assert_eq!(geometries(&show), [1], "only the candidate uses it");
    show.adopt();
    show.compose(&frame(&[(1, 2, None, 1)], None), now, holds(&[2], &[]));
    assert_eq!(
        geometries(&show),
        [1, 2],
        "the old one only the shown list uses"
    );
}

#[test]
fn when_the_last_picture_expires_the_shown_list_and_the_candidate_are_empty() {
    let now = Instant::now();
    let until = ms(now, 10);
    let mut show = showing(&[(1, 1, Some(until), 1)], now);
    assert!(show.expire(until), "nothing left is a change");
    assert_eq!(show.shown().pictures().len(), 0);
    let answers = show.compose(
        &frame(&[(1, 1, Some(until), 1)], None),
        until,
        holds(&[1], &[]),
    );
    assert_eq!(answers[0], Some(Outcome::Dropped));
    assert_eq!(show.candidate().pictures().len(), 0);
}

/// Five entries of 1,200 records each: two frames of two, then a fifth beside a kept one.
fn at_the_caps(now: Instant) -> Show {
    let most = STAGE_RECORDS / 5;
    let mut show = showing(&[(1, 1, None, most), (2, 2, None, most)], now);
    let more = frame(
        &[
            (1, 1, None, 1),
            (2, 2, None, 1),
            (3, 3, None, most),
            (4, 4, None, most),
        ],
        None,
    );
    show.compose(&more, now, holds(&[3, 4], &[]));
    show.adopt();
    let fifth = frame(
        &[
            (2, 2, None, 1),
            (3, 3, None, 1),
            (4, 4, None, 1),
            (5, 5, None, most),
        ],
        Some(swap(9, &[1], ms(now, 10))),
    );
    show.compose(&fifth, now, holds(&[5], &[]));
    show.adopt();
    show
}

#[test]
fn five_entries_fit_to_the_record_and_the_one_past_either_bound_is_left_out() {
    let now = Instant::now();
    let mut show = at_the_caps(now);
    assert_eq!(scenes(show.shown()), [1, 2, 3, 4, 5]);
    let records: usize = show
        .shown()
        .pictures()
        .iter()
        .map(|p| show.shown().records(p).len())
        .sum();
    assert_eq!(records, STAGE_RECORDS, "exactly full");
    let sixth = frame(
        &[
            (2, 2, None, 1),
            (3, 3, None, 1),
            (4, 4, None, 1),
            (6, 6, None, 1),
        ],
        Some(swap(9, &[1, 5], ms(now, 10))),
    );
    let answers = show.compose(&sixth, now, holds(&[2, 6], &[]));
    assert_eq!(
        answers[3],
        Some(Outcome::Dropped),
        "the sixth by scene order, with records to spare"
    );
    assert_eq!(scenes(show.candidate()), [1, 2, 3, 4, 5]);
    let unplaced = frame(
        &[
            (1, 1, None, 1),
            (2, 2, None, 1),
            (3, 3, None, 1),
            (6, 6, None, 2 * STAGE_RECORDS / 5 + 1),
        ],
        Some(swap(6, &[4, 5], ms(now, 10))),
    );
    let answers = show.compose(&unplaced, now, holds(&[6], &[]));
    assert_eq!(
        answers[3],
        Some(Outcome::Dropped),
        "a successor that doesn't fit"
    );
    assert_eq!(scenes(show.candidate()), [1, 2, 3, 4, 5], "hasn't arrived");
    let past = frame(
        &[
            (1, 1, None, 1),
            (2, 2, None, 1),
            (3, 3, None, 1),
            (5, 7, None, STAGE_RECORDS / 5 + 1),
        ],
        Some(swap(9, &[4], ms(now, 10))),
    );
    let answers = show.compose(&past, now, holds(&[7], &[]));
    assert_eq!(answers[3], Some(Outcome::Dropped), "one record past 6,000");
    assert_eq!(scenes(show.candidate()), [1, 2, 3, 4]);
}

#[test]
fn composing_unlisting_expiring_and_adopting_at_the_caps_never_reallocate() {
    let now = Instant::now();
    let mut show = at_the_caps(now);
    let before = show.reservation();
    assert_eq!(
        before.map(|[_, pictures, _, records]| [pictures, records]),
        [[5, 6_000]; 2],
        "as reserved"
    );
    let mut reservations = Vec::new();
    let full = frame(
        &[
            (2, 2, None, 1),
            (3, 3, None, 1),
            (4, 4, None, 1),
            (5, 5, None, 1),
        ],
        None,
    );
    show.compose(&full, now, holds(&[], &[]));
    reservations.push(show.reservation());
    show.adopt();
    reservations.push(show.reservation());
    show.unlist(&frame(&[(2, 2, None, 1)], None), now);
    reservations.push(show.reservation());
    show.expire(ms(now, 20));
    reservations.push(show.reservation());
    for (step, after) in reservations.iter().enumerate() {
        let mut expected = before;
        if step > 0 {
            expected.swap(0, 1);
        }
        assert_eq!(*after, expected, "step {step}");
    }
}

#[test]
fn a_barrier_removes_a_held_entry_its_keep_list_does_not_name() {
    let now = Instant::now();
    let mut show = showing(&[(1, 1, Some(ms(now, 10)), 1), (2, 2, None, 1)], now);
    let mut keep = [None; PICTURES];
    keep[0] = Some(SceneId(2));
    assert!(show.keep(&keep, None, now));
    assert_eq!(scenes(show.shown()), [2]);
}

#[test]
fn a_barrier_keeps_its_list_and_the_swaps_pictures_until_the_swaps_deadline() {
    let now = Instant::now();
    let until = ms(now, 10);
    let mut show = showing(&[(1, 1, None, 1), (2, 2, None, 1), (3, 3, None, 1)], now);
    let mut keep = [None; PICTURES];
    keep[0] = Some(SceneId(1));
    assert!(show.keep(&keep, Some(swap(9, &[2], until)), now));
    assert_eq!(scenes(show.shown()), [1, 2], "the cleared picture leaves");
    assert_eq!(entry(show.shown(), 2).hold, Some(until));
    assert!(show.keep(&keep, Some(swap(9, &[2], until)), until));
    assert_eq!(scenes(show.shown()), [1], "a passed deadline keeps nothing");
    keep[0] = Some(SceneId(4));
    let replaced = Some(swap(9, &[4], until));
    let mut both = showing(&[(4, 4, None, 1)], now);
    assert!(!both.keep(&keep, replaced, before(until)));
    assert_eq!(
        (scenes(both.shown()), both.next_expiry()),
        (vec![4], Some(until)),
        "named and replaced, it takes the deadline"
    );
    let mut late = showing(&[(4, 4, None, 1)], now);
    assert!(late.keep(&keep, replaced, until));
    assert!(
        late.shown().pictures().is_empty(),
        "named, but the deadline has passed"
    );
}

#[test]
fn a_scene_listed_twice_draws_its_first_listing_and_an_empty_frame_empties_the_candidate() {
    let now = Instant::now();
    let mut show = Show::new();
    let twice = frame(&[(1, 1, None, 2), (1, 2, None, 3)], None);
    let answers = show.compose(&twice, now, holds(&[1, 2], &[]));
    assert_eq!(
        answers[..2],
        [Some(Outcome::Presented), Some(Outcome::Dropped)]
    );
    assert_eq!(scenes(show.candidate()), [1]);
    assert_eq!(entry(show.candidate(), 1).geometry, GeometryId(1));
    show.adopt();
    show.compose(&FrameBuf::new(), now, holds(&[], &[]));
    assert_eq!(show.candidate().pictures().len(), 0);
}

#[test]
fn clear_after_a_compose_that_was_not_adopted_names_no_geometry() {
    let now = Instant::now();
    let mut show = showing(&[(1, 1, None, 1)], now);
    show.compose(&frame(&[(2, 2, None, 1)], None), now, holds(&[2], &[]));
    show.clear();
    assert_eq!(geometries(&show), [0_u64; 0]);
}

#[test]
fn record_writes_its_hold_into_the_header_and_a_swap_lasts_until_clear() {
    let view = fixture::view("s", &labelled("go"), &mut GlobalBudget::default());
    let mut boxed = Stager::new().stage(&view);
    let until = ms(Instant::now(), 10);
    let mut buf = FrameBuf::new();
    let waiting = swap(7, &[3], until);
    buf.set_swap(Some(waiting));
    let sample = fixture::sample(&view);
    assert_eq!(
        record(&mut buf, SceneId(7), Some(until), &sample, &mut *boxed),
        Ok(true)
    );
    assert_eq!(buf.pictures()[0].hold, Some(until));
    assert_eq!(buf.swap(), Some(waiting), "recording keeps the swap");
    buf.clear();
    assert_eq!(buf.swap(), None, "clear forgets it");
}

#[test]
fn show_debug_prints_counts_and_no_pose() {
    let now = Instant::now();
    let mut buf = FrameBuf::new();
    let planted = Record {
        transform: [1_234.5, 0.0, 0.0, 678.25, 0.0, 0.0],
        ..filler(0, 0, 1)
    };
    buf.picture(SceneId(1), GeometryId(1), None, |list| list.push(planted))
        .expect("it fits");
    let mut show = Show::new();
    show.compose(&buf, now, holds(&[1], &[]));
    let printed = format!("{show:?} {show:#?}");
    assert!(printed.contains("pictures: 1, records: 1"), "{printed}");
    let lists = [
        format!("{:?}", 1_234.5_f32.to_le_bytes()),
        format!("{:?}", 678.25_f32.to_le_bytes()),
    ];
    for marker in ["1234.5", "1234", "678.25"]
        .into_iter()
        .chain(lists.iter().map(String::as_str))
    {
        assert!(!printed.contains(marker), "no {marker} in {printed}");
    }
}
