//! Films with known times, from the voice to the saved file.

use std::ops::Range;

use crate::{Assessment, Candidate, Comparison, Evidence, catalog::worker};
use reelign_core::{Alignment, STEP_MS, SpeechTrack};

use super::*;

#[tokio::test]
async fn rapid_dialogue_section_estimates_require_review_even_after_restart() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    let (f, spoken) = app
        .scope(async || {
            let f = Fixture::new().await?;
            let mut preview = f.preview(Proposal::Sections);
            let mut source = String::new();
            let mut spoken = Vec::new();
            preview.cues.clear();
            for i in 0..36 {
                let start = 5000 + i * 1410 + i % 4 * 30;
                let delay = if (24..35).contains(&i) { 2300 } else { 1500 };
                let original = start + delay..start + delay + 440;
                let proposed = start..start + 440;
                let text = format!("Line {}", i + 1);
                source.push_str(&format!(
                    "{}\n{} --> {}\n{text}\n\n",
                    i + 1,
                    time(original.start),
                    time(original.end)
                ));
                spoken.push(proposed.clone());
                preview.cues.push(Line {
                    original,
                    proposed: Some(proposed),
                    text,
                });
            }
            fs::write(&f.source, source)?;
            f.check(&[preview]).await?;
            Ok::<_, Error>((f, spoken))
        })
        .await?;
    drop(app);
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let files = inspect(f.edition).await?.files;
        assert!(
            execute(Command::List).await?.items[0].editions[0]
                .publications
                .is_empty()
        );
        assert!(!f.output.exists());
        let approval = files[0].approval.ok_or(Error::Invalid("Missing review"))?;
        let plan = Plan::load(reviewed(approval), None).await?;
        let abandoned = plan.intent(Save::Export, None).await?;
        execute(Command::Recover(abandoned.id)).await?;
        assert!(!f.output.exists());
        assert!(execute(save(approval)).await.is_err());
        let exported = execute(Command::Publish(vec![crate::Fix {
            approval,
            target: Target::English,
            save: Save::Export,
            shift_ms: 0,
        }]))
        .await?;
        let output = &exported.items[0].editions[0].publications[0];
        assert_eq!(output.state, SaveState::Exported);
        assert!(!f.output.exists());
        let saved = reelign_core::parse_srt(&fs::read_to_string(&output.path)?)
            .map_err(io::Error::other)?;
        assert_eq!(
            saved
                .iter()
                .map(|cue| cue.timing.clone())
                .collect::<Vec<_>>(),
            spoken
        );
        Ok(())
    })
    .await
}

fn title(mut seed: u64) -> (Vec<Range<u32>>, Vec<bool>) {
    let mut random = |n| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 32) as u32 % n
    };
    let mut clock = 6100;
    let mut frames = vec![false; 31000];
    let mut lines = vec![];
    for _ in 0..54 {
        let start = clock + 1300 + random(1800);
        let end = start + 690 + random(1390);
        lines.push(start..end);
        let a = (start + random(41) - 20) as usize / 10;
        let b = (end + random(41) - 20) as usize / 10;
        frames[a..b].fill(true);
        clock = end;
    }
    (lines, frames)
}

/// The voice behind these lines. They come up a quarter of a second before it, as usual.
fn heard(frames: &[bool]) -> SpeechTrack {
    let mut frames = frames.to_vec();
    for run in frames.chunk_by_mut(|a, b| a == b).filter(|run| run[0]) {
        let before = run.len().min(25);
        run[..before].fill(false);
    }
    let step = |i: usize| f32::from(u8::from(frames[(i * STEP_MS as usize + 16) / 10]));
    let steps = frames.len() * 10 / STEP_MS as usize;
    SpeechTrack::new((0..steps).map(step).collect())
}

type Move = fn(u32) -> u32;

