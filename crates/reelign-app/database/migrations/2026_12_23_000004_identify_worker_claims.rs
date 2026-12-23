use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query("ALTER TABLE editions ADD COLUMN worker_pid INTEGER")
        .statement().await?;
    Ok(())
}
