use std::{
    collections::BTreeSet,
    num::NonZeroU16,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use laravel::{
    Application,
    container::Inject,
    db,
    queue::{self, Queueable, job},
};
use tokio::{
    sync::Notify,
    time::{Instant, timeout},
};

mod process;
use process::WorkerGroup;
pub(crate) use process::managed_worker_count;

use super::{
    Line, Outcome, Preview, Target, Verdict, inputs, path,
    publication::{Proposal, Provenance, Revision},
    targets,
    verdict::{assign_languages, judge},
};
use crate::{
    Alignment, Comparison, Evidence, Origin,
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
    loop {
        match app
            .scope(async || run_batch(&exe, &worker_lock).await)
            .await
        {
            Ok(Next::Idle) => {
                wake.notified().await;
                continue;
            }
            Ok(Next::Ready) => continue,
            Ok(Next::Backoff) => {}
            Err(err) => eprintln!("Cannot supervise library checks: {err}"),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn start_worker(exe: &Path, worker_lock: &Path) -> std::io::Result<WorkerGroup> {
    let count = super::check_limit()
        .await
        .and_then(worker_count)
        .map_err(std::io::Error::other)?;
    // Check lock file access before spawning another process.
    crate::worker_file(worker_lock)?;
    WorkerGroup::spawn(exe, count)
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
    async fn handle(self, sources: Inject<LibrarySources>) -> laravel::Result<()> {
        let Self { id, generation } = self;
        let pid = i64::from(std::process::id());
        let Some(row) = db::query!(
            "UPDATE editions SET state = 'checking', revision = NULL, worker_pid = {pid}
            WHERE id = {id} AND generation = {generation} AND state = 'queued' AND unavailable = 0
            AND id NOT IN (SELECT id FROM skipped_editions)
            RETURNING path, fingerprint, title, season, episode, ambiguous, source_retry, search_request,
            (SELECT path FROM library_roots WHERE id = editions.root_id) AS root,
            previews IS NOT NULL AS previous, (SELECT targets FROM preferences) AS targets"
        )
        .update_returning()
        .await?
        else {
            return Ok(());
        };

        let video = path(row.try_get("path")?);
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
            previous: row.try_get("previous")?,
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
                mut error,
            })) => {
                let Some(Checked {
                    plex_edition,
                    audio,
                    results,
                    previews,
                    speech,
                }) = evidence
                else {
                    // A decoder failure can leave usable downloads, but no new check.
                    db::query!(
                        "UPDATE editions SET state = 'blocked', fingerprint = {stamp}, error = {error},
                        source_summary = {source_summary}, source_retry = {source_retry}
                        WHERE id = {id} AND generation = {generation} AND state = 'checking'"
                    ).update().await?;
                    return Ok(());
                };
                // A partial search can add new candidates. Keep the previous check
                // only if replacing it would lose original cues for unchanged inputs.
                let keep = source.previous
                    && stamp == source.stamp
                    && error.is_some()
                    && self.lost_cues(&previews).await?;
                let results = serde_json::to_string(&results).map_err(std::io::Error::other)?;
                let has_download = previews.iter().any(Preview::downloaded);
                let previews = (!keep && !previews.is_empty())
                    .then(|| serde_json::to_vec(&previews))
                    .transpose()
                    .map_err(std::io::Error::other)?;
                if has_download
                    && let (Some(checked), Some(bytes), Some(lookup)) =
                        (&mut revision, &previews, &source.lookup)
                {
                    checked.download_digest = Some(
                        super::publication::download_digest(lookup, bytes, plex_edition.as_deref())
                            .map_err(std::io::Error::other)?,
                    );
                }
                let revision = revision
                    .map(|r| serde_json::to_string(&r))
                    .transpose()
                    .map_err(std::io::Error::other)?;
                if keep && let Some(reason) = &mut error {
                    reason.push_str(" Showing the previous check.");
                }
                let state = if error.is_some() { "blocked" } else { "done" };
                db::query!(
                    "UPDATE editions SET state = {state}, revision = {revision}, fingerprint = {stamp}, audio = {audio}, speech = {speech}, plex_edition = {plex_edition},
                    results = CASE WHEN {keep} THEN results ELSE {results} END,
                    previews = CASE WHEN {keep} THEN previews ELSE {previews} END, error = {error},
                    search_request = CASE WHEN {state} = 'blocked' THEN search_request END,
                    source_summary = {source_summary}, source_retry = {source_retry}
                    WHERE id = {id} AND generation = {generation} AND state = 'checking'"
                )
                .update()
                .await?;
            }
            Err(reason) => self.block(reason).await?,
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
        wait: Duration,
    ) -> laravel::Result<Option<services::Search<'a>>> {
        let Ok(search) = timeout(wait, sources.admit(path, lookup, request)).await else {
            return Ok(None);
        };
        // The earlier search can finish between two cancellation polls.
        if matches!(search, services::Search::Online { .. }) && !self.active().await? {
            return Ok(None);
        }
        Ok(Some(search))
    }

    // Waiting for an earlier provider search must not fail a valid check.
    // Only redispatch a still-current claim. No request has been sent yet.
    async fn defer(self) -> laravel::Result<()> {
        let Self { id, generation } = self;
        let pid = i64::from(std::process::id());
        if db::query!("UPDATE editions SET state = 'queued', worker_pid = NULL
            WHERE id = {id} AND generation = {generation} AND state = 'checking' AND worker_pid = {pid}")
            .update().await? > 0 {
            queue::bulk(vec![self]).await?;
        }
        Ok(())
    }

    async fn lost_cues(&self, current: &[Preview]) -> laravel::Result<bool> {
        let Self { id, generation } = *self;
        let Some(data) = db::query!(
            "SELECT previews FROM editions WHERE id = {id} AND generation = {generation}
            AND state = 'checking' AND previews IS NOT NULL"
        )
        .scalar::<Vec<u8>>()
        .await?
        else {
            return Ok(false);
        };
        let previous: Vec<Preview> =
            serde_json::from_slice(&data).map_err(std::io::Error::other)?;
        fn original(cue: &Line) -> (&std::ops::Range<u32>, &str) {
            (&cue.original, &cue.text)
        }
        Ok(previous.iter().any(|old| {
            !old.cues.is_empty()
                && !current.iter().any(|new| {
                    new.cues
                        .iter()
                        .map(original)
                        .eq(old.cues.iter().map(original))
                })
        }))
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
    previous: bool,
    video: PathBuf,
    stamp: Vec<u8>,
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
    pub(super) evidence: Option<Checked>,
    source_summary: Option<String>,
    source_retry: Option<Vec<u8>>,
    error: Option<String>,
}

async fn read_inputs(source: &Source) -> Result<(inputs::Inputs, Revision), String> {
    let root = source.root.clone();
    let path = source.video.clone();
    let (current, revision) = tokio::task::spawn_blocking(move || {
        let current = inputs::current(&path)?;
        let revision = Revision::capture(&root, &path, &current)?;
        Ok::<_, std::io::Error>((current, revision))
    })
    .await
    .map_err(|err| err.to_string())?
    .map_err(|err| format!("Cannot read media. Reconnect the folder or rescan ({err})."))?;
    inputs::check_sources(&source.stamp, &current, inputs::VideoPolicy::RequireMatch)?;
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
        let (inputs, revision) = read_inputs(source).await?;
        let video = video::probe(source.video.clone(), inputs.candidates).await?;
        Ok::<_, String>((inputs.stamp, revision, video))
    })
    .await
    .map_err(timed_out)??;
    let remaining = active_budget.saturating_sub(started.elapsed());
    if let Some(request) = source.request
        && (!targets.contains(&request.target) || stamp != source.stamp)
    {
        return Err("Search inputs changed. Check this edition again.".into());
    }
    let Some(search) = claim
        .admit(
            sources,
            &source.video,
            source.lookup.as_ref(),
            source.request,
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
    let unchanged = stamp == source.stamp;
    let retry = source.retry.as_deref().filter(|_| unchanged);
    let inputs =
        serde_json::to_vec(&(&revision, &source.lookup, targets)).map_err(|e| e.to_string())?;
    let search = search
        .run(&languages, super::publication::sha256(&inputs), retry)
        .await;
    let analysis = video::analyze_if_needed(video, &search).await;
    let selected = targets.to_vec();
    let lookup = source.lookup.clone();
    let mut report = tokio::task::spawn_blocking(move || match analysis {
        Ok(mut batch) => {
            batch.attach(search);
            summarize(batch, audio, &selected, stamp, lookup.as_ref())
        }
        Err(error) if !search.attempts.is_empty() => Ok(Report {
            revision: None,
            stamp,
            evidence: None,
            error: Some(error),
            source_summary: Some(search.summary()),
            source_retry: Some(serde_json::to_vec(&search).map_err(|err| err.to_string())?),
        }),
        Err(error) => Err(error),
    })
    .await
    .map_err(|err| err.to_string())??;
    if read_inputs(source).await?.1 != revision {
        return Err("Video or subtitle files changed during the check. Retry the check.".into());
    }
    // Older cues can survive a decoder failure and multiple partial retries.
    // Only bind an entirely successful comparison to its own input bytes.
    if report.error.is_none() && source.lookup.is_some() {
        report.revision = Some(revision);
    }
    Ok(report)
}

fn beside_video(video: &Path, subtitle: &Path) -> bool {
    let (Some(video_name), Some(name)) = (video.file_stem(), subtitle.file_stem()) else {
        return false;
    };
    video.parent() == subtitle.parent()
        && name
            .as_encoded_bytes()
            .strip_prefix(video_name.as_encoded_bytes())
            .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(b"."))
}

