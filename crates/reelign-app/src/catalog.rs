mod ai;
mod inputs;
mod model;
mod publication;
pub(super) mod scan;
mod series;
pub(super) mod targets;
mod verdict;
mod worker;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
    sync::atomic::Ordering,
    time::Duration,
};

use laravel::{Application, db};
use reelign_core::{EditionState, LibraryRoot};

use super::{Error, Snapshot};
pub(crate) use ai::{Lane, supervise as supervise_ai};
pub use model::{
    AiTiming, Catalog, Change, Command, Doubt, Edition, Episode, Fix, Gap, Inspection, Item, Line,
    Needs, Outcome, Place, Preview, Problem, Question, Untimed, Verdict,
};
pub(crate) use publication::marked;
pub use publication::{Approval, Proposal, Publication, Save, SaveState};
pub use series::{Series, Shared};
pub use targets::Target;
#[cfg(test)]
pub(crate) use worker::run_pending;
pub(crate) use worker::{
    WorkerGroup, end_with_desktop, managed_worker_count, prepare_worker, supervise,
};

// Increment when the interpretation of stored results or cue timing changes.
const CHECK_VERSION: i64 = 12;
const LOCAL_PREVIEW_VERSION: i64 = 2;

/// `unavailable` of a title whose folder was not there when its check was due. It goes on once
/// the folder is back. A file that the last scan did not find has 1 and needs another scan.
const AWAY: i64 = 2;

pub(super) async fn set_check_limit(count: std::num::NonZeroU16) -> Result<(), Error> {
    let count = count.get();
    if db::query!("UPDATE preferences SET check_limit = {count} WHERE id = 1")
        .update()
        .await?
        == 0
    {
        return Err(Error::Invalid("No library preferences found."));
    }
    Ok(())
}

pub(super) async fn check_limit() -> Result<i64, Error> {
    db::query!("SELECT check_limit FROM preferences WHERE id = 1")
        .scalar::<i64>()
        .await?
        .ok_or(Error::Invalid("No library preferences found."))
}

