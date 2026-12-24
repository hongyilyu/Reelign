//! A refresh retries independently of its verified library save.

use std::{path::Path, pin::Pin, time::Duration};

pub(super) use crate::services::plex::Edition as Item;
use crate::services::{plex::RefreshClient, refresh_enabled};
use laravel::db;

use super::{Error, Record, Revision, path};

type Request<'a> = Pin<Box<dyn Future<Output = Result<(), ()>> + Send + 'a>>;

pub(in crate::catalog) trait Plex: Sync {
    fn verify<'a>(&'a self, video: &'a Path, item: &'a Item) -> Request<'a>;
    fn refresh(&self, rating_key: u64) -> Request<'_>;
}

// An enabled refresh stays pending if credentials are unavailable at save time.
struct Configured(Option<RefreshClient>);

pub(in crate::catalog) fn configured(dir: &Path) -> Option<impl Plex + use<>> {
    refresh_enabled(dir).then(|| Configured(RefreshClient::load(dir).ok()))
}

impl Plex for Configured {
    fn verify<'a>(&'a self, video: &'a Path, item: &'a Item) -> Request<'a> {
        Box::pin(async move {
            self.0
                .as_ref()
                .ok_or(())?
                .verify(video, item)
                .await
                .map_err(|_| ())
        })
    }

    fn refresh(&self, rating_key: u64) -> Request<'_> {
        Box::pin(async move {
            self.0
                .as_ref()
                .ok_or(())?
                .refresh(rating_key)
                .await
                .map_err(|_| ())
        })
    }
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
    let record = Record::get(id).await?;
    let revision: Revision = serde_json::from_str(&record.revision)?;
    let verify_local = || -> Result<(), Error> {
        revision.verify_video(&video)?;
        record.dir()?.verify(&record, record.name()?)?;
        Ok(())
    };
    verify_local()?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    if !matches!(
        tokio::time::timeout_at(deadline, client.verify(&video, &item)).await,
        Ok(Ok(()))
    ) {
        return Err(Error::Invalid(
            "Verify this Plex edition again before refreshing.",
        ));
    }
    // Files may have changed while waiting for Plex.
    verify_local()?;
    let result = tokio::time::timeout_at(deadline, client.refresh(item.id.rating_key)).await;
    let state = if matches!(result, Ok(Ok(()))) {
        "sent"
    } else {
        "failed"
    };
    db::query!("UPDATE publications SET refresh={state} WHERE id={id} AND state='saved' AND refresh IN ('pending','failed')")
        .update()
        .await?;
    Ok(())
}
