//! Deterministic timing calculations on half-open millisecond intervals.
//! Compare the timing of dialogue independently of its words or language.

#![deny(missing_docs)]

use std::{fmt, ops::Range};

mod matches;
pub use matches::{Placement, place};
mod sections;
pub use sections::{Section, review_sections};
mod speech;
pub use speech::{STEP_MS, SpeechFit, SpeechTrack};

const PPM: u64 = 1_000_000;
const MAX_ERROR_MS: u32 = 3;
const MIN_DRIFT_STARTS: usize = 12;
const MIN_DRIFT_SPAN_MS: u64 = 60_000;
// A line break can leave up to two frames of space at 23.976 fps.
const LINE_BREAK_MS: u32 = 84;

/// Timing evidence only. A fit says nothing about identity or permission to save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alignment {
    /// The paired intervals match without editing.
    Unchanged,
    /// Add this signed number of milliseconds to each candidate timestamp.
    Offset(i64),
    /// Apply one speed correction and then a signed offset.
    Drift {
        /// Full multiplier in parts per million. 1_000_000 means unchanged speed.
        scale_ppm: u32,
        /// Milliseconds to add after rounding the scaled time.
        offset_ms: i64,
    },
    /// Parts of the track need different shifts. Only the time of each line says which.
    Parts,
    /// The evidence does not support any timing.
    Review(ReviewReason),
}

impl Alignment {
    /// Map a candidate timestamp to the reference timeline, returning `None`
    /// if no single map exists or for a result outside the unsigned millisecond range.
    pub fn map_ms(&self, candidate_ms: u32) -> Option<u32> {
        let (scaled, offset) = match *self {
            Self::Unchanged => return Some(candidate_ms),
            Self::Offset(offset) => (i64::from(candidate_ms), offset),
            Self::Drift {
                scale_ppm,
                offset_ms,
            } => (scale_ms(candidate_ms, scale_ppm), offset_ms),
            Self::Parts | Self::Review(_) => return None,
        };
        u32::try_from(scaled.checked_add(offset)?).ok()
    }
}

fn scale_ms(ms: u32, scale_ppm: u32) -> i64 {
    let product = u64::from(ms) * u64::from(scale_ppm);
    ((product + PPM / 2) / PPM) as i64
}

/// Why the comparison withheld a timing map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewReason {
    /// No voice in the audio, or too few lines to compare with it.
    WeakSpeech,
    /// Some part of the subtitles does not follow the dialogue.
    SpeechMismatch,
    /// The same dialogue comes more than once.
    AmbiguousSpeech,
    /// The input files identify different TV episodes.
    EpisodeMismatch,
    /// Too few distinct cues to compare their spacing.
    Sparse,
    /// Cues are empty, reversed or out of order.
    InvalidTimeline,
    /// The tracks have different numbers of dialogue intervals.
    Unpaired,
    /// The same sequence of cue durations and gaps repeats.
    Repeated,
    /// Too few distinct starts across the track to confirm a speed change.
    InsufficientCoverage,
    /// Mapping would lose a cue, an overlap or a timestamp.
    UnsafeTiming,
    /// No reliable shift or speed change aligns every start and end.
    InconsistentOffset,
}

impl fmt::Display for ReviewReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WeakSpeech => "Too few lines or too little speech to check the timing.",
            Self::SpeechMismatch => "The speech does not confirm the timing from start to end.",
            Self::AmbiguousSpeech => "The lines fit the speech in more than one place.",
            Self::EpisodeMismatch => "The filenames identify different episodes.",
            Self::Sparse => "Fewer than three distinct dialogue starts.",
            Self::InvalidTimeline => "An entry is empty, reversed or out of order.",
            Self::Unpaired => "The tracks have different numbers of dialogue intervals.",
            Self::Repeated => "The timing pattern repeats, making the match ambiguous.",
            Self::InsufficientCoverage => "The track lacks evidence of a steady speed change.",
            Self::UnsafeTiming => {
                "The change would lose an entry or overlap, or put a time out of range."
            }
            Self::InconsistentOffset => "No single offset or speed fits the full track.",
        })
    }
}

/// Evidence supporting one timing proposal over the whole track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fit {
    /// The proposed map from candidate time to reference time.
    pub alignment: Alignment,
    /// Number of paired dialogue intervals, after any grouping of adjacent lines.
    pub intervals: usize,
    /// Largest absolute start or end error across the paired intervals.
    pub worst_error_ms: u32,
}

/// Compare two tracks and withhold the map if there is no reliable fit.
pub fn compare(reference: &[Range<u32>], candidate: &[Range<u32>]) -> Alignment {
    assess(reference, candidate).map_or_else(Alignment::Review, |fit| fit.alignment)
}

