use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query("ALTER TABLE editions ADD COLUMN source_retry BLOB").statement().await?;
    tx.query("ALTER TABLE editions ADD COLUMN source_summary TEXT").statement().await?;
    Ok(())
}
