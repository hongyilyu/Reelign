//! One sustained departure from a dominant delay, for human review only.

use super::{FRAME_MS, SpeechTrack};
use crate::{LINE_BREAK_MS, Section, ordered, sections::peak};
use std::ops::Range;

const VOTE_RADIUS_MS: i32 = 100;
const MAX_ERROR_MS: u32 = 60;
const MIN_LEAD_MS: u32 = 30;
const MIN_SUPPORT: usize = 3;
const MIN_CHANGE_MS: u32 = 400;

impl SpeechTrack {
    /// Suggest one local delay change and an optional return to the original delay.
    /// Call after a speech mismatch. An empty result means manual adjustment is needed.
    /// These shifts are never evidence for an automatic save.
    pub fn review_sections(&self, lines: &[Range<u32>]) -> Vec<Section> {
        if !ordered(lines) {
            return vec![];
        }
        // Use alternating distinct starts to estimate the two delays. The
        // unselected starts must independently support both before preview.
        let sample: Vec<_> = lines
            .chunk_by(|a, b| a.start == b.start)
            .step_by(2)
            .map(|group| group[0].clone())
            .collect();
        if sample.len() < 2 * MIN_SUPPORT {
            return vec![];
        }
        let Some(base) = peak(&sample, &self.starts, VOTE_RADIUS_MS) else {
            return vec![];
        };
        let misses: Vec<_> = sample
            .into_iter()
            .filter(|line| self.nearest(line.start, base).is_none())
            .collect();
        if misses.len() < MIN_SUPPORT {
            return vec![];
        }
        let Some(local) = peak(&misses, &self.starts, VOTE_RADIUS_MS) else {
            return vec![];
        };
        if base.abs_diff(local) < MIN_CHANGE_MS {
            return vec![];
        }
        self.locate(lines, [base, local]).unwrap_or_default()
    }

    fn nearest(&self, start: u32, shift: i32) -> Option<(u32, u32)> {
        let at = start.checked_add_signed(shift)?;
        let i = self.starts.partition_point(|&t| t < at);
        self.starts[i.saturating_sub(1)..(i + 1).min(self.starts.len())]
            .iter()
            .map(|&t| (t.abs_diff(at), t))
            .min()
            .filter(|&(error, _)| error <= MAX_ERROR_MS)
    }

    fn locate(&self, lines: &[Range<u32>], shifts: [i32; 2]) -> Option<Vec<Section>> {
        let mut support = [[0; 2]; 2];
        let mut sections: Vec<Section> = Vec::new();
        let mut anchor = None;
        let mut first = 0;
        let mut tied = false;
        for (i, group) in lines.chunk_by(|a, b| a.start == b.start).enumerate() {
            let time = group[0].start;
            let [a, b] = shifts.map(|shift| self.nearest(time, shift));
            // An isolated second onset can fit both delays. Keep it inside
            // a supported run but never let it decide a boundary or vote.
            let (choice, t, ambiguous) = match (a, b) {
                (Some((_, t)), None) => (0, t, false),
                (None, Some((_, t))) => (1, t, false),
                (Some((x, t)), Some((y, _))) if x + MIN_LEAD_MS <= y => (0, t, false),
                (Some((x, _)), Some((y, t))) if y + MIN_LEAD_MS <= x => (1, t, false),
                (None, None) => {
                    let section = sections.last()?;
                    let mapped = time.checked_add_signed(section.shift_ms)?;
                    if time > lines[first - 1].end.saturating_add(LINE_BREAK_MS)
                        || !self.continues(anchor, i64::from(mapped) / FRAME_MS)
                    {
                        return None;
                    }
                    first += group.len();
                    continue;
                }
                (Some((_, t)), Some((_, u))) => {
                    if tied {
                        return None;
                    }
                    if sections.last()?.shift_ms == shifts[0] {
                        (0, t, true)
                    } else {
                        (1, u, true)
                    }
                }
            };
            let frame = i64::from(t) / FRAME_MS;
            if anchor.is_some_and(|prev| frame <= prev) {
                return None;
            }
            anchor = Some(frame);
            if !ambiguous {
                support[choice][i % 2] += 1;
            }
            let shift_ms = shifts[choice];
            if sections.last().is_none_or(|s| s.shift_ms != shift_ms) {
                if tied || sections.len() == 3 || (choice == 1 && sections.len() == 2) {
                    return None;
                }
                sections.push(Section { first, shift_ms });
            }
            tied = ambiguous;
            first += group.len();
        }
        if tied || support.iter().flatten().any(|&n| n < MIN_SUPPORT) {
            return None;
        }
        Some(sections)
    }
}
