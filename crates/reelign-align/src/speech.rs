//! Find when subtitle lines are spoken. A line speaks for a delay if a voice starts where the
//! line would start and stops where it would end. One pass over all lines finds the delay, the
//! playback speed and every cut.

use std::ops::Range;

use super::{
    Alignment, ReviewReason,
    matches::{AGREEMENT_MS, SPEEDS, retimed},
    ordered,
};

/// Length of the sound behind each value of a [`SpeechTrack`].
pub const STEP_MS: u32 = 32;

/// Delays up to five minutes in both directions, in steps. A delay of `REACH` changes nothing.
const REACH: usize = 300_000 / STEP_MS as usize;
const DELAYS: usize = 2 * REACH + 1;

// Evidence is a logarithm: 5 means that chance alone would do this once in 150 times.
/// What every part of a file has to show.
const CLEAR: f32 = 5.;
/// A line that touches no voice. One such line proves little.
const SILENT: f32 = -0.356_675; // ln 0.7
/// Reasons against a different speed, and against a scene that the film lacks.
const SPEED_PRICE: f32 = 5.;
const BACKWARDS_PRICE: f32 = 10.;

/// How likely it is that someone speaks, from the start of the video.
pub struct SpeechTrack {
    voice: Vec<f32>,
    starts: Vec<f32>,
    stops: Vec<f32>,
}

/// Times that the speech confirms from the first line to the last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechFit {
    /// What the times have in common.
    pub alignment: Alignment,
    /// One for each line.
    pub times: Vec<Range<u32>>,
}

/// The best delay for each line at one speed.
struct Path {
    speed: f64,
    delays: Vec<usize>,
    /// Evidence before each line and after the last, less the price of every cut.
    evidence: Vec<f32>,
}

impl SpeechTrack {
    /// Each value is the probability of a voice in the next [`STEP_MS`].
    pub fn new(voice: Vec<f32>) -> Self {
        // Subtitles usually come up about a quarter of a second before the voice.
        let starts = evidence(&voice, 8..24, 2..8);
        let stops = evidence(&voice, -16..0, 0..6);
        // Room for every delay on both sides. The film itself starts at `REACH`.
        let padded = |curve: Vec<f32>| {
            let mut padded = vec![SILENT; REACH];
            padded.extend(curve);
            padded.resize(voice.len() + REACH + 2 * DELAYS, SILENT);
            padded
        };
        Self {
            starts: padded(starts),
            stops: padded(stops),
            voice,
        }
    }

    /// Voice in each tenth of a second, from 0 to 10, for display.
    pub fn levels(&self) -> Vec<u8> {
        let step = STEP_MS as usize;
        (0..self.voice.len() * step / 100)
            .map(|tenth| (self.voice[(tenth * 100 + 50) / step] * 10.).round() as u8)
            .collect()
    }

    /// Give the lines the times at which they are spoken, but only if the first tenth of them,
    /// the last tenth and every fifth in between clearly follow the speech.
    pub fn assess(&self, lines: &[Range<u32>]) -> Result<SpeechFit, ReviewReason> {
        if !ordered(lines) {
            return Err(ReviewReason::InvalidTimeline);
        }
        if lines.len() < 10 || !self.voice.iter().any(|&voice| voice > 0.5) {
            return Err(ReviewReason::WeakSpeech);
        }
        let path = SPEEDS
            .into_iter()
            .map(|speed| self.path(lines, speed))
            .max_by(|a, b| a.total().total_cmp(&b.total()))
            .filter(Path::confirmed)
            .ok_or(ReviewReason::SpeechMismatch)?;
        if self.echo(lines, &path) > path.total() / 2. {
            return Err(ReviewReason::AmbiguousSpeech);
        }
        Ok(path.fit(lines))
    }

    /// The evidence of one line for every delay.
    fn heard(&self, line: &Range<u32>, speed: f64) -> (&[f32], &[f32]) {
        let (start, end) = (self.step(line.start, speed), self.step(line.end, speed));
        (
            &self.starts[start..start + DELAYS],
            &self.stops[end..end + DELAYS],
        )
    }

