//! AI timing takes over where a check finds no timing. It runs in the desktop, beside
//! the worker, so a check never waits for a film whose speech is being recognized.

use std::{
    collections::{HashMap, hash_map::Entry},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use laravel::{Application, db};
use reelign_core::Placement;
use reqwest::Url;
use secrecy::{ExposeSecret, SecretString};
use tokio::{
    sync::Notify,
    task::{Id, JoinSet},
    time::sleep,
};

use super::{
    AiTiming, Doubt, Edition, Gap, Outcome, Preview, Proposal, Target, Untimed, Verdict, inputs,
    publication::{Provenance, Revision, STALE, note_names, read_checked},
    targets::Hint,
    verdict::{assign_languages, other_form},
    worker::{self, beside_video, read_inputs},
};
use crate::{
    Error,
    ai::{
        Outage, Phrase,
        luna::{Answers, Luna},
        model, speech,
    },
    services::{ai_films, openai_key},
    text::Format,
    video,
};

#[cfg(test)]
mod tests;

const UNUSABLE: &str = "OpenAI’s answers couldn’t be used. Check again later.";

pub(super) async fn pause() -> laravel::Result<()> {
    db::query!("UPDATE editions SET ai = 'paused' WHERE ai IN ('waiting', 'running', 'away')")
        .update()
        .await?;
    Ok(())
}

pub(super) async fn resume() -> laravel::Result<()> {
    db::query!("UPDATE editions SET ai = 'waiting' WHERE ai = 'paused'")
        .update()
        .await?;
    Ok(())
}

pub(super) async fn start() -> laravel::Result<()> {
    db::query!(
        "UPDATE editions SET ai = 'waiting', ai_error = NULL WHERE ai IN ('paused', 'failed')"
    )
    .update()
    .await?;
    clear_stop().await
}

/// The state of a title that a check has just finished. While AI timing is paused, it waits
/// for the user like the others.
pub(super) async fn next_in_line(results: &[Outcome]) -> laravel::Result<Option<&'static str>> {
    if results.iter().all(|result| result.untimed.is_empty()) {
        return Ok(None);
    }
    let paused = db::query!(
        "SELECT 1 FROM editions WHERE ai = 'paused' AND id IN (SELECT id FROM current_checks)
        AND id NOT IN (SELECT id FROM skipped_titles) LIMIT 1"
    );
    let paused = paused.scalar::<i64>().await?.is_some();
    Ok(Some(if paused { "paused" } else { "waiting" }))
}

/// Add what AI timing is doing with this edition to what its check found.
pub(super) fn describe(edition: &mut Edition, state: Option<String>, error: Option<String>) {
    let targets: Vec<_> = edition.untimed().collect();
    if targets.is_empty() {
        return;
    }
    edition.ai = match state.as_deref() {
        Some("running") => Some(AiTiming::Running),
        Some("waiting") => Some(AiTiming::Waiting),
        Some("away") => Some(AiTiming::Away),
        Some("paused") => Some(AiTiming::Paused),
        _ => None,
    };
    if let Some(error) = error {
        for result in &mut edition.results {
            if targets.contains(&result.target) {
                result.verdict = Verdict::Blocked;
                result.files.clear();
                result.untimed.clear();
                (result.downloaded, result.guess) = (false, false);
                result.gaps.insert(0, Gap::Ai(error.clone()));
            }
        }
    }
}

pub(crate) struct Lane {
    pub dir: PathBuf,
    /// This program, for the process that recognizes speech.
    pub exe: PathBuf,
    pub openai: Result<Url, Outage>,
    pub model: Vec<model::Source>,
}

/// Films in progress. A film stays in here until its task has ended.
#[derive(Default)]
struct Films {
    tasks: JoinSet<()>,
    ids: HashMap<Id, i64>,
    /// None has ended since the last look for films without a result.
    settled: bool,
}

impl Films {
    fn contains(&self, id: i64) -> bool {
        self.ids.values().any(|&film| film == id)
    }

    /// Wait for one to end. Returns its edition if the task failed.
    async fn finished(&mut self) -> Option<i64> {
        let (task, failed) = match self.tasks.join_next_with_id().await? {
            Ok((task, ())) => (task, false),
            Err(error) => (error.id(), true),
        };
        self.settled = false;
        self.ids.remove(&task).filter(|_| failed)
    }

