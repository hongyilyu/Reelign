use std::{
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
};

use laravel::db;

use super::{LibraryRoot, Snapshot};

/// Changes apply to the local catalog only, never to the media directory.
#[derive(Debug)]
pub enum Command {
    /// Read saved paths even when their mounts are offline.
    List,
    /// Remember a readable directory once.
    Add(PathBuf),
    /// Forget a record by ID, leaving all files in place.
    Forget(i64),
}

pub(super) async fn execute(command: Command) -> Snapshot {
    match command {
        Command::List => {}
        Command::Add(path) => {
            let path = tokio::fs::canonicalize(path).await?;
            let _ = tokio::fs::read_dir(&path).await?;
            let bytes = path.as_os_str().as_bytes();
            db::query!(
                "INSERT INTO library_roots (path) VALUES ({bytes}) ON CONFLICT(path) DO NOTHING"
            )
            .insert()
            .await?;
        }
        Command::Forget(id) => {
            db::query!("DELETE FROM library_roots WHERE id = {id}")
                .delete()
                .await?;
        }
    }

    let rows = db::query!("SELECT id, path FROM library_roots ORDER BY id")
        .select()
        .await?;
    rows.iter()
        .map(|row| {
            Ok(LibraryRoot {
                id: row.try_get("id")?,
                path: OsString::from_vec(row.try_get("path")?).into(),
            })
        })
        .collect()
}
