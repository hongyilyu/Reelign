use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query("ALTER TABLE library_roots ADD COLUMN identity TEXT")
        .statement().await?;
    tx.query("CREATE TABLE preferences (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        targets TEXT NOT NULL,
        check_version INTEGER NOT NULL DEFAULT 1
    )").statement().await?;
    tx.query(r#"INSERT INTO preferences (id, targets) VALUES (1, '["English"]')"#)
        .insert().await?;
    tx.query("CREATE TABLE editions (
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
        error TEXT,
        audio TEXT,
        results TEXT,
        previews BLOB
    )").statement().await?;
    tx.query("CREATE INDEX editions_root ON editions(root_id)").statement().await?;
    Ok(())
}