    /// Films that ended without a result wait again, also those of an earlier run of the app.
    async fn put_back(&mut self) -> Result<(), Error> {
        if self.settled {
            return Ok(());
        }
        let started = serde_json::to_string(&self.ids.values().collect::<Vec<_>>())?;
        // An update would hold the write lock while it looks through every title.
        let ended = db::query!(
            "SELECT id FROM editions WHERE ai = 'running'
            AND id NOT IN (SELECT value FROM json_each({started}))"
        );
        for film in ended.select().await? {
            let id: i64 = film.try_get("id")?;
            db::query!("UPDATE editions SET ai = 'waiting' WHERE id = {id} AND ai = 'running'")
                .update()
                .await?;
        }
        self.settled = true;
        Ok(())
    }
}

/// The languages of one check that AI timing works on.
struct Film {
    id: i64,
    generation: i64,
    video: PathBuf,
    targets: Vec<Target>,
}

enum Next {
    /// Look again at once.
    Again,
    Wait,
}

pub(crate) async fn supervise(app: Application, lane: Arc<Lane>, wake: Arc<Notify>) {
    let path = lane.dir.join("ai.lock");
    // Another window may be at it. Take over once that one closes.
    let _lock = loop {
        if let Ok(Some(lock)) = crate::worker_file(&path).and_then(crate::try_lock) {
            break lock;
        }
        sleep(Duration::from_secs(5)).await;
    };
    let mut films = Films::default();
    let mut answered = None;
    loop {
        let next = app
            .scope(async || lane.turn(&app, &mut films, &mut answered).await)
            .await
            .unwrap_or_else(|error| {
                eprintln!("Cannot run AI timing: {error}");
                Next::Wait
            });
        if matches!(next, Next::Again) {
            continue;
        }
        tokio::select! {
            () = wake.notified() => {}
            failed = films.finished(), if !films.ids.is_empty() => {
                if let Some(id) = failed {
                    let reason = "AI timing stopped unexpectedly. Check again.";
                    let _ = app.scope(async || fail(id, reason).await).await;
                }
            }
            // A check can finish, or another window turn AI timing on, without waking this lane.
            () = sleep(Duration::from_secs(5)) => {}
        }
    }
}

async fn clear_stop() -> laravel::Result<()> {
    db::query!("UPDATE preferences SET ai_stopped = NULL")
        .update()
        .await?;
    Ok(())
}

/// Of several films that fail at once, the first says why.
async fn stop(outage: Outage) -> Result<(), Error> {
    let reason = serde_json::to_string(&outage)?;
    db::query!("UPDATE preferences SET ai_stopped = {reason} WHERE ai_stopped IS NULL")
        .update()
        .await?;
    Ok(())
}

async fn stopped() -> laravel::Result<bool> {
    Ok(
        db::query!("SELECT 1 FROM preferences WHERE ai_stopped IS NOT NULL")
            .scalar::<i64>()
            .await?
            .is_some(),
    )
}

/// Ends when another film has found out that OpenAI does not answer. This one starts over
/// later, but its speech is already recognized.
async fn interrupted() -> Trouble {
    loop {
        sleep(Duration::from_millis(500)).await;
        match stopped().await {
            Ok(false) => {}
            Ok(true) => return Trouble::Dropped,
            Err(error) => return error.into(),
        }
    }
}

async fn fail(id: i64, reason: &str) -> laravel::Result<()> {
    db::query!(
        "UPDATE editions SET ai = 'failed', ai_error = {reason} WHERE id = {id} AND ai = 'running'"
    )
    .update()
    .await?;
    Ok(())
}

async fn there(video: &Path) -> bool {
    tokio::fs::try_exists(video).await.unwrap_or(false)
}

/// Titles whose video was not there wait again once it is back, for example with its drive.
async fn look_for_missing_videos() -> laravel::Result<()> {
    let away = db::query!("SELECT id, path FROM editions WHERE ai = 'away'");
    for film in away.select().await? {
        if there(&super::path(film.try_get("path")?)).await {
            let id: i64 = film.try_get("id")?;
            db::query!("UPDATE editions SET ai = 'waiting' WHERE id = {id} AND ai = 'away'")
                .update()
                .await?;
        }
    }
    Ok(())
}

/// Why one film was not finished.
enum Trouble {
    /// Nobody wants the result any more, or it has to wait.
    Dropped,
    Outage(Outage),
    Title(String),
}

impl From<Outage> for Trouble {
    fn from(outage: Outage) -> Self {
        Self::Outage(outage)
    }
}

