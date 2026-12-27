//! Find when subtitle lines are spoken. A line speaks for a delay if a voice starts where the
//! line would start and stops where it would end. One pass over all lines finds the delay, the
//! playback speed and every cut.

use std::{hint::select_unpredictable, ops::Range};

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

// Evidence is a logarithm. At one given delay, chance reaches 5 once in 150 times. There are
// thousands of delays, so a wrong file can manage it in one part, but not in all of them.
// These values were chosen on 27 films and then tried on 14 others.
/// What every part of a file has to show.
const CLEAR: f32 = 5.;
/// With fewer lines, a tenth is too small to show that much.
const FEWEST: usize = 30;
/// What is left of the odds for a line that touches no voice. One such line proves little.
const MISS: f32 = 0.7;
/// Reasons against another delay (times the logarithm of its distance in steps) and against
/// another speed.
const CUT_PRICE: f32 = 2.5;
const SPEED_PRICE: f32 = 5.;

// Where to listen for the start and the stop of a line, in steps from its time. Subtitles
// usually come up about a quarter of a second before the voice.
const START: [Range<i64>; 2] = [2..8, 8..24];
const STOP: [Range<i64>; 2] = [0..6, -16..0];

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
    /// The evidence of each line alone.
    own: Vec<f32>,
    /// Evidence before each line and after the last, less the price of every cut.
    evidence: Vec<f32>,
}

impl SpeechTrack {
    /// Each value is the probability of a voice in the next [`STEP_MS`].
    pub fn new(voice: Vec<f32>) -> Self {
        let starts = evidence(&voice, START);
        let stops = evidence(&voice, STOP);
        // Room for every delay on both sides. The film itself starts at `REACH`.
        let padded = |curve: Vec<f32>| {
            let mut padded = vec![MISS.ln(); REACH];
            padded.extend(curve);
            padded.resize(voice.len() + REACH + DELAYS, MISS.ln());
            padded
        };
        Self {
            starts: padded(starts),
            stops: padded(stops),
            voice,
        }
    }

