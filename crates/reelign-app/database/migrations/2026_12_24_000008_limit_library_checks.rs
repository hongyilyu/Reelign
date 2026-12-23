use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query(
        "ALTER TABLE preferences ADD COLUMN check_limit INTEGER NOT NULL DEFAULT 1
        CHECK (typeof(check_limit) = 'integer' AND check_limit > 0)",
    )
    .statement()
    .await?;
    Ok(())
}