impl From<laravel::Error> for Trouble {
    fn from(error: laravel::Error) -> Self {
        Self::Title(format!("Cannot read or store the timing ({error})."))
    }
}

impl From<serde_json::Error> for Trouble {
    fn from(error: serde_json::Error) -> Self {
        Self::Title(format!("Cannot read or store the timing ({error})."))
    }
}

impl From<String> for Trouble {
    fn from(reason: String) -> Self {
        Self::Title(reason)
    }
}

impl Lane {
    /// Start whatever can start now, after getting the speech model if it is missing.
    async fn turn(
        self: &Arc<Self>,
        app: &Application,
        films: &mut Films,
        answered: &mut Option<SecretString>,
    ) -> Result<Next, Error> {
        films.put_back().await?;
        let Some(limit) = ai_films(&self.dir) else {
            return Ok(Next::Wait);
        };
        if stopped().await? {
            *answered = None;
            return Ok(Next::Wait);
        }
        look_for_missing_videos().await?;
        let folder = model::folder(&self.dir);
        let installed = model::installed(&folder, &self.model);
        let room = usize::from(limit.get()).saturating_sub(films.ids.len());
        let waiting = db::query!("SELECT 1 FROM editions WHERE ai = 'waiting' LIMIT 1");
        if installed && (room == 0 || waiting.scalar::<i64>().await?.is_none()) {
            return Ok(Next::Wait);
        }

        let catalog = super::snapshot().await?;
        let editions = catalog.items.iter().flat_map(|item| &item.editions);
        let mut ready = vec![];
        for edition in editions.filter(|e| e.ai == Some(AiTiming::Waiting)) {
            if ready.len() == room {
                break;
            }
            let id = edition.id;
            if films.contains(id) {
                continue;
            }
            if there(&edition.path).await {
                ready.push(edition);
            } else {
                db::query!("UPDATE editions SET ai = 'away' WHERE id = {id} AND ai = 'waiting'")
                    .update()
                    .await?;
            }
        }
        if !ready.is_empty() {
            match self.ask_first(answered).await {
                Ok(false) => {}
                // A lot can change until OpenAI answers.
                Ok(true) => return Ok(Next::Again),
                Err(outage) => return stop(outage).await.map(|()| Next::Again),
            }
        }
        if !installed {
            if !catalog.wants_speech_model() {
                return Ok(Next::Wait);
            }
            tokio::select! {
                done = model::install(&folder, &self.model) => {
                    if let Err(outage) = done {
                        stop(outage).await?;
                    }
                }
                result = self.unwanted() => result?,
            }
            return Ok(Next::Again);
        }
        if catalog.checking {
            return Ok(Next::Wait);
        }
        let at_once = films.ids.len() + ready.len();
        for edition in ready {
            let film = Film {
                id: edition.id,
                generation: edition.generation,
                video: edition.path.clone(),
                targets: edition.untimed().collect(),
            };
            let Film { id, generation, .. } = film;
            let claimed = db::query!(
                "UPDATE editions SET ai = 'running' WHERE id = {id} AND generation = {generation}
                AND state = 'done' AND ai = 'waiting'"
            );
            if claimed.update().await? == 0 {
                continue;
            }
            let (lane, app) = (self.clone(), app.clone());
            let task = films.tasks.spawn(async move {
                app.scope(async || lane.film(&film, at_once).await).await;
            });
            films.ids.insert(task.id(), id);
        }
        Ok(Next::Wait)
    }

    /// Recognizing speech takes minutes. Learn in a moment whether OpenAI would answer at all.
    /// Returns whether there was anything to ask.
    async fn ask_first(&self, answered: &mut Option<SecretString>) -> Result<bool, Outage> {
        let key = openai_key(&self.dir).ok_or(Outage::NoKey)?;
        let same = |old: &SecretString| old.expose_secret() == key.expose_secret();
        if answered.as_ref().is_some_and(same) {
            return Ok(false);
        }
        self.luna(key.clone())?.try_key().await?;
        *answered = Some(key);
        Ok(true)
    }

    fn luna(&self, key: SecretString) -> Result<Luna, Outage> {
        Luna::new(self.openai.clone()?, key)
    }

    /// Ends when the speech model is no longer worth downloading.
    async fn unwanted(&self) -> Result<(), Error> {
        while ai_films(&self.dir).is_some() && super::snapshot().await?.wants_speech_model() {
            sleep(Duration::from_millis(500)).await;
        }
        Ok(())
    }

