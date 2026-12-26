use std::{fs, sync::Arc, time::Duration};

use super::{
    CheckEdition, LaunchFailure, LibrarySources, Target, block_claims, block_launch, db,
    pending_requests, prepare_worker, run_pending, summarize,
};
use crate::{
    Command, Doubt, EditionState, Error, Preview, Verdict, boot,
    catalog::{execute, keep_previews},
};

mod chinese;
mod partial;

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
async fn requests_in_a_missing_folder_wait_while_others_are_checked() -> Result<(), Error> {
    for leaves_mount_point in [false, true] {
        let data = tempfile::tempdir()?;
        let media = tempfile::tempdir()?;
        let (drive, home) = (media.path().join("drive"), media.path().join("home"));
        for (folder, films) in [(&drive, ["Harbor", "Moon"]), (&home, ["Dune", "Salt"])] {
            fs::create_dir(folder)?;
            for film in films {
                fs::write(folder.join(format!("{film}.mkv")), [])?;
            }
        }
        let app = boot(data.path().into()).await?;
        app.scope(async || {
            let catalog = execute(Command::Add(vec![drive.clone(), home.clone()])).await?;
            let editions = catalog.items.iter().map(|item| item.editions[0].id);
            execute(Command::Check {
                editions: editions.collect(),
                recheck: false,
            })
            .await?;
            fs::rename(&drive, media.path().join("elsewhere"))?;
            if leaves_mount_point {
                fs::create_dir(&drive)?;
            }
            // One video in the other folder is missing, and one cannot be read.
            fs::remove_file(home.join("Dune.mkv"))?;
            run_pending(Arc::new(LibrarySources::load(data.path()))).await?;

            let catalog = execute(Command::List).await?;
            for edition in catalog.items.iter().map(|item| &item.editions[0]) {
                let expected = match edition.path.starts_with(&home) {
                    true => EditionState::Blocked,
                    false => EditionState::Queued,
                };
                assert_eq!((edition.state, edition.unavailable), (expected, false));
            }
            assert!(catalog.away && !catalog.checking && !catalog.active);
            assert!(pending_requests().await?.is_empty());

            // A scan that finds nothing in the folder ends the wait.
            if leaves_mount_point {
                let catalog = execute(Command::Rescan(catalog.roots[0].id)).await?;
                let mut editions = catalog.items.iter().map(|item| &item.editions[0]);
                assert!(editions.all(|e| e.unavailable != e.path.starts_with(&home)));
                assert!(!catalog.away);
            }
            Ok::<_, Error>(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn requests_go_on_once_their_folder_is_back_even_after_a_restart() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let (drive, elsewhere) = (media.path().join("drive"), media.path().join("elsewhere"));
    fs::create_dir(&drive)?;
    let sources = Arc::new(LibrarySources::load(data.path()));
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        queue_pair(&drive).await?;
        fs::rename(&drive, &elsewhere)?;
        run_pending(sources.clone()).await?;
        // Other languages need a new request, which waits as well.
        let catalog = execute(Command::Targets(vec![Target::French])).await?;
        assert!(!catalog.away);
        let editions = catalog.items.iter().map(|item| item.editions[0].id);
        let catalog = execute(Command::Check {
            editions: editions.collect(),
            recheck: false,
        })
        .await?;
        assert!(catalog.away && !catalog.checking);
        Ok::<_, Error>(())
    })
    .await?;
    drop(app);

    // Another drive can turn up in the same place.
    fs::write(elsewhere.join("Harbor.S01E01.mp4"), b"another film")?;
    fs::rename(&elsewhere, &drive)?;
    let app = boot(data.path().into()).await?;
    let lock = data.path().join("worker.lock");
    let supervisor = super::supervise(app.clone(), "true".into(), lock, Default::default());
    let observe = app.scope(async || {
        while !execute(Command::List).await?.checking {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok::<_, Error>(())
    });
    tokio::select! {
        result = observe => result?,
        _ = supervisor => panic!("supervisor exited"),
        _ = tokio::time::sleep(Duration::from_secs(60)) => panic!("still waiting"),
    }
    app.scope(async || {
        run_pending(sources).await?;
        let catalog = execute(Command::List).await?;
        let replaced = &catalog.items[0].editions[0];
        assert_eq!(replaced.state, EditionState::Blocked);
        let error = replaced.error.as_deref();
        assert!(error.is_some_and(|e| e.contains("The video changed")));
        Ok(())
    })
    .await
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
        block_launch(&lock, &original, LaunchFailure::Worker("failed launch")).await?;
        // Looking for claims does not wait for another program that writes.
        let writing = db::begin().await?;
        let limit = std::time::Duration::from_secs(4);
        let blocked = tokio::time::timeout(limit, block_claims(111, "old worker")).await;
        assert_eq!(blocked, Ok(0));
        writing.commit().await?;
        db::query!("UPDATE editions SET state = 'checking', worker_pid = 222 WHERE id = {first}")
            .update()
            .await?;
        assert_eq!(block_claims(111, "old worker").await, 0);
        let active = execute(Command::List).await?;
        assert_eq!(active.items[0].editions[0].state, EditionState::Checking);
        assert_eq!(active.items[1].editions[0].state, EditionState::Queued);
        Ok::<_, Error>(())
    })
    .await
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn startup_retry_holds_ownership_through_catalog_errors() -> Result<(), Error> {
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    use tokio::time::{sleep, timeout};

    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let lock = data.path().join("worker.lock");
    let exe = data.path().join("launch");
    let started = data.path().join("started");
    fs::write(&exe, "#!/bin/sh\ntouch \"${0%/*}/started\"\nexit 1\n")?;
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700))?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        queue_pair(media.path()).await?;
        let mut batch = std::pin::pin!(super::run_batch(&exe, &lock));
        tokio::select! {
            _ = &mut batch => panic!("batch ended before the first launch"),
            _ = async { while !started.exists() { sleep(Duration::from_millis(10)).await; } } => {}
            _ = sleep(Duration::from_secs(5)) => panic!("worker did not launch"),
        }

        // Break only the request refresh, after the initial snapshot. A
        // competing launcher must still be excluded after the retry delay.
        db::query!("ALTER TABLE editions RENAME COLUMN unavailable TO hidden_unavailable")
            .statement()
            .await?;
        let delay = Duration::from_millis(1500);
        assert!(timeout(delay, &mut batch).await.is_err());
        assert!(crate::try_launch_guard(&lock)?.is_none());

        // Now let the refresh succeed, but remove the retry executable and
        // reject the failure report until the guard has been checked again.
        db::query!("ALTER TABLE editions RENAME COLUMN hidden_unavailable TO unavailable")
            .statement()
            .await?;
        fs::remove_file(&exe)?;
        db::query!(
            "CREATE TRIGGER reject_report BEFORE UPDATE OF state ON editions
            WHEN NEW.state = 'blocked' BEGIN SELECT RAISE(ABORT, 'busy'); END"
        )
        .statement()
        .await?;
        assert!(timeout(delay, &mut batch).await.is_err());
        assert!(crate::try_launch_guard(&lock)?.is_none());
        assert_eq!(pending_requests().await?.len(), 2);

        db::query!("DROP TRIGGER reject_report").statement().await?;
        let result = timeout(Duration::from_secs(5), batch)
            .await
            .map_err(std::io::Error::other)??;
        assert!(matches!(result, super::Next::Backoff));
        assert!(crate::try_launch_guard(&lock)?.is_some());
        for item in execute(Command::List).await?.items {
            let edition = &item.editions[0];
            assert_eq!(edition.state, EditionState::Blocked);
            assert!(
                edition
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("Cannot start worker"))
            );
        }
        Ok(())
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
        block_launch(
            &lock,
            &pending_requests().await?,
            LaunchFailure::Worker("second launch"),
        )
        .await?;
        let current = execute(Command::List).await?;
        assert_eq!(current.items[0].editions[0].state, EditionState::Checking);
        assert_eq!(current.items[1].editions[0].state, EditionState::Queued);
        block_launch(
            &lock,
            &pending_requests().await?,
            LaunchFailure::Guard(std::io::ErrorKind::PermissionDenied.into()),
        )
        .await?;
        assert_eq!(execute(Command::List).await?, current);
        active.unlock()?;
        block_launch(
            &lock,
            &pending_requests().await?,
            LaunchFailure::Worker("interrupted with no owner"),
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
        // Without a claim, nothing may try to update the titles. Even an update that finds none
        // holds the write lock while it looks. With this trigger, each one fails.
        db::query!(
            "CREATE TRIGGER no_update BEFORE UPDATE ON editions BEGIN SELECT * FROM nowhere; END"
        )
        .statement()
        .await?;
        prepare_worker(None).await?;
        db::query!("DROP TRIGGER no_update").statement().await?;
        db::query!("UPDATE editions SET state = 'checking' WHERE id = {first}")
            .update()
            .await?;
        prepare_worker(None).await?;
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
        assert_eq!(block_claims(333, "interrupted").await, 1);
        let failed = execute(Command::List).await?;
        assert_eq!(failed.items[0].editions[0].state, EditionState::Blocked);
        assert_eq!(failed.items[1].editions[0].state, EditionState::Queued);
        let current = pending_requests().await?;
        block_launch(&lock, &current, LaunchFailure::Worker("could not start")).await?;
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
async fn a_video_that_needs_no_subtitles_keeps_its_request_without_being_checked()
-> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let first = queue_pair(media.path()).await?;
        let need = |nothing| {
            let languages = Default::default();
            Command::Need(vec![(first, crate::Needs { nothing, languages })])
        };
        let jobs = async || {
            prepare_worker(None).await?;
            let query = db::query!("SELECT COUNT(*) FROM jobs");
            Ok::<_, Error>((
                query.scalar::<i64>().await?,
                pending_requests().await?.len(),
            ))
        };
        assert_eq!(jobs().await?, (Some(2), 2));
        db::query!("UPDATE editions SET state = 'checking' WHERE id = {first}")
            .update()
            .await?;
        let claimed = pending_requests().await?[0].generation;
        let skipped = execute(need(true)).await?.items[0].editions[0].clone();
        // A running check stops, since its claim is out of date.
        assert_eq!(skipped.state, EditionState::Queued);
        assert!(skipped.generation > claimed);
        assert_eq!(jobs().await?, (Some(1), 1));
        // A job that is still in the queue and a failure meant for the whole batch pass it by.
        let lock = data.path().join("worker.lock");
        let request = |generation| CheckEdition {
            id: first,
            generation,
        };
        let sources = std::sync::Arc::new(super::LibrarySources::load(data.path()));
        request(skipped.generation).handle(sources.into()).await?;
        let batch = [request(skipped.generation)];
        block_launch(&lock, &batch, LaunchFailure::Worker("no start")).await?;
        request(skipped.generation).block("no claim".into()).await?;
        let unchanged = &execute(Command::List).await?.items[0].editions[0];
        assert_eq!(unchanged, &skipped);
        // Taking the answer back also brings back the check asked for before it.
        assert!(execute(need(false)).await?.active);
        assert_eq!(jobs().await?, (Some(2), 2));
        // A paused run has nothing to resume once its videos are skipped.
        execute(Command::Cancel).await?;
        let rest = execute(Command::List).await?.items[1].editions[0].id;
        assert!(execute(need(true)).await?.paused);
        let needs = crate::Needs {
            nothing: true,
            ..Default::default()
        };
        assert!(!execute(Command::Need(vec![(rest, needs)])).await?.paused);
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
        db::query!("UPDATE editions SET state = CASE WHEN id = {first} THEN 'done' ELSE 'checking' END, audio = 'old'")
            .update().await?;
        for item in &list.items {
            keep_previews(item.editions[0].id, b"[]").await?;
        }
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
        None,
        &Default::default(),
    )?;
    let evidence = report.evidence?;
    let verdicts: Vec<_> = evidence.results.iter().map(|r| r.verdict).collect();
    assert_eq!(verdicts, [Verdict::Review(Doubt::Timing), Verdict::Blocked]);
    let previews = evidence.previews;
    assert_eq!(previews.len(), 2);
    assert_eq!(previews.iter().flat_map(|p| &p.cues).count(), 1);
    Ok(())
}