fn ordered(track: &[Range<u32>]) -> bool {
    track.iter().all(|cue| !cue.is_empty())
        && track.windows(2).all(|pair| pair[0].start <= pair[1].start)
}

/// Compare boundaries first, then try grouping lines split within continuous
/// dialogue. A drift fit needs 12 distinct starts over at least a minute and
/// evidence of progression in each third. Every interval must agree within 3 ms.
pub fn assess(reference: &[Range<u32>], candidate: &[Range<u32>]) -> Result<Fit, ReviewReason> {
    use ReviewReason::*;
    if !ordered(reference) || !ordered(candidate) {
        return Err(InvalidTimeline);
    }
    let originals = [reference, candidate];
    match fit_intervals(reference, candidate, originals) {
        Err(reason @ (Unpaired | InconsistentOffset | InsufficientCoverage)) => {
            let grouped_ref = dialogue(reference);
            let grouped = dialogue(candidate);
            if grouped_ref.len() == reference.len() && grouped.len() == candidate.len() {
                return Err(reason);
            }
            fit_intervals(&grouped_ref, &grouped, originals)
        }
        result => result,
    }
}

fn dialogue(track: &[Range<u32>]) -> Vec<Range<u32>> {
    let mut intervals: Vec<Range<u32>> = Vec::new();
    for cue in track {
        if let Some(previous) = intervals.last_mut()
            && cue.start.abs_diff(previous.end) <= LINE_BREAK_MS
            && cue.end > previous.end
        {
            previous.end = cue.end;
        } else {
            intervals.push(cue.clone());
        }
    }
    intervals
}

fn fit_intervals(
    reference: &[Range<u32>],
    candidate: &[Range<u32>],
    originals: [&[Range<u32>]; 2],
) -> Result<Fit, ReviewReason> {
    use ReviewReason::*;
    if reference.len() != candidate.len() {
        return Err(Unpaired);
    }
    for track in [reference, candidate] {
        if track.chunk_by(|a, b| a.start == b.start).take(3).count() < 3 {
            return Err(Sparse);
        }
        if repeated_pattern(track) {
            return Err(Repeated);
        }
    }
    let difference = |a: u32, b: u32| i64::from(a) - i64::from(b);
    let offset = difference(reference[0].start, candidate[0].start);
    let constant = reference
        .iter()
        .zip(candidate)
        .all(|(a, b)| difference(a.start, b.start) == offset && difference(a.end, b.end) == offset);
    if constant {
        return Ok(Fit {
            alignment: if offset == 0 {
                Alignment::Unchanged
            } else {
                Alignment::Offset(offset)
            },
            intervals: candidate.len(),
            worst_error_ms: 0,
        });
    }
    let alignment = fit_drift(reference, candidate, originals)?;
    let mut worst_error_ms = 0;
    for (a, b) in reference.iter().zip(candidate) {
        for (input, target) in [(b.start, a.start), (b.end, a.end)] {
            let mapped = alignment.map_ms(input).ok_or(UnsafeTiming)?;
            worst_error_ms = worst_error_ms.max(mapped.abs_diff(target));
            if worst_error_ms > MAX_ERROR_MS {
                return Err(InconsistentOffset);
            }
        }
    }
    if loses_boundary(originals[1], alignment) {
        return Err(UnsafeTiming);
    }
    Ok(Fit {
        alignment,
        intervals: candidate.len(),
        worst_error_ms,
    })
}

// A start in the final millisecond can round onto the end, erasing a
// line or an overlap. Always check the original entries inside a group.
fn loses_boundary(entries: &[Range<u32>], alignment: Alignment) -> bool {
    entries.iter().any(|cue| {
        let final_ms = cue.end - 1;
        alignment.map_ms(final_ms) == alignment.map_ms(cue.end)
            && entries
                .binary_search_by_key(&final_ms, |cue| cue.start)
                .is_ok()
    })
}

// Find the shortest period of cue transitions with the KMP prefix function.
fn repeated_pattern(track: &[Range<u32>]) -> bool {
    let transition = |i: usize| {
        let (a, b) = (&track[i], &track[i + 1]);
        (a.len(), b.start - a.start, b.len())
    };
    let mut prefix = vec![0; track.len() - 1];
    let mut matched = 0;
    for i in 1..prefix.len() {
        while matched > 0 && transition(i) != transition(matched) {
            matched = prefix[matched - 1];
        }
        if transition(i) == transition(matched) {
            matched += 1;
        }
        prefix[i] = matched;
    }
    let period = prefix.len() - matched;
    period <= track.len() / 2
}

