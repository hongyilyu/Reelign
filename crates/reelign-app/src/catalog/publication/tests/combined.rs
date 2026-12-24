//! Catalog availability and source provenance across the combined library workflow.

use super::*;
use crate::{
    Alignment, Assessment, Candidate, Comparison, Evidence, Fit, Origin, ReviewReason,
    catalog::worker,
};
use std::os::unix::fs::PermissionsExt;

#[tokio::test]
async fn cleanup_keeps_interrupted_and_saved_versions_and_requires_a_new_check() -> Result<(), Error>
{
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let first = f.approve(Proposal::Unchanged).await?;
        assert!(
            execute(Command::Publish(vec![crate::Fix {
                approval: first,
                target: Target::English,
                save: Save::Replace(1),
                shift_ms: 0
            }]))
            .await
            .is_err()
        );
        assert!(!f.output.exists());
        let saved = execute(save(first)).await?;
        let id = saved.items[0].editions[0].publications[0].id;
        let pending = Plan::load(reviewed(first), None)
            .await?
            .intent(Save::Export, None)
            .await?;
        let held = f.root.path().join(".offline");
        fs::rename(&f.video, &held)?;
        execute(Command::Rescan(f.folder)).await?;
        let clean = || Command::RemoveUnavailable(vec![f.edition]);
        let after = execute(clean()).await?;
        let offline = &after.items[0].editions[0];
        assert!(offline.unavailable && offline.has_preview);
        assert_eq!(offline.publications.len(), 2);
        assert!(inspect(f.edition).await?.files[0].approval.is_none());
        assert!(execute(save(first)).await.is_err());
        execute(Command::Recover(pending.id)).await?;
        assert_eq!(execute(clean()).await?.items[0].editions[0].id, f.edition);
        fs::rename(&held, &f.video)?;
        let active = execute(Command::Rescan(f.folder)).await?;
        assert!(!active.items[0].editions[0].unavailable);
        assert!(inspect(f.edition).await?.files[0].approval.is_none());
        assert!(execute(save(first)).await.is_err());
        execute(Command::Undo(vec![id])).await?;
        assert!(!f.output.exists());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn reconnect_after_failed_undo_recovers_replacement_and_backup() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let saved = execute(save(f.approve(Proposal::Unchanged).await?)).await?;
        let id = saved.items[0].editions[0].publications[0].id;
        let offline = data.path().join("offline");
        fs::rename(f.root.path(), &offline)?;
        assert!(execute(Command::Undo(vec![id])).await.is_err());
        assert_eq!(Record::get(id).await?.state, "unverified");
        fs::rename(&offline, f.root.path())?;
        execute(Command::Rescan(f.folder)).await?;
        let next = f.approve(Proposal::Offset).await?;
        let current = execute(Command::List).await?;
        let copy = &current.items[0].editions[0].publications[0];
        assert_eq!(copy.state, SaveState::Unverified);
        assert!(copy.replaces(&f.output, Target::English));
        assert!(!copy.replaces(&f.output, Target::French));
        assert_eq!(fs::read_to_string(&f.output)?, ORIGINAL);
        let updated = execute(Command::Publish(vec![crate::Fix {
            approval: next,
            target: Target::English,
            save: Save::Replace(id),
            shift_ms: 0,
        }]))
        .await?;
        assert_eq!(fs::read_to_string(&f.output)?, RETIMED);
        execute(Command::Undo(vec![
            updated.items[0].editions[0].publications[0].id,
        ]))
        .await?;
        assert_eq!(fs::read_to_string(&f.output)?, ORIGINAL);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn target_and_identity_must_still_match() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let id = f.edition;
        let before = f.approve(Proposal::Offset).await?;
        execute(Command::Targets(vec![Target::English, Target::French])).await?;
        assert!(execute(save(before)).await.is_err());
        let approval = f.approve(Proposal::Offset).await?;
        assert!(
            execute(Command::Publish(vec![crate::Fix {
                approval,
                target: Target::French,
                save: Save::Export,
                shift_ms: 0
            }]))
            .await
            .is_err()
        );
        db::query!("UPDATE editions SET episode=2,season=NULL WHERE id={id}")
            .update()
            .await?;
        assert!(inspect(id).await?.files[0].approval.is_none());
        assert!(execute(save(approval)).await.is_err());
        db::query!("UPDATE editions SET episode=NULL,ambiguous=1 WHERE id={id}")
            .update()
            .await?;
        assert!(execute(save(approval)).await.is_err());
        assert!(
            execute(Command::List).await?.items[0].editions[0]
                .publications
                .is_empty()
        );
        assert!(!f.output.exists());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn unreadable_inputs_and_mismatched_original_cues_never_render() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let mut preview = f.preview(Proposal::Offset);
        preview.cues[0].text = "stale".into();
        let approval = f.check(&[preview]).await?[0]
            .approval
            .ok_or(Error::Invalid("fixture"))?;
        assert!(execute(save(approval)).await.is_err());
        fs::set_permissions(&f.source, fs::Permissions::from_mode(0o000))?;
        let unreadable = files::subtitle(&f.source).is_err();
        let first = Revision::capture(f.root.path(), &f.video, &inputs::current(&f.video)?)?;
        fs::set_permissions(&f.source, fs::Permissions::from_mode(0o600))?;
        if unreadable {
            assert!(
                first
                    .verify(f.root.path(), &f.video, Some(&f.source))
                    .is_err()
            );
        }
        assert!(!f.output.exists());
        Ok(())
    })
    .await
}