#[tokio::test]
async fn recheck_accepts_sidecar_changes_but_protects_the_scanned_video() -> Result<(), Error> {
    use super::{Source, inputs};
    let media = tempfile::tempdir()?;
    let video = media.path().join("Film.mp4");
    fs::write(&video, b"original")?;
    let mut source = Source {
        root: media.path().to_owned(),
        lookup: None,
        retry: None,
        request: None,
        open_searches: Default::default(),
        stamp: inputs::current(&video)?.stamp,
        video,
    };
    assert!(source.read_inputs().await.is_ok());
    fs::write(media.path().join("Film.en.srt"), b"new subtitle")?;
    assert_eq!(
        source.read_inputs().await.map(|(i, _)| i.candidates.len()),
        Ok(1)
    );
    source.stamp = inputs::current(&source.video)?.stamp;
    let sidecar = media.path().join("Film.en.srt");
    fs::remove_file(&sidecar)?;
    assert!(source.read_inputs().await.is_err());
    fs::write(&sidecar, b"edited")?;
    assert!(source.read_inputs().await.is_ok());
    fs::write(&source.video, b"replacement")?;
    assert!(source.read_inputs().await.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires Python 3, espeak-ng, ffmpeg and ffprobe"]
async fn a_cut_in_generated_dialogue_becomes_a_fix_in_the_library()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    crate::tests::spoken::copy_into(root)?;
    let video = root.join("Show.S01E02.mp4");
    let srt = root.join("Show.S01E02.en.srt");
    fs::copy(root.join("cut.srt"), &srt)?;
    let inputs = super::inputs::current(&video)?;
    assert_eq!(inputs.candidates, std::slice::from_ref(&srt));
    let source = super::Source {
        root: video.parent().ok_or("missing parent")?.to_owned(),
        lookup: super::identity(&video, "Show".into(), Some(1), Some(2), false),
        retry: None,
        request: None,
        open_searches: Default::default(),
        stamp: inputs.stamp,
        video,
    };
    let report = super::analyze(
        &CheckEdition {
            id: 1,
            generation: 1,
        },
        &source,
        &[Target::English],
        &super::LibrarySources::load(root),
        super::CHECK_TIME,
    )
    .await?
    .ok_or("unexpected deferral")?;
    let evidence = report.evidence?;
    let results = &evidence.results;
    assert_eq!(results[0].verdict, Verdict::Fix(crate::Change::Matched));
    let previews = evidence.previews;
    assert_eq!(previews.len(), 1);
    let times: Vec<[u32; 2]> = serde_json::from_slice(&fs::read(root.join("times.json"))?)?;
    assert_eq!(previews[0].cues.len(), times.len());
    for (line, [start, end]) in previews[0].cues.iter().zip(times) {
        let time = line.proposed.as_ref().ok_or("no time")?;
        assert!(time.start.abs_diff(start) <= 100 && time.end.abs_diff(end) <= 100);
    }
    assert_eq!(fs::read(srt)?, fs::read(root.join("cut.srt"))?);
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
        block_launch(
            &lock,
            &pending_requests().await?,
            LaunchFailure::Worker("failed launch"),
        )
        .await?;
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

#[tokio::test]
async fn launch_guard_failure_blocks_queued_work_and_preserves_claims() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    fs::create_dir(data.path().join("launch.lock"))?;
    app.scope(async || {
        let first = queue_pair(media.path()).await?;
        db::query!("UPDATE editions SET state = 'checking', worker_pid = 222 WHERE id = {first}")
            .update()
            .await?;
        Ok::<_, Error>(())
    })
    .await?;
    let supervisor = super::supervise(
        app.clone(),
        data.path().join("unused"),
        data.path().join("worker.lock"),
        Default::default(),
    );
    let observe = app.scope(async || {
        loop {
            let current = execute(Command::List).await?;
            assert_eq!(current.items[0].editions[0].state, EditionState::Checking);
            let waiting = &current.items[1].editions[0];
            if waiting.state == EditionState::Blocked {
                assert!(
                    waiting
                        .error
                        .as_deref()
                        .is_some_and(|e| e.contains("launch lock"))
                );
                return Ok::<_, Error>(());
            }
            tokio::task::yield_now().await;
        }
    });
    tokio::select! {
        result = observe => result,
        _ = supervisor => panic!("supervisor exited"),
        _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => panic!("no guard error"),
    }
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
        online: false,
        source: "Old.en.srt".into(),
        detail: "English".into(),
        origin: Default::default(),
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
        db::query!("UPDATE editions SET state = 'done', audio = 'first', results = '[]' WHERE id = {id}").update().await?;
        keep_previews(id, &previous).await?;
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
        assert_eq!(crate::catalog::inspect(id).await?.files, [preview]);
        Ok::<_, Error>(())
    })
    .await
}