fn fit_drift(
    reference: &[Range<u32>],
    candidate: &[Range<u32>],
    originals: [&[Range<u32>]; 2],
) -> Result<Alignment, ReviewReason> {
    use ReviewReason::*;

    let last = candidate.len() - 1;
    let span = |track: &[Range<u32>]| u64::from(track[last].start - track[0].start);
    let candidate_span = span(candidate);
    let reference_span = span(reference);
    let scale = (reference_span * PPM + candidate_span / 2) / candidate_span;
    // Require change above rounding noise and allow common 23.976, 24 and 25 fps transfers.
    if candidate_span.abs_diff(reference_span) < 50 || !(950_000..=1_050_000).contains(&scale) {
        return Err(InconsistentOffset);
    }
    if !has_drift_coverage(reference, candidate, candidate_span, originals) {
        return Err(InsufficientCoverage);
    }
    let scale_ppm = scale as u32;

    // Fit only the outer starts. Center the offset to share any whole-ppm
    // rounding error between them. All interior starts and all ends are held out.
    let offset_at =
        |i: usize| i64::from(reference[i].start) - scale_ms(candidate[i].start, scale_ppm);
    let left = offset_at(0);
    let right = offset_at(last);
    let end = candidate.iter().fold(0, |end, cue| end.max(cue.end));
    let low = left
        .min(right)
        .max(-scale_ms(candidate[0].start, scale_ppm));
    let high = left
        .max(right)
        .min(i64::from(u32::MAX) - scale_ms(end, scale_ppm));
    if low > high {
        return Err(UnsafeTiming);
    }
    Ok(Alignment::Drift {
        scale_ppm,
        offset_ms: i64::midpoint(left, right).clamp(low, high),
    })
}

fn has_drift_coverage(
    reference: &[Range<u32>],
    candidate: &[Range<u32>],
    span: u64,
    originals: [&[Range<u32>]; 2],
) -> bool {
    if span < MIN_DRIFT_SPAN_MS
        || candidate.chunk_by(|a, b| a.start == b.start).count() < MIN_DRIFT_STARTS
    {
        return false;
    }
    let offset = |i: usize| i64::from(reference[i].start) - i64::from(candidate[i].start);
    let direction = (offset(candidate.len() - 1) - offset(0)).signum();
    let mut first = 0;
    for third in 1..=3 {
        let end = candidate.partition_point(|cue| {
            let elapsed = u64::from(cue.start - candidate[0].start);
            third == 3 || elapsed * 3 < span * third
        });
        if end < first + 2 || candidate[first].start == candidate[end - 1].start {
            return false;
        }
        // Cuts can move a whole scene, even across a third boundary, but
        // a speed change also stretches or shrinks the dialogue itself.
        let progression = (offset(end - 1) - offset(first)) * direction;
        let raw_group = |side: usize, index: usize| {
            let raw = originals[side];
            let groups = [reference, candidate][side];
            let from = raw.partition_point(|c| c.start < groups[index].start);
            let to = groups.get(index + 1).map_or(raw.len(), |next| {
                raw.partition_point(|c| c.start < next.start)
            });
            &raw[from..to]
        };
        let mut occupied = 0;
        let mut duration = 0;
        for i in first..end {
            let left = raw_group(0, i);
            let right = raw_group(1, i);
            let a = Coverage::measure(left);
            let b = Coverage::measure(right);
            let support = (a.occupied - b.occupied) * direction - a.spans.max(b.spans);
            occupied += support;
            // Different splits can double-count an overlap on one side only.
            // For comparable groups also rule out merely redistributing pauses.
            duration += if left.len() == right.len() {
                (a.total - b.total) * direction - a.durations.max(b.durations)
            } else {
                support
            };
        }
        if progression <= 2 * i64::from(MAX_ERROR_MS) || occupied <= 0 || duration <= 0 {
            return false;
        }
        first = end;
    }
    true
}

#[derive(Default)]
struct Coverage {
    occupied: i64,
    total: i64,
    spans: i64,
    durations: i64,
}

impl Coverage {
    fn measure(lines: &[Range<u32>]) -> Self {
        let mut result = Self::default();
        let mut end = None;
        for line in lines {
            // Only a shared endpoint cancels rounding in the duration sum.
            if end != Some(line.start) {
                result.durations += 1;
            }
            if end.is_none_or(|last| line.start > last) {
                result.spans += 1;
            }
            let previous = end.unwrap_or(0);
            result.total += i64::from(line.end - line.start);
            result.occupied += i64::from(line.end.saturating_sub(line.start.max(previous)));
            end = Some(previous.max(line.end));
        }
        result
    }
}