    async fn film(&self, film: &Film, at_once: usize) {
        let result = tokio::select! {
            // What OpenAI has answered already comes first.
            biased;
            result = self.time(film, at_once) => result,
            trouble = self.dropped(film) => Err(trouble),
        };
        // The next turn puts a film without a result back in line.
        let recorded = match result {
            Ok(()) | Err(Trouble::Dropped) => Ok(()),
            Err(Trouble::Outage(outage)) => stop(outage).await,
            Err(Trouble::Title(_)) if !there(&film.video).await => Ok(()),
            Err(Trouble::Title(reason)) => fail(film.id, &reason).await.map_err(Into::into),
        };
        if let Err(error) = recorded {
            eprintln!("Cannot record AI timing: {error}");
        }
    }

    /// Ends when the claim is gone or AI timing is off.
    async fn dropped(&self, film: &Film) -> Trouble {
        let Film { id, generation, .. } = *film;
        loop {
            sleep(Duration::from_millis(500)).await;
            let claim = db::query!(
                "SELECT 1 FROM current_checks c JOIN editions e ON e.id = c.id
                WHERE e.id = {id} AND e.generation = {generation} AND e.ai = 'running'
                AND NOT EXISTS (SELECT 1 FROM skipped_titles WHERE id = {id})"
            );
            match claim.scalar::<i64>().await {
                Ok(Some(_)) if ai_films(&self.dir).is_some() => {}
                Ok(_) => return Trouble::Dropped,
                Err(error) => return error.into(),
            }
        }
    }

    async fn time(&self, film: &Film, at_once: usize) -> Result<(), Trouble> {
        let Film { id, generation, .. } = *film;
        let row = db::query!(
            "SELECT e.fingerprint, e.title, e.season, e.episode, e.results, v.previews,
            e.plex_edition, r.path AS root FROM editions e JOIN library_roots r ON r.id = e.root_id
            JOIN evidence v ON v.edition_id = e.id
            WHERE e.id = {id} AND e.generation = {generation} AND e.ai = 'running'"
        )
        .select_one()
        .await?
        .ok_or(Trouble::Dropped)?;
        let video = film.video.clone();
        let root = super::path(row.try_get("root")?);
        let stamp: Vec<u8> = row.try_get("fingerprint")?;
        let mut results: Vec<Outcome> = serde_json::from_str(&row.try_get::<String>("results")?)?;
        let mut previews: Vec<Preview> =
            serde_json::from_slice(&row.try_get::<Vec<u8>>("previews")?)?;
        let read = || read_inputs(root.clone(), video.clone(), &stamp);
        let (files, mut revision) = read().await?;
        // The stored lines came from these files. As for a check that waited, path, size and time
        // decide. Other marks can change when a drive is connected again.
        if files.stamp != stamp {
            return Err(Trouble::Title(STALE.into()));
        }

        let spoken = self.phrases(id, files, &video, at_once).await?;
        let answers = db::query!("SELECT answers FROM transcripts WHERE edition_id = {id}");
        let answers = answers.scalar::<Option<Vec<u8>>>().await?.flatten();
        let mut answers: Answers = answers
            .and_then(|json| serde_json::from_slice(&json).ok())
            .unwrap_or_default();
        let requested: Vec<_> = results.iter().map(|result| result.target).collect();
        let mut fits = HashMap::new();
        let mut unanswered = false;
        for result in &mut results {
            if !film.targets.contains(&result.target) {
                continue;
            }
            let mut found = None;
            let mut unclear = false;
            for &candidate in &result.untimed {
                let file = candidate.file;
                let preview = previews.get(file).ok_or_else(|| STALE.to_owned())?;
                let savable = preview.supports_target(&video, result.target);
                let answer = match fits.entry(file) {
                    Entry::Occupied(known) => known.into_mut(),
                    Entry::Vacant(new) => {
                        let mut unicode = true;
                        if stopped().await? {
                            return Err(Trouble::Dropped);
                        }
                        // Only lines that are still in the user's file may leave this computer.
                        if preview.origin.path().is_some() {
                            let (_, format) =
                                read_checked(preview).map_err(|error| match error {
                                    Error::Folder(error) => {
                                        format!("Cannot read the subtitle file ({error}).")
                                    }
                                    _ => STALE.into(),
                                })?;
                            unicode = format == Format::Utf8;
                        }
                        let luna = self.luna(openai_key(&self.dir).ok_or(Outage::NoKey)?)?;
                        let kept = answers.len();
                        let answer = tokio::select! {
                            biased;
                            answer = fit(&luna, &spoken, &video, preview, unicode, &mut answers) =>
                                answer.map_err(Trouble::from),
                            trouble = interrupted() => Err(trouble),
                        };
                        // The answers are paid for, even if this film cannot go on.
                        if answers.len() > kept
                            && let Err(error) = keep(film, &answers).await
                        {
                            eprintln!("Cannot keep answers for AI timing: {error}");
                        }
                        new.insert(answer?)
                    }
                };
                match answer {
                    Fit::Yes(timed) => {
                        // A file that fits but cannot be saved only counts if no other can.
                        let useful = savable || timed.proposal == Proposal::InSync;
                        if useful || found.is_none() {
                            found = Some((candidate, timed.clone()));
                        }
                        if useful {
                            unclear = false;
                            break;
                        }
                    }
                    Fit::Unanswered => unclear = true,
                    Fit::No => {}
                }
            }
            // A file that cannot be saved must not hide that OpenAI never judged a better one.
            if unclear {
                unanswered = true;
            } else {
                let found = found.map(|(candidate, timed)| {
                    previews[candidate.file] = timed;
                    candidate
                });
                settle(result, &video, &requested, &previews, found);
            }
        }

        if read().await?.1 != revision {
            return Err(Trouble::Title(STALE.into()));
        }
        let lookup = worker::identity(
            &video,
            row.try_get("title")?,
            row.try_get("season")?,
            row.try_get("episode")?,
            false,
        );
        let plex_edition: Option<String> = row.try_get("plex_edition")?;
        let json = serde_json::to_vec(&previews)?;
        revision.pin_downloads(&previews, &json, lookup.as_ref(), plex_edition.as_deref())?;
        let error = unanswered.then_some(UNUSABLE);
        // The check can be hours old by now.
        let results = note_names(id, root, video, results).await;
        let results =
            results.map_err(|error| format!("Cannot read or store the timing ({error})."))?;
        store(film, &results, &json, &revision, error).await
    }

