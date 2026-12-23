use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("library_roots", |table| {
            table.id();
            // Unix paths can contain non-UTF-8 bytes, including on mounted shares.
            table.binary("path").unique();
        })
        .await
}
