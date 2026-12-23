use std::fs;

use super::{
    CheckEdition, Target, block_claims, block_launch, db, pending_requests, prepare_worker,
    summarize,
};
use crate::{Command, EditionState, Error, Outcome, Preview, Verdict, boot, catalog::execute};

async fn queue_pair(media: &std::path::Path) -> Result<i64, Error> {
    fs::write(media.join("Harbor.S01E01.mp4"), [])?;
    fs::write(media.join("Harbor.S01E02.mp4"), [])?;
    let added = execute(Command::Add(vec![media.into()])).await?;
    let first = added.items[0].editions[0].id;
    let second = added.items[1].editions[0].id;
    execute(Command::Check {
        editions: vec![first, second],
        recheck: false,
    })
    .await?;
    Ok(first)
}

#[tokio::test]
async fn stale_workers_cannot_block_newer_claims() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let lock = data.path().join("worker.lock");
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let first = queue_pair(media.path()).await?;
        let original = pending_requests().await?;
        db::query!("UPDATE editions SET state = 'checking', worker_pid = 111 WHERE id = {first}")
            .update()
            .await?;
        execute(Command::Cancel).await?;
        execute(Command::Resume).await?;
        CheckEdition {
            id: first,
            generation: original[0].generation,
        }
        .block("stale".into())
        .await?;
        block_launch(&lock, &original, "failed launch").await?;
        block_claims(Some(111), "old worker").await?;
        db::query!("UPDATE editions SET state = 'checking', worker_pid = 222 WHERE id = {first}")
            .update()
            .await?;
        block_claims(Some(111), "old worker").await?;
        let active = execute(Command::List).await?;
        assert_eq!(active.items[0].editions[0].state, EditionState::Checking);
        assert_eq!(active.items[1].editions[0].state, EditionState::Queued);
        Ok::<_, Error>(())
    })
    .await
}

#[tokio::test]
async fn launch_failure_only_recovers_unowned_checks() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let lock = data.path().join("worker.lock");
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let first = queue_pair(media.path()).await?;
        db::query!("UPDATE editions SET state = 'checking', worker_pid = 222 WHERE id = {first}")
            .update()
            .await?;
        let active = fs::File::create(&lock)?;
        active.try_lock().map_err(std::io::Error::from)?;
        block_launch(&lock, &pending_requests().await?, "second launch").await?;
        let current = execute(Command::List).await?;
        assert_eq!(current.items[0].editions[0].state, EditionState::Checking);
        assert_eq!(current.items[1].editions[0].state, EditionState::Queued);
        active.unlock()?;
        block_launch(
            &lock,
            &pending_requests().await?,
            "interrupted with no owner",
        )
        .await?;
        assert!(
            execute(Command::List)
                .await?
                .items
                .iter()
                .all(|item| item.editions[0].state == EditionState::Blocked)
        );
        Ok::<_, Error>(())
    })
    .await
}

#[tokio::test]
async fn rebuilding_the_queue_is_idempotent_and_crashes_are_scoped() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let lock = data.path().join("worker.lock");
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let first = queue_pair(media.path()).await?;
        prepare_worker().await?;
        prepare_worker().await?;
        assert_eq!(
            db::query!("SELECT COUNT(*) FROM jobs")
                .scalar::<i64>()
                .await?,
            Some(2)
        );
        let recovered = execute(Command::List).await?;
        assert!(
            recovered
                .items
                .iter()
                .all(|item| item.editions[0].state == EditionState::Queued)
        );
        db::query!("UPDATE editions SET state = 'checking', worker_pid = 333 WHERE id = {first}")
            .update()
            .await?;
        block_claims(Some(333), "interrupted").await?;
        let failed = execute(Command::List).await?;
        assert_eq!(failed.items[0].editions[0].state, EditionState::Blocked);
        assert_eq!(failed.items[1].editions[0].state, EditionState::Queued);
        let current = pending_requests().await?;
        block_launch(&lock, &current, "could not start").await?;
        let failed = execute(Command::List).await?;
        assert_eq!(
            failed.items[0].editions[0].error.as_deref(),
            Some("interrupted")
        );
        assert_eq!(
            failed.items[1].editions[0].error.as_deref(),
            Some("could not start")
        );
        Ok::<_, Error>(())
    })
    .await
}