#[tokio::test]
async fn corrected_files_are_saved_within_100_ms_of_the_known_times() -> Result<(), Error> {
    for seed in [3485295890, 4013365980, 3980068040] {
        let data = tempfile::tempdir()?;
        let app = boot(data.path().into()).await?;
        let (truth, frames) = title(seed);
        app.scope(async || {
            let f = Fixture::new().await?;
            let beside = f.video.with_extension("srt");
            let cases: [(_, Move, _); 4] = [
                (&beside, |ms| ms, Proposal::InSync),
                (&f.source, |ms| ms, Proposal::Unchanged),
                (&f.source, |ms| ms + 1500, Proposal::Offset),
                (&f.source, |ms| (ms * 25 + 12) / 24 + 790, Proposal::Drift),
            ];
            for (origin, moved, expected) in cases {
                let mut source = String::new();
                for (index, line) in truth.iter().enumerate() {
                    source.push_str(&format!(
                        "{}\n{} --> {}\n<i>Line {index}</i>\n对话\n\n",
                        index + 1,
                        time(moved(line.start)),
                        time(moved(line.end))
                    ));
                }
                fs::write(origin, &source)?;
                let checked = f.check(&measure(&f, origin, &source, &frames)?).await?;
                assert_eq!(checked[0].proposal, expected, "{seed}");
                if expected == Proposal::InSync {
                    fs::remove_file(origin)?;
                    continue;
                }
                let approval = checked[0]
                    .approval
                    .ok_or(Error::Invalid("Expected a fix"))?;
                let saved = execute(save(approval)).await?;
                let output = &saved.items[0].editions[0].publications[0];
                assert_eq!(output.state, SaveState::Saved);
                let cues = reelign_core::parse_srt(&fs::read_to_string(&f.output)?)
                    .map_err(io::Error::other)?;
                assert_eq!(cues.len(), truth.len());
                for (index, (cue, line)) in cues.iter().zip(&truth).enumerate() {
                    assert_eq!(cue.text, format!("<i>Line {index}</i>\n对话"));
                    let error = (cue.timing.start.abs_diff(line.start))
                        .max(cue.timing.end.abs_diff(line.end));
                    assert!(error <= 100, "{seed} {expected:?} line {index}: {error} ms");
                }
                execute(Command::Undo(vec![output.id])).await?;
                assert_eq!(fs::read_to_string(origin)?, source);
                assert!(!f.output.exists());
            }
            Ok::<_, Error>(())
        })
        .await?;
    }
    Ok(())
}

/// What a check finds for this one file.
fn measure(
    f: &Fixture,
    origin: &Path,
    source: &str,
    frames: &[bool],
) -> Result<Vec<Preview>, Error> {
    let cues = reelign_core::parse_srt(source).map_err(io::Error::other)?;
    let times: Vec<_> = cues.iter().map(|cue| cue.timing.clone()).collect();
    let timing = heard(frames).assess(&times).map(Evidence::Speech);
    let mut batch = Comparison::empty(f.video.clone());
    batch.candidates.push(Candidate {
        path: origin.into(),
        origin: crate::Origin::File,
        sources: vec![],
        result: Ok(Assessment {
            cues,
            timing,
            script: None,
            needs_utf8: false,
            review: None,
        }),
    });
    let report = worker::summarize(
        batch,
        "Synthetic".into(),
        &[Target::English],
        vec![],
        None,
        &Default::default(),
    )
    .map_err(io::Error::other)?;
    Ok(report.evidence.map_err(Error::Scan)?.previews)
}

#[test]
fn a_short_edit_or_a_long_silence_still_gets_a_close_fit() -> Result<(), Error> {
    let (truth, frames) = title(903317);
    for (gap, count, extra) in [
        (true, 54, 40),
        (false, 1, 40),
        (false, 3, 40),
        (false, 6, 40),
        (false, 1, 120),
    ] {
        let mut edited = truth.clone();
        let mut mask = frames.clone();
        if gap {
            let split = edited[26].end as usize / 10 + 30;
            mask.splice(split..split, std::iter::repeat_n(false, 60000));
            for line in &mut edited[27..] {
                line.start += 600_000;
                line.end += 600_000;
            }
        }
        let source: Vec<_> = edited
            .iter()
            .enumerate()
            .map(|(i, line)| {
                let shift = if (27..27 + count).contains(&i) {
                    1500 + extra
                } else {
                    1500
                };
                line.start + shift..line.end + shift
            })
            .collect();
        let fit = heard(&mask)
            .assess(&source)
            .map_err(|_| Error::Invalid("Expected a close speech fit"))?
            .alignment;
        assert!(matches!(
            fit,
            Alignment::Offset(_) | Alignment::Drift { .. }
        ));
        let mut errors = vec![];
        for (line, known) in source.iter().zip(&edited) {
            for (ms, known) in [(line.start, known.start), (line.end, known.end)] {
                let ms = fit.map_ms(ms).ok_or(Error::Invalid("Missing a time"))?;
                errors.push(ms.abs_diff(known));
            }
        }
        errors.sort_unstable();
        if extra == 120 {
            assert!(errors[errors.len() * 95 / 100] <= 10);
            assert!(errors.last().is_some_and(|e| *e > 100));
        } else {
            assert!(errors.iter().all(|e| *e <= 100));
        }
    }
    Ok(())
}
