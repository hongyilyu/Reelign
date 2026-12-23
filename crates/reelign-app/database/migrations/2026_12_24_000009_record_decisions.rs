use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query("ALTER TABLE editions ADD COLUMN speech BLOB")
        .statement()
        .await?;
    // Answers about needing subtitles outlive every check. Null until the user gives one.
    tx.query("ALTER TABLE editions ADD COLUMN needs TEXT")
        .statement()
        .await?;
    // Files the user needs no subtitles for: none at all, or none in any requested language.
    tx.query(
        "CREATE VIEW skipped_editions AS SELECT id FROM editions
        WHERE json_extract(needs, '$.nothing') OR (needs IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM json_each((SELECT targets FROM preferences)) AS target
            WHERE json_extract(needs, '$.languages.' || target.value) IS NOT 0))",
    )
    .statement()
    .await?;
    // A null target stands for a check that failed as a whole. An outdated
    // generation leaves the row without effect.
    tx.query(
        "CREATE TABLE left_as_is (
        edition_id INTEGER NOT NULL REFERENCES editions(id) ON DELETE CASCADE,
        generation INTEGER NOT NULL,
        target TEXT
    )",
    )
    .statement()
    .await?;
    tx.query("CREATE UNIQUE INDEX left_result ON left_as_is(edition_id, IFNULL(target, ''))")
        .statement()
        .await?;
    tx.query("CREATE TABLE separate_films (series TEXT PRIMARY KEY)")
        .statement()
        .await?;
    Ok(())
}