#[test]
fn display_names_without_a_verified_download_cannot_produce_a_library_copy()
-> Result<(), Box<dyn std::error::Error>> {
    let reference = Path::new("/fixture/Show.S01E02.mp4");
    let mut batch = Comparison::empty(reference.to_owned());
    for (origin, styled, mismatch) in [
        (Origin::Download(0), false, false),
        (Origin::Embedded(3), false, false),
        (Origin::File, true, false),
        (Origin::File, false, true),
        (Origin::File, false, false),
    ] {
        batch.candidates.push(Candidate {
            path: reference.with_extension("en.srt"),
            origin,
            sources: vec!["Plex selection".into(), "Provider".into()],
            result: Ok(Assessment {
                timing: if mismatch {
                    Err(ReviewReason::EpisodeMismatch)
                } else {
                    Ok(Evidence::Subtitles(Fit {
                        alignment: Alignment::Offset(-1000),
                        intervals: 32,
                        worst_error_ms: 0,
                    }))
                },
                cues: reelign_core::parse_srt(ORIGINAL)?,
                script: styled.then(|| "Dialogue: {\\p1}m 0 0 l 1 1".into()),
                needs_utf8: false,
                review: None,
            }),
        });
    }
    let checked = worker::summarize(
        batch,
        "Audio".into(),
        &[Target::English],
        vec![],
        None,
        &Default::default(),
    )?
    .evidence?;
    let files = checked.previews;
    assert_eq!(files.len(), 5);
    for p in &files[..4] {
        assert_eq!(p.proposal, Proposal::Inspect);
    }
    assert!(
        files[..2]
            .iter()
            .all(|p| matches!(p.origin, Provenance::Unknown))
    );
    assert_eq!(files[4].proposal, Proposal::Offset);
    assert!(files[4].source.contains("Plex selection") && files[4].source.contains("Provider"));
    let mut p = files[4].clone();
    for suffix in [
        "tr-DE.srt",
        "2049.en.srt",
        "en-ja.srt",
        "forced.en.srt",
        "de.ass",
        "en.ssa",
    ] {
        p.origin = reference.with_extension(suffix).into();
        assert!(
            Target::ALL
                .iter()
                .all(|t| !p.supports_target(reference, *t)),
            "{suffix}"
        );
    }
    Ok(())
}

