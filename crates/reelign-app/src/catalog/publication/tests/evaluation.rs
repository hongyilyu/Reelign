//! Isolated pilot. The real worker has no verified identity or independent
//! coverage adapter yet, and cannot issue an automatic publication.

use std::ops::Range;

use crate::{Assessment, Candidate, Comparison, Evidence, catalog::worker};
use reelign_core::{Alignment, STEP_MS, SpeechTrack};

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    Leave,
    Review,
    Save(Approval),
}

// Do not infer these facts from a release name, provider count or timing score.
#[derive(Clone, Copy)]
struct EvidenceSet<'a> {
    edition_verified: bool,
    target_verified: bool,
    searches_complete: bool,
    independent_guide: bool,
    speech: &'a [Range<u32>],
    guide: &'a [Range<u32>],
}

fn decide(files: &[Preview], evidence: EvidenceSet<'_>) -> Decision {
    if !evidence.independent_guide
        || !evidence.edition_verified
        || !evidence.target_verified
        || !evidence.searches_complete
    {
        return Decision::Review;
    }
    let Some(winner) = files.first() else {
        return Decision::Review;
    };
    if files
        .iter()
        .any(|other| other.cues != winner.cues || other.proposal != winner.proposal)
    {
        return Decision::Review;
    }
    if !matches!(
        winner.proposal,
        Proposal::InSync | Proposal::Unchanged | Proposal::Offset | Proposal::Drift
    ) || winner.cues.len() < 24
        || winner.cues.len() != evidence.speech.len()
        || winner
            .cues
            .iter()
            .zip(evidence.speech)
            .any(|(line, voiced)| {
                line.proposed.as_ref().is_none_or(|time| {
                    time.start.abs_diff(voiced.start) > 100 || time.end.abs_diff(voiced.end) > 100
                })
            })
    {
        return Decision::Review;
    }
    // A short cut can fit the speech mask as a single offset or drift.
    // Require a second cue timeline in the synthetic pilot.
    let original: Vec<_> = winner
        .cues
        .iter()
        .map(|line| line.original.clone())
        .collect();
    if evidence.guide.len() != original.len()
        || !matches!(
            (
                winner.proposal,
                reelign_core::compare(evidence.guide, &original)
            ),
            (Proposal::InSync | Proposal::Unchanged, Alignment::Unchanged)
                | (Proposal::Offset, Alignment::Offset(_))
                | (Proposal::Drift, Alignment::Drift { .. })
        )
        || winner.cues.iter().zip(evidence.guide).any(|(line, guide)| {
            line.proposed.as_ref().is_none_or(|time| {
                time.start.abs_diff(guide.start) > 100 || time.end.abs_diff(guide.end) > 100
            })
        })
    {
        return Decision::Review;
    }
    if winner.proposal == Proposal::InSync {
        return Decision::Leave;
    }
    match winner.approval {
        Some(selection) => Decision::Save(selection),
        None => Decision::Review,
    }
}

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
        let evidence = EvidenceSet {
            guide: &spoken,
            ..verified(&spoken)
        };
        assert_eq!(decide(&files, evidence), Decision::Review);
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
        assert_eq!(
            decide(&inspect(f.edition).await?.files, evidence),
            Decision::Review
        );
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

fn verified(speech: &[Range<u32>]) -> EvidenceSet<'_> {
    EvidenceSet {
        edition_verified: true,
        target_verified: true,
        searches_complete: true,
        independent_guide: true,
        speech,
        guide: &[],
    }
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

fn speech_edges(frames: &[bool]) -> Vec<Range<u32>> {
    let mut edges = vec![];
    let mut start = 0;
    for (i, pair) in frames.windows(2).enumerate() {
        let t = (i as u32 + 1) * 10;
        match pair {
            [false, true] => start = t,
            [true, false] => edges.push(start..t),
            _ => {}
        }
    }
    edges
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Playable,
    Separate,
    Offset,
    Drift,
    Duplicate,
    Cut,
    TwoCuts,
    WrongEpisode,
    WrongLanguage,
    Sparse,
    RepeatedIntro,
    Competing,
    Incomplete,
}

impl Case {
    fn transform(self, index: usize, ms: u32) -> u32 {
        match self {
            Self::Playable | Self::Separate => ms,
            Self::Drift => (ms * 25 + 12) / 24 + 790,
            Self::Cut if index >= 31 => ms + 4100,
            Self::TwoCuts if (16..32).contains(&index) => ms + 2300,
            _ => ms + 1500,
        }
    }
}

