use laravel::db::Transaction;
use tokio::{fs::File, io::AsyncReadExt};

/// SQLite rewrites a whole row for every small change, and the texts in it can take hundreds of
/// kilobytes. Copying them to another table would take minutes and double the file. So the old
/// table keeps them under a new name, and everything small moves to a table of its own.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // Small values lie behind the texts. A hard disk can take minutes to follow them from title to
    // title, but only seconds to read the whole file in order. After that they come from memory.
    let library = laravel::config().app.base_path.join("reelign.sqlite");
    if let Ok(mut library) = File::open(library).await {
        let mut part = vec![0; 1 << 20];
        while library.read(&mut part).await.is_ok_and(|read| read > 0) {}
        // Closing this file would also drop the locks that SQLite holds on it. Another program
        // could then believe that nobody uses the library and delete the log with all new changes.
        tx.after_commit(|| async {
            std::mem::forget(library);
            Ok(())
        })
        .await?;
    }
    for sql in [
        "DROP VIEW current_checks",
        "DROP VIEW skipped_editions",
        "DROP TRIGGER keep_interrupted_publications",
        "DROP INDEX editions_root",
        // New rows of the old table hold nothing but texts.
        "ALTER TABLE editions ALTER COLUMN root_id DROP NOT NULL",
        "ALTER TABLE editions ALTER COLUMN path DROP NOT NULL",
        "ALTER TABLE editions ALTER COLUMN title DROP NOT NULL",
        "ALTER TABLE editions ALTER COLUMN ambiguous DROP NOT NULL",
        "ALTER TABLE editions ALTER COLUMN fingerprint DROP NOT NULL",
        // Removing a folder must not take its texts along, see `delete_removed_texts`. This is how
        // SQLite drops a reference without copying the table.
        "PRAGMA writable_schema = ON",
        "UPDATE sqlite_schema SET sql =
            replace(sql, ' REFERENCES library_roots(id) ON DELETE CASCADE', '')
            WHERE name = 'editions'",
        "PRAGMA writable_schema = RESET",
        // Without this, everything that refers to `editions` would follow the old table.
        "PRAGMA legacy_alter_table = ON",
        "ALTER TABLE editions RENAME TO evidence",
        "PRAGMA legacy_alter_table = OFF",
        // The marks say whether the stored value still counts. Clearing one leaves the texts alone.
        "CREATE TABLE editions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            root_id INTEGER NOT NULL REFERENCES library_roots(id) ON DELETE CASCADE,
            path BLOB NOT NULL UNIQUE,
            title TEXT NOT NULL,
            season INTEGER,
            episode INTEGER,
            ambiguous INTEGER NOT NULL,
            fingerprint BLOB NOT NULL,
            generation INTEGER NOT NULL DEFAULT 0,
            state TEXT NOT NULL DEFAULT 'idle' CHECK
                (state IN ('idle', 'queued', 'checking', 'paused', 'blocked', 'done')),
            unavailable INTEGER NOT NULL DEFAULT 0,
            worker_pid INTEGER,
            error TEXT,
            audio TEXT,
            results TEXT,
            source_summary TEXT,
            revision TEXT,
            plex_edition TEXT,
            needs TEXT,
            search_request TEXT,
            ai TEXT CHECK (ai IN ('waiting', 'running', 'away', 'paused', 'failed')),
            ai_error TEXT,
            has_preview INTEGER NOT NULL DEFAULT 0,
            has_source_retry INTEGER NOT NULL DEFAULT 0
        )",
        // The number of a removed edition must not come back.
        "UPDATE sqlite_sequence SET name = 'editions' WHERE name = 'evidence'",
        // An older version that is still open cannot store what AI timing finds for a film. The film
        // waits again, as after a crash, so that version cannot mark it as failed.
        "INSERT INTO editions (id, root_id, path, title, season, episode, ambiguous, fingerprint,
                generation, state, unavailable, worker_pid, error, audio, results, source_summary,
                revision, plex_edition, needs, search_request, ai, ai_error,
                has_preview, has_source_retry)
            SELECT id, root_id, path, title, season, episode, ambiguous, fingerprint,
                generation, state, unavailable, worker_pid, error, audio, results, source_summary,
                revision, plex_edition, needs, search_request,
                CASE ai WHEN 'running' THEN 'waiting' ELSE ai END, ai_error,
                typeof(previews) != 'null', typeof(source_retry) != 'null' FROM evidence",
        "ALTER TABLE evidence RENAME COLUMN id TO edition_id",
        "CREATE INDEX editions_root ON editions(root_id)",
        // Titles that are gone, but whose texts are not deleted yet.
        "CREATE TABLE removed_titles (id INTEGER PRIMARY KEY)",
        "CREATE TRIGGER note_removed_title AFTER DELETE ON editions
            BEGIN INSERT INTO removed_titles (id) VALUES (OLD.id); END",
        "CREATE TRIGGER keep_interrupted_publications BEFORE DELETE ON editions
            WHEN EXISTS (SELECT 1 FROM publications
                WHERE edition_id = OLD.id AND state IN ('writing','undoing'))
            BEGIN SELECT RAISE(ABORT, 'Verify interrupted saves before removing this edition.'); END",
        "CREATE VIEW current_checks AS
            SELECT id, root_id, path, generation, revision, plex_edition FROM editions
            WHERE state='done' AND unavailable=0 AND revision IS NOT NULL
              AND ambiguous=0 AND (episode IS NULL)=(season IS NULL)",
        // Older versions cannot check a title of this library, and would mark every waiting one as
        // failed. They look for them through `skipped_editions` and find none without it.
        "CREATE VIEW skipped_titles AS SELECT id FROM editions
            WHERE json_extract(needs, '$.nothing') OR (needs IS NOT NULL AND NOT EXISTS (
                SELECT 1 FROM json_each((SELECT targets FROM preferences)) AS target
                WHERE json_extract(needs, '$.languages.' || target.value) IS NOT 0))",
        // Removing a saved copy looks for one that replaced it.
        "CREATE INDEX publication_previous ON publications(previous) WHERE previous IS NOT NULL",
    ] {
        tx.query(sql).statement().await?;
    }
    Ok(())
}