#[tokio::test]
async fn boot_invalidates_outdated_evidence_and_keeps_pending_requests() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    fs::write(media.path().join("Harbor.S01E01.mp4"), [])?;
    fs::write(media.path().join("Harbor.S01E02.mp4"), [])?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let list = execute(Command::Add(vec![media.path().into()])).await?;
        let first = list.items[0].editions[0].id;
        db::query!("UPDATE editions SET state = CASE WHEN id = {first} THEN 'done' ELSE 'checking' END, audio = 'old', previews = X'5B5D'")
            .update().await?;
        db::query!("UPDATE preferences SET check_version = 0").update().await?;
        Ok::<_, Error>(())
    }).await?;
    drop(app);
    let reboot = boot(data.path().into()).await?;
    let list = reboot.scope(async || execute(Command::List).await).await?;
    assert_eq!(list.items[0].editions[0].state, EditionState::Idle);
    assert_eq!(list.items[1].editions[0].state, EditionState::Queued);
    assert!(
        list.items
            .iter()
            .flat_map(|i| &i.editions)
            .all(|e| !e.has_preview && e.audio.is_none())
    );
    Ok(())
}

#[test]
fn partial_results_keep_valid_cues_without_inferring_missing()
-> Result<(), Box<dyn std::error::Error>> {
    let media = tempfile::tempdir()?;
    let reference = media.path().join("Film.srt");
    let good = media.path().join("Film.en.srt");
    let bad = media.path().join("Film.fr.srt");
    fs::write(&reference, "1\n00:00:00,000 --> 00:00:01,000\nHello\n")?;
    fs::copy(&reference, &good)?;
    fs::write(&bad, "broken")?;
    let mut batch = crate::comparison::compare(reference.clone(), vec![good.clone(), bad.clone()])?;
    use crate::services::{Outcome as Remote, Report, Source};
    batch
        .report
        .record(Source::PlexSearch, "en", Ok(Remote::Listings(1)));
    let report = summarize(
        batch,
        "audio".into(),
        &[Target::English, Target::French],
        vec![],
    )?;
    assert!(report.error.is_some());
    let saved: Report = serde_json::from_slice(&report.source_retry.ok_or("missing retry")?)?;
    assert!(matches!(saved.attempts[0].result, Ok(Remote::Listings(1))));
    let evidence = report.evidence.ok_or("missing evidence")?;
    let results = serde_json::from_str::<Vec<Outcome>>(&evidence.results)?;
    assert_eq!(results.len(), 1);
    assert_eq!(
        (results[0].target, results[0].verdict),
        (Target::English, Verdict::Review)
    );
    let previews = evidence.previews;
    assert_eq!(previews.len(), 2);
    assert_eq!(previews.iter().flat_map(|p| &p.cues).count(), 1);
    Ok(())
}

