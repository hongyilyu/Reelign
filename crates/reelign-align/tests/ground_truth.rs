use std::ops::Range;

use reelign_align::{Alignment, ReviewReason, compare};

// Two adjacent lines intentionally overlap.
const REFERENCE: [Range<u32>; 4] = [2500..3900, 3700..5000, 8100..9450, 14200..16000];

const DIALOGUE: [Range<u32>; 12] = [
    5_003..6_400,
    6_120..7_502,
    31_607..32_441,
    107_200..110_005,
    156_850..158_700,
    190_108..191_700,
    221_801..224_240,
    273_021..276_004,
    308_521..309_945,
    350_000..351_781,
    393_954..395_050,
    453_278..455_080,
];

fn retime(track: &[Range<u32>], map: impl Fn(u32) -> u32) -> Vec<Range<u32>> {
    track
        .iter()
        .map(|cue| map(cue.start)..map(cue.end))
        .collect()
}

fn assert_review(reference: &[Range<u32>], candidate: &[Range<u32>]) {
    let alignment = compare(reference, candidate);
    assert!(matches!(alignment, Alignment::Review(_)), "{alignment:?}");
    assert_eq!(alignment.map_ms(candidate[0].start), None);
}

#[test]
fn keeps_an_aligned_track_unchanged() {
    assert_eq!(compare(&REFERENCE, &REFERENCE), Alignment::Unchanged);
    assert_eq!(Alignment::Unchanged.map_ms(u32::MAX), Some(u32::MAX));
}

#[test]
fn recovers_positive_and_negative_offsets() {
    for shift in [-1750, 2350] {
        let candidate = REFERENCE
            .map(|cue| cue.start.strict_add_signed(shift)..cue.end.strict_add_signed(shift));
        let alignment = compare(&REFERENCE, &candidate);
        assert_eq!(alignment, Alignment::Offset(-i64::from(shift)));
        for (cue, expected) in candidate.iter().zip(REFERENCE) {
            assert_eq!(alignment.map_ms(cue.start), Some(expected.start));
            assert_eq!(alignment.map_ms(cue.end), Some(expected.end));
        }
    }
    let shift = u32::MAX - 16_000;
    let high = retime(&REFERENCE, |ms| ms + shift);
    assert_eq!(
        compare(&REFERENCE, &high),
        Alignment::Offset(-i64::from(shift))
    );
    assert_eq!(
        compare(&high, &REFERENCE),
        Alignment::Offset(i64::from(shift))
    );
}

#[test]
fn maps_checked_timestamps_with_rounding_before_the_signed_offset() {
    let drift = Alignment::Drift {
        scale_ppm: 1_001_000,
        offset_ms: -501,
    };
    assert_eq!(drift.map_ms(499), None);
    assert_eq!(drift.map_ms(500), Some(0));
    assert_eq!(drift.map_ms(1_500), Some(1_001));
    assert_eq!(drift.map_ms(u32::MAX), None);
    assert_eq!(Alignment::Offset(-1).map_ms(0), None);
    assert_eq!(Alignment::Offset(1).map_ms(u32::MAX), None);
    assert_eq!(Alignment::Offset(i64::MAX).map_ms(1), None);
    assert_eq!(Alignment::Offset(i64::MIN).map_ms(0), None);
    let wide = Alignment::Drift {
        scale_ppm: 2_000_000,
        offset_ms: -i64::from(u32::MAX),
    };
    assert_eq!(wide.map_ms(u32::MAX), Some(u32::MAX));
}

#[test]
fn does_not_fit_a_constant_shift_across_a_cut() {
    let mut candidate = REFERENCE;
    candidate[3] = 17200..19000;
    assert_eq!(
        compare(&REFERENCE, &candidate),
        Alignment::Review(ReviewReason::InconsistentOffset)
    );
}

