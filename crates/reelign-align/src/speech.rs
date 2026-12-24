//! Fit subtitle occupancy to audio, then check the fit against individual speech starts.

mod local;

use std::ops::{Range, RangeInclusive};

use super::{
    Alignment, ReviewReason, dialogue, loses_boundary, ordered, repeated_pattern, scale_ms,
};

const FRAME_MS: i64 = 10;
const MAX_SHIFT: i64 = 120_000 / FRAME_MS;
const SPEEDS: RangeInclusive<u32> = 950_000..=1_050_000;
const MIN_AGREEMENT: f64 = 0.33;
const MIN_LOCAL_AGREEMENT: f64 = 0.16;
const SIMPLE_MARGIN: f64 = 0.012;
const AMBIGUITY_MARGIN: f64 = 0.025;
const LOCAL_IMPROVEMENT: f64 = 0.075;
const MAX_ONSET_MS: i64 = 400;
const MIN_ONSET_MS: i64 = 180;
const CONTINUATION_FRAMES: i64 = 100 / FRAME_MS;
const MIN_STEP_MS: f64 = 300.0;
const STEP_ERROR_RATIO: f64 = 0.75;
const ONSET_WINDOW: usize = 6;
const MIN_ONSETS: usize = 4;
const DISTINCT_MS: u64 = 600;
const SEARCH_STEP: i64 = 10;
const NORMAL: u32 = 1_000_000;
const STANDARD_RATES: [u32; 7] = [
    NORMAL, 999_001, 1_001_000, 960_000, 1_041_667, 959_041, 1_042_708,
];
type Span = Range<i64>;

/// Counts of voiced 10 ms frames on the media timeline, shared by all subtitle files.
pub struct SpeechTrack {
    prefix: Vec<u32>,
    starts: Vec<u32>,
}

/// Agreement between the transformed subtitle track and observed speech.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpeechFit {
    /// A safe map for every original subtitle entry.
    pub alignment: Alignment,
    /// Number of independently checked sections throughout the file.
    pub sections: usize,
    /// Largest remaining local shift suggested by the speech signal.
    pub max_lag_ms: u32,
    /// One-based cue and largest measurable difference from its speech edges in ms.
    pub worst_boundary: Option<(usize, u32)>,
    /// First one-based cue without distinct speech boundaries.
    pub unmatched: Option<usize>,
}

impl SpeechTrack {
    /// Build a timeline starting at video time zero, one decision per 10 ms.
    pub fn new(frames: &[bool]) -> Self {
        let mut prefix = Vec::with_capacity(frames.len() + 1);
        prefix.push(0);
        let mut total = 0;
        for &frame in frames {
            total += u32::from(frame);
            prefix.push(total);
        }
        let starts = frames
            .iter()
            .enumerate()
            .filter(|&(i, &voiced)| voiced && (i == 0 || !frames[i - 1]))
            .filter_map(|(i, _)| u32::try_from(i as i64 * FRAME_MS).ok())
            .collect();
        Self { prefix, starts }
    }

    /// Voiced frames in each tenth of a second, from 0 to 10, for display.
    pub fn levels(&self) -> Vec<u8> {
        self.prefix
            .windows(2)
            .map(|pair| (pair[1] - pair[0]) as u8)
            .collect::<Vec<_>>()
            .chunks(10)
            .map(|frames| frames.iter().sum())
            .collect()
    }

    fn len(&self) -> i64 {
        self.prefix.len() as i64 - 1
    }

    fn voiced(&self, start: i64, end: i64) -> i64 {
        let count = |t: i64| self.prefix[t.clamp(0, self.len()) as usize] as i64;
        count(end) - count(start)
    }