#[tokio::test]
async fn a_preview_with_a_proposal_from_an_older_version_goes() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let id = queue_pair(media.path()).await?;
        let old = |proposal: &str| {
            format!(r#"[{{"source":"A.srt","detail":"","proposal":{proposal},"cues":[]}}]"#)
        };
        for (proposal, stays) in [(r#""Offset""#, true), (r#"{"Conflict":28}"#, false)] {
            keep_previews(id, old(proposal).as_bytes()).await?;
            db::query!("UPDATE preferences SET check_version = 11")
                .update()
                .await?;
            crate::catalog::refresh_version().await?;
            assert_eq!(crate::catalog::inspect(id).await.is_ok(), stays);
            let list = execute(Command::List).await?;
            assert_eq!(list.items[0].editions[0].has_preview, stays);
        }
        Ok::<_, Error>(())
    })
    .await
}

#[tokio::test]
async fn a_stored_search_counts_until_a_single_search_or_an_update() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let id = queue_pair(media.path()).await?;
        let counts = async || {
            db::query!("SELECT has_source_retry FROM editions WHERE id = {id}")
                .scalar::<i64>()
                .await
        };
        for (request, stays) in [(None, 1), (Some("{}"), 0)] {
            db::query!("UPDATE editions SET state = 'blocked', search_request = {request}, has_source_retry = 1 WHERE id = {id}")
                .update()
                .await?;
            let editions = vec![id];
            execute(Command::Check { editions, recheck: true }).await?;
            assert_eq!(counts().await?, Some(stays));
        }
        db::query!("UPDATE editions SET has_source_retry = 1").update().await?;
        db::query!("UPDATE preferences SET check_version = 1000").update().await?;
        crate::catalog::refresh_version().await?;
        assert_eq!(counts().await?, Some(0));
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
        let report = summarize(
            batch,
            "audio".into(),
            &[Target::English],
            vec![],
            None,
            &Default::default(),
        )?;
        let evidence = report.evidence?;
        assert!(evidence.previews.is_empty());
        assert_eq!(evidence.results[0].gaps.is_empty(), empty);
        assert_eq!(
            evidence.results[0].verdict,
            if empty {
                Verdict::Missing
            } else {
                Verdict::Blocked
            }
        );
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
        let report = summarize(
            batch,
            "audio".into(),
            &[target],
            vec![],
            None,
            &Default::default(),
        )?;
        assert_eq!(report.source_retry.is_some(), blocked);
        assert_eq!(
            report.evidence?.results[0].verdict,
            if blocked {
                Verdict::Blocked
            } else {
                Verdict::Missing
            }
        );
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
        assert_eq!(crate::catalog::check_limit().await?, 100000);
        Ok::<_, Error>(())
    })
    .await
}