#[test]
fn recovers_drift_and_offset_across_the_whole_track() {
    for (num, den, shift, expected_ppm) in [
        (25, 24, -1_750, 1_041_667),
        (24, 25, 2_350, 960_000),
        (1001, 1000, -500, 1_001_000),
    ] {
        let reference = retime(&DIALOGUE, |ms| {
            ((ms * num + den / 2) / den).strict_add_signed(shift)
        });
        let alignment = compare(&reference, &DIALOGUE);
        let Alignment::Drift {
            scale_ppm,
            offset_ms,
        } = alignment
        else {
            panic!("expected {num}/{den} drift, got {alignment:?}");
        };
        assert!(scale_ppm.abs_diff(expected_ppm) <= 3);
        assert!(offset_ms.abs_diff(i64::from(shift)) <= 1);
        let inverse = compare(&DIALOGUE, &reference);
        for (actual, expected) in DIALOGUE.iter().zip(reference) {
            for (ms, target) in [(actual.start, expected.start), (actual.end, expected.end)] {
                assert!(
                    alignment
                        .map_ms(ms)
                        .is_some_and(|t| t.abs_diff(target) <= 2)
                );
                assert!(inverse.map_ms(target).is_some_and(|t| t.abs_diff(ms) <= 2));
            }
        }
    }
}

#[test]
fn drift_from_time_zero_stays_in_range_after_rounding() {
    let candidate: Vec<_> = (0..12)
        .map(|i| {
            let start = 50_000 * i * (i + 1);
            start..start + 1_000 + 100 * i
        })
        .collect();
    let reference = retime(&candidate, |ms| (ms * 25 + 12) / 24);
    let fit = compare(&reference, &candidate);
    assert_eq!(fit.map_ms(0), Some(0));
    for (c, r) in candidate.iter().zip(reference) {
        for (x, y) in [(c.start, r.start), (c.end, r.end)] {
            assert!(fit.map_ms(x).is_some_and(|t| t.abs_diff(y) <= 3));
        }
    }
}

#[test]
fn isolated_groups_with_different_offsets_cannot_prove_a_speed_change() {
    for (scenes, lines) in [(3, 4), (4, 3), (6, 2), (8, 3), (12, 4)] {
        let track = |spacing: u32| {
            (0..scenes * lines)
                .map(|i| {
                    let start = spacing * (i / lines) + 3_000 * (i % lines);
                    start..start + 1_000 + i * 100
                })
                .collect::<Vec<_>>()
        };
        let reference = track(600_000);
        let mut edited = track(600_200);
        assert_review(&reference, &edited);
        assert_review(&edited, &reference);
        for cue in edited
            .iter_mut()
            .skip(lines as usize - 1)
            .step_by(lines as usize)
        {
            *cue = cue.start + 1..cue.end + 1;
        }
        assert_review(&reference, &edited);
    }
}

#[test]
fn compares_dialogue_split_differently_in_another_language() {
    let mut split = DIALOGUE.to_vec();
    split.splice(5..=5, [190_108..190_850, 190_890..191_700]);
    split.splice(10..=10, [350_000..350_612, 350_612..351_781]);
    assert_eq!(compare(&DIALOGUE, &split), Alignment::Unchanged);
    let late = retime(&split, |t| t + 1_250);
    assert_eq!(compare(&DIALOGUE, &late), Alignment::Offset(-1_250));
    assert_eq!(compare(&late, &DIALOGUE), Alignment::Offset(1_250));
    let faster = retime(&split, |t| (t * 24 + 12) / 25 + 960);
    let fit = compare(&DIALOGUE, &faster);
    for (cue, expected) in faster.iter().zip(&split) {
        assert!(
            fit.map_ms(cue.start)
                .is_some_and(|t| t.abs_diff(expected.start) <= 2)
        );
        assert!(
            fit.map_ms(cue.end)
                .is_some_and(|t| t.abs_diff(expected.end) <= 2)
        );
    }
    let cut = retime(&split, |t| if t < 195_000 { t } else { t + 900 });
    assert_review(&DIALOGUE, &cut);
    split.remove(7);
    assert_review(&DIALOGUE, &split);
}

#[test]
fn refuses_a_fit_that_would_clip_the_last_cue() {
    // At 24/25 speed the last cue ends at 436_877 ms, one past the available range.
    let offset = u32::MAX - 436_876;
    let clipped = retime(&DIALOGUE, |ms| ((ms * 24 + 12) / 25).saturating_add(offset));
    assert_review(&clipped, &DIALOGUE);
}