    /// Find one delay and speed for the whole video. Require the same timing to
    /// explain speech away from the regions used to choose the transformation.
    pub fn assess(&self, entries: &[Range<u32>]) -> Result<SpeechFit, ReviewReason> {
        use ReviewReason::*;
        if !ordered(entries) {
            return Err(InvalidTimeline);
        }
        let lines = merged(entries);
        if lines.len() < 9
            || lines[lines.len() - 1].end - lines[0].start < 20_000
            || self.voiced(0, self.len()) < 200
        {
            return Err(WeakSpeech);
        }
        if repeated_pattern(&lines) {
            return Err(Repeated);
        }
        let last = lines[lines.len() - 1].end;
        if scale_ms(last, *SPEEDS.start()) > (self.len() + MAX_SHIFT) * FRAME_MS {
            return Err(SpeechMismatch);
        }
        // Reserve alternating groups for checking the fit. Bound the search cost
        // for long films without ignoring the end or checking just the intro.
        let count = (lines.len() / 6).clamp(3, 15) | 1;
        let groups: Vec<_> = (0..count)
            .map(|i| &lines[i * lines.len() / count..(i + 1) * lines.len() / count])
            .collect();
        let sample: Vec<_> = groups
            .iter()
            .step_by(2)
            .map(|g| {
                let start = g.len().saturating_sub(14) / 2;
                &g[start..(start + 14).min(g.len())]
            })
            .collect();
        let winner = self.find_map(&sample, lines[0].start, last)?;
        let offset = winner.shift * FRAME_MS;
        let alignment = match (winner.speed, offset) {
            (NORMAL, 0) => Alignment::Unchanged,
            (NORMAL, ms) => Alignment::Offset(ms),
            (scale_ppm, offset_ms) => Alignment::Drift {
                scale_ppm,
                offset_ms,
            },
        };
        if loses_boundary(entries, alignment) {
            return Err(UnsafeTiming);
        }
        let mut worst_boundary = None;
        let mut unmatched = None;
        let mut previous_end = 0;
        for (index, entry) in entries.iter().enumerate() {
            let start = alignment.map_ms(entry.start).ok_or(UnsafeTiming)?;
            let end = alignment.map_ms(entry.end).ok_or(UnsafeTiming)?;
            if start >= end || i64::from(end) > self.len() * FRAME_MS {
                return Err(UnsafeTiming);
            }
            let next = entries
                .get(index + 1)
                .and_then(|entry| alignment.map_ms(entry.start));
            let spoken = self.speech_span(start..end);
            let supported = spoken.filter(|span| {
                span.start >= previous_end && next.is_none_or(|next| span.end <= next)
            });
            previous_end = previous_end.max(end);
            if let Some(span) = supported {
                let error = start.abs_diff(span.start).max(end.abs_diff(span.end));
                if worst_boundary.is_none_or(|(_, previous)| error > previous) {
                    worst_boundary = Some((index + 1, error));
                }
            } else {
                unmatched.get_or_insert(index + 1);
            }
        }

        self.check_onsets(entries, winner)?;
        let (sections, max_lag_ms) = self.check_groups(&groups, winner)?;
        Ok(SpeechFit {
            alignment,
            sections,
            max_lag_ms,
            worst_boundary,
            unmatched,
        })
    }

    // Use the outer edges of speech overlapping this cue. An internal pause
    // must not change the evidence for another cue elsewhere in the file.
    fn speech_span(&self, cue: Range<u32>) -> Option<Range<u32>> {
        let stop = |i: usize| {
            let from = i64::from(self.starts[i]) / FRAME_MS;
            let until = self
                .starts
                .get(i + 1)
                .map_or_else(|| self.len(), |&t| i64::from(t) / FRAME_MS);
            ((from + self.voiced(from, until)) * FRAME_MS) as u32
        };
        let last = self
            .starts
            .partition_point(|&t| t < cue.end)
            .checked_sub(1)?;
        let mut first = self.starts.partition_point(|&t| t < cue.start);
        if first > 0 && stop(first - 1) > cue.start {
            first -= 1;
        }
        (first <= last).then(|| self.starts[first]..stop(last))
    }

    fn onset(&self, frame: i64) -> bool {
        self.voiced(frame - 1, frame) == 0 && self.voiced(frame, frame + 1) == 1
    }

