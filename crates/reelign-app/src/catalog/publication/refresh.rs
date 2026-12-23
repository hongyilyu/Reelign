//! Only the isolated Plex double supplies a client. Desktop discovery stays read-only.
//! A failed request leaves the publication and its undo record unchanged.

use std::{path::Path, pin::Pin, time::Duration};

pub(super) use crate::services::plex::Edition as Item;
use laravel::db;

use super::{Error, Record, Revision, path};

pub(in crate::catalog) trait Plex: Sync {
    fn verified_item(&self, video: &Path) -> Option<Item>;
    fn refresh(&self, rating_key: u64)
    -> Pin<Box<dyn Future<Output = Result<(), ()>> + Send + '_>>;
}

pub(super) async fn request(id: i64, client: &dyn Plex) -> Result<(), Error> {
    let row = db::query!(
        "SELECT e.path, p.plex_item
        FROM publications p JOIN editions e ON e.id=p.edition_id
        WHERE p.id={id} AND e.unavailable=0 AND e.ambiguous=0 AND p.state='saved' AND p.local=0 AND p.refresh IN ('pending','failed')"
    )
    .select_one()
    .await?
    .ok_or(Error::Invalid("No pending refresh for this save."))?;
    let video = path(row.try_get("path")?);
    let item: Item = serde_json::from_str(&row.try_get::<String>("plex_item")?)?;
    if client.verified_item(&video).as_ref() != Some(&item) {
        return Err(Error::Invalid(
            "Verify this Plex edition again before refreshing.",
        ));
    }
    let record = Record::get(id).await?;
    let revision: Revision = serde_json::from_str(&record.revision)?;
    revision.verify_video(&video)?;
    record.dir()?.verify(&record, record.name()?)?;
    let result =
        tokio::time::timeout(Duration::from_secs(10), client.refresh(item.id.rating_key)).await;
    let state = if matches!(result, Ok(Ok(()))) {
        "sent"
    } else {
        "failed"
    };
    db::query!("UPDATE publications SET refresh={state} WHERE id={id} AND state='saved'")
        .update()
        .await?;
    Ok(())
}