pub(super) async fn refresh_version() -> laravel::Result<()> {
    let mut tx = db::begin().await?;
    let before = tx
        .query("SELECT check_version FROM preferences")
        .scalar::<i64>()
        .await?
        .unwrap_or_default();
    let preserve = before >= LOCAL_PREVIEW_VERSION;
    // Previews from before version 12 can hold a proposal that no longer exists.
    let gone = r#""proposal":{"Conflict":"#;
    if db::query!(
        tx,
        "UPDATE preferences SET check_version = {CHECK_VERSION}
        WHERE check_version != {CHECK_VERSION}"
    )
    .update()
    .await?
        > 0
    {
        db::query!(
            tx,
            "UPDATE editions SET generation = generation + 1, revision = NULL, error = NULL,
            audio = CASE WHEN {preserve} THEN audio END, results = NULL,
            has_preview = CASE WHEN {before} >= 12 THEN has_preview
                ELSE {preserve} AND has_preview AND NOT EXISTS (SELECT 1 FROM evidence
                    WHERE edition_id = editions.id AND instr(previews, {gone})) END,
            has_source_retry = 0, search_request = NULL, source_summary = NULL,
            state = CASE WHEN state IN ('queued','checking') THEN 'queued'
                WHEN state = 'paused' THEN 'paused' ELSE 'idle' END",
        )
        .update()
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub(super) async fn execute(command: Command) -> Snapshot {
    let client = matches!(command, Command::Publish { .. } | Command::RetryRefresh(_))
        .then(|| publication::configured(&laravel::config().app.base_path))
        .flatten();
    execute_with(
        command,
        client
            .as_ref()
            .map(|client| client as &dyn publication::Plex),
    )
    .await
}

async fn execute_with(command: Command, plex: Option<&dyn publication::Plex>) -> Snapshot {
    match command {
        Command::List => {}
        Command::Add(paths) => {
            scan::FOUND.store(0, Ordering::Relaxed);
            add_folders(paths).await?;
        }
        Command::Rescan(id) => {
            scan::FOUND.store(0, Ordering::Relaxed);
            let root = roots()
                .await?
                .into_iter()
                .find(|root| root.id == id)
                .ok_or(Error::Invalid("This folder is no longer in the library."))?;
            reconcile(root.path).await?;
        }
        Command::Forget(id) => {
            db::query!("DELETE FROM library_roots WHERE id = {id}")
                .delete()
                .await?;
        }
        Command::RemoveUnavailable(ids) => {
            let mut tx = db::begin().await?;
            for id in ids {
                db::query!(
                    tx,
                    "DELETE FROM editions WHERE id = {id} AND unavailable = 1
                     AND NOT EXISTS (SELECT 1 FROM publications WHERE edition_id={id}
                     AND state IN ('writing','undoing','saved','unverified','backup'))"
                )
                .delete()
                .await?;
            }
            tx.commit().await?;
        }
        Command::Targets(mut targets) => {
            if targets.is_empty() {
                return Err(Error::Invalid("Choose at least one target."));
            }
            targets.sort();
            targets.dedup();
            let json = serde_json::to_string(&targets)?;
            let mut tx = db::begin().await?;
            if db::query!(
                tx,
                "UPDATE preferences SET targets = {json}
                WHERE targets != {json}"
            )
            .update()
            .await?
                > 0
            {
                tx.query(
                    "UPDATE editions SET generation = generation + 1, revision = NULL, state = 'idle',
                    error = NULL, results = NULL, search_request = NULL, source_summary = NULL",
                )
                .update()
                .await?;
            }
            tx.commit().await?;
        }
        Command::Check { editions, recheck } => check(editions, recheck, false).await?,
        Command::AskAgain(editions) => check(editions, true, true).await?,
        Command::Search(Question {
            edition,
            generation,
            target,
        }) => {
            let target = target.ok_or(Error::Invalid("Choose a language to search for."))?;
            let request = serde_json::to_string(&crate::services::SearchRequest {
                target,
                revision: crate::services::config::revision(&laravel::config().app.base_path),
            })?;
            if db::query!(
                "UPDATE editions SET state = 'queued', generation = generation + 1,
                revision = NULL, error = NULL, search_request = {request}
                WHERE id = {edition} AND generation = {generation} AND unavailable = 0
                AND NOT EXISTS (SELECT 1 FROM skipped_titles WHERE id = {edition})
                AND ((state = 'done' AND EXISTS (SELECT 1 FROM json_each(results)
                    WHERE value ->> '$.target' = json_extract({request}, '$.target')
                    AND (value ->> '$.verdict' = 'Missing' OR value ->> '$.gaps[0]' IS NOT NULL OR ai = 'failed'
                        OR value ->> '$.verdict.Review.Only' IS NOT NULL)))
                OR (state = 'blocked' AND json_extract(search_request, '$.target') = json_extract({request}, '$.target')))"
            ).update().await? == 0 {
                return Err(Error::Invalid("This search is stale. Check the edition again."));
            }
        }
        Command::Publish(fixes) => {
            each(fixes.into_iter().map(|fix| publication::publish(fix, plex))).await?;
        }
        Command::Undo(ids) => each(ids.into_iter().map(publication::undo)).await?,
        Command::Leave(questions) => {
            let mut tx = db::begin().await?;
            for Question {
                edition,
                generation,
                target,
            } in questions
            {
                let target = target.map(|t| serde_json::to_string(&t)).transpose()?;
                db::query!(
                    tx,
                    "INSERT OR REPLACE INTO left_as_is (edition_id, generation, target)
                    SELECT id, generation, {target} FROM editions
                    WHERE id = {edition} AND generation = {generation}"
                )
                .insert()
                .await?;
            }
            tx.commit().await?;
        }
        Command::Reopen(questions) => {
            let mut tx = db::begin().await?;
            for Question {
                edition,
                generation,
                target,
            } in questions
            {
                let target = target.map(|t| serde_json::to_string(&t)).transpose()?;
                db::query!(
                    tx,
                    "DELETE FROM left_as_is WHERE edition_id = {edition}
                    AND generation = {generation} AND target IS {target}"
                )
                .delete()
                .await?;
            }
            tx.commit().await?;
        }
        Command::Need(answers) => {
            let mut tx = db::begin().await?;
            for (id, needs) in answers {
                let needs = serde_json::to_string(&needs)?;
                db::query!(tx, "UPDATE editions SET needs = {needs} WHERE id = {id}")
                    .update()
                    .await?;
            }
            // The worker drops a claim of an older generation.
            tx.query(
                "UPDATE editions SET state = 'queued', generation = generation + 1
                WHERE state = 'checking' AND id IN (SELECT id FROM skipped_titles)",
            )
            .update()
            .await?;
            tx.commit().await?;
        }
        Command::GroupFilms { series, together } => {
            let key = scan::series_key(&series);
            if together {
                db::query!("DELETE FROM separate_films WHERE series = {key}")
                    .delete()
                    .await?;
            } else {
                db::query!("INSERT OR IGNORE INTO separate_films (series) VALUES ({key})")
                    .insert()
                    .await?;
            }
        }
        Command::RetryRefresh(id) => publication::retry_refresh(id, plex).await?,
        Command::Recover(id) => publication::recover(id).await?,
        Command::Cancel => {
            db::query!(
                "UPDATE editions SET state = 'paused', generation = generation + 1
                WHERE state IN ('queued', 'checking')"
            )
            .update()
            .await?;
            ai::pause().await?;
        }
        Command::Resume => {
            db::query!("UPDATE editions SET state = 'queued' WHERE state = 'paused'")
                .update()
                .await?;
            ai::resume().await?;
        }
        Command::StartAi => ai::start().await?,
    }
    snapshot().await
}

/// Give back the space of removed titles, also of those that an earlier run of the app left.
pub(crate) async fn clear_removed(app: Application) {
    loop {
        if let Err(error) = app.scope(delete_removed_texts).await {
            eprintln!("Cannot delete the texts of removed titles: {error}");
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// To delete a row, SQLite reads all of it. For the texts of a large folder, a slow disk needs much
/// longer than the 5 seconds that others wait for a write to end. So the titles go first, and
/// their texts follow here, a few at a time and read before the write. More titles can go in
/// between, so the write keeps to the list that was read.
pub(super) async fn delete_removed_texts() -> laravel::Result<()> {
    while let Some(titles) = db::query!(
        "SELECT json_group_array(id) FROM (SELECT id FROM removed_titles LIMIT 100)
        HAVING count(*) > 0"
    )
    .scalar::<String>()
    .await?
    {
        db::query!(
            "SELECT max(previews), max(speech), max(source_retry) FROM evidence
            WHERE edition_id IN (SELECT value FROM json_each({titles}))"
        )
        .select()
        .await?;
        let mut tx = db::begin().await?;
        db::query!(
            tx,
            "DELETE FROM evidence
            WHERE edition_id IN (SELECT value FROM json_each({titles}))"
        )
        .delete()
        .await?;
        db::query!(
            tx,
            "DELETE FROM removed_titles WHERE id IN (SELECT value FROM json_each({titles}))"
        )
        .delete()
        .await?;
        tx.commit().await?;
    }
    Ok(())
}

async fn check(editions: Vec<i64>, recheck: bool, forget_answers: bool) -> Result<(), Error> {
    // Check again can resume a failed search, but never repeats a one-off search.
    let mut tx = db::begin().await?;
    for id in editions {
        let queued = db::query!(
            tx,
            "UPDATE editions SET state = 'queued', generation = generation + 1, revision = NULL, error = NULL,
            has_source_retry = has_source_retry AND search_request IS NULL,
            search_request = NULL
            WHERE id = {id} AND unavailable != 1 AND state NOT IN ('queued', 'checking')
            AND (state != 'done' OR {recheck})"
        )
        .update()
        .await?;
        if forget_answers && queued == 1 {
            db::query!(
                tx,
                "UPDATE transcripts SET answers = NULL WHERE edition_id = {id}"
            )
            .update()
            .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

// Keep going after a failure. Every job is an independent file operation, and
// the caller reads the outcome of each one from the next snapshot.
async fn each<F: Future<Output = Result<(), Error>>>(
    jobs: impl ExactSizeIterator<Item = F>,
) -> Result<(), Error> {
    let total = jobs.len();
    let mut failed = 0;
    let mut first = None;
    for job in jobs {
        if let Err(error) = job.await {
            failed += 1;
            first.get_or_insert(error);
        }
    }
    match first {
        None => Ok(()),
        Some(only) if total == 1 => Err(only),
        Some(first) => Err(Error::Partial {
            failed,
            total,
            first: Box::new(first),
        }),
    }
}

fn path(bytes: Vec<u8>) -> PathBuf {
    OsString::from_vec(bytes).into()
}

const ROOTS: &str = "SELECT id, path FROM library_roots ORDER BY id";

async fn roots() -> Result<Vec<LibraryRoot>, Error> {
    decode_roots(db::connection("sqlite")?.query(ROOTS).select().await?)
}

fn decode_roots(rows: Vec<db::Row>) -> Result<Vec<LibraryRoot>, Error> {
    rows.into_iter()
        .map(|row| {
            Ok(LibraryRoot {
                id: row.try_get("id")?,
                path: path(row.try_get("path")?),
            })
        })
        .collect()
}

async fn add_folders(paths: Vec<PathBuf>) -> Result<(), Error> {
    let saved = roots().await?;
    let mut failures = vec![];
    let mut selected = BTreeSet::new();
    for path in paths {
        // A saved folder is scanned as it is, even if a link has replaced it.
        if saved.iter().any(|root| root.path == path) {
            selected.insert(path);
            continue;
        }
        match tokio::fs::canonicalize(&path).await {
            Ok(root) => {
                selected.insert(root);
            }
            Err(err) => failures.push(format!("{} ({err})", path.display())),
        }
    }

    // Parents sort before descendants. Scan each tree only once per selection.
    let mut previous: Option<PathBuf> = None;
    for root in selected {
        if previous
            .as_ref()
            .is_some_and(|parent| root.starts_with(parent))
        {
            continue;
        }
        if let Some(other) = saved.iter().find(|other| {
            root != other.path && (other.path.starts_with(&root) || root.starts_with(&other.path))
        }) {
            failures.push(format!(
                "{} overlaps saved folder {}",
                root.display(),
                other.path.display()
            ));
            continue;
        }
        match reconcile(root.clone()).await {
            Ok(()) => previous = Some(root),
            Err(err) => failures.push(format!("{} ({err})", root.display())),
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(Error::Scan(failures.join("\n")))
    }
}

async fn reconcile(root: PathBuf) -> Result<(), Error> {
    let bytes = root.as_os_str().as_bytes();
    let saved = roots().await?;
    let existing_id = saved.iter().find(|r| r.path == root).map(|r| r.id);
    let mut others = saved
        .into_iter()
        .map(|r| r.path)
        .filter(|p| p != &root)
        .collect::<BTreeSet<_>>();
    // A bind mount can alias only a subfolder. Compare live directory identities,
    // including parents of catalogued files, without rewalking other media trees.
    let mut preferred = std::collections::HashSet::new();
    for row in db::query!(
        "SELECT e.path, r.path = {bytes} AS own FROM editions e JOIN library_roots r ON r.id = e.root_id"
    ).select().await? {
        let mut parent = path(row.try_get("path")?);
        parent.pop();
        if row.try_get::<bool>("own")? {
            while parent.starts_with(&root) && preferred.insert(parent.clone()) {
                parent.pop();
            }
        } else {
            others.insert(parent);
        }
    }
    let scan_path = root.clone();
    let inventory = tokio::task::spawn_blocking(move || {
        let inventory = inputs::inventory(&scan_path, &preferred)?;
        let others: Vec<_> = others.into_iter().collect();
        let identities = inputs::at_once(&others, |other| inputs::identity(other));
        for (other, identity) in others.iter().zip(identities) {
            if identity.is_ok_and(|id| inventory.directories.contains(&id)) {
                return Err(Error::Scan(format!(
                    "Already included through {}",
                    other.display()
                )));
            }
        }
        Ok::<_, Error>(inventory)
    })
    .await
    .map_err(std::io::Error::other)??;
    let mut tx = db::begin().await?;
    let root_id = match existing_id {
        Some(id) => id,
        None => db::query!(
            tx,
            "INSERT INTO library_roots (path) VALUES ({bytes}) RETURNING id"
        )
        .insert_returning_id()
        .await?
        .ok_or(Error::Invalid("Could not add the folder."))?,
    };

    let mut existing = HashMap::new();
    for row in db::query!(
        tx,
        "SELECT id, path, fingerprint, title, season, episode, ambiguous, unavailable,
         (results IS NOT NULL OR has_preview OR audio IS NOT NULL) AS has_evidence
         FROM editions WHERE root_id = {root_id}"
    )
    .select()
    .await?
    {
        existing.insert(
            path(row.try_get("path")?),
            (
                row.try_get::<i64>("id")?,
                row.try_get::<Vec<u8>>("fingerprint")?,
                row.try_get::<bool>("has_evidence")?,
                row.try_get::<bool>("unavailable")?,
                (
                    row.try_get::<String>("title")?,
                    row.try_get::<Option<i64>>("season")?,
                    row.try_get::<Option<i64>>("episode")?,
                    row.try_get::<bool>("ambiguous")?,
                ),
            ),
        );
    }
    for (file, inputs) in inventory.files {
        let stamp = &inputs.stamp;
        let title = file.title;
        let season = file.season.map(i64::from);
        let episode = file.episode.map(i64::from);
        let ambiguous = file.ambiguous;
        if let Some((id, old, has_evidence, away, name)) = existing.get(&file.path) {
            let changed = old != stamp;
            let policy = if *has_evidence {
                inputs::VideoPolicy::RequireMatch
            } else {
                inputs::VideoPolicy::RefreshUnchecked
            };
            if changed && inputs::check_sources(old, &inputs, policy).is_err() {
                continue;
            }
            let id = *id;
            if *away {
                db::query!(tx, "UPDATE editions SET unavailable = 0 WHERE id = {id}")
                    .update()
                    .await?;
            }
            if *name != (title.clone(), season, episode, ambiguous) {
                db::query!(
                    tx,
                    "UPDATE editions SET title = {title}, season = {season}, episode = {episode},
                    ambiguous = {ambiguous}, generation = generation + 1, revision = NULL,
                    state = CASE WHEN state IN ('queued','checking') THEN 'queued'
                        WHEN state = 'paused' THEN 'paused' ELSE 'idle' END,
                    results = NULL, has_preview = 0, audio = NULL, error = NULL,
                    has_source_retry = 0, search_request = NULL, source_summary = NULL
                    WHERE id = {id}"
                )
                .update()
                .await?;
            }
            if changed {
                db::query!(
                    tx,
                    "UPDATE editions SET fingerprint = {stamp}, generation = generation + 1, revision = NULL,
                    state = 'idle', results = NULL, has_preview = 0, audio = NULL, error = NULL,
                    search_request = NULL, source_summary = NULL
                    WHERE id = {id}"
                )
                .update()
                .await?;
            }
            existing.remove(&file.path);
            continue;
        }
        let filename = file.path.as_os_str().as_bytes();
        db::query!(
            tx,
            "INSERT INTO editions (root_id, path, title, season, episode, ambiguous, fingerprint)
            VALUES ({root_id}, {filename}, {title}, {season}, {episode}, {ambiguous}, {stamp})"
        )
        .insert()
        .await?;
    }
    // Absence is not proof of deletion. A nested share may be disconnected.
    for (id, ..) in existing.into_values() {
        db::query!(
            tx,
            "UPDATE editions SET unavailable = 1, revision = NULL, generation = generation + (state IN ('queued','checking')),
            state = CASE WHEN state = 'checking' THEN 'queued' ELSE state END
            WHERE id = {id} AND unavailable != 1"
        )
        .update()
        .await?;
    }
    tx.commit().await?;
    publication::release_deleted(root_id).await?;
    publication::refresh_names(root_id, &root).await
}

async fn snapshot() -> Snapshot {
    // Neither wait for a write nor hold one up. On a slow disk this can take longer than others wait.
    let mut tx = db::connection("reader")?.begin().await?;
    let mut catalog = Catalog {
        roots: decode_roots(tx.query(ROOTS).select().await?)?,
        ..Catalog::default()
    };
    let targets = tx
        .query("SELECT targets FROM preferences")
        .scalar::<String>()
        .await?
        .ok_or(Error::Invalid("No subtitle preferences found."))?;
    catalog.targets = serde_json::from_str(&targets)?;
    let ai_on = crate::services::ai_films(&laravel::config().app.base_path).is_some();
    catalog.ai_stopped = tx
        .query("SELECT ai_stopped FROM preferences")
        .scalar::<Option<String>>()
        .await?
        .flatten()
        .filter(|_| ai_on)
        .map(|stop| serde_json::from_str::<crate::ai::Outage>(&stop))
        .transpose()?
        .map(|outage| outage.to_string());
    let rows = tx.query("SELECT id, root_id, path, title, season, episode, ambiguous, unavailable, state, results, error, audio, source_summary, search_request, has_preview,
        needs, generation, ai, ai_error, id IN (SELECT id FROM current_checks) AS current_check,
        id IN (SELECT id FROM skipped_titles) AS skipped
        FROM editions ORDER BY path").select().await?;
    let mut publications = publication::history(&mut tx).await?;
    let mut left = HashMap::<i64, Vec<Option<Target>>>::new();
    for row in tx
        .query(
            "SELECT l.edition_id, l.target FROM left_as_is l
            JOIN editions e ON e.id = l.edition_id AND e.generation = l.generation",
        )
        .select()
        .await?
    {
        let target = row
            .try_get::<Option<String>>("target")?
            .map(|json| serde_json::from_str(&json))
            .transpose()?;
        left.entry(row.try_get("edition_id")?)
            .or_default()
            .push(target);
    }
    let mut separate = HashSet::new();
    for row in tx
        .query("SELECT series FROM separate_films")
        .select()
        .await?
    {
        separate.insert(row.try_get::<String>("series")?);
    }
    tx.commit().await?;
    let mut items = BTreeMap::new();
    let mut titles = HashMap::new();
    for row in rows {
        let id = row.try_get::<i64>("id")?;
        let title = row.try_get::<String>("title")?;
        let season = row.try_get::<Option<u16>>("season")?;
        let episode = row
            .try_get::<Option<u16>>("episode")?
            .map(|number| Episode { season, number });
        let ambiguous = row.try_get::<bool>("ambiguous")?;
        let filename = path(row.try_get("path")?);
        let key = scan::series_key(&title);
        let scope = scan::movie_scope(&title, episode, &filename);
        let title = if ambiguous || episode.is_none() {
            title
        } else {
            titles.entry(key.clone()).or_insert(title).clone()
        };
        let item = items
            .entry((key, episode, scope, ambiguous.then_some(id)))
            .or_insert_with(|| Item {
                title,
                episode,
                unnumbered_season: season.filter(|_| episode.is_none()),
                ambiguous,
                series: None,
                editions: vec![],
            });
        let state = row.try_get::<String>("state")?;
        let mut results = row
            .try_get::<Option<String>>("results")?
            .map(|json| serde_json::from_str::<Vec<Outcome>>(&json))
            .transpose()?
            .unwrap_or_default();
        let missing = row.try_get::<i64>("unavailable")?;
        let away = missing == AWAY;
        let unavailable = missing != 0 && !away;
        if unavailable || state != "done" {
            results.retain(|r| !matches!(r.verdict, Verdict::Missing | Verdict::Blocked));
        }
        let mut edition = Edition {
            id,
            unavailable,
            path: filename,
            root_id: row.try_get("root_id")?,
            state: match state.as_str() {
                "idle" => EditionState::Idle,
                "checking" => EditionState::Checking,
                "blocked" => EditionState::Blocked,
                "queued" => EditionState::Queued,
                "paused" => EditionState::Paused,
                "done" => EditionState::Checked,
                _ => return Err(Error::Invalid("Unknown edition state.")),
            },
            results,
            publications: publications.remove(&id).unwrap_or_default(),
            has_preview: row.try_get("has_preview")?,
            error: row.try_get("error")?,
            audio: row.try_get("audio")?,
            search_target: row
                .try_get::<Option<String>>("search_request")?
                .map(|json| serde_json::from_str::<crate::services::SearchRequest>(&json))
                .transpose()?
                .map(|request| request.target),
            source_summary: row.try_get("source_summary")?,
            generation: row.try_get("generation")?,
            current: row.try_get("current_check")?,
            left: left.remove(&id).unwrap_or_default(),
            needs: row
                .try_get::<Option<String>>("needs")?
                .map(|json| serde_json::from_str(&json))
                .transpose()?
                .unwrap_or_default(),
            skipped: row.try_get("skipped")?,
            ai: None,
        };
        if ai_on {
            ai::describe(&mut edition, row.try_get("ai")?, row.try_get("ai_error")?);
        }
        if edition.wanted() {
            use EditionState::{Checking, Paused, Queued};
            let asked = matches!(edition.state, Queued | Checking);
            catalog.checking |= asked && !away;
            catalog.away |= asked && away;
            catalog.paused |= edition.state == Paused || edition.ai == Some(AiTiming::Paused);
            match edition.ai {
                Some(AiTiming::Waiting) => catalog.active |= catalog.ai_stopped.is_none(),
                Some(AiTiming::Running) => catalog.active = true,
                Some(AiTiming::Away) => catalog.away = true,
                Some(AiTiming::Paused) | None => {}
            }
        }
        item.editions.push(edition);
    }
    catalog.active |= catalog.checking;
    catalog.items = items.into_values().collect();
    series::group(&mut catalog.items, &catalog.roots, &separate);
    Ok(catalog)
}

/// Keep these texts like a finished check.
#[cfg(test)]
pub(super) async fn keep_previews(id: i64, previews: &[u8]) -> laravel::Result<()> {
    db::query!("INSERT OR REPLACE INTO evidence (edition_id, previews) VALUES ({id}, {previews})")
        .insert()
        .await?;
    db::query!("UPDATE editions SET has_preview = 1 WHERE id = {id}")
        .update()
        .await?;
    Ok(())
}

pub(super) async fn inspect(id: i64) -> Result<Inspection, Error> {
    let row = db::query!(
        "SELECT v.previews, v.speech, e.generation, EXISTS(SELECT 1 FROM current_checks WHERE id={id}) AS current_check
            FROM editions e JOIN evidence v ON v.edition_id = e.id
            WHERE e.id = {id} AND e.has_preview"
    )
    .select_one()
    .await?
    .ok_or(Error::Invalid("This result is no longer available."))?;
    let bytes = row.try_get::<Vec<u8>>("previews")?;
    let mut files: Vec<Preview> = serde_json::from_slice(&bytes)?;
    if files.is_empty() {
        return Err(Error::Invalid("This result is no longer available."));
    }
    if row.try_get("current_check")? {
        let generation = row.try_get("generation")?;
        for (index, file) in files.iter_mut().enumerate() {
            if file.proposal.can_save() {
                file.approval = Some(Approval {
                    id,
                    generation,
                    index,
                });
            }
        }
    }
    Ok(Inspection {
        speech: row
            .try_get::<Option<Vec<u8>>>("speech")?
            .unwrap_or_default(),
        files,
    })
}