#[test]
fn refuses_drift_with_too_few_cues_or_only_two_clusters() {
    let drift = |ms| ms * 25 / 24;
    assert_review(&REFERENCE, &retime(&REFERENCE, drift));
    let clusters = retime(&DIALOGUE, |ms| {
        if ms < 200_000 {
            ms / 100
        } else {
            300_000 + ms / 100
        }
    });
    assert_review(&clusters, &retime(&clusters, drift));
}

#[test]
fn refuses_a_cut_that_looks_like_drift_at_the_endpoints() {
    let cut = retime(&DIALOGUE, |t| if t < 200_000 { t } else { t + 448 });
    assert_review(&DIALOGUE, &cut);
}

#[test]
fn refuses_a_different_episode_with_the_same_intro_and_credits() {
    let mut other = DIALOGUE;
    other[4..8].clone_from_slice(&[
        145_631..146_943,
        148_400..150_111,
        205_230..208_107,
        286_541..287_905,
    ]);
    assert_review(&DIALOGUE, &other);
}

#[test]
fn refuses_a_moved_scene_between_lines_that_agree() {
    let mut moved = DIALOGUE;
    for cue in &mut moved[4..8] {
        *cue = cue.start - 1_200..cue.end - 1_200;
    }
    assert_review(&DIALOGUE, &moved);
}

#[test]
fn checks_cue_ends_even_when_every_start_fits() {
    for mut reference in [DIALOGUE.to_vec(), retime(&DIALOGUE, |ms| ms * 24 / 25)] {
        reference[7].end += 250;
        assert_review(&reference, &DIALOGUE);
    }
}

#[test]
fn refuses_rounding_that_would_erase_an_overlap_or_a_cue() {
    let mut candidate = DIALOGUE;
    // At 24/25 speed, both 31_612 and 31_613 round to 30_348.
    candidate[2].start = 31_612;
    for index in [0, 2] {
        candidate[index].end = 31_613;
        let mut reference = retime(&candidate, |ms| (ms * 24 + 12) / 25);
        reference[index].end = 30_349;
        assert_review(&reference, &candidate);
        candidate[index].end = DIALOGUE[index].end;
    }
}

#[test]
fn refuses_implausible_speeds_and_rounding_noise() {
    assert_review(&retime(&DIALOGUE, |ms| ms * 2), &DIALOGUE);
    assert_review(&retime(&DIALOGUE, |ms| ms + ms / 100_000), &DIALOGUE);
}

#[test]
fn refuses_a_repeating_timing_pattern_even_with_an_exact_shift() {
    let mut repeated = REFERENCE.to_vec();
    repeated.extend(retime(&REFERENCE, |ms| ms + 30_000));
    assert_review(&repeated, &retime(&repeated, |ms| ms + 500));
}

#[test]
fn refuses_sparse_or_unpaired_tracks() {
    assert_eq!(compare(&[], &[]), Alignment::Review(ReviewReason::Sparse));
    let sparse = [1_000..1_500, 1_000..1_600, 2_000..2_500, 2_000..2_600];
    assert_eq!(
        compare(&sparse, &sparse),
        Alignment::Review(ReviewReason::Sparse)
    );
    assert_eq!(
        compare(&REFERENCE, &REFERENCE[1..]),
        Alignment::Review(ReviewReason::Unpaired)
    );
}

#[test]
fn refuses_invalid_intervals_even_if_both_tracks_match() {
    let mut invalid = REFERENCE;
    invalid.swap(1, 2);
    assert_review(&invalid, &invalid);
    invalid.swap(1, 2);
    invalid[1].end = invalid[1].start;
    assert_eq!(
        compare(&invalid, &invalid),
        Alignment::Review(ReviewReason::InvalidTimeline)
    );
}

#[test]
fn translations_can_split_different_lines_with_the_same_entry_count() {
    let reference = [1_000..3_000, 8_000..9_000, 30_000..31_000, 31_000..32_500];
    let candidate = [1_000..2_000, 2_084..3_000, 8_000..9_000, 30_000..32_500];
    assert_eq!(compare(&reference, &candidate), Alignment::Unchanged);
    let late = retime(&candidate, |t| t + 500);
    assert_eq!(compare(&reference, &late), Alignment::Offset(-500));
    assert_eq!(compare(&late, &reference), Alignment::Offset(500));
}