#[tokio::test]
async fn recheck_accepts_sidecar_changes_but_protects_the_scanned_video() -> Result<(), Error> {
    use super::{Source, inputs, read_inputs};
    let media = tempfile::tempdir()?;
    let video = media.path().join("Film.mp4");
    fs::write(&video, b"original")?;
    let mut source = Source {
        root: media.path().to_owned(),
        lookup: None,
        retry: None,
        previous: false,
        stamp: inputs::current(&video)?.stamp,
        video,
    };
    assert!(read_inputs(&source).await.is_ok());
    fs::write(media.path().join("Film.en.srt"), b"new subtitle")?;
    assert_eq!(
        read_inputs(&source).await.map(|(i, _)| i.candidates.len()),
        Ok(1)
    );
    source.stamp = inputs::current(&source.video)?.stamp;
    let sidecar = media.path().join("Film.en.srt");
    fs::remove_file(&sidecar)?;
    assert!(read_inputs(&source).await.is_err());
    fs::write(&sidecar, b"edited")?;
    assert!(read_inputs(&source).await.is_ok());
    fs::write(&source.video, b"replacement")?;
    assert!(read_inputs(&source).await.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires Python 3, espeak-ng, ffmpeg and ffprobe"]
async fn generated_dialogue_in_library_keeps_review_only_section_times()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/dialogue.py");
    assert!(
        std::process::Command::new("python3")
            .arg(fixture)
            .current_dir(root)
            .status()?
            .success()
    );
    let video = root.join("Show.S01E02.mp4");
    let srt = root.join("Show.S01E02.en.srt");
    fs::copy(root.join("rapid.srt"), &srt)?;
    let inputs = super::inputs::current(&video)?;
    assert_eq!(inputs.candidates, std::slice::from_ref(&srt));
    let source = super::Source {
        root: video.parent().ok_or("missing parent")?.to_owned(),
        lookup: None,
        retry: None,
        previous: false,
        stamp: inputs.stamp,
        video,
    };
    let report = super::analyze(
        &source,
        &[Target::English],
        &super::LibrarySources::load(root),
    )
    .await?;
    assert!(report.error.is_none());
    let evidence = report.evidence.ok_or("missing evidence")?;
    let results = serde_json::from_str::<Vec<Outcome>>(&evidence.results)?;
    assert_eq!(results[0].verdict, Verdict::Review);
    let previews = evidence.previews;
    assert_eq!(previews.len(), 1);
    assert!(previews[0].detail.contains("Detected speech"));
    assert_eq!(previews[0].cues.len(), 36);
    for (i, line) in previews[0].cues.iter().enumerate() {
        let delay = if (24..35).contains(&i) { 2300 } else { 1500 };
        assert_eq!(
            line.proposed,
            Some(line.original.start - delay..line.original.end - delay)
        );
    }
    assert_eq!(fs::read(srt)?, fs::read(root.join("rapid.srt"))?);
    Ok(())
}

#[tokio::test]
async fn lock_access_failure_reports_queued_work_without_taking_claims() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let lock = data.path().join("missing-parent/worker.lock");
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let first = queue_pair(media.path()).await?;
        db::query!("UPDATE editions SET state = 'checking', worker_pid = 222 WHERE id = {first}")
            .update()
            .await?;
        block_launch(&lock, &pending_requests().await?, "failed launch").await?;
        let current = execute(Command::List).await?;
        assert_eq!(current.items[0].editions[0].state, EditionState::Checking);
        assert_eq!(current.items[1].editions[0].state, EditionState::Blocked);
        assert!(
            current.items[1].editions[0]
                .error
                .as_ref()
                .is_some_and(|e| e.contains("lock"))
        );
        Ok::<_, Error>(())
    })
    .await
}

#[test]
fn provider_queries_require_one_consistent_catalog_identity() {
    let lookup = |file: &str, season, episode, ambiguous| {
        super::identity(
            file.as_ref(),
            "Harbor (2022)".into(),
            season,
            episode,
            ambiguous,
        )
    };
    let movie = lookup("Harbor (2022).mp4", None, None, false);
    assert_eq!(
        movie,
        Some(crate::services::Lookup {
            title: "Harbor".into(),
            year: Some(2022),
            episode: None
        })
    );
    assert_eq!(
        lookup("E03.mkv", Some(2), Some(3), false).and_then(|l| l.episode),
        Some((2, 3))
    );
    assert!(lookup("E03.mkv", None, Some(3), false).is_none());
    assert!(lookup("Extra.mkv", Some(2), None, false).is_none());
    assert!(lookup("S01E03.mkv", Some(2), Some(3), false).is_none());
    assert!(lookup("S02E03-E04.mkv", Some(2), Some(3), false).is_none());
    assert!(lookup("Harbor.S02E03.mkv", Some(2), Some(3), true).is_none());
}

