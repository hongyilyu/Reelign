use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // Set by a finished check that left something for AI timing, so it only counts while
    // the edition is 'done'.
    tx.query(
        "ALTER TABLE editions ADD COLUMN ai TEXT CHECK
            (ai IN ('waiting', 'running', 'away', 'paused', 'failed'))",
    )
    .statement()
    .await?;
    tx.query("ALTER TABLE editions ADD COLUMN ai_error TEXT")
        .statement()
        .await?;
    // A problem all titles share, such as a refused key. Nothing is tried until it is cleared.
    tx.query("ALTER TABLE preferences ADD COLUMN ai_stopped TEXT")
        .statement()
        .await?;
    // The words of a film outlive its checks. The key names the audio and the model.
    tx.query(
        "CREATE TABLE transcripts (
        edition_id INTEGER PRIMARY KEY REFERENCES editions(id) ON DELETE CASCADE,
        key BLOB NOT NULL,
        phrases BLOB NOT NULL
    )",
    )
    .statement()
    .await?;
    Ok(())
}
