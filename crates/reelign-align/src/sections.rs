//! Section offsets for human review, using packet times from an embedded track.
//! Translations may merge or split lines, so compare clusters of starts, not indices.

use std::ops::Range;

/// A suggested shift starting at a particular subtitle entry. It requires review.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Section {
    /// Index of the first affected entry, starting at zero.
    pub first: usize,
    /// Milliseconds to add to both ends of each entry in the section.
    pub shift_ms: i32,
}

const STEP: i32 = 50;
const LIMIT: i32 = 30_000;
const RADIUS: i32 = 300;
const WINDOW: usize = 36;
const MIN_STARTS: usize = 24;
const DISTINCT_SHIFT_MS: u32 = 500;
const MAX_NEARBY_STARTS: usize = 160;

/// Estimate local delays from embedded subtitle starts on the playback timeline.
/// Return no suggestions when a different offset fits nearly as well, or a
/// section has too little support. These estimates never grant an automatic fit.
pub fn review_sections(lines: &[Range<u32>], starts: &[u32]) -> Vec<Section> {
    if lines.len() < WINDOW
        || starts.len() < MIN_STARTS
        || !starts.is_sorted()
        || !super::ordered(lines)
    {
        return vec![];
    }
    let groups = lines.len() / WINDOW;
    let mut sections: Vec<Section> = Vec::new();
    for i in 0..groups {
        let first = i * lines.len() / groups;
        let end = (i + 1) * lines.len() / groups;
        let Some(shift_ms) = peak(&lines[first..end], starts, RADIUS) else {
            return vec![];
        };
        if sections
            .last()
            .is_none_or(|s| s.shift_ms.abs_diff(shift_ms) >= DISTINCT_SHIFT_MS)
        {
            sections.push(Section { first, shift_ms });
        }
    }
    // Move each boundary off the window grid to the point where the cumulative
    // advantage of the old delay over the new one is greatest.
    for i in 1..sections.len() {
        let left = sections[i - 1];
        let right = sections[i];
        let end = sections.get(i + 1).map_or(lines.len(), |s| s.first);
        let mut advantage = 0i64;
        let mut best = i64::MIN;
        for (j, line) in lines.iter().enumerate().take(end).skip(left.first) {
            let score = |shift| {
                let t = i64::from(line.start) + i64::from(shift);
                let at = starts.partition_point(|&v| i64::from(v) < t);
                starts[at.saturating_sub(1)..(at + 1).min(starts.len())]
                    .iter()
                    .map(|&v| (i64::from(RADIUS) - (i64::from(v) - t).abs()).max(0))
                    .max()
                    .unwrap_or(0)
            };
            advantage += score(left.shift_ms) - score(right.shift_ms);
            if advantage > best {
                best = advantage;
                sections[i].first = j + 1;
            }
        }
    }
    for i in 0..sections.len() {
        let end = sections.get(i + 1).map_or(lines.len(), |s| s.first);
        let part = &lines[sections[i].first..end];
        if part.len() < WINDOW / 2 {
            return vec![];
        }
        let Some(shift) = peak(part, starts, RADIUS) else {
            return vec![];
        };
        if shift.abs_diff(sections[i].shift_ms) > RADIUS as u32 {
            return vec![];
        }
        sections[i].shift_ms = shift;
    }
    sections
}

// Each line casts at most one vote per bin, strongest at the nearest start.
// This keeps rapid exchanges or a packet burst from dominating a window.
pub(super) fn peak(lines: &[Range<u32>], starts: &[u32], radius: i32) -> Option<i32> {
    let mut bins = vec![0u64; (2 * LIMIT / STEP + 1) as usize];
    let mut votes = vec![0u32; bins.len()];
    let mut touched = Vec::new();
    for line in lines {
        let near = (LIMIT + radius) as u32;
        let lo = starts.partition_point(|&t| t < line.start.saturating_sub(near));
        let hi = starts.partition_point(|&t| t <= line.start.saturating_add(near));
        if hi - lo > MAX_NEARBY_STARTS {
            return None;
        }
        for &t in &starts[lo..hi] {
            let delta = (i64::from(t) - i64::from(line.start)) as i32;
            let center = (delta + LIMIT).div_euclid(STEP);
            for j in
                (center - radius / STEP).max(0)..=(center + radius / STEP).min(2 * LIMIT / STEP)
            {
                let weight = radius - (j * STEP - LIMIT - delta).abs();
                if weight <= 0 {
                    continue;
                }
                let vote = &mut votes[j as usize];
                if *vote == 0 {
                    touched.push(j as usize);
                }
                *vote = (*vote).max(weight as u32);
            }
        }
        for bin in touched.drain(..) {
            bins[bin] += u64::from(std::mem::take(&mut votes[bin]));
        }
    }
    let (i, &best) = bins.iter().enumerate().max_by_key(|(_, v)| *v)?;
    let other = bins
        .iter()
        .enumerate()
        .filter(|(j, _)| i.abs_diff(*j) >= DISTINCT_SHIFT_MS as usize / STEP as usize)
        .map(|(_, v)| *v)
        .max()?;
    let possible = lines.len() as u64 * radius as u64;
    (best * 100 >= possible * 28 && (best - other) * 100 >= possible * 7)
        .then_some(i as i32 * STEP - LIMIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_changes_between_windows_with_different_line_breaks() {
        let mut starts = Vec::new();
        let mut t = 5000u32;
        let lines: Vec<_> = (0..160)
            .map(|i| {
                t += 1200 + (127 * i * i + 107 * i) % 4600;
                let shift = if i < 55 {
                    1200
                } else if i < 117 {
                    2450
                } else {
                    -550
                };
                if i % 7 != 2 {
                    starts.push(t.strict_add_signed(shift + ((i % 5) as i32 - 2) * 20));
                }
                if i % 5 == 1 {
                    starts.push(t + 3800);
                }
                t..t + 700
            })
            .collect();
        starts.sort();
        let sections = review_sections(&lines, &starts);
        assert_eq!(
            sections
                .iter()
                .map(|s| (s.first, s.shift_ms))
                .collect::<Vec<_>>(),
            [(0, 1200), (55, 2450), (117, -550)]
        );
    }

    #[test]
    fn rejects_sparse_unrelated_and_ambiguous_timelines() {
        let lines: Vec<_> = (0..90).map(|i| i * 3000..i * 3000 + 1400).collect();
        let starts: Vec<_> = lines.iter().map(|r| r.start + 900).collect();
        assert!(review_sections(&lines, &starts).is_empty());
        assert!(review_sections(&lines[..9], &starts).is_empty());
        assert!(review_sections(&lines, &[45; 100]).is_empty());
    }
}