#[test]
fn worker_arguments_match_laravels_positive_u16_without_starting_jobs() -> Result<(), Error> {
    let exe = std::path::Path::new("reelign");
    for count in [1, 20, 65535] {
        let value = crate::parse_check_limit(&count.to_string())?;
        assert_eq!(value, super::worker_count(count)?);
        let command = super::process::worker_command(exe, value);
        let marker = command
            .as_std()
            .get_envs()
            .find(|(key, _)| *key == "REELIGN_DESKTOP_CHECKS");
        assert_eq!(
            marker.and_then(|(_, value)| value),
            Some(std::ffi::OsStr::new(&count.to_string()))
        );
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
    assert!(super::worker_count(0).is_err());
    let Err(error) = super::worker_count(65536) else {
        panic!("queue count overflow")
    };
    assert!(error.to_string().contains("Laravel"));
    Ok(())
}

#[tokio::test]
async fn unsupported_saved_count_blocks_pending_checks_with_settings_guidance() -> Result<(), Error>
{
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        queue_pair(media.path()).await?;
        db::query!("UPDATE preferences SET check_limit = 100000")
            .update()
            .await?;
        Ok::<_, Error>(())
    })
    .await?;
    let supervisor = super::supervise(
        app.clone(),
        data.path().join("unused"),
        data.path().join("worker.lock"),
        Default::default(),
    );
    let observe = app.scope(async || {
        loop {
            let catalog = execute(Command::List).await?;
            if !catalog.active {
                assert!(catalog.items.iter().all(|item| {
                    let edition = &item.editions[0];
                    edition.state == EditionState::Blocked
                        && edition
                            .error
                            .as_deref()
                            .is_some_and(|msg| msg.contains("Settings"))
                }));
                assert_eq!(crate::catalog::check_limit().await?, 100000);
                return Ok::<_, Error>(());
            }
            tokio::task::yield_now().await;
        }
    });
    tokio::select! {
        result = observe => result,
        _ = supervisor => panic!("supervisor exited"),
        _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => panic!("no launch error"),
    }
}