    /// The film's words, recognized once and kept.
    async fn phrases(
        &self,
        id: i64,
        files: inputs::Inputs,
        path: &Path,
        at_once: usize,
    ) -> Result<Vec<Phrase>, Trouble> {
        // Like every check, this always listens to the default audio stream.
        let mut key = files.video_stamp().to_vec();
        key.extend(speech::VERSION.as_bytes());
        let saved =
            db::query!("SELECT phrases FROM transcripts WHERE edition_id = {id} AND key = {key}")
                .scalar::<Vec<u8>>()
                .await?;
        if let Some(saved) = saved {
            return Ok(serde_json::from_slice(&saved)?);
        }
        let video = video::probe(path.to_owned(), files.candidates).await?;
        let folder = model::folder(&self.dir);
        let phrases = speech::recognize(&self.exe, &folder, &video, at_once).await?;
        let json = serde_json::to_vec(&phrases)?;
        db::query!(
            "INSERT OR REPLACE INTO transcripts (edition_id, key, phrases)
            VALUES ({id}, {key}, {json})"
        )
        .insert()
        .await?;
        Ok(phrases)
    }
}

async fn keep(film: &Film, answers: &Answers) -> Result<(), Error> {
    let Film { id, generation, .. } = *film;
    let json = serde_json::to_vec(answers)?;
    // A film that is still running must not bring back what `AskAgain` has just forgotten.
    db::query!(
        "UPDATE transcripts SET answers = {json} WHERE edition_id = {id}
        AND {generation} = (SELECT generation FROM editions WHERE id = {id})"
    )
    .update()
    .await?;
    Ok(())
}