    // A caption break can be inside an utterance. Speech at the break alone
    // is insufficient: after a cut it may belong to a different speaker.
    fn continues(&self, anchor: Option<i64>, start: i64) -> bool {
        let end = start + CONTINUATION_FRAMES;
        anchor.is_some_and(|t| t <= start && self.voiced(t, end) == end - t)
    }

    fn check_onsets(&self, entries: &[Range<u32>], fit: Peak) -> Result<(), ReviewReason> {
        let mut next = 0;
        let mut observations = Vec::new();
        let mut previous_end = None;
        let mut anchor = None;
        for simultaneous in entries.chunk_by(|a, b| a.start == b.start) {
            let time = simultaneous[0].start;
            let start = scale_ms(time, fit.speed) / FRAME_MS + fit.shift;
            let from = next.max(start - MAX_ONSET_MS / FRAME_MS);
            let to = (start + MAX_ONSET_MS / FRAME_MS).min(self.len() - 1);
            let onset = (from..=to)
                .filter(|&t| self.onset(t))
                .min_by_key(|t| t.abs_diff(start));
            let split = previous_end
                .is_some_and(|end: u32| time <= end.saturating_add(super::LINE_BREAK_MS));
            previous_end = simultaneous.iter().map(|c| c.end).max();
            if let Some(t) = onset {
                next = t + 1;
            } else if split && self.continues(anchor, start) {
                continue;
            }
            anchor = onset;
            observations.push(Observation {
                time_ms: i64::from(time),
                predicted: start,
                onset,
            });
        }
        let mut residuals: Vec<_> = observations
            .iter()
            .filter_map(Observation::error_ms)
            .collect();
        let middle = residuals.len() / 2;
        if residuals.len() < MIN_ONSETS {
            return Err(ReviewReason::SpeechMismatch);
        }
        let median = *residuals.select_nth_unstable(middle).1;
        let tolerance = (median * 3).clamp(MIN_ONSET_MS, MAX_ONSET_MS);
        let supported = |o: &Observation| o.error_ms().is_some_and(|error| error <= tolerance);
        if observations
            .windows(2)
            .any(|pair| !pair.iter().any(supported))
            || observations
                .windows(ONSET_WINDOW)
                .any(|run| run.iter().filter(|o| supported(o)).count() < MIN_ONSETS)
            || self.step_fits_better(&observations)
        {
            return Err(ReviewReason::SpeechMismatch);
        }
        Ok(())
    }

    // A long silence can make an edit look like a speed change. Score two
    // constant delays using prefix sums, with the same evidence for both fits.
    fn step_fits_better(&self, observations: &[Observation]) -> bool {
        let mut count = 0;
        let (mut sum, mut squares, mut error) = (0., 0., 0.);
        for o in observations {
            if let Some(t) = o.onset {
                let lag = (t * FRAME_MS - o.time_ms) as f64;
                count += 1;
                sum += lag;
                squares += lag * lag;
                error += (((t - o.predicted) * FRAME_MS) as f64).powi(2);
            }
        }
        let mut left = 0.;
        let mut n = 0;
        for (i, o) in observations.iter().enumerate() {
            let Some(t) = o.onset else { continue };
            n += 1;
            left += (t * FRAME_MS - o.time_ms) as f64;
            if n < 2 || count - n < 2 {
                continue;
            }
            let a = left / f64::from(n);
            let b = (sum - left) / f64::from(count - n);
            if (a - b).abs() < MIN_STEP_MS {
                continue;
            }
            let step_error = squares - left * a - (sum - left) * b;
            if step_error < error * STEP_ERROR_RATIO {
                return true;
            }
            // Consecutive misses have already failed. At a possible cut,
            // the fit's narrow search may have omitted the decisive line.
            let missing = &observations[i + 1];
            if missing.onset.is_some() {
                continue;
            }
            let Some(next) = observations[i + 2].onset else {
                continue;
            };
            if let Some(frame) = self.isolated_onset(missing.time_ms, [a, b], t, next) {
                let lag = (frame * FRAME_MS - missing.time_ms) as f64;
                let added = (lag - a).abs().min((lag - b).abs()).powi(2);
                let residual = ((frame - missing.predicted) * FRAME_MS) as f64;
                if step_error + added < (error + residual * residual) * STEP_ERROR_RATIO {
                    return true;
                }
            }
        }
        false
    }

