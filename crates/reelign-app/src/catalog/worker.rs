use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use laravel::{
    Application, db,
    queue::{self, Queueable, job},
};
use tokio::{process::Command, sync::Notify};

use super::{Line, Preview, Target, Verdict, inputs, path, targets};
use crate::{Alignment, Comparison, Evidence, video};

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
        // Avoid starting more processes until the worker can open its lock again.
        let child = crate::worker_file(&worker_lock).and_then(|_| {
            Command::new(&exe)
                .args(["queue:work", "--stop-when-empty"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .kill_on_drop(true)
                .spawn()
        });
        let result = match child {
            Ok(mut child) => {
                let pid = child.id().map(i64::from);
                let reason = match child.wait().await {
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
    Ok(())
}

#[job(timeout = 40.minutes())]
impl CheckEdition {
    async fn handle(self) -> laravel::Result<()> {
        let Self { id, generation } = self;
        let pid = i64::from(std::process::id());
        let Some(row) = db::query!(
            "UPDATE editions SET state = 'checking', worker_pid = {pid}
            WHERE id = {id} AND generation = {generation} AND state = 'queued' AND unavailable = 0
            RETURNING path, fingerprint, previews IS NOT NULL AS previous, (SELECT targets FROM preferences) AS targets"
        )
        .update_returning()
        .await?
        else {
            return Ok(());
        };

        let source = Source {
            previous: row.try_get("previous")?,
            video: path(row.try_get("path")?),
            stamp: row.try_get("fingerprint")?,
        };
        let targets = row.try_get::<String>("targets")?;
        let targets =
            serde_json::from_str::<Vec<Target>>(&targets).map_err(std::io::Error::other)?;
        let check = analyze(&source, &targets);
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
                stamp,
                audio,
                results,
                previews,
                error,
            }) => {
                let state = if error.is_some() { "blocked" } else { "done" };
                db::query!(
                    "UPDATE editions SET state = {state}, fingerprint = {stamp}, audio = {audio},
                    results = {results}, previews = {previews}, error = {error}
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

struct Source {
    previous: bool,
    video: PathBuf,
    stamp: Vec<u8>,
}

struct Report {
    stamp: Vec<u8>,
    audio: String,
    results: String,
    previews: Option<Vec<u8>>,
    error: Option<String>,
}

async fn read_inputs(source: &Source) -> Result<inputs::Inputs, String> {
    let path = source.video.clone();
    let current = tokio::task::spawn_blocking(move || inputs::current(&path))
        .await
        .map_err(|err| err.to_string())?
        .map_err(|err| format!("Cannot read media. Reconnect the folder or rescan ({err})."))?;
    inputs::check_sources(
        &source.stamp,
        &current.stamp,
        inputs::VideoPolicy::RequireMatch,
    )?;
    Ok(current)
}

async fn analyze(source: &Source, targets: &[Target]) -> Result<Report, String> {
    let inputs::Inputs { stamp, candidates } = read_inputs(source).await?;
    let video = video::probe(source.video.clone(), candidates).await?;
    let audio = video.audio_label();
    let batch = if video.found_count() == 0 {
        Comparison {
            reference: source.video.clone(),
            candidates: vec![],
        }
    } else {
        let nearby = video.nearby().to_vec();
        video::analyze(video, nearby).await?
    };
    if read_inputs(source).await?.stamp != stamp {
        return Err("Video or subtitle files changed during the check. Retry the check.".into());
    }
    let report = summarize(batch, audio, targets, stamp)?;
    // A retry must not splice evidence by display name or by comparison rank.
    if source.previous
        && source.stamp == report.stamp
        && let Some(error) = &report.error
    {
        return Err(format!("{error} Showing the previous check."));
    }
    Ok(report)
}

fn summarize(
    batch: Comparison,
    audio: String,
    targets: &[Target],
    stamp: Vec<u8>,
) -> Result<Report, String> {
    let mut previews = vec![];
    let mut hints = vec![];
    let mut error = None;
    for file in batch.candidates {
        let tag = targets::hint(&batch.reference, &file.path);
        let name = file
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let source = if file.embedded {
            format!("Embedded · {name}")
        } else {
            file.path.display().to_string()
        };
        let language = tag.label();
        let assessment = match file.result {
            Ok(a) => a,
            Err(err) => {
                error = Some(format!("Cannot check {name} ({err})"));
                previews.push(Preview {
                    source,
                    detail: err,
                    cues: vec![],
                });
                continue;
            }
        };
        hints.push((tag, name));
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
            .collect();
        previews.push(Preview {
            source,
            detail,
            cues,
        });
    }
    let results: Vec<_> = targets
        .iter()
        .map(|target| target.outcome(&hints))
        .filter(|result| error.is_none() || result.verdict != Verdict::Missing)
        .collect();
    Ok(Report {
        stamp,
        audio,
        error,
        results: serde_json::to_string(&results).map_err(|err| err.to_string())?,
        previews: (!previews.is_empty())
            .then(|| serde_json::to_vec(&previews))
            .transpose()
            .map_err(|err| err.to_string())?,
    })
}