async fn evaluate(
    f: &Fixture,
    case: Case,
    truth: &[Range<u32>],
    frames: &[bool],
) -> Result<(Decision, Vec<u32>), Error> {
    use Case::*;
    let signals = speech_edges(frames);
    let guide: Vec<_> = truth
        .iter()
        .map(|line| line.start + 17..line.end + 17)
        .collect();
    let mut facts = verified(&signals);
    facts.guide = if matches!(case, Separate | Playable) {
        truth
    } else {
        &guide
    };
    facts.edition_verified = case != WrongEpisode;
    facts.target_verified = case != WrongLanguage;
    facts.searches_complete = case != Incomplete;
    let mut source = String::new();
    for (index, line) in truth.iter().enumerate() {
        if case == Sparse && index >= 4 {
            break;
        }
        let shift = |t| time(case.transform(index, t));
        let line = if case == RepeatedIntro {
            let t = 4200 * index as u32;
            t..t + 1200
        } else {
            line.clone()
        };
        source.push_str(&format!(
            "{}\n{} --> {}\n<i>Line {index}</i>\n对话\n\n",
            index + 1,
            shift(line.start),
            shift(line.end)
        ));
    }
    let origin = if case == Playable {
        f.video.with_extension("srt")
    } else {
        f.source.clone()
    };
    fs::write(&origin, &source)?;
    let cues = reelign_core::parse_srt(&source).map_err(io::Error::other)?;
    let times: Vec<_> = cues.iter().map(|cue| cue.timing.clone()).collect();
    let timing = heard(frames).assess(&times).map(Evidence::Speech);
    let mut batch = Comparison::empty(f.video.clone());
    batch.candidates.push(Candidate {
        path: origin.clone(),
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
    let mut previews = report.evidence.map_err(Error::Scan)?.previews;
    if matches!(case, Duplicate | Competing) {
        let mut other = previews[0].clone();
        other.source = "Second release".into();
        if case == Competing {
            for line in &mut other.cues {
                line.proposed = line.proposed.as_ref().map(|r| r.start + 600..r.end + 600);
            }
        }
        previews.push(other);
    }
    let checked = f.check(&previews).await?;
    let decision = decide(&checked, facts);
    for evidence in [
        EvidenceSet {
            guide: &[],
            ..facts
        },
        EvidenceSet {
            independent_guide: false,
            ..facts
        },
    ] {
        assert_eq!(decide(&checked, evidence), Decision::Review);
    }
    let mut errors = vec![];
    if let Decision::Save(approval) = decision {
        let saved = execute(save(approval)).await?;
        let output = &saved.items[0].editions[0].publications[0];
        assert_eq!(output.state, SaveState::Saved);
        let bytes = fs::read_to_string(&f.output)?;
        let actual = reelign_core::parse_srt(&bytes).map_err(io::Error::other)?;
        assert_eq!(actual.len(), truth.len());
        for (index, (cue, line)) in actual.iter().zip(truth).enumerate() {
            assert_eq!(cue.text, format!("<i>Line {index}</i>\n对话"));
            errors.extend([
                cue.timing.start.abs_diff(line.start),
                cue.timing.end.abs_diff(line.end),
            ]);
        }
        execute(Command::Undo(vec![output.id])).await?;
    }
    assert_eq!(fs::read_to_string(&origin)?, source);
    assert!(!f.output.exists());
    if case == Playable {
        fs::remove_file(origin)?;
    }
    Ok((decision, errors))
}

#[tokio::test]
async fn replay_original_speech_masks() -> Result<(), Error> {
    evaluate_titles([73219, 493141, 750311, 555912, 887920, 1010507]).await
}

#[tokio::test]
async fn held_out_speech_masks() -> Result<(), Error> {
    evaluate_titles([
        3485295890, 4013365980, 3980068040, 2729748266, 2957314427, 206064273,
    ])
    .await
}

async fn evaluate_titles(seeds: [u64; 6]) -> Result<(), Error> {
    use Case::*;
    let mut errors = vec![];
    let mut automatic = 0;
    let mut reviews = 0;
    let mut incorrect = 0;
    for seed in seeds {
        let data = tempfile::tempdir()?;
        let app = boot(data.path().into()).await?;
        let (truth, frames) = title(seed);
        app.scope(async || {
            let f = Fixture::new().await?;
            for case in [
                Playable,
                Separate,
                Offset,
                Drift,
                Duplicate,
                Cut,
                TwoCuts,
                WrongEpisode,
                WrongLanguage,
                Sparse,
                RepeatedIntro,
                Competing,
                Incomplete,
            ] {
                let (decision, boundaries) = evaluate(&f, case, &truth, &frames).await?;
                let eligible = matches!(case, Separate | Offset | Drift | Duplicate);
                match decision {
                    Decision::Save(_) => {
                        automatic += 1;
                        incorrect +=
                            usize::from(!eligible || boundaries.iter().any(|error| *error > 100));
                        errors.extend(boundaries);
                    }
                    Decision::Review => reviews += 1,
                    Decision::Leave => assert_eq!(case, Playable),
                }
                assert_eq!(
                    matches!(decision, Decision::Save(_)),
                    eligible,
                    "{seed} {case:?} {decision:?}"
                );
                assert_eq!(decision == Decision::Leave, case == Playable);
            }
            Ok::<_, Error>(())
        })
        .await?;
    }
    errors.sort_unstable();
    let n = errors.len();
    eprintln!(
        "First seed {}. {n} saved boundaries, median {} ms, p95 {} ms, worst {} ms. Automatic {automatic}/24, incorrect {incorrect}, review {reviews}/78.",
        seeds[0],
        errors[n / 2],
        errors[(95 * n).div_ceil(100) - 1],
        errors[n - 1]
    );
    assert_eq!((automatic, incorrect, reviews, n), (24, 0, 48, 2592));
    Ok(())
}

#[tokio::test]
async fn a_short_edit_or_cut_across_silence_needs_review_even_with_a_close_speech_fit()
-> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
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
            let speech = speech_edges(&mask);
            let guide: Vec<_> = edited.iter().map(|r| r.start + 17..r.end + 17).collect();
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
                .map_err(|_| Error::Invalid("Expected a close speech fit"))?;
            let proposal = match fit.alignment {
                Alignment::Offset(_) => Proposal::Offset,
                Alignment::Drift { .. } => Proposal::Drift,
                _ => return Err(Error::Invalid("Expected offset or drift")),
            };
            let mut preview = f.preview(proposal);
            preview.cues = source
                .into_iter()
                .map(|original| {
                    let proposed = fit
                        .alignment
                        .map_ms(original.start)
                        .zip(fit.alignment.map_ms(original.end))
                        .map(|(a, b)| a..b);
                    Line {
                        original,
                        proposed,
                        text: "Line".into(),
                    }
                })
                .collect();
            let mut errors = Vec::new();
            for (line, reference) in preview.cues.iter().zip(&edited) {
                let p = line
                    .proposed
                    .as_ref()
                    .ok_or(Error::Invalid("Missing proposed timing"))?;
                errors.extend([
                    p.start.abs_diff(reference.start),
                    p.end.abs_diff(reference.end),
                ]);
            }
            errors.sort_unstable();
            if extra == 120 {
                assert!(errors[errors.len() * 95 / 100] <= 10);
                assert!(errors.last().is_some_and(|e| *e > 100));
            } else {
                assert!(errors.iter().all(|e| *e <= 100));
            }
            let checked = f.check(&[preview]).await?;
            assert!(checked[0].approval.is_some());
            assert_eq!(
                decide(
                    &checked,
                    EvidenceSet {
                        guide: &guide,
                        ..verified(&speech)
                    }
                ),
                Decision::Review
            );
            assert!(!f.output.exists());
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn conflicting_or_shared_timing_cannot_verify_a_playable_track_or_download()
-> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let (guide, _) = title(903317);
        let mut shared = guide.clone();
        shared[27].end += 120;
        for proposal in [Proposal::InSync, Proposal::Unchanged] {
            let mut preview = f.preview(proposal);
            preview.cues = shared
                .iter()
                .map(|r| Line {
                    original: r.clone(),
                    proposed: Some(r.clone()),
                    text: "Line".into(),
                })
                .collect();
            let files = f.check(&[preview]).await?;
            for evidence in [
                EvidenceSet {
                    guide: &guide,
                    ..verified(&shared)
                },
                EvidenceSet {
                    guide: &shared,
                    independent_guide: false,
                    ..verified(&shared)
                },
            ] {
                assert_eq!(decide(&files, evidence), Decision::Review);
            }
        }
        Ok(())
    })
    .await
}