pub(super) fn summarize(
    mut batch: Comparison,
    audio: String,
    targets: &[Target],
    stamp: Vec<u8>,
    identity: Option<&Lookup>,
) -> Result<Report, String> {
    let speech = batch.speech_levels();
    let mut previews = vec![];
    let mut tags = vec![];
    let source_summary = batch.searched().then(|| batch.source_summary());
    let incomplete = batch.report.attempts.iter().any(|a| a.result.is_err());
    let mut error = None;
    for file in batch.candidates {
        let origin = Provenance::checked(file.origin, file.path.clone(), &batch.report);
        let tag = match file.origin {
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
        tags.push(tag);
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
        let language = tag.label();
        let assessment = match file.result {
            Ok(a) => a,
            Err(err) => {
                error = Some(format!("Cannot check {name} ({err})"));
                previews.push(Preview {
                    source,
                    detail: err,
                    origin: Provenance::Unknown,
                    approval: None,
                    proposal: Proposal::Inspect,
                    cues: vec![],
                });
                continue;
            }
        };
        let forced = tag == targets::Hint::Forced;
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
            Alignment::Review(reason) => reason.to_string(),
        };
        let mut detail = format!("Tag · {language} · {timing}");
        let mut conflict = None;
        if let Ok(evidence @ Evidence::Speech(fit)) = assessment.timing {
            if let Some((line, discrepancy)) = evidence.disputed_boundary() {
                conflict = Some(line);
                detail = match discrepancy {
                    Some(ms) => format!(
                        "{language} · Line {line} differs from speech by {ms} ms after the proposed adjustment."
                    ),
                    None => format!(
                        "{language} · Line {line} has no distinct speech boundaries. Check this estimate in the video."
                    ),
                };
            } else {
                detail.push_str(&format!(
                    " · {} sections · max section lag {} ms",
                    fit.sections, fit.max_lag_ms
                ));
            }
        }
        let review = assessment
            .review
            .as_ref()
            .filter(|review| review.source.is_some() && review.validate(&assessment.cues).is_ok());
        if let Some(source) = review.and_then(|review| review.source.as_deref()) {
            detail.push_str(&format!(" · Review timing · {source}"));
        }
        let local = file.origin == Origin::File;
        let playable = matches!(file.origin, Origin::Embedded(_))
            || (local && beside_video(&batch.reference, &file.path));
        let cues = assessment
            .cues
            .iter()
            .enumerate()
            .map(|(index, cue)| {
                let original = cue.timing.clone();
                let proposed = match review {
                    Some(review) => review.preview(&assessment.cues, index),
                    None => alignment
                        .map_ms(original.start)
                        .zip(alignment.map_ms(original.end))
                        .map(|(start, end)| start..end),
                };
                Line {
                    original,
                    proposed,
                    text: cue.text.clone(),
                }
            })
            .collect::<Vec<_>>();
        let proposal = match alignment {
            _ if forced || assessment.script.is_some() => Proposal::Inspect,
            _ if cues
                .iter()
                .any(|line| line.proposed.as_ref().is_none_or(|range| range.is_empty())) =>
            {
                Proposal::Inspect
            }
            _ if let Some(line) = conflict => Proposal::Conflict(line),
            Alignment::Unchanged if playable => Proposal::InSync,
            _ if matches!(origin, Provenance::Unknown) => Proposal::Inspect,
            Alignment::Unchanged => Proposal::Unchanged,
            Alignment::Offset(_) => Proposal::Offset,
            Alignment::Drift { .. } => Proposal::Drift,
            Alignment::Review(crate::ReviewReason::EpisodeMismatch) => Proposal::Inspect,
            Alignment::Review(_) if review.is_some() => Proposal::Sections,
            Alignment::Review(_) => Proposal::Inspect,
        };
        previews.push(Preview {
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
            if (preview.proposal.can_save() || matches!(preview.proposal, Proposal::Conflict(_)))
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
    super::verdict::merge_local_copies(&batch.reference, &mut previews, &mut tags);
    assign_languages(&mut tags, &previews, targets);
    let mut results: Vec<_> = targets
        .iter()
        .map(|&target| {
            let video = &batch.reference;
            let (verdict, files) = judge(video, target, &previews, &tags, identity.is_some());
            let Some(&first) = files.first() else {
                return Outcome {
                    target,
                    verdict,
                    files,
                    name_taken: false,
                    downloaded: false,
                    detail: "No matching subtitle".into(),
                };
            };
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
                files,
                name_taken: previews
                    .iter()
                    .any(|file| file.occupies_destination(video, target)),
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
    if incomplete {
        error.get_or_insert_with(|| "Subtitle search incomplete. Check source details.".into());
    } else if error.is_none() {
        let missing: BTreeSet<_> = results
            .iter()
            .filter(|result| result.verdict == Verdict::Missing)
            .flat_map(|result| result.target.languages())
            .filter_map(|lang| lang.split('-').next())
            .collect();
        if batch.report.attempts.iter().any(|a| {
            matches!(a.result, Ok(services::Outcome::Listings(_)))
                && missing.contains(a.language.as_str())
        }) {
            error = Some(
                "Plex offers are listings only. Add a text subtitle or try a direct provider."
                    .into(),
            );
            batch.report.retry_listings(&missing);
        }
    }
    if error.is_some() {
        results.retain(|result| result.verdict != Verdict::Missing);
    }
    let keep_retry = if error.is_some() {
        source_summary.is_some()
    } else if results
        .iter()
        .any(|result| result.verdict == Verdict::Missing)
    {
        batch.report.carry_tracks(|hint| {
            results
                .iter()
                .any(|r| r.verdict != Verdict::Missing && r.target.rank(&hint).is_some())
        });
        batch.report.downloaded()
    } else {
        false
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
        error,
        evidence: Some(Checked {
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
        request.handle(sources.clone().into()).await?;
    }
    Ok(())
}