    fn isolated_onset(
        &self,
        time_ms: i64,
        delays: [f64; 2],
        before: i64,
        after: i64,
    ) -> Option<i64> {
        let mut matches = delays
            .into_iter()
            .flat_map(|delay| {
                let at = ((time_ms as f64 + delay) / FRAME_MS as f64).round() as i64;
                let radius = MAX_ONSET_MS / FRAME_MS;
                (at - radius).max(before + 1)..=(at + radius).min(after - 1)
            })
            .filter(|&frame| self.onset(frame));
        let first = matches.next()?;
        matches.all(|t| t == first).then_some(first)
    }

    fn check_groups(
        &self,
        groups: &[&[Range<u32>]],
        winner: Peak,
    ) -> Result<(usize, u32), ReviewReason> {
        let mut max_lag = 0;
        let mut sections = 0;
        for group in groups {
            let parts = group.len().div_ceil(24);
            for i in 0..parts {
                let part = &group[i * group.len() / parts..(i + 1) * group.len() / parts];
                let block = Block::new(part, winner.speed);
                let at_fit = self.score(&block, winner.shift);
                if at_fit < MIN_LOCAL_AGREEMENT {
                    return Err(ReviewReason::SpeechMismatch);
                }
                let mut best = at_fit;
                let mut lag = 0;
                for delta in (-400..=400).step_by(5) {
                    let value = self.score(&block, winner.shift + delta);
                    if value > best {
                        best = value;
                        lag = delta.unsigned_abs() as u32;
                    }
                }
                if lag > 60 || (lag > 30 && best - at_fit > LOCAL_IMPROVEMENT) {
                    return Err(ReviewReason::SpeechMismatch);
                }
                max_lag = max_lag.max(lag);
                sections += 1;
            }
        }
        Ok((sections, max_lag * FRAME_MS as u32))
    }

    fn find_map(
        &self,
        sample: &[&[Range<u32>]],
        first: u32,
        last: u32,
    ) -> Result<Peak, ReviewReason> {
        use ReviewReason::*;
        let mut peaks = Vec::new();
        // Include 23.976, 24 and 25 fps transfers. The coarse grid also
        // seeds refinement for rates unrelated to a particular film format.
        let speeds = STANDARD_RATES
            .into_iter()
            .chain(SPEEDS.step_by(5000).filter(|s| *s != NORMAL));
        for speed in speeds {
            let blocks = scaled(sample, speed);
            if last - first > 300_000
                && let Some(estimate) = self.estimate_rate(sample, &blocks, speed)
            {
                peaks.push(estimate);
            }
            peaks.extend(self.offset_peaks(&blocks, speed, first, last));
        }
        let coarse = peaks
            .iter()
            .copied()
            .max_by(|a, b| a.score.total_cmp(&b.score))
            .ok_or(SpeechMismatch)?;
        let mid = u32::midpoint(first, last);
        let mut winner = self.refine_rate(sample, coarse, mid);
        if winner.score < MIN_AGREEMENT {
            return Err(SpeechMismatch);
        }
        // Prefer a single delay (and then a known transfer rate) when the
        // improvement from a more precise rate is below the noise floor.
        if let Some(simple) = peaks.iter().find(|p| {
            STANDARD_RATES.contains(&p.speed)
                && p.score >= winner.score - SIMPLE_MARGIN
                && p.close_to(winner, first, last)
        }) {
            winner = *simple;
        }
        if winner.shift.abs() > MAX_SHIFT {
            return Err(SpeechMismatch);
        }
        // A second copy of the dialogue can peak between grid speeds too.
        // Search again at the fitted rate and refine distinct competing fits.
        let blocks = scaled(sample, winner.speed);
        peaks.extend(self.offset_peaks(&blocks, winner.speed, first, last));
        // Compare equally refined peaks even if the displayed rate was simplified.
        let reference = self.refine_rate(sample, winner, mid);
        for peak in peaks {
            if peak.close_to(winner, first, last) && peak.close_to(reference, first, last) {
                continue;
            }
            let other = self.refine_rate(sample, peak, mid);
            if other.score >= winner.score - AMBIGUITY_MARGIN
                && !other.close_to(reference, first, last)
            {
                return Err(AmbiguousSpeech);
            }
        }
        if winner.speed == NORMAL && winner.shift.abs() <= 10 {
            winner.shift = 0;
        }
        Ok(winner)
    }