#[test]
fn actual_episode_conflicts_and_disagreeing_image_guides_are_inspection_only()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::review::{Guide, Review};
    let media = tempfile::tempdir()?;
    let episode = media.path().join("Show.S01E02.mkv");
    let reference = episode.with_extension("srt");
    let wrong = media.path().join("Show.S01E03.en.srt");
    let mut text = String::new();
    for i in 0..144 {
        let start = 5000 + 3800 * i + (313 * i * i + 371 * i) % 1800;
        let end = start + 1400 + (i * 419) % 350;
        text.push_str(&format!(
            "{}\n{} --> {}\nLine {i}\n\n",
            i + 1,
            time(start),
            time(end)
        ));
    }
    fs::write(&reference, &text)?;
    fs::copy(&reference, &wrong)?;
    fs::write(&episode, [])?;
    assert!(!inputs::current(&episode)?.candidates.contains(&wrong));
    let mut batch = crate::comparison::compare(reference, vec![wrong])?;
    assert!(matches!(
        batch.candidates[0].result.as_ref().map(|a| a.alignment()),
        Ok(Alignment::Review(ReviewReason::EpisodeMismatch))
    ));
    let cues = reelign_core::parse_srt(&text)?;
    for shifts in [[1200, 950, 1450], [1450, 950, 1200]] {
        let guides = shifts.map(|shift| Guide {
            label: "Image".into(),
            starts: cues.iter().map(|c| c.timing.start + shift).collect(),
            ends: None,
        });
        let review = Review::new(&cues, &guides, None);
        assert!(review.source.is_none());
        batch.candidates.push(Candidate {
            path: episode.with_extension("en.srt"),
            origin: Origin::File,
            sources: vec![],
            result: Ok(Assessment {
                timing: Err(ReviewReason::SpeechMismatch),
                cues: cues.clone(),
                script: None,
                needs_utf8: false,
                review: Some(review),
            }),
        });
    }
    let checked = worker::summarize(
        batch,
        "Audio".into(),
        &[Target::English],
        vec![],
        None,
        &Default::default(),
    )?
    .evidence?;
    assert_eq!(checked.previews.len(), 3);
    assert!(
        checked
            .previews
            .iter()
            .all(|p| p.proposal == Proposal::Inspect)
    );
    Ok(())
}

#[test]
fn a_check_records_language_identity_and_a_taken_name() -> Result<(), Box<dyn std::error::Error>> {
    use crate::{Change, Doubt, Outcome, Verdict};
    let video = Path::new("/fixture/Film (2025).mkv");
    let targets = [Target::English, Target::French];
    let check = |suffix: &str, identified: bool| -> Result<Vec<Outcome>, String> {
        let mut batch = Comparison::empty(video.into());
        batch.candidates.push(Candidate {
            path: video.with_extension(suffix),
            origin: Origin::File,
            sources: vec![],
            result: Ok(Assessment {
                timing: Ok(Evidence::Subtitles(Fit {
                    alignment: Alignment::Offset(-1000),
                    intervals: 32,
                    worst_error_ms: 0,
                })),
                cues: reelign_core::parse_srt(
                    "1\n00:00:02,000 --> 00:00:03,000\nClose the door.\n",
                )
                .map_err(|e| e.to_string())?,
                script: None,
                needs_utf8: false,
                review: None,
            }),
        });
        let lookup = identified
            .then(|| crate::services::Lookup::from_title("Film (2025)", None))
            .flatten();
        let report = worker::summarize(
            batch,
            "Audio".into(),
            &targets,
            vec![],
            lookup.as_ref(),
            &Default::default(),
        )?;
        Ok(report.evidence?.results)
    };
    let fix = Verdict::Fix(Change::Shift(-1000));
    let unlabeled = check("srt", true)?;
    let verdicts: Vec<_> = unlabeled.iter().map(|r| r.verdict).collect();
    assert_eq!(verdicts, [fix, Verdict::Missing]);
    assert!(!unlabeled[0].name_taken);
    let named = &check("en.srt", true)?[0];
    assert_eq!((named.verdict, named.name_taken), (fix, true));
    assert_eq!(
        check("en.srt", false)?[0].verdict,
        Verdict::Review(Doubt::Identity)
    );
    Ok(())
}