fn loopback_sources(
    dir: &std::path::Path,
    media: &std::path::Path,
    listener: &tokio::net::TcpListener,
) -> Result<super::LibrarySources, Error> {
    use std::os::unix::fs::PermissionsExt;
    let config = serde_json::json!({"library":true,"plex":{
        "url":format!("http://{}/", listener.local_addr()?),
        "mappings":[{"section":7, "kind":"episode","local":media,"server":"/media/TV"}]
    }});
    for (name, value) in [
        ("sources.json", config.to_string()),
        ("plex.token", "fixture".to_owned()),
    ] {
        let file = dir.join(name);
        fs::write(&file, value)?;
        fs::set_permissions(file, fs::Permissions::from_mode(0o600))?;
    }
    Ok(super::LibrarySources::load(dir))
}

#[tokio::test]
async fn provider_wait_defers_current_work_and_rechecks_cancellation_before_requests()
-> Result<(), Error> {
    use std::time::Duration;
    use tokio::{io::AsyncWriteExt, net::TcpListener, time::timeout};

    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let sources = loopback_sources(data.path(), media.path(), &listener)?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        queue_pair(media.path()).await?;
        let pid = i64::from(std::process::id());
        db::query!("UPDATE editions SET state = 'checking', worker_pid = {pid}")
            .update()
            .await?;
        let mut claims = db::query!("SELECT id, generation FROM editions ORDER BY id")
            .select_as::<CheckEdition>()
            .await?
            .into_iter();
        let first = claims.next().ok_or(Error::Invalid("no first edition"))?;
        let second = claims.next().ok_or(Error::Invalid("no second edition"))?;
        let path = media.path().join("Harbor.S01E01.mp4");
        let other = media.path().join("Harbor.S01E02.mp4");
        let lookup = super::Lookup::from_title("Harbor", Some((1, 1)));
        let query = super::Lookup::from_title("Harbor", Some((1, 2)));
        let short = Duration::from_millis(10);
        let permit = first
            .admit(&sources, &path, lookup.as_ref(), None, short)
            .await?
            .ok_or(Error::Invalid("missing permit"))?;
        let languages = std::collections::BTreeSet::from(["en".to_owned()]);
        let holder = permit.run(&languages, [0; 32], None);
        let control = async {
            let (mut socket, _) = listener.accept().await?;
            // Simulate the full wait budget while a different edition holds the permit.
            assert!(
                second
                    .admit(&sources, &other, query.as_ref(), None, short)
                    .await?
                    .is_none()
            );
            let id = second.id;
            let generation = second.generation;
            second.defer().await?;
            assert_eq!(
                db::query!("SELECT COUNT(*) FROM jobs")
                    .scalar::<i64>()
                    .await?,
                Some(1)
            );
            assert_eq!(
                db::query!(
                    "UPDATE editions SET state = 'checking', worker_pid = {pid}
                WHERE id = {id} AND generation = {generation} AND state = 'queued'"
                )
                .update()
                .await?,
                1
            );
            let retry = CheckEdition { id, generation };
            let waiting = retry.admit(
                &sources,
                &other,
                query.as_ref(),
                None,
                Duration::from_secs(2),
            );
            tokio::pin!(waiting);
            assert!(timeout(short, &mut waiting).await.is_err());
            execute(Command::Cancel).await?;
            socket
                .write_all(
                    b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await?;
            drop(socket);
            assert!(waiting.await?.is_none());
            assert!(timeout(short, listener.accept()).await.is_err());
            assert!(execute(Command::List).await?.paused);
            Ok::<_, Error>(())
        };
        timeout(Duration::from_secs(5), async {
            tokio::join!(holder, control).1
        })
        .await
        .map_err(|_| Error::Invalid("provider fixture stalled"))?
    })
    .await
}