    /// The values this was made from.
    pub fn voice(&self) -> &[f32] {
        &self.voice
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
        if lines.len() < FEWEST || !self.voice.iter().any(|&voice| voice > 0.5) {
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
            .map(|i| CUT_PRICE * (1. + i.abs_diff(DELAYS) as f32).ln())
            .collect();
        let cut = |from: usize| &price[DELAYS - from..][..DELAYS];
        let mut score = vec![0f32; DELAYS];
        // As wide as a score, so that the compiler can work on several delays at once.
        let mut since = vec![0u32; DELAYS];
        // For each line, the best delay so far, its score and the first line that has it.
        let mut best: Vec<(usize, f32, usize)> = Vec::with_capacity(lines.len());
        for (i, line) in (0..).zip(lines) {
            if let Some(&(from, top, _)) = best.last() {
                let price = cut(from);
                for delay in 0..DELAYS {
                    let moved = top - price[delay];
                    let better = moved > score[delay];
                    // With a branch, the compiler would take the delays one by one.
                    score[delay] = select_unpredictable(better, moved, score[delay]);
                    since[delay] = select_unpredictable(better, i, since[delay]);
                }
            }
            let (starts, stops) = self.heard(line, speed);
            for delay in 0..DELAYS {
                score[delay] += starts[delay] + stops[delay];
            }
            let (delay, top) = highest(&score);
            best.push((delay, top, since[delay] as usize));
        }
        let mut delays = vec![0; lines.len()];
        let mut end = lines.len();
        while end > 0 {
            let (delay, _, from) = best[end - 1];
            delays[from..end].fill(delay);
            end = from;
        }
        let mut total = if speed == 1. { 0. } else { -SPEED_PRICE };
        let mut own = vec![];
        let mut evidence = vec![total];
        for (i, line) in lines.iter().enumerate() {
            let delay = delays[i];
            if i > 0 {
                total -= cut(delays[i - 1])[delay];
            }
            let (starts, stops) = self.heard(line, speed);
            own.push(starts[delay] + stops[delay]);
            total += own[i];
            evidence.push(total);
        }
        Path {
            speed,
            delays,
            own,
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
                *score += at.map_or(2. * MISS.ln(), |at| starts[at] + stops[at]);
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

    /// Lines that nobody speaks can end up anywhere, even out of order. Then those with the most
    /// evidence keep their times. The others follow the lines around them. If those moved apart,
    /// the film lacks a scene, and its lines have to give way.
    fn make_way(&self, lines: &mut [Range<f64>], shifts: &mut [f64]) {
        let time = |(line, shift): (&Range<f64>, &f64)| line.start + shift;
        let mut starts: Vec<_> = lines.iter().zip(&*shifts).map(time).collect();
        // For each line, the most evidence that lines in order can have up to it, and the line
        // before it.
        let mut best: Vec<(f32, Option<usize>)> = Vec::with_capacity(lines.len());
        for i in 0..lines.len() {
            let earlier = (0..i).filter(|&j| starts[j] <= starts[i]);
            let before = earlier.max_by(|&a, &b| best[a].0.total_cmp(&best[b].0));
            let before_it = before.map_or(0., |line| best[line].0);
            best.push((before_it + self.own[i].max(0.01), before));
        }
        let most = |a: &usize, b: &usize| best[*a].0.total_cmp(&best[*b].0);
        let mut kept = (0..lines.len()).max_by(most);
        let mut after = None;
        for i in (0..lines.len()).rev() {
            if kept == Some(i) {
                kept = best[i].1;
                after = Some(shifts[i]);
                continue;
            }
            let before = kept.map(|line| shifts[line]);
            match (before, after) {
                (Some(a), Some(b)) if f64::abs(a - b) > AGREEMENT_MS => {
                    // Right before the next line and very short, so that nobody will notice.
                    shifts[i] = starts[i + 1] - 1. - lines[i].start;
                    lines[i].end = lines[i].start + 1.;
                }
                _ => shifts[i] = after.or(before).unwrap_or_default(),
            }
            starts[i] = lines[i].start + shifts[i];
        }
    }

    fn fit(&self, lines: &[Range<u32>]) -> SpeechFit {
        let shift = |&delay: &usize| (delay as f64 - REACH as f64) * f64::from(STEP_MS);
        let mut shifts: Vec<_> = self.delays.iter().map(shift).collect();
        let scaled = |line: &Range<u32>| {
            f64::from(line.start) * self.speed..f64::from(line.end) * self.speed
        };
        let mut scaled: Vec<_> = lines.iter().map(scaled).collect();
        self.make_way(&mut scaled, &mut shifts);
        let fits = |shifts: &[f64]| {
            let moves = lines.iter().zip(&scaled).zip(shifts);
            let mut moves =
                moves.map(|((old, new), shift)| new.start + shift - f64::from(old.start));
            moves.all(|ms| ms.abs() <= AGREEMENT_MS)
        };
        if fits(&shifts) {
            return SpeechFit {
                alignment: Alignment::Unchanged,
                times: lines.to_vec(),
            };
        }
        // One shift for all lines is enough if it is close to each of them. It may not hide that
        // some need a fix.
        let mut sorted = shifts.clone();
        sorted.sort_by(f64::total_cmp);
        let middle = sorted[sorted.len() / 2];
        let one = vec![middle; lines.len()];
        let together = sorted[sorted.len() - 1] - sorted[0] <= AGREEMENT_MS && !fits(&one);
        if together {
            shifts = one;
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
/// in the film.
fn evidence(voice: &[f32], [pause, speech]: [Range<i64>; 2]) -> Vec<f32> {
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
            // Only the clearest rises count. Times 9, the average is 1.
            9. * rank.powi(8)
        })
        .collect();
    // Subtitles are rarely exact to the frame. Two steps either way still count.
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
            (MISS + (1. - MISS) * (f64::from(value) / usual) as f32).ln()
        })
        .collect()
}

/// The first delay with the highest score, and that score.
fn highest(score: &[f32]) -> (usize, f32) {
    let mut top = (0, f32::MIN);
    for (i, group) in score.chunks(32).enumerate() {
        // Few groups have a new highest score. `any` could stop early, so it would take the
        // scores one by one. This compares several at once.
        let higher = |any, &score: &f32| any | (score > top.1);
        if group.iter().fold(false, higher) {
            for (delay, &score) in (i * 32..).zip(group) {
                if score > top.1 {
                    top = (delay, score);
                }
            }
        }
    }
    top
}

fn running_total(values: impl Iterator<Item = f32>) -> Vec<f64> {
    let mut total = 0.;
    let add = |value| {
        total += f64::from(value);
        total
    };
    std::iter::once(0.).chain(values.map(add)).collect()
}