#[test]
fn incomplete_maps_are_inspection_only() -> Result<(), Box<dyn std::error::Error>> {
    let video = Path::new("/fixture/Film.mp4");
    let mut batch = Comparison::empty(video.into());
    for alignment in [
        Alignment::Offset(-2500),
        Alignment::Drift {
            scale_ppm: 1_010_000,
            offset_ms: -2500,
        },
    ] {
        batch.candidates.push(Candidate {
            path: video.with_extension("en.srt"),
            origin: Origin::File,
            sources: vec![],
            result: Ok(Assessment {
                timing: Ok(Evidence::Subtitles(Fit {
                    alignment,
                    intervals: 32,
                    worst_error_ms: 0,
                })),
                cues: reelign_core::parse_srt(ORIGINAL)?,
                script: None,
                needs_utf8: false,
                review: None,
            }),
        });
    }
    let checked = worker::summarize(
        batch,
        "Audio".into(),
        &[Target::English],
        vec![],
        None,
        &Default::default(),
    )?
    .evidence?;
    assert_eq!(checked.previews.len(), 2);
    for file in checked.previews {
        assert!(file.cues[0].proposed.is_none());
        assert_eq!(file.proposal, Proposal::Inspect);
    }
    Ok(())
}

#[tokio::test]
async fn a_checked_fix_saves_the_file_it_was_measured_on() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let video = f.video.clone();
        let cues = reelign_core::parse_srt(ORIGINAL).map_err(|_| Error::Invalid("bad fixture"))?;
        let candidate = |suffix: &str, alignment| Candidate {
            path: if suffix == "en.srt" {
                f.source.clone()
            } else {
                video.with_extension(suffix)
            },
            origin: Origin::File,
            sources: vec![],
            result: Ok(Assessment {
                timing: Ok(Evidence::Subtitles(Fit {
                    alignment,
                    intervals: 32,
                    worst_error_ms: 0,
                })),
                cues: cues.clone(),
                script: None,
                needs_utf8: false,
                review: None,
            }),
        };
        // Files in sync come first, so the English fix is not the first preview.
        let mut batch = Comparison::empty(video.clone());
        batch.candidates = vec![
            candidate("fr.srt", Alignment::Unchanged),
            candidate("en.srt", Alignment::Offset(-1000)),
        ];
        let targets = [Target::English, Target::French, Target::Spanish];
        let lookup = crate::services::Lookup::from_title("Film (2025)", None);
        let report = worker::summarize(
            batch,
            "Audio".into(),
            &targets,
            vec![],
            lookup.as_ref(),
            &Default::default(),
        )
        .map_err(Error::Scan)?;
        let checked = report.evidence.map_err(Error::Scan)?;
        f.check(&checked.previews).await?;
        let (id, results) = (f.edition, serde_json::to_string(&checked.results)?);
        db::query!("UPDATE editions SET results = {results} WHERE id = {id}")
            .update()
            .await?;
        let catalog = execute(Command::List).await?;
        let edition = &catalog.items[0].editions[0];
        let problems: Vec<_> = edition.problems().collect();
        use crate::{Change, Problem, Verdict};
        assert_eq!(
            problems,
            [
                Problem::Result(Target::English, Verdict::Fix(Change::Shift(-1000))),
                Problem::Result(Target::Spanish, Verdict::Missing),
            ]
        );
        let outcome = edition
            .outcome(Target::English)
            .ok_or(Error::Invalid("no outcome"))?;
        let approval = edition
            .approval(outcome.files[0])
            .ok_or(Error::Invalid("not current"))?;
        execute(save(approval)).await?;
        assert_eq!(fs::read_to_string(&f.output)?, RETIMED);
        Ok(())
    })
    .await
}