#[test]
fn a_pause_between_lines_cannot_establish_a_speed_change() {
    let scenes = |step: u32, gap: u32| {
        let mut lines = Vec::new();
        for i in 0..12 {
            let start = (600_000 + step) * (i / 3) + 3_000 * (i % 3);
            let end = start + 1_000 + i * 100;
            if i % 3 == 2 {
                lines.extend([start..start + 500, start + 500 + gap..end + gap]);
            } else {
                lines.push(start..end);
            }
        }
        lines
    };
    let reference = scenes(0, 40);
    for pause in 40..=44 {
        let mut candidate = scenes(200, pause);
        assert_review(&reference, &candidate);
        assert_review(&candidate, &reference);
        for line in &mut candidate {
            line.end += 1;
        }
        assert_review(&reference, &candidate);
        assert_review(&candidate, &reference);
    }
}

#[test]
fn changing_pauses_and_resplitting_a_line_is_not_drift() {
    let scenes = |step: u32, gap: u32| {
        let mut lines = Vec::new();
        for i in 0..12 {
            let start = (600_000 + step) * (i / 3) + 2_500 * (i % 3);
            let end = start + 1_000 + i * 100;
            if i == 0 {
                lines.push(start..end);
            } else {
                lines.extend([start..start + 500, start + 500 + gap..end + gap]);
            }
        }
        lines
    };
    let original = scenes(0, 40);
    let mut edited = scenes(130, 42);
    edited[1].end += 100;
    edited[2].start += 100;
    assert_review(&original, &edited);
    assert_review(&edited, &original);
    edited.splice(0..1, [0..500, 500..1000]);
    assert_review(&original, &edited);
    assert_review(&edited, &original);
}

#[test]
fn changing_only_the_distribution_of_overlaps_is_not_drift() {
    let track = |step: u32, moved: u32| {
        let mut lines = Vec::new();
        for i in 0..12 {
            let t = (600_000 + step) * (i / 3) + 2500 * (i % 3);
            lines.extend([
                t..t + 300,
                t + 340 - moved..t + 700 - moved,
                t + 660..t + 1000 + i * 100,
            ]);
        }
        lines
    };
    let original = track(0, 0);
    for moved in [4, 40] {
        let cut = track(130, moved);
        assert_review(&original, &cut);
        assert_review(&cut, &original);
    }
}

#[test]
fn continuous_caption_splits_preserve_drift_evidence() {
    let original: Vec<_> = (0u32..36)
        .map(|i| {
            let t = 5000 + 3800 * i + (313 * i * i + 371 * i) % 1800;
            t..t + 1450 + (i * 419) % 350
        })
        .collect();
    let scale = |t: u32| (t * 1001 + 500) / 1000;
    let split: Vec<_> = original
        .iter()
        .flat_map(|r| {
            let mid = scale(r.start.midpoint(r.end));
            [scale(r.start)..mid, mid..scale(r.end)]
        })
        .collect();
    let normal = retime(&original, scale);
    assert!(matches!(
        compare(&original, &normal),
        Alignment::Drift { .. }
    ));
    assert_eq!(compare(&original, &normal), compare(&original, &split));
    assert_eq!(compare(&normal, &original), compare(&split, &original));
    for overlap in [10, 40] {
        let mut partly_split = original.clone();
        let first = &original[0];
        let mid = first.start.midpoint(first.end);
        partly_split.splice(0..1, [first.start..mid + overlap, mid..first.end]);
        assert_eq!(compare(&normal, &partly_split), compare(&normal, &original));
        assert_eq!(compare(&partly_split, &normal), compare(&original, &normal));
    }
}

#[test]
fn independent_overlapping_endpoints_each_allow_for_rounding() {
    let scenes = |step: u32, jitter: u32| {
        (0..12)
            .flat_map(|i| {
                let start = (600_000 + step) * (i / 3) + 2500 * (i % 3);
                let middle = start + 500 + jitter;
                [
                    start..middle,
                    middle - 40..start + 1000 + i * 100 + 2 * jitter,
                ]
            })
            .collect::<Vec<_>>()
    };
    let a = scenes(0, 0);
    let b = scenes(130, 1);
    assert_review(&a, &b);
    assert_review(&b, &a);
}
