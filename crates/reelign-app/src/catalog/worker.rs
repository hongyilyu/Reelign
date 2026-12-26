use std::{
    collections::{BTreeMap, HashMap},
    io,
    num::NonZeroU16,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use laravel::{
    Application,
    container::Inject,
    db,
    queue::{self, Attempt, Queueable, job},
};
use tokio::{
    sync::{Notify, oneshot},
    time::{Instant, timeout},
};

mod process;
pub(crate) use process::{WorkerGroup, end_with_desktop, managed_worker_count};

use super::{
    AWAY, Doubt, Gap, Line, Outcome, Preview, Target, Untimed, Verdict, inputs, path,
    publication::{Proposal, Provenance, Revision, note_names},
    targets::{self, Reading},
    verdict::{assign_languages, judge},
};
use crate::{
    Alignment, Comparison, Origin,
    discovery::Name,
    services::{self, LibrarySources, Lookup},
    video,
};

#[cfg(test)]
mod tests;

#[derive(Queueable, db::FromRow, PartialEq, Eq)]
struct CheckEdition {
    id: i64,
    generation: i64,
}

// The exclusive worker owns this queue. Rebuild it from committed requests so a crash
// between committing a batch and dispatching it, or after reserving a job, loses no work.
pub(crate) async fn prepare_worker(expected: Option<NonZeroU16>) -> laravel::Result<()> {
    db::query!("DELETE FROM jobs WHERE queue = 'media'")
        .delete()
        .await?;
    // What the user asked for stays in front, even if the last worker had just started it.
    db::query!("UPDATE jobs SET attempts = 0, reserved_at = NULL WHERE queue = 'asked'")
        .update()
        .await?;
    db::query!("UPDATE editions SET state = 'queued' WHERE state = 'checking'")
        .update()
        .await?;
    // If the desktop saved a new count before our snapshot, leave these
    // generations for a fresh launch. A manual CLI worker owns its own count.
    let expected = expected.map(NonZeroU16::get);
    let jobs = db::query!(
        "SELECT id, generation FROM editions WHERE state = 'queued' AND unavailable = 0
         AND id NOT IN (SELECT id FROM skipped_editions)
         AND ({expected} IS NULL OR {expected} = (SELECT check_limit FROM preferences WHERE id = 1))
         ORDER BY id"
    )
    .select_as::<CheckEdition>()
    .await?;
    if !jobs.is_empty() {
        queue::bulk(jobs).await?;
    }
    Ok(())
}

/// More titles than this wait like the rest, so that one asked for later still comes soon.
const ASKED_TOGETHER: usize = 10;

/// Let a running worker take these titles before the rest of its batch. A title that is
/// already in the batch then has two jobs, but only the first one can claim it.
pub(super) async fn check_next(editions: &[i64]) -> laravel::Result<()> {
    if editions.len() > ASKED_TOGETHER {
        return Ok(());
    }
    let ids = serde_json::to_string(editions).map_err(std::io::Error::other)?;
    let jobs = db::query!(
        "SELECT id, generation FROM editions
        WHERE id IN (SELECT value FROM json_each({ids})) ORDER BY id"
    )
    .select_as::<CheckEdition>()
    .await?;
    queue::bulk(jobs).on_queue("asked").await?;
    Ok(())
}

async fn pending_requests() -> laravel::Result<Vec<CheckEdition>> {
    db::query!(
        "SELECT id, generation FROM editions
        WHERE unavailable = 0 AND state IN ('queued','checking')
        AND id NOT IN (SELECT id FROM skipped_editions) ORDER BY id"
    )
    .select_as::<CheckEdition>()
    .await
}

fn worker_count(value: i64) -> Result<NonZeroU16, crate::Error> {
    u16::try_from(value)
        .ok()
        .and_then(NonZeroU16::new)
        .ok_or(crate::Error::Invalid(
            "Laravel’s queue cannot use the saved count. Choose a smaller count in Settings",
        ))
}

enum Next {
    Idle,
    Ready,
    Backoff,
}

pub(crate) async fn supervise(
    app: Application,
    exe: PathBuf,
    worker_lock: PathBuf,
    wake: Arc<Notify>,
) {
    let mut looks = HashMap::new();
    loop {
        match app
            .scope(async || match run_batch(&exe, &worker_lock).await? {
                Next::Idle => rest(&wake, &mut looks).await,
                next => Ok(next),
            })
            .await
        {
            Ok(Next::Idle | Next::Ready) => continue,
            Ok(Next::Backoff) => {}
            Err(err) => eprintln!("Cannot supervise library checks: {err}"),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Wait for new requests, or for a folder whose titles were set aside.
async fn rest(
    wake: &Notify,
    looks: &mut HashMap<i64, oneshot::Receiver<bool>>,
) -> laravel::Result<Next> {
    // Asking for the state first saves reading past the stored lines of every finished check.
    let away = db::query!(
        "SELECT id, path FROM library_roots WHERE id IN
        (SELECT root_id FROM editions WHERE state != 'done' AND unavailable = {AWAY})"
    )
    .select()
    .await?;
    if away.is_empty() {
        wake.notified().await;
        return Ok(Next::Ready);
    }
    let pause = Duration::from_secs(5);
    let mut back = false;
    while !back && timeout(pause, wake.notified()).await.is_err() {
        for root in &away {
            let id: i64 = root.try_get("id")?;
            let folder = path(root.try_get("path")?);
            // A dead mount may never answer. Wait for that look instead of adding another.
            let look = looks.entry(id).or_insert_with(|| look_at(folder));
            let Ok(there) = timeout(Duration::from_secs(1), look).await else {
                continue;
            };
            looks.remove(&id);
            if there == Ok(true) {
                back = true;
                db::query!(
                    "UPDATE editions SET unavailable = 0
                    WHERE root_id = {id} AND state != 'done' AND unavailable = {AWAY}"
                )
                .update()
                .await?;
            }
        }
    }
    Ok(Next::Ready)
}

/// Whether the folder is there, even if reading it is not allowed. A drive that is not connected
/// can leave its empty mount point behind. The runtime could not shut down while one of its own
/// threads waits for a dead mount.
fn look_at(folder: PathBuf) -> oneshot::Receiver<bool> {
    let (tell, told) = oneshot::channel();
    std::thread::spawn(move || {
        tell.send(match std::fs::read_dir(folder) {
            Ok(mut entries) => matches!(entries.next(), Some(Ok(_))),
            Err(err) => err.kind() == io::ErrorKind::PermissionDenied,
        })
    });
    told
}

async fn start_worker(exe: &Path, worker_lock: &Path) -> std::io::Result<WorkerGroup> {
    let count = super::check_limit()
        .await
        .and_then(worker_count)
        .map_err(std::io::Error::other)?;
    // Check lock file access before spawning another process.
    crate::worker_file(worker_lock)?;
    WorkerGroup::spawn(process::worker_command(exe, count))
}

async fn run_batch(exe: &Path, worker_lock: &Path) -> laravel::Result<Next> {
    // Take the snapshot under the guard. A busy guard belongs to another
    // launcher. An inaccessible guard needs a report if there is work.
    let Some(guard) = crate::try_launch_guard(worker_lock).transpose() else {
        return Ok(Next::Backoff);
    };
    let pending = pending_requests().await?;
    if pending.is_empty() {
        return Ok(Next::Idle);
    }
    match guard {
        Ok(_guard) => Ok(run_owned_batch(exe, worker_lock, &pending).await),
        Err(err) => {
            block_launch(worker_lock, &pending, LaunchFailure::Guard(err)).await?;
            Ok(Next::Backoff)
        }
    }
}

// Once an attempt starts, keep ownership until its outcome is committed.
// A catalog error must not give the same requests a fresh pair of attempts.
async fn run_owned_batch(exe: &Path, worker_lock: &Path, pending: &[CheckEdition]) -> Next {
    let mut retried = false;
    let reason = loop {
        let mut child = match start_worker(exe, worker_lock).await {
            Ok(child) => child,
            Err(err) => break format!("Cannot start worker. {err}. Retry the check."),
        };
        let pid = child.pid();
        let reason = match child.wait().await {
            Ok(status) if status.success() => return Next::Ready,
            Ok(status) if status.code() == Some(75) => return Next::Backoff,
            Ok(status) => format!("Worker stopped ({status}). Retry the check."),
            Err(err) => format!("Cannot monitor worker ({err}). Retry the check."),
        };
        if block_claims(pid, &reason).await > 0 {
            return Next::Backoff;
        }
        if retried {
            break reason;
        }
        // Give the same requests one retry with the latest saved count.
        // Changed generations start fresh, including Cancel all followed by Resume.
        tokio::time::sleep(Duration::from_secs(1)).await;
        if retry_recovery(pending_requests).await != pending {
            return Next::Ready;
        }
        retried = true;
    };
    retry_recovery(|| block_launch(worker_lock, pending, LaunchFailure::Worker(&reason))).await;
    Next::Backoff
}

async fn retry_recovery<T, F: Future<Output = laravel::Result<T>>>(
    mut operation: impl FnMut() -> F,
) -> T {
    loop {
        match operation().await {
            Ok(result) => return result,
            Err(err) => {
                eprintln!("Cannot complete worker recovery: {err}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn block_claims(pid: i64, error: &str) -> u64 {
    retry_recovery(|| async {
        db::query!(
            "UPDATE editions SET state = 'blocked', error = {error}
             WHERE state = 'checking' AND worker_pid = {pid}"
        )
        .update()
        .await
    })
    .await
}

enum LaunchFailure<'a> {
    Guard(std::io::Error),
    Worker(&'a str),
}

async fn block_launch(
    lock_path: &Path,
    pending: &[CheckEdition],
    failure: LaunchFailure<'_>,
) -> laravel::Result<()> {
    // Even if the launch guard is inaccessible, never block a live worker's
    // queue. Recover checking rows only when we hold both locks.
    let lock = std::fs::File::open(lock_path).or_else(|_| crate::worker_file(lock_path));
    let (guard, reason, owns_queue) = match (lock.and_then(crate::try_lock), failure) {
        (Ok(None), _) => return Ok(()),
        (Ok(guard), LaunchFailure::Worker(reason)) => (guard, reason.to_owned(), true),
        (Ok(guard), LaunchFailure::Guard(err)) => (
            guard,
            format!("Cannot access launch lock ({err}). Restore access and retry."),
            false,
        ),
        (Err(err), _) => (
            None,
            format!("Cannot access worker lock ({err}). Restore access and retry."),
            false,
        ),
    };
    let mut tx = db::begin().await?;
    for &CheckEdition { id, generation } in pending {
        db::query!(
            tx,
            "UPDATE editions SET state = 'blocked', error = {reason}
            WHERE id = {id} AND generation = {generation} AND unavailable = 0
            AND id NOT IN (SELECT id FROM skipped_editions)
            AND (state = 'queued' OR ({owns_queue} AND state = 'checking'))"
        )
        .update()
        .await?;
    }
    tx.commit().await?;
    if let Some(guard) = guard {
        let _ = guard.unlock();
    }
    Ok(())
}

// Give admission its own budget. The queue watchdog covers both phases,
// plus time for claiming the row and committing the result.
const CHECK_TIME: Duration = Duration::from_secs(40 * 60);
#[job(timeout = CHECK_TIME * 2 + Duration::from_secs(60))]
impl CheckEdition {
    async fn handle(
        self,
        sources: Inject<LibrarySources>,
        attempt: &Attempt,
    ) -> laravel::Result<()> {
        let asked = attempt.queue() == "asked";
        // The user may have asked because of new settings. Only the next worker has them.
        if asked && sources.outdated(&laravel::config().app.base_path) {
            return Ok(());
        }
        self.check(sources, asked).await
    }

    async fn check(self, sources: Inject<LibrarySources>, asked: bool) -> laravel::Result<()> {
        let Self { id, generation } = self;
        let pid = i64::from(std::process::id());
        let Some(row) = db::query!(
            "UPDATE editions SET state = 'checking', revision = NULL, worker_pid = {pid}
            WHERE id = {id} AND generation = {generation} AND state = 'queued' AND unavailable = 0
            AND id NOT IN (SELECT id FROM skipped_editions)
            RETURNING path, fingerprint, title, season, episode, ambiguous, source_retry, search_request,
            (SELECT path FROM library_roots WHERE id = editions.root_id) AS root,
            results, (SELECT targets FROM preferences) AS targets"
        )
        .update_returning()
        .await?
        else {
            return Ok(());
        };

        let video = path(row.try_get("path")?);
        let previous = row
            .try_get::<Option<String>>("results")?
            .map(|json| serde_json::from_str::<Vec<Outcome>>(&json))
            .transpose()
            .map_err(std::io::Error::other)?
            .unwrap_or_default();
        let source = Source {
            root: path(row.try_get("root")?),
            lookup: identity(
                &video,
                row.try_get("title")?,
                row.try_get("season")?,
                row.try_get("episode")?,
                row.try_get("ambiguous")?,
            ),
            retry: row.try_get("source_retry")?,
            request: row
                .try_get::<Option<String>>("search_request")?
                .map(|json| serde_json::from_str(&json))
                .transpose()
                .map_err(std::io::Error::other)?,
            open_searches: previous
                .into_iter()
                .filter(|_| sources.covers(&video))
                .map(|mut result| {
                    result.gaps.retain(Gap::is_search);
                    (result.target, result.gaps)
                })
                .collect(),
            asked,
            video,
            stamp: row.try_get("fingerprint")?,
        };
        let targets = row.try_get::<String>("targets")?;
        let targets =
            serde_json::from_str::<Vec<Target>>(&targets).map_err(std::io::Error::other)?;
        let outcome = {
            let check = analyze(&self, &source, &targets, &sources, CHECK_TIME);
            tokio::pin!(check);
            loop {
                tokio::select! {
                    done = &mut check => break done,
                    _ = tokio::time::sleep(Duration::from_millis(250)) => {
                        if !self.active().await? {
                            return Ok(());
                        }
                    }
                }
            }
        };
        match outcome {
            Ok(None) => self.defer().await?,
            Ok(Some(Report {
                mut revision,
                stamp,
                evidence,
                source_summary,
                source_retry,
            })) => {
                let Checked {
                    plex_edition,
                    audio,
                    results,
                    previews,
                    speech,
                } = match evidence {
                    Ok(checked) => checked,
                    Err(error) => {
                        // A decoder failure can leave usable downloads, but no new check.
                        db::query!(
                            "UPDATE editions SET fingerprint = {stamp},
                            source_summary = {source_summary}, source_retry = {source_retry}
                            WHERE id = {id} AND generation = {generation} AND state = 'checking'"
                        )
                        .update()
                        .await?;
                        return self.give_up(source.root, error).await;
                    }
                };
                let (root, video) = (source.root.clone(), source.video.clone());
                let found = note_names(id, root, video, results)
                    .await
                    .map_err(std::io::Error::other)?;
                let results = serde_json::to_string(&found).map_err(std::io::Error::other)?;
                let files = previews;
                let previews = (!files.is_empty())
                    .then(|| serde_json::to_vec(&files))
                    .transpose()
                    .map_err(std::io::Error::other)?;
                if let (Some(checked), Some(json)) = (&mut revision, &previews) {
                    let (lookup, item) = (source.lookup.as_ref(), plex_edition.as_deref());
                    checked
                        .pin_downloads(&files, json, lookup, item)
                        .map_err(std::io::Error::other)?;
                }
                let revision = revision
                    .map(|r| serde_json::to_string(&r))
                    .transpose()
                    .map_err(std::io::Error::other)?;
                let ai = super::ai::next_in_line(&found).await?;
                db::query!(
                    "UPDATE editions SET state = 'done', error = NULL, revision = {revision}, fingerprint = {stamp},
                    audio = {audio}, speech = {speech}, plex_edition = {plex_edition}, results = {results}, previews = {previews},
                    search_request = NULL, source_summary = {source_summary}, source_retry = {source_retry},
                    ai = {ai}, ai_error = NULL
                    WHERE id = {id} AND generation = {generation} AND state = 'checking'"
                )
                .update()
                .await?;
            }
            Err(reason) => self.give_up(source.root, reason).await?,
        }
        Ok(())
    }

    async fn failed(self, error: &laravel::Error) {
        if let Err(err) = self.block(error.to_string()).await {
            eprintln!("Cannot report check failure: {err}");
        }
    }
}

impl CheckEdition {
    async fn active(&self) -> laravel::Result<bool> {
        let Self { id, generation } = *self;
        let pid = i64::from(std::process::id());
        Ok(db::query!(
            "SELECT 1 FROM editions WHERE id = {id} AND generation = {generation}
            AND state = 'checking' AND worker_pid = {pid}"
        )
        .scalar::<i64>()
        .await?
        .is_some())
    }

    async fn admit<'a>(
        &self,
        sources: &'a LibrarySources,
        path: &'a Path,
        lookup: Option<&'a Lookup>,
        request: Option<services::SearchRequest>,
        asked: bool,
        wait: Duration,
    ) -> laravel::Result<Option<services::Search<'a>>> {
        let Ok(search) = timeout(wait, sources.admit(path, lookup, request)).await else {
            return Ok(None);
        };
        if matches!(search, services::Search::Online { .. }) {
            // The earlier search can finish between two cancellation polls.
            if !self.active().await? {
                return Ok(None);
            }
            // The user may have fixed something in Plex before asking for this title. The
            // newest job stands for all requests in line, so a group reads Plex only once.
            let mut newest = 0;
            if asked {
                let job = db::query!("SELECT id FROM jobs ORDER BY id DESC LIMIT 1");
                newest = job.scalar().await?.unwrap_or(0);
            }
            sources.renew(newest);
        }
        Ok(Some(search))
    }

    // Waiting for an earlier provider search must not fail a valid check or cost it its turn.
    // Only redispatch a still-current claim. No request has been sent yet.
    async fn defer(self) -> laravel::Result<()> {
        let Self { id, generation } = self;
        let pid = i64::from(std::process::id());
        if db::query!("UPDATE editions SET state = 'queued', worker_pid = NULL
            WHERE id = {id} AND generation = {generation} AND state = 'checking' AND worker_pid = {pid}")
            .update().await? > 0 {
            queue::bulk(vec![self]).on_queue("asked").await?;
        }
        Ok(())
    }

    /// Block the title. If its folder is not there, everything requested in it waits instead.
    async fn give_up(&self, root: PathBuf, reason: String) -> laravel::Result<()> {
        // A folder that needs longer than this is as good as gone.
        let look = timeout(Duration::from_secs(30), look_at(root)).await;
        if matches!(look, Ok(Ok(true))) {
            return self.block(reason).await;
        }
        let Self { id, generation } = *self;
        db::query!(
            "UPDATE editions SET unavailable = {AWAY}, state = 'queued', worker_pid = NULL,
            generation = generation + 1
            WHERE state IN ('queued', 'checking') AND unavailable = 0
            AND root_id = (SELECT root_id FROM editions
                WHERE id = {id} AND generation = {generation} AND state = 'checking')"
        )
        .update()
        .await?;
        Ok(())
    }

    async fn block(&self, reason: String) -> laravel::Result<()> {
        let Self { id, generation } = *self;
        db::query!(
            "UPDATE editions SET state = 'blocked', error = {reason}
            WHERE id = {id} AND generation = {generation} AND state IN ('checking', 'queued')
            AND id NOT IN (SELECT id FROM skipped_editions)"
        )
        .update()
        .await?;
        Ok(())
    }
}

pub(super) fn identity(
    video: &Path,
    title: String,
    season: Option<u16>,
    number: Option<u16>,
    ambiguous: bool,
) -> Option<Lookup> {
    if ambiguous {
        return None;
    }
    let episode = match (season, number) {
        (Some(s), Some(n)) => Some((s, n)),
        (None, None) => None,
        _ => return None,
    };
    if !Name::parse(video).matches_episode(episode) {
        return None;
    }
    Lookup::from_title(&title, episode)
}

struct Source {
    root: PathBuf,
    lookup: Option<Lookup>,
    retry: Option<Vec<u8>>,
    request: Option<services::SearchRequest>,
    /// What the last search for each language left open.
    open_searches: BTreeMap<Target, Vec<Gap>>,
    /// The user asked for this title, alone or in a small group.
    asked: bool,
    video: PathBuf,
    stamp: Vec<u8>,
}

impl Source {
    async fn read_inputs(&self) -> Result<(inputs::Inputs, Revision), String> {
        read_inputs(self.root.clone(), self.video.clone(), &self.stamp).await
    }
}

pub(super) struct Checked {
    plex_edition: Option<String>,
    audio: String,
    speech: Vec<u8>,
    pub(super) results: Vec<Outcome>,
    pub(super) previews: Vec<Preview>,
}

pub(super) struct Report {
    revision: Option<Revision>,
    stamp: Vec<u8>,
    source_summary: Option<String>,
    source_retry: Option<Vec<u8>>,
    /// The error says why the video could not be checked at all.
    pub(super) evidence: Result<Checked, String>,
}

pub(super) async fn read_inputs(
    root: PathBuf,
    path: PathBuf,
    stamp: &[u8],
) -> Result<(inputs::Inputs, Revision), String> {
    let (current, revision) = tokio::task::spawn_blocking(move || {
        let current = inputs::current(&path)?;
        let revision = Revision::capture(&root, &path, &current)?;
        Ok::<_, std::io::Error>((current, revision))
    })
    .await
    .map_err(|err| err.to_string())?
    .map_err(|err| format!("Cannot read media. Reconnect the folder or rescan ({err})."))?;
    inputs::check_sources(stamp, &current, inputs::VideoPolicy::RequireMatch)?;
    Ok((current, revision))
}

async fn analyze(
    claim: &CheckEdition,
    source: &Source,
    targets: &[Target],
    sources: &LibrarySources,
    active_budget: Duration,
) -> Result<Option<Report>, String> {
    let timed_out = |_| "Library check timed out. Retry the check.".to_owned();
    let started = Instant::now();
    let (stamp, revision, video) = timeout(active_budget, async {
        let (inputs, revision) = source.read_inputs().await?;
        let video = video::probe(source.video.clone(), inputs.candidates).await?;
        Ok::<_, String>((inputs.stamp, revision, video))
    })
    .await
    .map_err(timed_out)??;
    let remaining = active_budget.saturating_sub(started.elapsed());
    if let Some(request) = source.request
        && !targets.contains(&request.target)
    {
        return Err("Search inputs changed. Check this edition again.".into());
    }
    let Some(search) = claim
        .admit(
            sources,
            &source.video,
            source.lookup.as_ref(),
            source.request,
            source.asked,
            CHECK_TIME,
        )
        .await
        .map_err(|err| err.to_string())?
    else {
        return Ok(None);
    };
    timeout(
        remaining,
        compare(source, targets, stamp, revision, video, search),
    )
    .await
    .map_err(timed_out)?
    .map(Some)
}

async fn compare(
    source: &Source,
    targets: &[Target],
    stamp: Vec<u8>,
    revision: Revision,
    video: crate::Video,
    search: services::Search<'_>,
) -> Result<Report, String> {
    let audio = video.audio_label();
    let requested = source.request.map(|request| request.target);
    let languages = requested
        .as_ref()
        .map_or(targets, std::slice::from_ref)
        .iter()
        .flat_map(|target| target.languages())
        .map(|s| s.to_string())
        .collect();
    let retry = source.retry.as_deref();
    let inputs =
        serde_json::to_vec(&(&revision, &source.lookup, targets)).map_err(|e| e.to_string())?;
    let search = search
        .run(&languages, super::publication::sha256(&inputs), retry)
        .await;
    // A check that does not search for a language says nothing about its last search.
    let asked = |target| requested.map_or(!search.attempts.is_empty(), |only| only == target);
    let kept: BTreeMap<_, _> = targets
        .iter()
        .filter(|&&target| !asked(target))
        .map(|&target| {
            let gaps = source.open_searches.get(&target);
            (target, gaps.cloned().unwrap_or_default())
        })
        .collect();
    let analysis = video::analyze_if_needed(video, &search).await;
    let selected = targets.to_vec();
    let lookup = source.lookup.clone();
    let mut report = tokio::task::spawn_blocking(move || match analysis {
        Ok(mut batch) => {
            batch.attach(search);
            summarize(batch, audio, &selected, stamp, lookup.as_ref(), &kept)
        }
        Err(error) if !search.attempts.is_empty() => Ok(Report {
            revision: None,
            stamp,
            evidence: Err(error),
            source_summary: Some(search.summary()),
            source_retry: Some(serde_json::to_vec(&search).map_err(|err| err.to_string())?),
        }),
        Err(error) => Err(error),
    })
    .await
    .map_err(|err| err.to_string())??;
    if source.read_inputs().await?.1 != revision {
        return Err("Video or subtitle files changed during the check. Retry the check.".into());
    }
    // Each file was compared or failed on its own, all from these input bytes.
    report.revision = source.lookup.is_some().then_some(revision);
    Ok(report)
}

pub(super) fn beside_video(video: &Path, subtitle: &Path) -> bool {
    let (Some(video_name), Some(name)) = (video.file_stem(), subtitle.file_stem()) else {
        return false;
    };
    video.parent() == subtitle.parent()
        && name
            .as_encoded_bytes()
            .strip_prefix(video_name.as_encoded_bytes())
            .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(b"."))
}

/// Better timing would make this file playable, or worth saving, for the right title.
fn usable(file: &Preview, video: &Path, target: Target, identity: Option<&Lookup>) -> bool {
    let Some(path) = file.origin.path() else {
        return !file.downloaded() || file.supports_target(video, target);
    };
    identity.is_some_and(|lookup| Name::parse(path).matches_episode(lookup.episode))
        && (beside_video(video, path) || file.supports_target(video, target))
}

/// `kept` lists the languages this check did not search for, each with what its last
/// search left open. An empty list means nothing. A failure now only concerns the rest.
pub(super) fn summarize(
    mut batch: Comparison,
    audio: String,
    targets: &[Target],
    stamp: Vec<u8>,
    identity: Option<&Lookup>,
    kept: &BTreeMap<Target, Vec<Gap>>,
) -> Result<Report, String> {
    let speech = batch.speech_levels();
    let mut previews = vec![];
    let mut readings: Vec<Reading> = vec![];
    let source_summary = batch.searched().then(|| batch.source_summary());
    let mut unreadable: Vec<(targets::Hint, String)> = vec![];
    for file in std::mem::take(&mut batch.candidates) {
        let origin = Provenance::checked(file.origin, file.path.clone(), &batch.report);
        let name_hint = match file.origin {
            _ if file.result.is_err() => targets::Hint::Other,
            Origin::Download(i) if matches!(origin, Provenance::Unknown) => {
                match batch.report.attempts.get(i).map(|a| &a.result) {
                    Some(Ok(services::Outcome::Track(track)))
                        if matches!(track.extension.as_str(), "ass" | "ssa") =>
                    {
                        track.hint()
                    }
                    _ => targets::Hint::Other,
                }
            }
            Origin::Download(_) => origin.hint(&batch.reference),
            _ => targets::hint(&batch.reference, &file.path),
        };
        let forced = name_hint == targets::Hint::Forced;
        let name = file
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let mut source = match file.origin {
            Origin::Embedded(_) => format!("Embedded · {name}"),
            Origin::File => file.path.display().to_string(),
            Origin::Download(_) => String::new(),
        };
        for label in file.sources {
            if !source.is_empty() {
                source.push_str(" · ");
            }
            source.push_str(&label);
        }
        let assessment = match file.result {
            Ok(a) => a,
            Err(err) => {
                let mut hint = targets::hint(&batch.reference, &file.path);
                if hint.chinese() {
                    // Only the text could tell its form.
                    hint = targets::Hint::Chinese;
                }
                unreadable.push((hint, format!("Cannot check {name} ({err}).")));
                previews.push(Preview {
                    source,
                    online: matches!(file.origin, Origin::Download(_)),
                    detail: err,
                    origin,
                    approval: None,
                    proposal: Proposal::Inspect,
                    cues: vec![],
                });
                readings.push(Reading::new(name_hint, std::iter::empty()));
                continue;
            }
        };
        let cues = assessment.cues.iter();
        let reading = Reading::new(name_hint, cues.map(|cue| (&cue.timing, cue.text.as_str())));
        let language = reading.label();
        let alignment = assessment.alignment();
        let timing = match alignment {
            Alignment::Unchanged => "No shift proposed".into(),
            Alignment::Offset(ms) => format!("Shift {ms:+} ms"),
            Alignment::Drift {
                scale_ppm,
                offset_ms,
            } => format!(
                "Speed {:.6}× · {offset_ms:+} ms",
                scale_ppm as f64 / 1_000_000.0
            ),
            Alignment::Parts => "Parts are off by different amounts".into(),
            Alignment::Review(reason) => reason.to_string(),
        };
        let mut detail = format!("{language} · {timing}");
        let review = assessment
            .review
            .as_ref()
            .filter(|review| review.source.is_some() && review.validate(&assessment.cues).is_ok());
        if let Some(source) = review.and_then(|review| review.source.as_deref()) {
            detail.push_str(&format!(" · Review timing · {source}"));
        }
        let local = file.origin == Origin::File;
        let within_reach = matches!(file.origin, Origin::Embedded(_))
            || (local && beside_video(&batch.reference, &file.path));
        let playable = within_reach && !assessment.needs_utf8;
        if alignment == Alignment::Unchanged && !playable {
            detail = format!(
                "{language} · The timing fits, but players {}",
                if within_reach {
                    "may show the wrong characters until the file is saved as UTF-8."
                } else {
                    "need it beside the video and named after it."
                }
            );
        }
        let cues = assessment
            .cues
            .iter()
            .enumerate()
            .map(|(index, cue)| {
                let original = cue.timing.clone();
                let proposed = match review {
                    Some(review) => review.preview(&assessment.cues, index),
                    None => assessment.proposed(index),
                };
                Line {
                    original,
                    proposed,
                    text: cue.text.clone(),
                }
            })
            .collect::<Vec<_>>();
        let incomplete =
            (cues.iter()).any(|line| line.proposed.as_ref().is_none_or(|range| range.is_empty()));
        let untimed = !forced
            && assessment.script.is_none()
            && (matches!(file.origin, Origin::Embedded(_))
                || !matches!(origin, Provenance::Unknown))
            && alignment != Alignment::Review(crate::ReviewReason::EpisodeMismatch)
            && (incomplete || matches!(alignment, Alignment::Review(_)));
        let proposal = match alignment {
            _ if forced || incomplete => Proposal::Inspect,
            Alignment::Unchanged if playable => Proposal::InSync,
            // Styled scripts are read-only.
            _ if assessment.script.is_some() => Proposal::Inspect,
            _ if matches!(origin, Provenance::Unknown) => Proposal::Inspect,
            Alignment::Unchanged if within_reach && assessment.needs_utf8 => Proposal::Encoded,
            Alignment::Unchanged => Proposal::Unchanged,
            Alignment::Offset(_) => Proposal::Offset,
            Alignment::Drift { .. } => Proposal::Drift,
            Alignment::Parts => Proposal::Matched,
            Alignment::Review(crate::ReviewReason::EpisodeMismatch) => Proposal::Inspect,
            Alignment::Review(_) if review.is_some() => Proposal::Sections,
            Alignment::Review(_) => Proposal::Inspect,
        };
        readings.push(Reading { untimed, ..reading });
        previews.push(Preview {
            online: matches!(file.origin, Origin::Download(_)),
            proposal,
            origin,
            approval: None,
            source,
            detail,
            cues,
        });
    }
    if let Some(lookup) = identity {
        for preview in &mut previews {
            if preview.proposal.can_save()
                && !matches!(preview.origin, Provenance::Unknown)
                && (preview
                    .origin
                    .path()
                    .is_some_and(|p| !Name::parse(p).matches_episode(lookup.episode))
                    || !targets
                        .iter()
                        .any(|target| preview.supports_target(&batch.reference, *target)))
            {
                preview.proposal = Proposal::Inspect;
            }
        }
    }
    super::verdict::merge_local_copies(&batch.reference, &mut previews, &mut readings);
    let hints: Vec<_> = unreadable.iter().map(|&(hint, _)| hint).collect();
    let guesses = assign_languages(&mut readings, &previews, targets, &hints);
    let results: Vec<_> = targets
        .iter()
        .map(|&target| {
            let video = &batch.reference;
            let (verdict, files) = judge(
                video,
                target,
                targets,
                &previews,
                &readings,
                identity.is_some(),
            );
            let settled = matches!(verdict, Verdict::InSync | Verdict::Fix(_));
            let mut gaps: Vec<_> = unreadable
                .iter()
                .filter(|(hint, _)| !settled && target.rank(hint).is_some())
                .map(|(_, reason)| Gap::File(reason.clone()))
                .collect();
            match kept.get(&target) {
                Some(earlier) => gaps.extend_from_slice(earlier),
                None => gaps.extend(batch.report.gap(target)),
            }
            let Some(&first) = files.first() else {
                let (verdict, detail) = if gaps.is_empty() {
                    (verdict, "No matching subtitle")
                } else {
                    (Verdict::Blocked, "Nothing found so far")
                };
                return Outcome {
                    target,
                    verdict,
                    files,
                    taken: [true; 2],
                    downloaded: false,
                    gaps,
                    guess: false,
                    untimed: vec![],
                    ai: false,
                    detail: detail.into(),
                };
            };
            gaps.retain(|gap| !matches!(gap, Gap::Listing(_)));
            let mut untimed: Vec<_> = (previews.iter().zip(&readings).enumerate())
                .filter(|_| matches!(verdict, Verdict::Review(Doubt::Timing | Doubt::Cut)))
                .filter(|(_, (file, reading))| {
                    reading.untimed && usable(file, video, target, identity)
                })
                .filter_map(|(i, (_, reading))| Some((reading.rank(target)?, i)))
                .collect();
            untimed.sort_unstable();
            let selected = &previews[first];
            let name = selected
                .origin
                .path()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
                .unwrap_or(&selected.source);
            Outcome {
                target,
                verdict,
                downloaded: files.iter().any(|&i| previews[i].downloaded()),
                gaps,
                guess: guesses.contains(&first)
                    || matches!(verdict, Verdict::Fix(_) | Verdict::Review(Doubt::Choice))
                        && files.iter().any(|&i| previews[i].unproven(video, target))
                    || verdict != Verdict::Review(Doubt::Script)
                        && readings[first].hint(target) == targets::Hint::Chinese,
                untimed: (untimed.into_iter())
                    .map(|(_, file)| Untimed {
                        file,
                        guess: guesses.contains(&file),
                    })
                    .collect(),
                ai: false,
                files,
                taken: [true; 2],
                detail: if verdict == Verdict::InSync && identity.is_none() {
                    format!(
                        "Available for playback. Verify the edition, language and timing · {name}"
                    )
                } else {
                    format!("Verify language and timing · {name}")
                },
            }
        })
        .collect();
    let keep_retry = if results.iter().any(|result| !result.gaps.is_empty()) {
        batch.report.forget_answers();
        source_summary.is_some()
    } else {
        batch.report.carry_tracks(|reading| {
            results.iter().any(|r| match r.verdict {
                Verdict::Missing => false,
                // The text in another form is all there is to show.
                Verdict::Review(Doubt::Only { found, .. }) => {
                    reading.text == targets::Hint::Tagged(found)
                }
                _ => reading.rank(r.target).is_some(),
            })
        });
        batch.report.downloaded()
    };
    let source_retry = keep_retry
        .then(|| serde_json::to_vec(&batch.report))
        .transpose()
        .map_err(|err| err.to_string())?;
    Ok(Report {
        revision: None,
        stamp,
        source_summary,
        source_retry,
        evidence: Ok(Checked {
            plex_edition: batch
                .report
                .edition
                .as_ref()
                .filter(|item| item.section != 0 && !item.server.is_empty())
                .map(serde_json::to_string)
                .transpose()
                .map_err(|e| e.to_string())?,
            audio,
            speech,
            results,
            previews,
        }),
    })
}

#[cfg(test)]
pub(crate) async fn run_pending(sources: Arc<LibrarySources>) -> Result<(), crate::Error> {
    for request in pending_requests().await? {
        request.check(sources.clone().into(), false).await?;
    }
    Ok(())
}