#[tokio::test]
async fn version_two_previews_remain_inspectable_with_the_share_offline() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    let preview = Preview {
        source: "Old.en.srt".into(),
        detail: "English".into(),
        origin: vec![],
        approval: None,
        proposal: crate::Proposal::Inspect,
        cues: vec![super::Line {
            original: 50..500,
            proposed: None,
            text: "previous".into(),
        }],
    };
    let id = app.scope(async || {
        let id = queue_pair(media.path()).await?;
        let previous = serde_json::to_vec(&[&preview])?;
        db::query!("UPDATE editions SET state = 'done', previews = {previous}, audio = 'first', results = '[]' WHERE id = {id}").update().await?;
        db::query!("UPDATE preferences SET check_version = 2").update().await?;
        Ok::<_,Error>(id)
    }).await?;
    drop(app);
    media.close()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let list = execute(Command::List).await?;
        assert_eq!(list.items[0].editions[0].state, EditionState::Idle);
        assert_eq!(list.items[1].editions[0].state, EditionState::Queued);
        assert_eq!(crate::catalog::inspect(id).await?, [preview]);
        Ok::<_, Error>(())
    })
    .await
}

#[test]
fn listings_and_incomplete_sources_cannot_prove_a_missing_target()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::services::{Failure, Outcome as Remote, Source};
    for result in [
        Ok(Remote::Listings(1)),
        Err(Failure::Throttled(u64::MAX)),
        Err(Failure::Expired),
        Err(Failure::Unavailable),
        Ok(Remote::Empty),
    ] {
        let empty = matches!(result, Ok(Remote::Empty));
        let mut batch = crate::Comparison::empty("Film.mp4".into());
        batch.report.record(Source::PlexSearch, "en", result);
        let report = summarize(batch, "audio".into(), &[Target::English], vec![])?;
        let evidence = report.evidence.ok_or("missing evidence")?;
        let outcomes = serde_json::from_str::<Vec<Outcome>>(&evidence.results)?;
        assert_eq!(report.error.is_none(), empty);
        assert!(evidence.previews.is_empty());
        if empty {
            assert_eq!(outcomes[0].verdict, Verdict::Missing);
        } else {
            assert!(outcomes.is_empty());
        }
    }
    Ok(())
}

#[test]
fn listings_block_only_the_requested_languages_without_usable_text()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::services::{Outcome as Remote, Source};
    for (lang, target, blocked) in [
        ("en", Target::French, false),
        ("fr", Target::French, true),
        ("zh", Target::Traditional, true),
        ("zh", Target::Bilingual, true),
    ] {
        let mut batch = crate::Comparison::empty("Film.mp4".into());
        batch
            .report
            .record(Source::PlexSearch, lang, Ok(Remote::Listings(1)));
        let report = summarize(batch, "audio".into(), &[target], vec![])?;
        assert_eq!(report.error.is_some(), blocked);
        assert_eq!(report.source_retry.is_some(), blocked);
        let evidence = report.evidence.ok_or("missing evidence")?;
        let outcomes = serde_json::from_str::<Vec<Outcome>>(&evidence.results)?;
        if blocked {
            assert!(outcomes.is_empty());
        } else {
            assert_eq!(outcomes[0].verdict, Verdict::Missing);
        }
    }
    Ok(())
}

#[tokio::test]
async fn check_limit_storage_requires_a_positive_integer_independent_of_worker_type()
-> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        for value in ["0", "-1", "1.5", "many"] {
            assert!(
                db::query!("UPDATE preferences SET check_limit = {value}")
                    .update()
                    .await
                    .is_err()
            );
        }
        db::query!("UPDATE preferences SET check_limit = 100000")
            .update()
            .await?;
        assert_eq!(crate::catalog::check_limit(None).await?, 100000);
        Ok::<_, Error>(())
    })
    .await
}

#[test]
fn worker_arguments_match_laravels_positive_u16_without_starting_jobs() -> Result<(), Error> {
    let exe = std::path::Path::new("reelign");
    for count in [1, 20, 65535] {
        let command = super::worker_command(exe, count)?;
        assert_eq!(
            command.as_std().get_args().collect::<Vec<_>>(),
            [
                "queue:work",
                "--stop-when-empty",
                "--concurrency",
                &count.to_string()
            ]
        );
    }
    assert!(super::worker_command(exe, 0).is_err());
    let Err(error) = super::worker_command(exe, 65536) else {
        panic!("queue count overflow")
    };
    assert!(error.to_string().contains("Laravel"));
    Ok(())
}