#[test]
fn unchanged_timing_only_needs_a_copy_for_external_text() -> Result<(), Box<dyn std::error::Error>>
{
    use crate::services::{Outcome, Source, Track};
    let video = Path::new("/fixture/Film (2025).mp4");
    let mut batch = Comparison::empty(video.to_owned());
    batch.report.record(
        Source::OpenSubtitles,
        "en",
        Ok(Outcome::Track(Track {
            id: "70".into(),
            language: "en".into(),
            extension: "srt".into(),
            bilingual: false,
            language_conflict: false,
            text: ORIGINAL.into(),
        })),
    );
    for origin in [Origin::Download(0), Origin::File, Origin::Embedded(2)] {
        batch.candidates.push(Candidate {
            path: video.with_extension("en.srt"),
            origin,
            sources: vec![],
            result: Ok(Assessment {
                timing: Ok(Evidence::Subtitles(Fit {
                    alignment: Alignment::Unchanged,
                    intervals: 32,
                    worst_error_ms: 0,
                })),
                cues: reelign_core::parse_srt(ORIGINAL)?,
                script: None,
                needs_utf8: false,
                review: None,
            }),
        });
    }
    let result = worker::summarize(
        batch,
        "Audio".into(),
        &[Target::English],
        vec![],
        None,
        &Default::default(),
    )?
    .evidence?;
    assert_eq!(result.results[0].verdict, crate::Verdict::InSync);
    let files = result.previews;
    assert_eq!(files[0].proposal, Proposal::Unchanged);
    assert_eq!(render(&files[0])?, ORIGINAL.as_bytes());
    assert!(
        files[1..]
            .iter()
            .all(|f| f.proposal == Proposal::InSync && !f.proposal.can_save())
    );
    Ok(())
}

#[test]
fn disputed_boundary_is_a_review_only_above_the_limit_or_when_unpaired()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::{Change, Doubt, Verdict};
    let video = Path::new("/fixture/Film (2025).mp4");
    let lookup = crate::services::Lookup::from_title("Film (2025)", None);
    for (error, unmatched) in [(100, None), (101, None), (0, Some(1))] {
        let mut batch = Comparison::empty(video.to_owned());
        batch.candidates.push(Candidate {
            path: video.with_extension("en.srt"),
            origin: Origin::File,
            sources: vec![],
            result: Ok(Assessment {
                timing: Ok(Evidence::Speech(reelign_core::SpeechFit {
                    alignment: Alignment::Offset(-1000),
                    sections: 5,
                    max_lag_ms: 0,
                    worst_boundary: Some((1, error)),
                    unmatched,
                })),
                cues: reelign_core::parse_srt(ORIGINAL)?,
                script: None,
                needs_utf8: false,
                review: None,
            }),
        });
        let mut embedded = batch.candidates[0].clone();
        embedded.origin = Origin::Embedded(1);
        batch.candidates.insert(0, embedded);
        let checked = worker::summarize(
            batch,
            "Audio".into(),
            &[Target::English],
            vec![],
            lookup.as_ref(),
            &Default::default(),
        )?
        .evidence?;
        let verdict = checked.results[0].verdict;
        assert_eq!(checked.results[0].files[0], 1);
        let proposal = checked.previews[1].proposal;
        if error == 100 {
            assert_eq!(proposal, Proposal::Offset);
            assert_eq!(verdict, Verdict::Fix(Change::Shift(-1000)));
        } else {
            assert_eq!(proposal, Proposal::Conflict(1));
            assert_eq!(verdict, Verdict::Review(Doubt::Timing));
        }
    }
    Ok(())
}

