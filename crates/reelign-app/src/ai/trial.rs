//! Real films, real speech recognition and real answers from OpenAI, scored against
//! times found independently. Set `REELIGN_TRIAL` to a folder that holds:
//!
//! - `models` with the speech model, `openai.key`, and one folder for each case.
//! - In each case `film.mkv`, `subtitle.srt` and, if the subtitle belongs to the film,
//!   `times.json`, which maps line numbers to the milliseconds where they are spoken.
//!   Without that file, AI timing has to refuse the case.
//!
//! `film.mkv` can be a link. Recognized speech is kept beside the file it leads to, so
//! cases can share a film and a second run only asks OpenAI again.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    ops::Range,
    path::{Path, PathBuf},
};

use reelign_core::Placement;

use super::{Phrase, luna, speech};
use crate::{catalog::Line, video};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn phrases(exe: &Path, models: &Path, film: &Path) -> Result<Vec<Phrase>> {
    let film = film.canonicalize()?;
    let mut saved = film.clone().into_os_string();
    saved.push(format!(".{}.json", speech::VERSION));
    if let Ok(json) = fs::read(&saved) {
        return Ok(serde_json::from_slice(&json)?);
    }
    let video = video::probe(film, vec![]).await?;
    let phrases = speech::recognize(exe, models, &video, 1).await?;
    fs::write(&saved, serde_json::to_vec(&phrases)?)?;
    Ok(phrases)
}

/// Median and largest error, and how many lines are within half a second, one second and beyond two.
fn score(starts: impl Fn(usize) -> u32, times: &BTreeMap<usize, u32>) -> ([u32; 2], [usize; 3]) {
    let mut errors: Vec<_> = (times.iter())
        .map(|(&line, &spoken)| starts(line - 1).abs_diff(spoken))
        .collect();
    errors.sort_unstable();
    let count = |test: fn(&u32) -> bool| errors.iter().filter(|&error| test(error)).count();
    let counts = [
        count(|e| *e <= 500),
        count(|e| *e <= 1_000),
        count(|e| *e > 2_000),
    ];
    let middle = errors.len() / 2;
    ([errors[middle], errors[errors.len() - 1]], counts)
}

/// How late a file usually is, going by the first line matched to each phrase.
fn lag(lines: &[Range<u32>], starts: &[u32], matches: &[Option<usize>]) -> i64 {
    let mut seen = BTreeSet::new();
    let mut lags: Vec<_> = (lines.iter().zip(matches))
        .filter_map(|(line, phrase)| phrase.filter(|&p| seen.insert(p)).map(|p| (line, p)))
        .map(|(line, phrase)| i64::from(line.start) - i64::from(starts[phrase]))
        .collect();
    lags.sort_unstable();
    lags.get(lags.len() / 2).copied().unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires REELIGN_BIN, REELIGN_TRIAL, FFmpeg and an OpenAI key"]
async fn accepts_what_fits_and_refuses_the_rest() -> Result<()> {
    let trial = PathBuf::from(std::env::var("REELIGN_TRIAL")?);
    let exe = PathBuf::from(std::env::var("REELIGN_BIN")?);
    let key = fs::read_to_string(trial.join("openai.key"))?;
    let luna = luna::Luna::new(luna::address()?, key.trim().to_owned().into())?;
    let mut cases: Vec<_> = fs::read_dir(&trial)?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.join("subtitle.srt").exists())
        .collect();
    cases.sort();
    let (mut wrong, mut lines_checked, mut total) = (vec![], 0, [0; 3]);
    for case in cases {
        let name = case
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let phrases = phrases(&exe, &trial.join("models"), &case.join("film.mkv")).await?;
        let cues = reelign_core::parse_srt(&fs::read_to_string(case.join("subtitle.srt"))?)?;
        let lines: Vec<_> = (cues.into_iter())
            .map(|cue| Line {
                original: cue.timing,
                proposed: None,
                text: cue.text,
            })
            .collect();
        let mut known = luna::Answers::new();
        let found = luna.matches(&phrases, &lines, &mut known).await?;
        let original: Vec<_> = lines.iter().map(|line| line.original.clone()).collect();
        let starts: Vec<_> = phrases.iter().map(|phrase| phrase.start).collect();
        let matched = 100 * found.phrases.iter().flatten().count() / lines.len();
        let placed = match reelign_core::place(&original, &starts, &found.phrases) {
            Placement::Rejected => None,
            Placement::InPlace => {
                let lag = lag(&original, &starts, &found.phrases);
                Some((
                    format!("already right, typically {lag} ms late"),
                    original.clone(),
                ))
            }
            Placement::Moved(times) => Some(("moved".into(), times)),
        };
        let times: Option<BTreeMap<usize, u32>> = match fs::read(case.join("times.json")) {
            Ok(json) => Some(serde_json::from_slice(&json)?),
            Err(_) => None,
        };
        // An answer that cannot be used proves nothing about the subtitle.
        let unanswered = placed.is_none() && !found.complete;
        print!("{name:24} {matched:3}% matched");
        match (&placed, &times) {
            (Some((how, placed)), Some(times)) if !times.is_empty() => {
                let ([before, _], _) = score(|line| original[line].start, times);
                let ([median, largest], counts) = score(|line| placed[line].start, times);
                let share = counts.map(|count| 100 * count / times.len());
                lines_checked += times.len();
                for (sum, count) in total.iter_mut().zip(counts) {
                    *sum += count;
                }
                println!(
                    ", {how}: median {before} -> {median} ms, {} lines, {}% within 0.5 s, {}% within 1 s, {}% over 2 s, largest {largest} ms",
                    times.len(),
                    share[0],
                    share[1],
                    share[2],
                );
            }
            (Some((how, _)), _) => println!(", {how}"),
            (None, _) if unanswered => println!(", no usable answer"),
            (None, _) => println!(", refused"),
        }
        if unanswered || placed.is_some() != times.is_some() {
            wrong.push(name);
        }
    }
    let share = total.map(|count| 100. * count as f64 / f64::from(lines_checked.max(1) as u32));
    println!(
        "{lines_checked} checked lines: {:.1}% within 0.5 s, {:.1}% within 1 s, {:.1}% over 2 s",
        share[0], share[1], share[2],
    );
    assert!(wrong.is_empty(), "decided differently: {wrong:?}");
    Ok(())
}
