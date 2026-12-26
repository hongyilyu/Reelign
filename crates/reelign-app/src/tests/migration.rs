use laravel::config::Env;

use super::*;

/// Write the library of an older version, with a change of its own.
async fn older(dir: PathBuf, change: &'static str) -> laravel::Result<()> {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.base_path = dir;
            config.database.default = "sqlite".into();
            config.database.connections.insert(
                "sqlite".into(),
                ConnectionConfig::new("sqlite://reelign.sqlite?mode=rwc"),
            );
        })
        .try_create()?;
    app.boot().await?;
    app.scope(async || {
        let library = include_str!("../../tests/fixtures/library-11.sql");
        for sql in [library, change] {
            db::connection("sqlite")?.query(sql).unprepared().await?;
        }
        Ok(())
    })
    .await
}

async fn number(sql: &'static str) -> laravel::Result<Option<i64>> {
    db::connection("sqlite")?.query(sql).scalar::<i64>().await
}

#[tokio::test]
async fn an_older_library_keeps_every_value_when_its_texts_move_apart() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    older(data.path().into(), "").await?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let same = number(
            "SELECT count(*) FROM before b JOIN editions e USING (id)
            JOIN evidence v ON v.edition_id = b.id WHERE
            (e.root_id, e.path, e.title, e.season, e.episode, e.ambiguous, e.fingerprint,
                e.generation, e.state, e.unavailable, e.worker_pid, e.error, e.audio, e.results,
                e.source_summary, e.revision, e.plex_edition, e.needs, e.search_request, e.ai, e.ai_error,
                v.previews, v.speech, v.source_retry, e.has_preview, e.has_source_retry)
            IS (b.root_id, b.path, b.title, b.season, b.episode, b.ambiguous, b.fingerprint,
                b.generation, b.state, b.unavailable, b.worker_pid, b.error, b.audio, b.results,
                b.source_summary, b.revision, b.plex_edition, b.needs, b.search_request, b.ai, b.ai_error,
                b.previews, b.speech, b.source_retry, b.previews IS NOT NULL, b.source_retry IS NOT NULL)",
        );
        assert_eq!(same.await?, Some(3));
        assert_eq!(number("SELECT count(*) FROM editions").await?, Some(3));

        // Removing a saved copy looks for this for each one.
        let search = "EXPLAIN QUERY PLAN SELECT 1 FROM publications WHERE previous = 1";
        let plan = db::connection("sqlite")?.query(search).select().await?;
        let plan: String = plan[0].try_get("detail")?;
        assert!(plan.starts_with("SEARCH"), "{plan}");

        // A check is only current while its video is there.
        let current = "SELECT count(*) FROM current_checks";
        assert_eq!(number(current).await?, Some(1));
        db::query!("UPDATE editions SET unavailable = 1").update().await?;
        assert_eq!(number(current).await?, Some(0));

        // Everything that belongs to a title still does.
        let owned = "SELECT (SELECT count(*) FROM publications) + (SELECT count(*) FROM left_as_is)
            + (SELECT count(*) FROM transcripts)";
        assert_eq!(number(owned).await?, Some(4));
        assert!(catalog::execute(Command::Forget(3)).await.is_err(), "a save is unfinished");
        assert_eq!(number(owned).await?, Some(4));
        db::query!("UPDATE publications SET state = 'saved' WHERE state = 'writing'")
            .update()
            .await?;
        let library = catalog::execute(Command::Forget(3)).await?;
        assert_eq!(library.items.len(), 2);
        assert_eq!(number(owned).await?, Some(0));
        catalog::execute(Command::RemoveUnavailable(vec![6])).await?;
        // The texts follow later, because reading them can take long.
        let texts = "SELECT count(*) FROM evidence";
        assert_eq!(number(texts).await?, Some(3));
        catalog::delete_removed_texts().await?;
        assert_eq!(number(texts).await?, Some(1));

        // A title was removed earlier. Its number stays unused.
        let added = "INSERT INTO editions (root_id, path, title, ambiguous, fingerprint)
            VALUES (5, X'00', '', 0, X'') RETURNING id";
        assert_eq!(number(added).await?, Some(10));
        Ok(())
    })
    .await
}

/// It cannot use the library any more. Whatever waits must not end up as failed.
#[tokio::test]
async fn a_window_of_an_older_version_leaves_waiting_titles_alone() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    older(
        data.path().into(),
        "UPDATE editions SET state = 'queued', ai = 'running'",
    )
    .await?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        // What the older version runs after a check or a film did not work.
        let check = db::query!(
            "UPDATE editions SET state = 'blocked' WHERE state IN ('checking', 'queued')
            AND NOT EXISTS (SELECT 1 FROM skipped_editions WHERE id = editions.id)"
        );
        assert!(check.update().await.is_err());
        let film = db::query!("UPDATE editions SET ai = 'failed' WHERE ai = 'running'");
        assert_eq!(film.update().await?, 0);
        let waiting = "SELECT count(*) FROM editions WHERE state = 'queued' AND ai = 'waiting'";
        assert_eq!(number(waiting).await?, Some(3));
        Ok(())
    })
    .await
}

/// Without the lock, another program that closes the library deletes the log with all new changes.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_library_stays_locked_after_the_file_was_read() -> Result<(), Error> {
    use std::os::unix::fs::MetadataExt;
    let data = tempfile::tempdir()?;
    older(data.path().into(), "").await?;
    let _app = boot(data.path().into()).await?;
    let library = std::fs::metadata(data.path().join("reelign.sqlite"))?;
    let lock = format!(":{} ", library.ino());
    assert!(std::fs::read_to_string("/proc/locks")?.contains(&lock));
    Ok(())
}
