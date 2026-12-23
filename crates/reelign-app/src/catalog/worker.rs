use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use laravel::{
    Application,
    container::Inject,
    db,
    queue::{self, Queueable, job},
};
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::{
    process::{Child, Command},
    sync::Notify,
};

use super::{
    Line, Preview, Target, Verdict, inputs, path,
    publication::{Proposal, Revision},
    targets,
};
use crate::{
    Alignment, Comparison, Evidence, Origin,
    discovery::Name,
    services::{self, LibrarySources, Lookup},
    video,
};

#[cfg(test)]
mod tests;

#[derive(Queueable, db::FromRow)]
struct CheckEdition {
    id: i64,
    generation: i64,
}

// The exclusive worker owns this queue. Rebuild it from committed requests so a crash
// between committing a batch and dispatching it, or after reserving a job, loses no work.
pub(crate) async fn prepare_worker() -> laravel::Result<()> {
    db::query!("DELETE FROM jobs WHERE queue = 'media'")
        .delete()
        .await?;
    db::query!("UPDATE editions SET state = 'queued' WHERE state = 'checking'")
        .update()
        .await?;
    let jobs = db::query!(
        "SELECT id, generation FROM editions WHERE state = 'queued' AND unavailable = 0 ORDER BY id"
    )
    .select_as::<CheckEdition>()
    .await?;
    if !jobs.is_empty() {
        queue::bulk(jobs).await?;
    }
    Ok(())
}

#[derive(db::FromRow, PartialEq, Eq)]
struct Pending {
    id: i64,
    generation: i64,
    checking: bool,
}

async fn pending_requests() -> laravel::Result<Vec<Pending>> {
    db::query!(
        "SELECT id, generation, state = 'checking' AS checking FROM editions
        WHERE unavailable = 0 AND state IN ('queued','checking') ORDER BY id"
    )
    .select_as::<Pending>()
    .await
}

// Quitting drops the supervisor. Killing just the worker would orphan its media
// tools, which could still be reading files when the desktop resumes the queue.
struct WorkerGroup(Child);

impl Drop for WorkerGroup {
    fn drop(&mut self) {
        // After wait has reaped the child, its PID may be reused. Never signal it.
        if let Some(id) = self.0.id()
            && let Ok(raw) = i32::try_from(id)
            && let Some(group) = Pid::from_raw(raw)
        {
            let _ = kill_process_group(group, Signal::KILL);
        }
    }
}

fn worker_command(exe: &Path, count: i64) -> Result<Command, crate::Error> {
    let count = count.to_string();
    crate::parse_check_limit(&count)?;
    let mut command = Command::new(exe);
    command
        .args(["queue:work", "--stop-when-empty", "--concurrency", &count])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    Ok(command)
}

