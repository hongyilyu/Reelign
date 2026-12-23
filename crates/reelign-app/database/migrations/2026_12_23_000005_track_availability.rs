use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query("ALTER TABLE editions ADD COLUMN unavailable INTEGER NOT NULL DEFAULT 0")
        .statement().await?;
    tx.query("ALTER TABLE library_roots DROP COLUMN identity")
        .statement().await?;
    Ok(())
}
