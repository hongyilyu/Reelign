use std::ops::Range;

use reelign_align::{Placement, place};

/// Sixty lines with uneven gaps, each spoken in a phrase of its own.
fn film() -> Vec<Range<u32>> {
    let mut at = 20_000;
    (0..60)
        .map(|n: u32| {
            at += 2_600 + n * n * 137 % 4_100;
            at..at + 1_100 + n * 61 % 900
        })
        .collect()
}

fn starts(lines: &[Range<u32>]) -> Vec<u32> {
    lines.iter().map(|line| line.start).collect()
}

fn all(lines: usize) -> Vec<Option<usize>> {
    (0..lines).map(Some).collect()
}

fn moved(lines: &[Range<u32>], phrases: &[u32], matches: &[Option<usize>]) -> Vec<Range<u32>> {
    match place(lines, phrases, matches) {
        Placement::Moved(lines) => lines,
        other => panic!("expected new times, got {other:?}"),
    }
}

#[test]
fn every_line_follows_its_side_of_a_cut() {
    let lines = film();
    // This version of the film starts two seconds later and has 40 more seconds before line 30.
    let spoken: Vec<_> = (lines.iter().enumerate())
        .map(|(i, line)| {
            let later = if i < 30 { 2_000 } else { 42_000 };
            line.start + later..line.end + later
        })
        .collect();
    let mut matches = all(lines.len());
    // Lines without a match, including the ones at both ends and around the cut.
    for i in [0, 1, 12, 29, 30, 45, 59] {
        matches[i] = None;
    }
    // Isolated wrong matches.
    matches[20] = Some(3);
    matches[50] = Some(33);
    assert_eq!(moved(&lines, &starts(&spoken), &matches), spoken);
}

#[test]
fn a_scene_with_few_matches_does_not_follow_the_next_one() {
    let lines = film();
    // Ten lines before a cut of 70 seconds. Lines 5 to 9 have a match, but one of them is wrong,
    // so only two of them agree with enough of their neighbours.
    let spoken: Vec<_> = (lines.iter().enumerate())
        .map(|(i, line)| {
            let later = if i < 10 { 2_000 } else { 72_000 };
            line.start + later..line.end + later
        })
        .collect();
    let mut matches = all(lines.len());
    matches[..5].fill(None);
    matches[8] = Some(40);
    assert_eq!(moved(&lines, &starts(&spoken), &matches), spoken);
}

#[test]
fn one_odd_match_moves_its_neighbours_little_or_not_at_all() {
    let spoken = film();
    let late: Vec<_> = (spoken.iter())
        .map(|line| line.start + 3_000..line.end + 3_000)
        .collect();
    // It is the nearest match for the lines beside it.
    let mut matches = all(60);
    for i in [28, 29, 31, 32] {
        matches[i] = None;
    }
    for (odd, most) in [(600, 600), (2_000, 0), (9_000, 0)] {
        let mut phrases = starts(&spoken);
        phrases[30] += odd;
        let lines = moved(&late, &phrases, &matches);
        for (line, spoken) in lines.iter().zip(&spoken) {
            assert!(line.start.abs_diff(spoken.start) <= most, "{odd}: {line:?}");
        }
    }
}

#[test]
fn recovers_a_common_speed_difference() {
    let spoken = film();
    let lines: Vec<_> = (spoken.iter())
        .map(|line| {
            let fast = |ms: u32| (f64::from(ms) * 24. / 25.).round() as u32;
            fast(line.start)..fast(line.end)
        })
        .collect();
    let lines = moved(&lines, &starts(&spoken), &all(60));
    for (line, spoken) in lines.iter().zip(&spoken) {
        assert!(
            line.start.abs_diff(spoken.start) <= 2,
            "{line:?} {spoken:?}"
        );
        assert!(line.end.abs_diff(spoken.end) <= 2, "{line:?} {spoken:?}");
    }
}

#[test]
fn a_mostly_unmatched_file_is_rejected_even_if_the_rest_agrees() {
    let spoken = film();
    let late: Vec<_> = (spoken.iter())
        .map(|line| line.start + 3_000..line.end + 3_000)
        .collect();
    let mut matches = all(60);
    matches[..30].fill(None);
    assert_eq!(moved(&late, &starts(&spoken), &matches), spoken);
    matches[30] = None;
    assert_eq!(
        place(&late, &starts(&spoken), &matches),
        Placement::Rejected
    );
}

#[test]
fn three_in_five_matches_have_to_agree_with_their_neighbours() {
    let spoken = film();
    let late: Vec<_> = (spoken.iter())
        .map(|line| line.start + 3_000..line.end + 3_000)
        .collect();
    let mut matches = all(60);
    matches[36..].reverse();
    assert_eq!(moved(&late, &starts(&spoken), &matches)[..36], spoken[..36]);
    let mut matches = all(60);
    matches[35..].reverse();
    assert_eq!(
        place(&late, &starts(&spoken), &matches),
        Placement::Rejected
    );
}

#[test]
fn matches_that_disagree_are_rejected() {
    let spoken = film();
    let matches: Vec<_> = (0..60).map(|i| Some(i * 23 % 60)).collect();
    let phrases = starts(&spoken);
    assert_eq!(place(&spoken, &phrases, &matches), Placement::Rejected);
    // Counting upwards from the wrong place looks orderly, but the shifts still scatter.
    let matches: Vec<_> = (0..60).map(|i| Some(i / 2 + 20)).collect();
    assert_eq!(place(&spoken, &phrases, &matches), Placement::Rejected);
    assert_eq!(place(&spoken, &[], &matches), Placement::Rejected);
    assert_eq!(place(&spoken[..4], &phrases, &all(4)), Placement::Rejected);
}

#[test]
fn lines_that_already_fit_stay_where_they_are() {
    let spoken = film();
    let near: Vec<_> = (spoken.iter())
        .map(|line| line.start + 600..line.end + 600)
        .collect();
    assert_eq!(place(&near, &starts(&spoken), &all(60)), Placement::InPlace);
    // One late scene is enough to need new times.
    let mut late = spoken.clone();
    for line in &mut late[45..] {
        *line = line.start + 900..line.end + 900;
    }
    assert_eq!(moved(&late, &starts(&spoken), &all(60)), spoken);
}

#[test]
fn new_times_stay_in_order_and_within_the_film() {
    let spoken = film();
    let mut lines = spoken.clone();
    // A line at the very start, and three that start together.
    lines.insert(0, 100..900);
    lines[21] = lines[20].clone();
    lines[22] = lines[20].clone();
    let phrases: Vec<_> = spoken.iter().map(|line| line.start - 9_000).collect();
    let matches: Vec<_> = (0..lines.len()).map(|i| i.checked_sub(1)).collect();
    let lines = moved(&lines, &phrases, &matches);
    assert_eq!(lines[0], 0..1);
    for pair in lines.windows(2) {
        assert!(pair[0].start < pair[1].start && pair[0].start < pair[0].end);
    }
}
