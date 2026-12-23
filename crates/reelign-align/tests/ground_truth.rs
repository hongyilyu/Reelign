use std::ops::Range;

use reelign_align::{Alignment, ReviewReason, compare};

// Two adjacent lines intentionally overlap.
const REFERENCE: [Range<u32>; 4] = [2500..3900, 3700..5000, 8100..9450, 14200..16000];

#[test]
fn keeps_an_aligned_track_unchanged() {
    assert_eq!(compare(&REFERENCE, &REFERENCE), Alignment::Unchanged);
}

#[test]
fn recovers_positive_and_negative_offsets() {
    for shift in [-1750, 2350] {
        let candidate = REFERENCE
            .map(|cue| cue.start.strict_add_signed(shift)..cue.end.strict_add_signed(shift));
        assert_eq!(
            compare(&REFERENCE, &candidate),
            Alignment::Offset(-i64::from(shift))
        );
    }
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
fn progressive_drift_requires_review_with_the_baseline() {
    let candidate = REFERENCE.map(|cue| cue.start * 25 / 24..cue.end * 25 / 24);
    assert_eq!(
        compare(&REFERENCE, &candidate),
        Alignment::Review(ReviewReason::InconsistentOffset)
    );
}

#[test]
fn refuses_sparse_or_unpaired_tracks() {
    assert_eq!(compare(&[], &[]), Alignment::Review(ReviewReason::Sparse));
    assert_eq!(
        compare(&REFERENCE, &REFERENCE[1..]),
        Alignment::Review(ReviewReason::Unpaired)
    );
}

#[test]
fn refuses_invalid_intervals_even_if_both_tracks_match() {
    let mut invalid = REFERENCE;
    invalid[1].end = invalid[1].start;
    assert_eq!(
        compare(&invalid, &invalid),
        Alignment::Review(ReviewReason::InvalidTimeline)
    );
}
