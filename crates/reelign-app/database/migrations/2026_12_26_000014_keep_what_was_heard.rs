use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for sql in [
        // Where someone speaks in a film, and the subtitles inside it. Only a pass over the whole
        // file can tell, so this outlives its checks. The key names the file and the way to listen.
        // Without a reference to its edition, removing a folder does not wait for all of this.
        "CREATE TABLE heard (
            edition_id INTEGER PRIMARY KEY,
            key TEXT NOT NULL,
            film BLOB NOT NULL
        )",
        // Titles that are gone, but what was heard in them is not deleted yet.
        "CREATE TABLE IF NOT EXISTS removed_titles (id INTEGER PRIMARY KEY)",
        "CREATE TRIGGER IF NOT EXISTS note_removed_title AFTER DELETE ON editions
            BEGIN INSERT INTO removed_titles (id) VALUES (OLD.id); END",
    ] {
        tx.query(sql).statement().await?;
    }
    Ok(())
}
