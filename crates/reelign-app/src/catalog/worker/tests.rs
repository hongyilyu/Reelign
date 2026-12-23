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
        drop(active);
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
    let batch = crate::comparison::compare(reference.clone(), vec![good.clone(), bad.clone()])?;
    let report = summarize(
        batch,
        "audio".into(),
        &[Target::English, Target::French],
        vec![],
    )?;
    assert!(report.error.is_some());
    let results = serde_json::from_str::<Vec<Outcome>>(&report.results)?;
    assert_eq!(results.len(), 1);
    assert_eq!(
        (results[0].target, results[0].verdict),
        (Target::English, Verdict::Review)
    );
    let previews =
        serde_json::from_slice::<Vec<Preview>>(&report.previews.ok_or("missing previews")?)?;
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
        previous: false,
        stamp: inputs::current(&video)?.stamp,
        video,
    };
    assert!(read_inputs(&source).await.is_ok());
    fs::write(media.path().join("Film.en.srt"), b"new subtitle")?;
    assert_eq!(
        read_inputs(&source).await.map(|i| i.candidates.len()),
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
        previous: false,
        stamp: inputs.stamp,
        video,
    };
    let report = super::analyze(&source, &[Target::English]).await?;
    assert!(report.error.is_none());
    let results = serde_json::from_str::<Vec<Outcome>>(&report.results)?;
    assert_eq!(results[0].verdict, Verdict::Review);
    let previews = serde_json::from_slice::<Vec<Preview>>(&report.previews.ok_or("no preview")?)?;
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
