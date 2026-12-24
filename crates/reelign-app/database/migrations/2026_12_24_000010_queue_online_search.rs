use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query("ALTER TABLE editions ADD COLUMN search_request TEXT")
        .statement()
        .await?;
    Ok(())
}