#[test]
fn an_identical_shifted_stream_or_conflicting_hit_cannot_absorb_a_download()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::services::{Lookup, Outcome, Report, Source, Track};
    use crate::{Change, Verdict};
    let video = Path::new("/fixture/Film (2025).mkv");
    let mut batch = Comparison::empty(video.to_owned());
    let assessment = Assessment {
        timing: Ok(Evidence::Subtitles(Fit {
            alignment: Alignment::Offset(-1000),
            intervals: 32,
            worst_error_ms: 0,
        })),
        cues: reelign_core::parse_srt(ORIGINAL)?,
        script: None,
        needs_utf8: false,
        review: None,
    };
    batch.candidates.push(Candidate {
        path: video.with_extension("en.srt"),
        origin: Origin::Embedded(1),
        sources: vec![],
        result: Ok(assessment.clone()),
    });
    batch.candidates.push(Candidate {
        path: video.with_extension("ru.en.srt"),
        origin: Origin::File,
        sources: vec![],
        result: Ok(assessment.clone()),
    });
    let mut report = Report::default();
    for (i, provider) in [Source::SubDl, Source::OpenSubtitles]
        .into_iter()
        .enumerate()
    {
        let track = Track {
            id: i.to_string(),
            language: "en".into(),
            bilingual: false,
            language_conflict: i == 0,
            extension: "srt".into(),
            text: ORIGINAL.into(),
        };
        batch.candidates.push(Candidate {
            path: video.with_extension("en.srt"),
            origin: Origin::Download(i),
            sources: vec![track.label(provider)],
            result: Ok(assessment.clone()),
        });
        report.record(provider, "en", Ok(Outcome::Track(track)));
    }
    batch.attach(report);
    assert_eq!(batch.report.attempts[0].source, Source::SubDl);
    assert_eq!(batch.candidates.len(), 4);
    let lookup = Lookup::from_title("Film (2025)", None);
    let checked = worker::summarize(
        batch,
        "Audio".into(),
        &[Target::English],
        vec![],
        lookup.as_ref(),
        &Default::default(),
    )?
    .evidence?;
    let answer = &checked.results[0];
    assert_eq!(answer.verdict, Verdict::Fix(Change::Shift(-1000)));
    assert!(answer.downloaded);
    assert_eq!(answer.files.len(), 1);
    let preview = &checked.previews[answer.files[0]];
    assert!(preview.source.contains("OpenSubtitles"));
    assert_eq!(render(preview)?, RETIMED.as_bytes());
    Ok(())
}

#[test]
fn equivalent_download_keeps_the_playable_or_writable_local_file()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::services::{Lookup, Outcome, Report, Source, Track};
    use crate::{Change, Verdict};
    let video = Path::new("/fixture/Film.mkv");
    let lookup = Lookup::from_title("Film", None);
    for (origin, suffix, language, target, line) in [
        (
            Origin::File,
            "srt",
            "en",
            Target::English,
            "Close the door.",
        ),
        (
            Origin::Embedded(2),
            "und.track-2.srt",
            "en",
            Target::English,
            "Close the door.",
        ),
        (
            Origin::File,
            "en.srt",
            "en",
            Target::English,
            "Close the door.",
        ),
        (
            Origin::File,
            "zh.srt",
            "zh-cn",
            Target::Simplified,
            "把门关上，我们明天再说吧。",
        ),
        (
            Origin::File,
            "zh.srt",
            "zh-tw",
            Target::Traditional,
            "把門關上，我們明天再說吧。",
        ),
    ] {
        let embedded = matches!(origin, Origin::Embedded(_));
        for alignment in [Alignment::Unchanged, Alignment::Offset(-1000)] {
            if embedded && alignment != Alignment::Unchanged {
                continue;
            }
            let mut batch = Comparison::empty(video.into());
            let mut report = Report::default();
            let track = Track {
                id: "71".into(),
                language: language.into(),
                bilingual: false,
                language_conflict: false,
                extension: "srt".into(),
                text: format!("1\n00:00:02,000 --> 00:00:03,000\n{line}\n"),
            };
            let provider = Source::OpenSubtitles;
            for origin in [origin, Origin::Download(0)] {
                batch.candidates.push(Candidate {
                    path: video.with_extension(suffix),
                    origin,
                    sources: vec![track.label(provider)],
                    result: Ok(Assessment {
                        timing: Ok(Evidence::Subtitles(Fit {
                            alignment,
                            intervals: 32,
                            worst_error_ms: 0,
                        })),
                        cues: reelign_core::parse_srt(&track.text)?,
                        script: None,
                        needs_utf8: false,
                        review: None,
                    }),
                });
            }
            report.record(provider, language, Ok(Outcome::Track(track)));
            batch.attach(report);
            let single = worker::summarize(
                batch.clone(),
                "Audio".into(),
                &[target],
                vec![],
                lookup.as_ref(),
                &Default::default(),
            )?
            .evidence?;
            let checked = worker::summarize(
                batch,
                "Audio".into(),
                &[Target::French, target],
                vec![],
                lookup.as_ref(),
                &Default::default(),
            )?
            .evidence?;
            assert_eq!(checked.results[0].verdict, Verdict::Missing);
            let answer = &checked.results[1];
            let expected = if alignment == Alignment::Unchanged {
                Verdict::InSync
            } else {
                Verdict::Fix(Change::Shift(-1000))
            };
            assert_eq!(single.results[0].verdict, expected, "{suffix} {language}");
            assert_eq!(answer.verdict, expected, "{suffix} {language}");
            assert_eq!(answer.files, [0]);
            assert!(!answer.downloaded);
            assert_eq!(checked.previews.len(), 1);
            let local = &checked.previews[0];
            if embedded {
                assert!(local.origin.path().is_none());
                assert!(!local.supports_target(video, target));
                assert_eq!(local.proposal, Proposal::InSync);
            } else {
                assert_eq!(
                    local.origin.path(),
                    Some(video.with_extension(suffix).as_path())
                );
            }
            assert!(local.source.contains("OpenSubtitles"));
        }
    }
    Ok(())
}