    /// Lines long after the end of the film are all equally wrong.
    fn step(&self, time: u32, speed: f64) -> usize {
        let step = (f64::from(time) * speed / f64::from(STEP_MS)).round() as usize;
        step.min(self.voice.len() + REACH)
    }

    fn path(&self, lines: &[Range<u32>], speed: f64) -> Path {
        // A cut costs more the further it goes, since there are more places to go by chance.
        let price: Vec<f32> = (0..2 * DELAYS)
            .map(|i| 2.5 * (1. + i.abs_diff(DELAYS) as f32).ln())
            .collect();
        let start = |line: usize| self.step(lines[line].start, speed);
        let backwards =
            |line: usize, from: usize, to: usize| start(line) + to < start(line - 1) + from;
        let mut score = vec![0f32; DELAYS];
        let mut since = vec![0; DELAYS];
        // For each line, the best delay so far, its score and the first line that has it.
        let mut best: Vec<(usize, f32, usize)> = Vec::with_capacity(lines.len());
        for (i, line) in lines.iter().enumerate() {
            if let Some(&(from, top, _)) = best.last() {
                let price = &price[DELAYS - from..][..DELAYS];
                let earliest = from.saturating_sub(start(i) - start(i - 1));
                for delay in 0..DELAYS {
                    let extra = if delay < earliest {
                        BACKWARDS_PRICE
                    } else {
                        0.
                    };
                    let cut = top - price[delay] - extra;
                    if cut > score[delay] {
                        score[delay] = cut;
                        since[delay] = i;
                    }
                }
            }
            let (starts, stops) = self.heard(line, speed);
            let mut top = (0, f32::MIN);
            for delay in 0..DELAYS {
                score[delay] += starts[delay] + stops[delay];
                if score[delay] > top.1 {
                    top = (delay, score[delay]);
                }
            }
            best.push((top.0, top.1, since[top.0]));
        }
        let mut delays = vec![0; lines.len()];
        let mut end = lines.len();
        while end > 0 {
            let (delay, _, from) = best[end - 1];
            delays[from..end].fill(delay);
            end = from;
        }
        let mut total = if speed == 1. { 0. } else { -SPEED_PRICE };
        let mut evidence = vec![total];
        for (i, line) in lines.iter().enumerate() {
            let delay = delays[i];
            if i > 0 && delays[i - 1] != delay {
                total -= price[DELAYS + delay.abs_diff(delays[i - 1])];
                if backwards(i, delays[i - 1], delay) {
                    total -= BACKWARDS_PRICE;
                }
            }
            let (starts, stops) = self.heard(line, speed);
            total += starts[delay] + stops[delay];
            evidence.push(total);
        }
        Path {
            speed,
            delays,
            evidence,
        }
    }

    /// The most evidence for the same times moved by more than half a second. Dialogue that
    /// comes twice fits twice.
    fn echo(&self, lines: &[Range<u32>], path: &Path) -> f32 {
        let near = 500 / STEP_MS as usize;
        let mut score = vec![0f32; DELAYS];
        for (line, &delay) in lines.iter().zip(&path.delays) {
            let (starts, stops) = self.heard(line, path.speed);
            // Compare up to the edge of what can be heard at this delay.
            for (moved, score) in score.iter_mut().enumerate() {
                let at = (moved + delay).checked_sub(REACH).filter(|&at| at < DELAYS);
                *score += at.map_or(2. * SILENT, |at| starts[at] + stops[at]);
            }
        }
        let far = |&(moved, _): &(usize, &f32)| moved.abs_diff(REACH) > near;
        let others = score.iter().enumerate().filter(far);
        others.map(|(_, &score)| score).fold(f32::MIN, f32::max)
    }
}

impl Path {
    fn total(&self) -> f32 {
        self.evidence[self.evidence.len() - 1]
    }

    /// At an end, only one side vouches for a stretch without evidence. A cut could hide there.
    fn confirmed(&self) -> bool {
        let lines = self.evidence.len() - 1;
        let tenth = lines / 10;
        let clear = |from: usize, to: usize| self.evidence[to] - self.evidence[from] >= CLEAR;
        clear(0, tenth)
            && clear(lines - tenth, lines)
            && (0..=lines - 2 * tenth).all(|from| clear(from, from + 2 * tenth))
    }