pub(crate) async fn supervise(
    app: Application,
    exe: PathBuf,
    worker_lock: PathBuf,
    wake: Arc<Notify>,
) {
    let mut stalled = Vec::new();
    loop {
        let pending = match app.scope(async || pending_requests().await).await {
            Ok(requests) if !requests.is_empty() => requests,
            Ok(_) => {
                stalled.clear();
                wake.notified().await;
                continue;
            }
            Err(err) => {
                eprintln!("Cannot load queued checks: {err}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        // Snapshot the setting only at launch. An active worker drains its own batch.
        let command = app
            .scope(async || super::check_limit(None).await)
            .await
            .and_then(|count| worker_command(&exe, count));
        let mut command = match command {
            Ok(command) => command,
            Err(err) => {
                eprintln!("Cannot start library checks: {err}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        // Avoid starting more processes until the worker can open its lock again.
        let child = crate::worker_file(&worker_lock)
            .and_then(|_| command.spawn())
            .map(WorkerGroup);
        let result = match child {
            Ok(mut child) => {
                let pid = child.0.id().map(i64::from);
                let reason = match child.0.wait().await {
                    Ok(status) if status.success() => {
                        stalled.clear();
                        continue;
                    }
                    Ok(status) if status.code() == Some(75) => {
                        stalled.clear();
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                    Ok(status) => format!("Worker stopped ({status}). Retry the check."),
                    Err(err) => format!("Cannot monitor worker ({err}). Retry the check."),
                };
                app.scope(async || {
                    // Retry a claimless exit once. Never charge a stale failure to a new batch.
                    if block_claims(pid, &reason).await? > 0 {
                        stalled.clear();
                    } else if stalled == pending {
                        block_launch(&worker_lock, &pending, &reason).await?;
                        stalled.clear();
                    } else {
                        stalled = pending;
                    }
                    Ok::<_, laravel::Error>(())
                })
                .await
            }
            Err(err) => {
                let reason = format!("Cannot start worker ({err}). Retry the check.");
                app.scope(async || block_launch(&worker_lock, &pending, &reason).await)
                    .await
            }
        };
        if let Err(err) = result {
            eprintln!("Cannot report a worker failure: {err}");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn block_claims(pid: Option<i64>, error: &str) -> laravel::Result<u64> {
    db::query!(
        "UPDATE editions SET state = 'blocked', error = {error}
         WHERE state = 'checking' AND worker_pid = {pid}"
    )
    .update()
    .await
}

async fn block_launch(lock_path: &Path, pending: &[Pending], error: &str) -> laravel::Result<()> {
    // A different window may still be running its worker. Only the lock owner can
    // recover a claim left behind by a process which died before this launch.
    let lock = std::fs::File::open(lock_path).or_else(|_| crate::worker_file(lock_path));
    let (guard, reason) = match lock.and_then(crate::try_lock) {
        Ok(Some(guard)) => (Some(guard), error.to_owned()),
        Ok(None) => return Ok(()),
        Err(err) => (
            None,
            format!("Cannot access worker lock ({err}). Restore access and retry."),
        ),
    };
    let owns_queue = guard.is_some();
    let mut tx = db::begin().await?;
    for &Pending { id, generation, .. } in pending {
        db::query!(
            tx,
            "UPDATE editions SET state = 'blocked', error = {reason}
            WHERE id = {id} AND generation = {generation} AND unavailable = 0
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

#[job(timeout = 40.minutes())]
impl CheckEdition {
    async fn handle(self, sources: Inject<LibrarySources>) -> laravel::Result<()> {
        let Self { id, generation } = self;
        let pid = i64::from(std::process::id());
        let Some(row) = db::query!(
            "UPDATE editions SET state = 'checking', revision = NULL, worker_pid = {pid}
            WHERE id = {id} AND generation = {generation} AND state = 'queued' AND unavailable = 0
            RETURNING path, fingerprint, title, season, episode, ambiguous, source_retry,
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
            previous: row.try_get("previous")?,
            video,
            stamp: row.try_get("fingerprint")?,
        };
        let targets = row.try_get::<String>("targets")?;
        let targets =
            serde_json::from_str::<Vec<Target>>(&targets).map_err(std::io::Error::other)?;
        let check = analyze(&source, &targets, &sources);
        tokio::pin!(check);
        let outcome = loop {
            tokio::select! {
                done = &mut check => break done,
                _ = tokio::time::sleep(Duration::from_millis(250)) => {
                    if db::query!("SELECT 1 FROM editions WHERE id = {id} AND generation = {generation}
                        AND state = 'checking'").scalar::<i64>().await?.is_none() {
                        return Ok(());
                    }
                }
            }
        };
        match outcome {
            Ok(Report {
                revision,
                stamp,
                evidence,
                source_summary,
                source_retry,
                mut error,
            }) => {
                let Some(Checked {
                    plex_edition,
                    audio,
                    results,
                    previews,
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
                let previews = (!keep && !previews.is_empty())
                    .then(|| serde_json::to_vec(&previews))
                    .transpose()
                    .map_err(std::io::Error::other)?;
                if keep && let Some(reason) = &mut error {
                    reason.push_str(" Showing the previous check.");
                }
                let state = if error.is_some() { "blocked" } else { "done" };
                db::query!(
                    "UPDATE editions SET state = {state}, revision = {revision}, fingerprint = {stamp}, audio = {audio}, plex_edition = {plex_edition},
                    results = CASE WHEN {keep} THEN results ELSE {results} END,
                    previews = CASE WHEN {keep} THEN previews ELSE {previews} END, error = {error},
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
            WHERE id = {id} AND generation = {generation} AND state IN ('checking', 'queued')"
        )
        .update()
        .await?;
        Ok(())
    }
}

fn identity(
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
    previous: bool,
    video: PathBuf,
    stamp: Vec<u8>,
}

pub(super) struct Checked {
    plex_edition: Option<String>,
    audio: String,
    results: String,
    pub(super) previews: Vec<Preview>,
}

pub(super) struct Report {
    revision: Option<String>,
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
    source: &Source,
    targets: &[Target],
    sources: &LibrarySources,
) -> Result<Report, String> {
    let (
        inputs::Inputs {
            stamp, candidates, ..
        },
        revision,
    ) = read_inputs(source).await?;
    let video = video::probe(source.video.clone(), candidates).await?;
    let audio = video.audio_label();
    let languages = targets
        .iter()
        .flat_map(|target| target.languages())
        .map(|s| s.to_string())
        .collect();
    let unchanged = stamp == source.stamp;
    let retry = source.retry.as_deref().filter(|_| unchanged);
    let search = sources
        .search(&source.video, source.lookup.as_ref(), &languages, retry)
        .await;
    let analysis = video::analyze_if_needed(video, &search).await;
    let selected = targets.to_vec();
    let mut report = tokio::task::spawn_blocking(move || match analysis {
        Ok(mut batch) => {
            batch.attach(search);
            summarize(batch, audio, &selected, stamp)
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
    if report.error.is_none()
        && let Some(lookup) = &source.lookup
        && let Some(checked) = &mut report.evidence
    {
        for preview in &mut checked.previews {
            if preview.proposal.can_save()
                && (!Name::parse(&path(preview.origin.clone())).matches_episode(lookup.episode)
                    || !targets
                        .iter()
                        .any(|target| preview.supports_target(&source.video, *target)))
            {
                preview.proposal = Proposal::Inspect;
            }
        }
        report.revision = Some(serde_json::to_string(&revision).map_err(|e| e.to_string())?);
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
) -> Result<Report, String> {
    let mut previews = vec![];
    let mut hints = vec![];
    let source_summary = batch.searched().then(|| batch.source_summary());
    let incomplete = batch.report.attempts.iter().any(|a| a.result.is_err());
    let mut error = None;
    for file in batch.candidates {
        let tag = targets::hint(&batch.reference, &file.path);
        let name = file
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let mut source = match file.origin {
            Origin::Embedded(_) => format!("Embedded · {name}"),
            Origin::File => file.path.display().to_string(),
            Origin::Download => String::new(),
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
                    origin: vec![],
                    approval: None,
                    proposal: Proposal::Inspect,
                    cues: vec![],
                });
                continue;
            }
        };
        let forced = tag == targets::Hint::Forced;
        if file.origin != Origin::Download {
            hints.push((tag, name));
        }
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
        if let Ok(Evidence::Speech(fit)) = assessment.timing {
            detail.push_str(&format!(
                " · {} sections · max lag {} ms",
                fit.sections, fit.max_lag_ms
            ));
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
            Alignment::Unchanged if playable => Proposal::InSync,
            _ if !local => Proposal::Inspect,
            Alignment::Unchanged => Proposal::Unchanged,
            Alignment::Offset(_) => Proposal::Offset,
            Alignment::Drift { .. } => Proposal::Drift,
            Alignment::Review(crate::ReviewReason::EpisodeMismatch) => Proposal::Inspect,
            Alignment::Review(_) if review.is_some() => Proposal::Sections,
            Alignment::Review(_) => Proposal::Inspect,
        };
        previews.push(Preview {
            proposal,
            origin: if local {
                file.path.into_os_string().into_encoded_bytes()
            } else {
                vec![]
            },
            approval: None,
            source,
            detail,
            cues,
        });
    }
    // Identical text can carry different language tags at each source.
    for attempt in &batch.report.attempts {
        if let Ok(services::Outcome::Track(track)) = &attempt.result {
            let tag = if track.bilingual {
                targets::Hint::Tagged(Target::Bilingual)
            } else {
                targets::language_hint(&track.language.to_lowercase())
            };
            hints.push((tag, track.label(attempt.source)));
        }
    }
    let mut results: Vec<_> = targets
        .iter()
        .map(|target| target.outcome(&hints))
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
    let source_retry = (error.is_some() && source_summary.is_some())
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
            results: serde_json::to_string(&results).map_err(|err| err.to_string())?,
            previews,
        }),
    })
}