#[tokio::test]
#[ignore = "requires ffmpeg and ffprobe"]
async fn waiting_longer_than_the_active_budget_still_allows_comparison()
-> Result<(), Box<dyn std::error::Error>> {
    use std::time::Duration;
    use tokio::{io::AsyncWriteExt, net::TcpListener, time::timeout};

    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let sources = loopback_sources(data.path(), media.path(), &listener)?;
    let app = boot(data.path().into()).await.map_err(Error::from)?;
    app.scope(async || {
        let id = queue_pair(media.path()).await?;
        let video = media.path().join("Harbor.S01E01.mp4");
        assert!(
            std::process::Command::new("ffmpeg")
                .args(["-nostdin", "-v", "error", "-y"])
                .args(["-f", "lavfi", "-i", "color=s=16x16:r=1:d=2"])
                .args(["-f", "lavfi", "-i", "anullsrc=r=8000:cl=mono:d=2"])
                .args(["-c:v", "mpeg4", "-c:a", "aac"])
                .arg(&video)
                .status()?
                .success()
        );
        let source = super::Source {
            root: media.path().into(),
            lookup: super::Lookup::from_title("Harbor", Some((1, 1))),
            retry: None,
            request: None,
            open_searches: Default::default(),
            stamp: super::inputs::current(&video)?.stamp,
            video,
        };
        let pid = i64::from(std::process::id());
        let generation = db::query!(
            "UPDATE editions SET state = 'checking', worker_pid = {pid}
            WHERE id = {id} RETURNING generation"
        )
        .update_returning()
        .await
        .map_err(Error::from)?
        .ok_or("missing edition")?
        .try_get("generation")
        .map_err(Error::from)?;
        let claim = CheckEdition { id, generation };
        let permit = sources
            .admit(&source.video, source.lookup.as_ref(), None)
            .await;
        let budget = Duration::from_secs(1);
        let check = super::analyze(&claim, &source, &[Target::English], &sources, budget);
        tokio::pin!(check);
        // Waiting longer than the entire active budget must not time out the
        // claim or spend any of the time reserved for the comparison.
        assert!(
            timeout(budget + Duration::from_millis(100), &mut check)
                .await
                .is_err()
        );
        drop(permit);
        let respond = async {
            let (mut socket, _) = listener.accept().await?;
            socket
                .write_all(
                    b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
        };
        let (report, sent) = timeout(Duration::from_secs(3), async {
            tokio::join!(check, respond)
        })
        .await?;
        sent?;
        assert!(report?.is_some());
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await
}

#[tokio::test]
async fn one_time_search_requires_a_current_missing_target_or_its_own_retry() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let first = queue_pair(media.path()).await?;
        let results = serde_json::to_string(&[crate::Outcome {
            target: Target::English,
            verdict: Verdict::Missing,
            files: vec![],
            taken: [false; 2],
            downloaded: false,
            gaps: vec![],
            guess: false,
            untimed: vec![],
            ai: false,
            detail: String::new(),
        }])?;
        db::query!("UPDATE editions SET state='done', results={results} WHERE id={first}")
            .update()
            .await?;
        let need = |nothing| {
            Command::Need(vec![(
                first,
                crate::Needs {
                    nothing,
                    ..Default::default()
                },
            )])
        };
        let skipped = execute(need(true)).await?;
        let search =
            |edition: &crate::Edition, target| Command::Search(edition.question(Some(target)));
        assert!(
            execute(search(&skipped.items[0].editions[0], Target::English))
                .await
                .is_err()
        );
        let ready = execute(need(false)).await?;
        let edition = &ready.items[0].editions[0];
        assert!(execute(search(edition, Target::French)).await.is_err());
        execute(search(edition, Target::English)).await?;
        db::query!("UPDATE editions SET state='blocked' WHERE id={first}")
            .update()
            .await?;
        assert!(execute(search(edition, Target::English)).await.is_err());
        let blocked = execute(Command::List).await?;
        let current = &blocked.items[0].editions[0];
        assert!(execute(search(current, Target::French)).await.is_err());
        execute(search(current, Target::English)).await?;
        db::query!("UPDATE editions SET state='blocked' WHERE id={first}")
            .update()
            .await?;
        let regular = execute(Command::Check {
            editions: vec![first],
            recheck: true,
        })
        .await?;
        assert_eq!(regular.items[0].editions[0].search_target, None);
        Ok(())
    })
    .await
}