    fn offset_peaks(&self, blocks: &[Block], speed: u32, first: u32, last: u32) -> Vec<Peak> {
        let low = (-MAX_SHIFT).max(-scale_ms(first, speed) / FRAME_MS);
        let high = MAX_SHIFT.min(self.len() - (scale_ms(last, speed) + FRAME_MS - 1) / FRAME_MS);
        let scores: Vec<_> = (low..=high)
            .step_by(SEARCH_STEP as usize)
            .map(|shift| Peak {
                speed,
                shift,
                score: self.agreement(blocks, shift),
            })
            .filter(|p| p.score > 0.0)
            .collect();
        let mut peaks = Vec::new();
        for _ in 0..2 {
            let Some(best) = scores
                .iter()
                .filter(|p| {
                    peaks.iter().all(|other: &Peak| {
                        p.shift.abs_diff(other.shift)
                            >= DISTINCT_MS / FRAME_MS as u64 - SEARCH_STEP as u64 / 2
                    })
                })
                .max_by(|a, b| a.score.total_cmp(&b.score))
            else {
                break;
            };
            peaks.push(self.refine(blocks, *best));
        }
        peaks
    }

    fn refine_rate(&self, sample: &[&[Range<u32>]], mut winner: Peak, mid: u32) -> Peak {
        // Refine speed about the midpoint without changing the delay there.
        for step in [1000, 200, 40, 8] {
            let base = winner;
            for delta in -4..=4 {
                let speed = (base.speed as i32 + step * delta) as u32;
                if delta == 0 || !SPEEDS.contains(&speed) {
                    continue;
                }
                let shift =
                    base.shift + (scale_ms(mid, base.speed) - scale_ms(mid, speed)) / FRAME_MS;
                let trial = self.refine(
                    &scaled(sample, speed),
                    Peak {
                        speed,
                        shift,
                        score: 0.0,
                    },
                );
                if trial.score > winner.score {
                    winner = trial;
                }
            }
        }
        winner
    }

    // On long movies a small rate difference can move the ending by many
    // seconds. Estimate the slope from two independent local delay peaks,
    // then rescore that candidate across the entire training sample.
    fn estimate_rate(
        &self,
        sample: &[&[Range<u32>]],
        blocks: &[Block],
        speed: u32,
    ) -> Option<Peak> {
        let anchor = |index: usize| {
            let group = sample[index];
            let t = i64::from(u32::midpoint(group[0].start, group[group.len() - 1].end));
            // The nearest coarse rate is at most 2,500 ppm away.
            let radius = MAX_SHIFT + t / 400 / FRAME_MS;
            let block = &blocks[index];
            let mut best = Peak::default();
            for shift in (-radius..=radius).step_by(10) {
                let score = self.score(block, shift);
                if score > best.score {
                    best = Peak {
                        speed,
                        shift,
                        score,
                    };
                }
            }
            let refined = self.refine(std::slice::from_ref(block), best);
            (refined.score > MIN_AGREEMENT).then_some((t, refined.shift))
        };
        let (a, left) = anchor(0)?;
        let (b, right) = anchor(blocks.len() - 1)?;
        let delta = (right - left) * FRAME_MS * i64::from(NORMAL) / (b - a);
        let speed = u32::try_from(i64::from(speed) + delta).ok()?;
        let shift = left - delta * a / i64::from(NORMAL) / FRAME_MS;
        if !SPEEDS.contains(&speed) || shift.abs() > MAX_SHIFT {
            return None;
        }
        Some(self.refine(
            &scaled(sample, speed),
            Peak {
                speed,
                shift,
                score: 0.0,
            },
        ))
    }