/// Replace what the check found.
async fn store(
    film: &Film,
    results: &[Outcome],
    previews: &[u8],
    revision: &Revision,
    error: Option<&str>,
) -> Result<(), Trouble> {
    let Film { id, generation, .. } = *film;
    // A language the user has ruled out so far stays open, in case they change their mind.
    let open = results.iter().any(|result| !result.untimed.is_empty());
    let ai = match error {
        Some(_) => Some("failed"),
        None => open.then_some("waiting"),
    };
    let results = serde_json::to_string(results)?;
    let revision = serde_json::to_string(revision)?;
    let mut tx = db::begin().await?;
    // A new generation keeps an open panel or an old approval from saving unseen times.
    let stored = db::query!(
        tx,
        "UPDATE editions SET results = {results},
        revision = {revision}, generation = generation + 1, ai = {ai}, ai_error = {error}
        WHERE id = {id} AND generation = {generation} AND ai = 'running'
        AND EXISTS (SELECT 1 FROM current_checks WHERE id = {id})"
    )
    .update()
    .await?;
    if stored == 1 {
        db::query!(
            tx,
            "UPDATE evidence SET previews = {previews} WHERE edition_id = {id}"
        )
        .update()
        .await?;
        db::query!(
            tx,
            "UPDATE left_as_is SET generation = generation + 1
            WHERE edition_id = {id} AND generation = {generation}"
        )
        .update()
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

enum Fit {
    /// The file with the times of its words.
    Yes(Preview),
    No,
    /// It does not fit so far, but OpenAI has not looked at all of it.
    Unanswered,
}

/// Give the file's lines the times of their words, if enough of them are in the film. Some
/// players cannot read a file that is not `unicode`.
async fn fit(
    luna: &Luna,
    spoken: &[Phrase],
    video: &Path,
    file: &Preview,
    unicode: bool,
    answers: &mut Answers,
) -> Result<Fit, Outage> {
    let found = luna.matches(spoken, &file.cues, answers).await?;
    let lines: Vec<_> = (file.cues.iter())
        .map(|line| line.original.clone())
        .collect();
    let starts: Vec<_> = spoken.iter().map(|phrase| phrase.start).collect();
    let embedded = matches!(file.origin, Provenance::Unknown);
    let beside = file.origin.path().is_some_and(|p| beside_video(video, p));
    let (proposal, times) = match reelign_core::place(&lines, &starts, &found.phrases) {
        Placement::InPlace if beside && !unicode => (Proposal::Encoded, lines),
        Placement::InPlace if embedded || beside => (Proposal::InSync, lines),
        Placement::InPlace => (Proposal::Unchanged, lines),
        // An embedded track has no file to correct.
        Placement::Moved(times) if !embedded => (Proposal::Matched, times),
        Placement::Rejected if !found.complete => return Ok(Fit::Unanswered),
        _ => return Ok(Fit::No),
    };
    let mut timed = file.clone();
    timed.proposal = proposal;
    timed.detail = match proposal {
        Proposal::Encoded => {
            "The timing fits, but players may show the wrong characters until the file is saved as UTF-8."
        }
        _ => "AI matched these lines to the speech.",
    }
    .into();
    for (line, time) in timed.cues.iter_mut().zip(times) {
        line.proposed = Some(time);
    }
    Ok(Fit::Yes(timed))
}

fn settle(
    result: &mut Outcome,
    video: &Path,
    requested: &[Target],
    previews: &[Preview],
    found: Option<Untimed>,
) {
    let tried = std::mem::take(&mut result.untimed).len();
    result.ai = true;
    if let Some(Untimed { file, guess }) = found {
        let preview = &previews[file];
        // As in a check, the text can leave open which kind of Chinese it is, and the name
        // whether the file can be saved for this language.
        let unclear = preview.reading(video).hint(result.target) == Hint::Chinese;
        result.verdict = match preview.change() {
            Some(change) if preview.supports_target(video, result.target) => Verdict::Fix(change),
            Some(_) => Verdict::Review(Doubt::ReadOnly),
            None if unclear => Verdict::Review(Doubt::Script),
            None => Verdict::InSync,
        };
        result.files = vec![file];
        result.downloaded = preview.downloaded();
        result.guess = guess
            || unclear && result.verdict != Verdict::Review(Doubt::Script)
            || matches!(result.verdict, Verdict::Fix(_)) && preview.unproven(video, result.target);
        // Files that could not be read no longer matter. A failed search still can.
        result.gaps.retain(Gap::is_search);
        result.detail = format!("AI matched the lines to the speech · {}", preview.source);
        return;
    }
    let mut readings: Vec<_> = previews.iter().map(|file| file.reading(video)).collect();
    assign_languages(&mut readings, previews, requested, &[]);
    (result.verdict, result.files) = other_form(result.target, requested, previews, &readings);
    if result.verdict == Verdict::Missing && !result.gaps.is_empty() {
        result.verdict = Verdict::Blocked;
    }
    result.downloaded = result.files.iter().any(|&file| previews[file].downloaded());
    result.guess = false;
    result.detail = match tried {
        1 => "AI compared one subtitle with the speech. It can’t be used.".into(),
        n => format!("AI compared {n} subtitles with the speech. None can be used."),
    };
}
