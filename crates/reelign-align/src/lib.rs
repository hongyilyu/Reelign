//! Deterministic timing calculations on half-open millisecond intervals.
//! The baseline assumes cues have already been paired in dialogue order.

#![deny(missing_docs)]

use std::ops::Range;

/// Timing evidence only. A fit says nothing about identity or permission to save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alignment {
    /// The paired intervals match without editing.
    Unchanged,
    /// Add this signed number of milliseconds to each candidate timestamp.
    Offset(i64),
    /// The baseline could not verify one constant offset.
    Review(ReviewReason),
}

/// Why the baseline withheld a timing map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewReason {
    /// Too few distinct cues to compare their spacing.
    Sparse,
    /// Cues are empty, reversed or out of order.
    InvalidTimeline,
    /// The tracks have different cue counts.
    Unpaired,
    /// No single shift aligns every start and end.
    InconsistentOffset,
}

/// Compare already paired cues using exact integer arithmetic.
///
/// This deliberately narrow baseline is for synthetic ground truth. It leaves
/// drift, edits and differences in cue segmentation for later matchers.
pub fn compare(reference: &[Range<u32>], candidate: &[Range<u32>]) -> Alignment {
    use ReviewReason::*;

    if reference.len() != candidate.len() {
        return Alignment::Review(Unpaired);
    }
    for track in [reference, candidate] {
        if track.iter().any(Range::is_empty)
            || track.windows(2).any(|pair| pair[0].start > pair[1].start)
        {
            return Alignment::Review(InvalidTimeline);
        }
        if track.chunk_by(|a, b| a.start == b.start).take(3).count() < 3 {
            return Alignment::Review(Sparse);
        }
    }

    let difference = |a: u32, b: u32| i64::from(a) - i64::from(b);
    let offset = difference(reference[0].start, candidate[0].start);
    for (a, b) in reference.iter().zip(candidate) {
        if difference(a.start, b.start) != offset || difference(a.end, b.end) != offset {
            return Alignment::Review(InconsistentOffset);
        }
    }
    if offset == 0 {
        Alignment::Unchanged
    } else {
        Alignment::Offset(offset)
    }
}
