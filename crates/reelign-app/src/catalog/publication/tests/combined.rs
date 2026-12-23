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
        assert!(copy.can_replace(&f.video, Target::English));
        assert!(!copy.can_replace(&f.video, Target::French));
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
                    .verify(f.root.path(), &f.video, f.source.as_os_str().as_bytes())
                    .is_err()
            );
        }
        assert!(!f.output.exists());
        Ok(())
    })
    .await
}

#[test]
fn only_local_srt_provenance_can_produce_a_library_copy() -> Result<(), Box<dyn std::error::Error>>
{
    let reference = Path::new("/fixture/Show.S01E02.mp4");
    let mut batch = Comparison::empty(reference.to_owned());
    for (origin, styled, mismatch) in [
        (Origin::Download, false, false),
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
                review: None,
            }),
        });
    }
    let checked = worker::summarize(batch, "Audio".into(), &[Target::English], vec![], None)?
        .evidence
        .ok_or("no evidence")?;
    let files = checked.previews;
    assert_eq!(files.len(), 5);
    for p in &files[..4] {
        assert_eq!(p.proposal, Proposal::Inspect);
    }
    assert!(files[..2].iter().all(|p| p.origin.is_empty()));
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
        p.origin = reference
            .with_extension(suffix)
            .into_os_string()
            .into_encoded_bytes();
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
                review: Some(review),
            }),
        });
    }
    let checked = worker::summarize(batch, "Audio".into(), &[Target::English], vec![], None)?
        .evidence
        .ok_or("no evidence")?;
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
                review: None,
            }),
        });
        let lookup = identified
            .then(|| crate::services::Lookup::from_title("Film (2025)", None))
            .flatten();
        let report = worker::summarize(batch, "Audio".into(), &targets, vec![], lookup.as_ref())?;
        Ok(report.evidence.ok_or("no evidence")?.results)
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
                review: None,
            }),
        });
    }
    let checked = worker::summarize(batch, "Audio".into(), &[Target::English], vec![], None)?
        .evidence
        .ok_or("no evidence")?;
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
        let report = worker::summarize(batch, "Audio".into(), &targets, vec![], lookup.as_ref())
            .map_err(Error::Scan)?;
        let checked = report.evidence.ok_or(Error::Invalid("no evidence"))?;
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