    fn fit(&self, lines: &[Range<u32>]) -> SpeechFit {
        let shift = |&delay: &usize| (delay as f64 - REACH as f64) * f64::from(STEP_MS);
        let mut shifts: Vec<_> = self.delays.iter().map(shift).collect();
        let mut sorted = shifts.clone();
        sorted.sort_by(f64::total_cmp);
        let middle = sorted[sorted.len() / 2];
        let together = sorted[sorted.len() - 1] - sorted[0] <= AGREEMENT_MS;
        if together {
            shifts.fill(middle);
        }
        let scaled = |line: &Range<u32>| {
            f64::from(line.start) * self.speed..f64::from(line.end) * self.speed
        };
        let scaled: Vec<_> = lines.iter().map(scaled).collect();
        let moves = lines.iter().zip(&scaled).zip(&shifts);
        let mut moves = moves.map(|((old, new), shift)| new.start + shift - f64::from(old.start));
        if moves.all(|ms| ms.abs() <= AGREEMENT_MS) {
            return SpeechFit {
                alignment: Alignment::Unchanged,
                times: lines.to_vec(),
            };
        }
        SpeechFit {
            alignment: if !together {
                Alignment::Parts
            } else if self.speed == 1. {
                Alignment::Offset(middle as i64)
            } else {
                Alignment::Drift {
                    scale_ppm: (self.speed * 1e6).round() as u32,
                    offset_ms: middle as i64,
                }
            },
            times: retimed(&scaled, &shifts),
        }
    }
}

/// For each moment, how much more the voice rises from `pause` to `speech` there than elsewhere
/// in the film. Both are steps from that moment.
fn evidence(voice: &[f32], speech: Range<i64>, pause: Range<i64>) -> Vec<f32> {
    let total = running_total(voice.iter().copied());
    let steps = voice.len() as i64;
    let mean = |total: &[f64], range: Range<i64>| {
        let at = |step: i64| total[step.clamp(0, steps) as usize];
        (at(range.end) - at(range.start)) / (range.end - range.start) as f64
    };
    let rises: Vec<_> = (0..steps)
        .map(|t| {
            let near = |range: &Range<i64>| mean(&total, t + range.start..t + range.end);
            near(&speech) - near(&pause)
        })
        .collect();
    // The rank says how unusual a rise is, in a quiet film as much as in a talkative one.
    let mut sorted = rises.clone();
    sorted.sort_by(f64::total_cmp);
    let unusual: Vec<_> = rises
        .iter()
        .map(|rise| {
            let below = sorted.partition_point(|other| other < rise);
            let up_to = sorted.partition_point(|other| other <= rise);
            let rank = (below + up_to) as f64 / (2 * rises.len()) as f64;
            9. * rank.powi(8)
        })
        .collect();
    // Subtitles are rarely exact to the frame.
    let weights = [-6i32, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6]
        .map(|step| (step, (-f64::from(step * step) / 8.).exp()));
    let whole: f64 = weights.iter().map(|(_, weight)| weight).sum();
    let blurred: Vec<_> = (0..unusual.len())
        .map(|t| {
            let near = |&(step, weight): &(i32, f64)| {
                let value = t.checked_add_signed(step as isize);
                value
                    .and_then(|t| unusual.get(t))
                    .map_or(0., |v| v * weight)
            };
            (weights.iter().map(near).sum::<f64>() / whole) as f32
        })
        .collect();
    // Where people talk a lot, any line would hit something. Only more than usual counts.
    let total = running_total(blurred.iter().copied());
    let around = 15_000 / i64::from(STEP_MS);
    (0..steps)
        .zip(&blurred)
        .map(|(t, &value)| {
            let range = (t - around).max(0)..(t + around).min(steps);
            let usual = mean(&total, range).max(1.);
            (0.7 + 0.3 * f64::from(value) / usual).ln() as f32
        })
        .collect()
}

fn running_total(values: impl Iterator<Item = f32>) -> Vec<f64> {
    let mut total = 0.;
    let add = |value| {
        total += f64::from(value);
        total
    };
    std::iter::once(0.).chain(values.map(add)).collect()
}