#[test]
fn timed_ass_download_is_inspectable_without_displacing_an_untagged_local()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::services::{Lookup, Outcome, Source, Track};
    use crate::{Change, Doubt, Verdict};
    let video = Path::new("/fixture/Film.mkv");
    let lookup = Lookup::from_title("Film", None);
    let script = "[Events]\nFormat: Start,End,Text\nDialogue: 0:00:02.00,0:00:03.00,Text";
    for local in [false, true] {
        let mut batch = Comparison::empty(video.into());
        let track = Track {
            id: "42".into(),
            language: "en".into(),
            extension: "ass".into(),
            bilingual: false,
            language_conflict: false,
            text: script.into(),
        };
        let assessment = Assessment {
            timing: Ok(Evidence::Subtitles(Fit {
                alignment: Alignment::Offset(-1000),
                intervals: 32,
                worst_error_ms: 0,
            })),
            cues: reelign_core::parse_ass(script)?,
            script: Some(script.into()),
            needs_utf8: false,
            review: None,
        };
        batch.candidates.push(Candidate {
            path: video.with_extension("en.ass"),
            origin: Origin::Download(0),
            sources: vec![track.label(Source::OpenSubtitles)],
            result: Ok(assessment.clone()),
        });
        batch
            .report
            .record(Source::OpenSubtitles, "en", Ok(Outcome::Track(track)));
        if local {
            batch.candidates.push(Candidate {
                path: video.with_extension("srt"),
                origin: Origin::File,
                sources: vec![],
                result: Ok(Assessment {
                    script: None,
                    ..assessment
                }),
            });
        }
        let checked = worker::summarize(
            batch,
            "Audio".into(),
            &[Target::English],
            vec![],
            lookup.as_ref(),
            &Default::default(),
        )?
        .evidence?;
        let answer = &checked.results[0];
        assert_eq!(checked.previews[0].proposal, Proposal::Inspect);
        assert!(!checked.previews[0].supports_target(video, Target::English));
        assert!(!answer.downloaded);
        if local {
            assert_eq!(answer.verdict, Verdict::Fix(Change::Shift(-1000)));
            assert_eq!(answer.files, [1]);
            assert!(answer.detail.ends_with("Film.srt"));
        } else {
            assert_eq!(answer.verdict, Verdict::Review(Doubt::ReadOnly));
            assert_eq!(answer.files, [0]);
            assert!(answer.detail.contains("OpenSubtitles"));
        }
    }
    Ok(())
}