    fn refine(&self, blocks: &[Block], mut best: Peak) -> Peak {
        for shift in best.shift - SEARCH_STEP..=best.shift + SEARCH_STEP {
            let score = self.agreement(blocks, shift);
            if score > best.score {
                best = Peak {
                    shift,
                    score,
                    ..best
                };
            }
        }
        best
    }

    fn agreement(&self, blocks: &[Block], shift: i64) -> f64 {
        blocks
            .iter()
            .map(|block| self.score(block, shift))
            .sum::<f64>()
            / blocks.len() as f64
    }

    // Pearson correlation of two binary timelines. Prefix counts let each
    // interval contribute in constant time. Continuous noise scores zero.
    fn score(&self, block: &Block, shift: i64) -> f64 {
        let voice = self.voiced(block.start + shift, block.end + shift) as f64;
        let n = (block.end - block.start) as f64;
        let text = block.duration as f64;
        let variance = text * (n - text) * voice * (n - voice);
        if variance <= 0.0 {
            return 0.0;
        }
        let mut both = 0;
        let mut onsets = 0;
        for line in &block.lines {
            let start = line.start + shift;
            let end = line.end + shift;
            both += self.voiced(start, end);
            // Captions often stay up after the speaker stops. A transition
            // into speech near the start still identifies the right delay.
            onsets += self.voiced(start, start + 30) - self.voiced(start - 30, start);
        }
        let occupancy = (n * both as f64 - text * voice) / variance.sqrt();
        let onset = onsets as f64 / (30 * block.lines.len()) as f64;
        0.6 * occupancy + 0.4 * onset
    }
}

struct Observation {
    time_ms: i64,
    predicted: i64,
    onset: Option<i64>,
}

impl Observation {
    fn error_ms(&self) -> Option<i64> {
        self.onset.map(|t| (t - self.predicted).abs() * FRAME_MS)
    }
}

fn merged(entries: &[Range<u32>]) -> Vec<Range<u32>> {
    let mut lines = Vec::<Range<u32>>::new();
    for line in dialogue(entries) {
        if let Some(last) = lines.last_mut()
            && line.start <= last.end
        {
            last.end = last.end.max(line.end);
        } else {
            lines.push(line);
        }
    }
    lines
}

#[derive(Default, Clone, Copy)]
struct Peak {
    speed: u32,
    shift: i64,
    score: f64,
}

impl Peak {
    fn close_to(self, other: Self, first: u32, last: u32) -> bool {
        [first, last].into_iter().all(|t| {
            let mapped = |p: Self| scale_ms(t, p.speed) + p.shift * FRAME_MS;
            mapped(self).abs_diff(mapped(other)) < DISTINCT_MS
        })
    }
}

struct Block {
    lines: Vec<Span>,
    start: i64,
    end: i64,
    duration: i64,
}

impl Block {
    fn new(lines: &[Range<u32>], speed: u32) -> Self {
        let tick = |t| (scale_ms(t, speed) + FRAME_MS / 2) / FRAME_MS;
        let lines: Vec<_> = lines.iter().map(|r| tick(r.start)..tick(r.end)).collect();
        let duration = lines.iter().map(|r| r.end - r.start).sum();
        Self {
            start: lines[0].start - 75,
            end: lines[lines.len() - 1].end + 75,
            lines,
            duration,
        }
    }
}

fn scaled(groups: &[&[Range<u32>]], speed: u32) -> Vec<Block> {
    groups.iter().map(|g| Block::new(g, speed)).collect()
}
