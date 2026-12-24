//! Turn matches between subtitle lines and spoken phrases into times.
//! Only the matches matter here, not who made them or what the words mean.

use std::ops::Range;

/// Matches within this distance of each other agree about the timing.
const AGREEMENT_MS: f64 = 700.;
/// Below this difference, the shifts on both sides of a line belong together.
const SAME_SHIFT_MS: f64 = 350.;
const WINDOW: usize = 11;
const MIN_WINDOW: usize = 5;
/// At most this many agreeing matches decide the shift on each side of a line.
const SIDE: usize = 6;
/// Playback speeds films are commonly converted between.
const SPEEDS: [f64; 7] = [
    1.,
    25. / 24.,
    24. / 25.,
    25_000. / 23_976.,
    23_976. / 25_000.,
    24_000. / 23_976.,
    23_976. / 24_000.,
];

/// What the matches say about a subtitle file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Too few matches, or too few that agree with the lines around them.
    Rejected,
    /// Every line is already where its words are spoken.
    InPlace,
    /// New times, one for each line.
    Moved(Vec<Range<u32>>),
}

/// Move each line to the words it was matched with, keeping its length and the
/// rhythm of its neighbours. `matches` holds a position in `phrases`, the start
/// times of the spoken phrases, for each line in order.
pub fn place(lines: &[Range<u32>], phrases: &[u32], matches: &[Option<usize>]) -> Placement {
    let matches: Vec<_> = matches
        .iter()
        .map(|found| found.filter(|&phrase| phrase < phrases.len()))
        .collect();
    let matched = matches.iter().flatten().count();
    if matched * 2 < lines.len() {
        return Placement::Rejected;
    }
    let mut best: Option<(f64, Fit)> = None;
    for speed in SPEEDS {
        let scaled: Vec<_> = lines
            .iter()
            .map(|line| f64::from(line.start) * speed..f64::from(line.end) * speed)
            .collect();
        let fit = Fit::new(scaled, phrases, &matches);
        // A speed change has to explain clearly more matches than a simpler one.
        if fit.agreeing.len() >= MIN_WINDOW
            && best.as_ref().is_none_or(|(_, best)| {
                fit.agreeing.len() as f64 > best.agreeing.len() as f64 * 1.03
            })
        {
            best = Some((speed, fit));
        }
    }
    let Some((speed, fit)) = best else {
        return Placement::Rejected;
    };
    if (fit.agreeing.len() as f64) < 0.6 * fit.usable as f64 {
        return Placement::Rejected;
    }
    let shifts: Vec<_> = (0..lines.len()).map(|line| fit.shift(line)).collect();
    if speed == 1. && shifts.iter().all(|shift| shift.abs() <= AGREEMENT_MS) {
        return Placement::InPlace;
    }
    Placement::Moved(fit.moved(&shifts))
}

/// A matched line and how far it is from its words.
#[derive(Clone, Copy)]
struct Sample {
    line: usize,
    shift: f64,
}

/// The lines at one playback speed.
struct Fit {
    lines: Vec<Range<f64>>,
    usable: usize,
    agreeing: Vec<Sample>,
}

impl Fit {
    fn new(lines: Vec<Range<f64>>, phrases: &[u32], matches: &[Option<usize>]) -> Self {
        // Only the first line spoken in a phrase has a known start.
        let mut seen = vec![false; phrases.len()];
        let samples: Vec<_> = matches
            .iter()
            .enumerate()
            .filter_map(|(line, phrase)| {
                let phrase = (*phrase)?;
                let first = !std::mem::replace(&mut seen[phrase], true);
                first.then(|| Sample {
                    line,
                    shift: f64::from(phrases[phrase]) - lines[line].start,
                })
            })
            .collect();
        let agreeing = samples
            .iter()
            .enumerate()
            .filter(|&(at, sample)| {
                let around = |before: usize, after: usize| {
                    let near =
                        &samples[at.saturating_sub(before)..(at + after + 1).min(samples.len())];
                    let agree = near
                        .iter()
                        .filter(|other| (other.shift - sample.shift).abs() <= AGREEMENT_MS)
                        .count();
                    near.len() >= MIN_WINDOW && agree as f64 >= (0.6 * near.len() as f64).max(4.)
                };
                around(WINDOW / 2, WINDOW / 2) || around(WINDOW - 1, 0) || around(0, WINDOW - 1)
            })
            .map(|(_, &sample)| sample)
            .collect();
        Self {
            usable: samples.len(),
            lines,
            agreeing,
        }
    }

    fn shift(&self, line: usize) -> f64 {
        let at = self.agreeing.partition_point(|sample| sample.line < line);
        let (before, after) = self.agreeing.split_at(at);
        let before = near(before.iter().rev());
        let after = near(after.iter());
        let (Some(last), Some(next)) = (before.first(), after.first()) else {
            return median(before.iter().chain(&after));
        };
        let (left, right) = (median(&before), median(&after));
        if (left - right).abs() <= SAME_SHIFT_MS {
            return median(before.iter().chain(&after));
        }
        // The film was cut between the two sides. Follow the one this line belongs to.
        let start = |line: usize| self.lines[line].start;
        let follows_left = if next.line == line {
            (next.shift - left).abs() < (next.shift - right).abs()
        } else {
            start(line) - start(last.line) <= start(next.line) - start(line)
        };
        if follows_left { left } else { right }
    }

    fn moved(&self, shifts: &[f64]) -> Vec<Range<u32>> {
        let mut moved: Vec<_> = self
            .lines
            .iter()
            .zip(shifts)
            .map(|(line, shift)| {
                let end = ((line.end + shift).round() as u32).max(1);
                (line.start + shift).round() as u32..end
            })
            .collect();
        for i in 1..moved.len() {
            let previous = moved[i - 1].start;
            if moved[i].start <= previous {
                moved[i].start = previous + 1;
                moved[i].end = moved[i].end.max(previous + 301);
            }
        }
        for i in 1..moved.len() {
            // Lines that did not overlap before must not start to.
            if self.lines[i - 1].end <= self.lines[i].start && moved[i - 1].end > moved[i].start {
                moved[i - 1].end = moved[i].start;
            }
        }
        moved
    }
}

/// The next few matches that agree with the first of them. The others lie beyond a cut.
fn near<'a>(side: impl Iterator<Item = &'a Sample>) -> Vec<Sample> {
    let mut side = side.take(SIDE).copied().peekable();
    let nearest = side.peek().map_or(0., |sample| sample.shift);
    side.filter(|sample| (sample.shift - nearest).abs() <= AGREEMENT_MS)
        .collect()
}

fn median<'a>(samples: impl IntoIterator<Item = &'a Sample>) -> f64 {
    let mut shifts: Vec<_> = samples.into_iter().map(|sample| sample.shift).collect();
    shifts.sort_by(f64::total_cmp);
    match shifts.len() {
        0 => 0.,
        n if n % 2 == 1 => shifts[n / 2],
        n => (shifts[n / 2 - 1] + shifts[n / 2]) / 2.,
    }
}
