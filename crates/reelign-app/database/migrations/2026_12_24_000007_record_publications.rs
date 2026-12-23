use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query("ALTER TABLE editions ADD COLUMN revision TEXT").statement().await?;
    tx.query("ALTER TABLE editions ADD COLUMN plex_edition TEXT").statement().await?;
    tx.query("CREATE VIEW current_checks AS
        SELECT id, root_id, path, generation, revision, previews, plex_edition FROM editions
        WHERE state='done' AND unavailable=0 AND revision IS NOT NULL
          AND ambiguous=0 AND (episode IS NULL)=(season IS NULL)")
        .statement().await?;
    tx.query("CREATE TABLE publications (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        edition_id INTEGER NOT NULL REFERENCES editions(id) ON DELETE CASCADE,
        generation INTEGER NOT NULL,
        target TEXT NOT NULL,
        source BLOB NOT NULL,
        proposal TEXT NOT NULL,
        revision TEXT NOT NULL,
        destination BLOB NOT NULL,
        digest BLOB NOT NULL,
        token TEXT NOT NULL UNIQUE,
        identity TEXT,
        previous INTEGER REFERENCES publications(id),
        state TEXT NOT NULL CHECK (state IN
            ('writing','saved','unverified','undoing','undone','backup','blocked')),
        local INTEGER NOT NULL,
        detail TEXT,
        plex_item TEXT,
        refresh TEXT CHECK (refresh IN ('pending','failed','sent'))
    )").statement().await?;
    tx.query("CREATE INDEX publication_history ON publications(edition_id, target, id)")
        .statement().await?;
    tx.query("CREATE TRIGGER keep_interrupted_publications BEFORE DELETE ON editions
        WHEN EXISTS (SELECT 1 FROM publications
            WHERE edition_id = OLD.id AND state IN ('writing','undoing'))
        BEGIN SELECT RAISE(ABORT, 'Verify interrupted saves before removing this edition.'); END")
        .statement().await?;
    Ok(())
}
