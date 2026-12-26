use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // What OpenAI answered about these words. New words replace the row and start without any.
    tx.query("ALTER TABLE transcripts ADD COLUMN answers BLOB")
        .statement()
        .await?;
    Ok(())
}
