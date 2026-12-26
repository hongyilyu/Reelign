//! Plex hears about a verified copy after its save, so nobody waits for a server that is slow
//! or gone. The journal keeps what Plex still has to hear about.

use std::{
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) use crate::services::plex::Edition as Item;
use crate::services::{plex::RefreshClient, refresh_enabled};
use laravel::{Application, db};
use tokio::{
    sync::{Notify, mpsc::UnboundedSender, oneshot},
    time::{sleep, timeout},
};

use super::{Error, Record, Revision, path};

/// How long to leave Plex alone after each round in which it took nothing.
pub(crate) const PAUSES: &[Duration] = &[
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_mins(1),
    Duration::from_mins(5),
    Duration::from_mins(20),
    Duration::from_hours(1),
];
/// A server that is there refuses faster than this.
pub(super) const SILENCE: Duration = Duration::from_secs(1);

pub(super) type Request<'a> = Pin<Box<dyn Future<Output = Result<(), ()>> + Send + 'a>>;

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

/// Tell Plex about every copy that still waits, also about those from before a restart.
/// While it takes none, each pause is longer. A success or `wake` starts again with the first.
/// `told` gets the ids of the copies it took.
pub(crate) async fn supervise(
    app: Application,
    dir: PathBuf,
    pauses: &[Duration],
    wake: Arc<Notify>,
    told: UnboundedSender<i64>,
) {
    let (mut misses, mut turn) = (0, (0, 0));
    loop {
        let round = app.scope(async || round(&dir, &mut turn, &told).await);
        let sent = round.await.unwrap_or_else(|error| {
            eprintln!("Cannot look for pending Plex refreshes: {error}");
            Some(0)
        });
        if sent.is_some_and(|sent| sent > 0) {
            misses = 0;
        }
        let pause = pauses[misses.min(pauses.len() - 1)];
        tokio::select! {
            () = wake.notified() => misses = 0,
            // If no copy waits, only work on the folders can change that.
            () = sleep(pause), if sent.is_some() => misses += 1,
        }
    }
}

/// Ask for one refresh after the other until Plex falls silent or a new copy is saved.
/// Returns how many it took, or `None` if no copy waits. `turn` keeps the newest copy seen and
/// the one after which a round ended early.
pub(super) async fn round(
    dir: &Path,
    turn: &mut (i64, i64),
    told: &UnboundedSender<i64>,
) -> Result<Option<usize>, Error> {
    // Copies that are new since the last round come first, then those it did not get to.
    // So none can hold up the others.
    let (newest, last) = *turn;
    let waiting = db::query!(
        "SELECT id FROM publications WHERE state='saved' AND refresh IN ('pending','failed')
        ORDER BY id <= {newest}, id <= {last}, id"
    )
    .select()
    .await?;
    if waiting.is_empty() {
        return Ok(None);
    }
    let Some(client) = configured(dir) else {
        return Ok(Some(0));
    };
    // Another window may be at it.
    let lock = crate::worker_file(&dir.join("refresh.lock"))?;
    let Some(_lock) = crate::try_lock(lock)? else {
        return Ok(Some(0));
    };
    let ids = waiting.iter().map(|copy| copy.try_get("id"));
    let ids = ids.collect::<Result<Vec<i64>, _>>()?;
    let newest = ids.iter().copied().fold(newest, i64::max);
    turn.0 = newest;
    let (mut sent, total) = (0, ids.len());
    for id in ids {
        let start = Instant::now();
        let took = matches!(request(id, &client).await, Ok(true));
        let silent = !took && start.elapsed() > SILENCE;
        if took {
            sent += 1;
            // Nobody listens once the window is closed.
            let _ = told.send(id);
        }
        // A new save does not wait for the older copies.
        let newer = db::query!(
            "SELECT 1 FROM publications WHERE id > {newest} AND state='saved' AND refresh='pending' LIMIT 1"
        );
        if silent || newer.scalar::<i64>().await?.is_some() {
            turn.1 = id;
            break;
        }
    }
    if sent < total {
        // Never print paths, tokens or responses.
        eprintln!("Plex refresh pending for {} saved copies.", total - sent);
    }
    Ok(Some(sent))
}

/// Ask for one refresh. Returns whether Plex took it.
pub(super) async fn request(id: i64, client: &dyn Plex) -> Result<bool, Error> {
    let (video, item) = unchanged(id).await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    if !matches!(
        tokio::time::timeout_at(deadline, client.verify(&video, &item)).await,
        Ok(Ok(()))
    ) {
        return Err(Error::Invalid(
            "Verify this Plex edition again before refreshing.",
        ));
    }
    // Files may have changed while waiting for Plex. The copy may be undone by now.
    unchanged(id).await?;
    let result = tokio::time::timeout_at(deadline, client.refresh(item.id.rating_key)).await;
    let sent = matches!(result, Ok(Ok(())));
    let state = if sent { "sent" } else { "failed" };
    db::query!("UPDATE publications SET refresh={state} WHERE id={id} AND state='saved' AND refresh IN ('pending','failed')")
        .update()
        .await?;
    Ok(sent)
}

/// The video and Plex item of a copy that waits for its refresh, if both files are as they were.
async fn unchanged(id: i64) -> Result<(PathBuf, Item), Error> {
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
    // A stalled share must not hold up anything else. The runtime waits for its own threads
    // when the window is closed, so this is not one of them.
    let (reply, checked) = oneshot::channel();
    std::thread::spawn(move || {
        let check = || {
            revision.verify_video(&video)?;
            record.dir()?.verify(&record, record.name()?)?;
            Ok((video, item))
        };
        let _ = reply.send(check());
    });
    match timeout(Duration::from_secs(10), checked).await {
        Ok(checked) => checked.map_err(std::io::Error::other)?,
        Err(_) => Err(Error::Invalid("The disk did not answer in time.")),
    }
}
