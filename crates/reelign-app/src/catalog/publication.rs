//! The journal is committed before staging. Recovery can recognize an installed
//! file, but cannot turn a check or an abandoned stage into permission to save.

mod files;
mod proposal;
use proposal::render;
mod refresh;
pub(super) use proposal::read_checked;
pub(crate) use refresh::{PAUSES as REFRESH_PAUSES, supervise as supervise_refreshes};
pub(super) use refresh::{Plex, configured};
mod source;
pub(super) use files::{STALE, sha256};
pub(crate) use source::Provenance;
#[cfg(test)]
mod tests;

use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(super) use files::Revision;
pub(crate) use files::marked;
use files::{Directory, Videos, download_digest};
use laravel::db;
use serde::{Deserialize, Serialize};

use super::{Fix, Preview, Target, inputs, path};
use crate::Error;

/// A proposal describes what would be written. No variant authorizes a write.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Proposal {
    /// Unavailable, incompatible, or lacks a safe proposal.
    #[default]
    Inspect,
    /// Already playable without a new file.
    InSync,
    /// Copy the text and times of the external candidate as UTF-8.
    Unchanged,
    /// The same, for a file in reach whose encoding is the only problem.
    Encoded,
    /// Change every cue by the same delay.
    Offset,
    /// Correct a constant speed difference.
    Drift,
    /// A human-only section estimate.
    Sections,
    /// Give every line a time of its own, from the check or from AI timing.
    Matched,
}

impl Proposal {
    pub(super) fn can_save(self) -> bool {
        !matches!(self, Self::Inspect | Self::InSync)
    }
}

/// Identifies the original stored preview. Callers cannot supply output bytes or paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Approval {
    pub(super) id: i64,
    pub(super) generation: i64,
    pub(super) index: usize,
}

/// Reviewer choice for the selected candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Save {
    /// Only install a new file next to the video, under a second name if the usual one is taken.
    BesideVideo,
    /// Save under a distinct name beside the local source, or the video for a download.
    Alternate,
    /// Keep a separate copy in the local application data directory.
    Export,
    /// Back up this precise previous version before installing its replacement.
    Replace(i64),
}

/// Last observed publication state. Check progress is independent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveState {
    /// A durable intent needs reconciliation.
    Interrupted,
    /// Verified beside the video.
    Saved,
    /// Verified only in the local export directory.
    Exported,
    /// A previously saved file or its backup could not be verified.
    Unverified,
    /// No verified output was established.
    Blocked,
    /// The app removed its own copy.
    Undone,
}

/// A recorded publication or attempt for a target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publication {
    /// Stable identifier for undo or reconciliation.
    pub id: i64,
    /// Language confirmed when saving.
    pub target: Target,
    /// Actual or intended destination.
    pub path: PathBuf,
    /// Last verified result.
    pub state: SaveState,
    /// Explanation of a failure or fallback.
    pub detail: Option<String>,
    /// A verified write still needs an item-specific refresh.
    pub needs_refresh: bool,
    /// Plex accepted a refresh request for this version.
    pub refreshed: bool,
    /// Undo will restore the previous managed copy.
    pub has_backup: bool,
}

impl Publication {
    /// Whether to offer review of an existing managed copy at this destination.
    pub fn replaces(&self, destination: &Path, target: Target) -> bool {
        self.target == target
            && matches!(self.state, SaveState::Saved | SaveState::Unverified)
            && self.path == destination
    }
}

pub(super) async fn history(
    tx: &mut db::Transaction<'_>,
) -> Result<HashMap<i64, Vec<Publication>>, Error> {
    let mut history = HashMap::<_, Vec<_>>::new();
    for row in db::query!(
        tx,
        "SELECT id,edition_id,target,destination,state,local,detail,refresh,previous FROM publications
        WHERE state != 'backup' AND (state NOT IN ('blocked','undone') OR id IN
            (SELECT MAX(id) FROM publications GROUP BY edition_id,target))
        ORDER BY id DESC"
    )
    .select()
    .await?
    {
        let state = match row.try_get::<String>("state")?.as_str() {
            "writing" | "undoing" => SaveState::Interrupted,
            "saved" if row.try_get::<bool>("local")? => SaveState::Exported,
            "saved" => SaveState::Saved,
            "unverified" => SaveState::Unverified,
            "undone" => SaveState::Undone,
            "blocked" => SaveState::Blocked,
            _ => return Err(Error::Invalid("Unknown publication state.")),
        };
        let refresh = row.try_get::<Option<String>>("refresh")?;
        let saved = state == SaveState::Saved;
        let has_backup = row.try_get::<Option<i64>>("previous")?.is_some()
            && matches!(state, SaveState::Saved | SaveState::Unverified);
        history
            .entry(row.try_get::<i64>("edition_id")?)
            .or_default()
            .push(Publication {
                id: row.try_get("id")?,
                target: serde_json::from_str(&row.try_get::<String>("target")?)?,
                path: path(row.try_get("destination")?),
                state,
                detail: match refresh.as_deref() {
                    Some("failed") if saved => Some("Plex did not confirm the refresh request.".into()),
                    Some("pending") if saved => Some("The Plex item check or refresh did not finish.".into()),
                    _ => row.try_get("detail")?,
                },
                refreshed: saved && refresh.as_deref() == Some("sent"),
                has_backup,
                needs_refresh: saved && matches!(refresh.as_deref(), Some("failed" | "pending")),
            });
    }
    Ok(history)
}

#[derive(db::FromRow)]
struct Record {
    id: i64,
    edition_id: i64,
    generation: i64,
    target: String,
    revision: String,
    destination: Vec<u8>,
    digest: Vec<u8>,
    token: String,
    identity: Option<String>,
    previous: Option<i64>,
    state: String,
    local: bool,
}

impl Record {
    async fn get(id: i64) -> Result<Self, Error> {
        db::query!("SELECT * FROM publications WHERE id = {id}")
            .select_as::<Self>()
            .await?
            .pop()
            .ok_or(Error::Invalid("Publication no longer available."))
    }

    fn hidden(&self, suffix: &str) -> String {
        format!(".reelign-{}.{suffix}", self.token)
    }

    fn path(&self) -> &Path {
        Path::new(OsStr::from_bytes(&self.destination))
    }

    fn name(&self) -> Result<&OsStr, Error> {
        self.path()
            .file_name()
            .ok_or(Error::Invalid("Invalid publication name."))
    }

    fn dir(&self) -> Result<Directory, Error> {
        let folder = self
            .path()
            .parent()
            .ok_or(Error::Invalid("Missing destination folder."))?;
        let revision: Revision = serde_json::from_str(&self.revision)?;
        Ok(Directory::open(folder, (!self.local).then_some(&revision))?)
    }

    async fn backup(&self) -> Result<Option<Self>, Error> {
        let Some(previous) = self.previous else {
            return Ok(None);
        };
        let old = Self::get(previous).await?;
        if old.destination != self.destination
            || old.edition_id != self.edition_id
            || old.target != self.target
            || old.local
            || !matches!(old.state.as_str(), "saved" | "backup")
        {
            return Err(Error::Invalid(
                "The approved backup no longer matches this edition.",
            ));
        }
        Ok(Some(old))
    }

    async fn blocked(&self, reason: &str) -> Result<(), Error> {
        let id = self.id;
        db::query!("UPDATE publications SET state = 'blocked', detail = {reason} WHERE id = {id} AND state = 'writing'")
            .update().await?;
        Ok(())
    }

    async fn verify_saved(&self) -> Result<bool, Error> {
        match self.check_files().await {
            Ok(present) => Ok(present),
            Err(error) => {
                let error = match error {
                    Error::Folder(e) if e.kind() == io::ErrorKind::InvalidData => {
                        Error::Invalid(files::CHANGED)
                    }
                    other => other,
                };
                let id = self.id;
                let detail = error.to_string();
                db::query!(
                    "UPDATE publications SET state='unverified', detail={detail}
                     WHERE id={id} AND state IN ('saved','unverified')"
                )
                .update()
                .await?;
                Err(error)
            }
        }
    }

    async fn check_files(&self) -> Result<bool, Error> {
        let dir = self.dir()?;
        if let Some(old) = self.backup().await? {
            dir.verify(&old, self.hidden("backup").as_ref())?;
        }
        let name = self.name()?;
        let present = dir.exists(name)?;
        if present {
            dir.verify(self, name)?;
        }
        Ok(present)
    }
}

struct Plan {
    approval: Approval,
    target: Target,
    video: PathBuf,
    root: PathBuf,
    revision: Revision,
    source: Provenance,
    proposal: Proposal,
    bytes: Vec<u8>,
    plex_item: Option<String>,
}

impl Revision {
    // Both callers require a current_checks row, which excludes ambiguous editions.
    fn verify_download(&self, row: &db::Row, video: &Path, previews: &[u8]) -> Result<(), Error> {
        let lookup = super::worker::identity(
            video,
            row.try_get("title")?,
            row.try_get("season")?,
            row.try_get("episode")?,
            false,
        );
        let lookup = lookup.ok_or(Error::Invalid("The checked edition changed."))?;
        let item: Option<String> = row.try_get("plex_edition")?;
        if self.download_digest != Some(download_digest(&lookup, previews, item.as_deref())?) {
            return Err(Error::Invalid(
                "The checked download no longer matches this edition.",
            ));
        }
        Ok(())
    }
}

impl Plan {
    async fn load(fix: Fix, plex: Option<&dyn Plex>) -> Result<Self, Error> {
        let Fix {
            approval,
            target,
            shift_ms,
            ..
        } = fix;
        let Approval {
            id,
            generation,
            index,
        } = approval;
        let row = db::query!(
            "SELECT e.path, e.revision, e.previews, e.plex_edition, r.path AS root, d.title, d.season, d.episode
            FROM current_checks e JOIN editions d ON d.id=e.id JOIN library_roots r ON r.id=e.root_id
            WHERE e.id={id} AND e.generation={generation}"
        )
        .select_one()
        .await?
        .ok_or(Error::Invalid("This check is stale. Inspect a new result."))?;
        let targets = db::query!("SELECT targets FROM preferences")
            .scalar::<String>()
            .await?
            .ok_or(Error::Invalid("Missing targets."))?;
        let data = row.try_get::<Vec<u8>>("previews")?;
        let previews: Vec<Preview> = serde_json::from_slice(&data)?;
        let mut file = previews
            .into_iter()
            .nth(index)
            .filter(|file| file.proposal.can_save())
            .ok_or(Error::Invalid("This candidate cannot be saved."))?;
        file.shift(shift_ms)?;
        if !serde_json::from_str::<Vec<Target>>(&targets)?.contains(&target) {
            return Err(Error::Invalid("Select a configured target."));
        }
        let video = path(row.try_get("path")?);
        let root = path(row.try_get("root")?);
        let revision: Revision = serde_json::from_str(&row.try_get::<String>("revision")?)?;
        if !file.supports_target(&video, target) {
            return Err(Error::Invalid(
                "The target does not match this checked source.",
            ));
        }
        revision.verify(&root, &video, file.origin.path())?;
        if file.downloaded() || revision.download_digest.is_some() {
            revision.verify_download(&row, &video, &data)?;
        }
        let plex_item = plex.and(row.try_get("plex_edition")?);
        Ok(Self {
            approval,
            target,
            video,
            root,
            revision,
            proposal: file.proposal,
            bytes: render(&file)?,
            source: file.origin,
            plex_item,
        })
    }

    async fn prior(
        &self,
        target: &str,
        save: Save,
        digest: &[u8],
        destination: &[u8],
    ) -> Result<Option<Record>, Error> {
        let id = self.approval.id;
        let local = save == Save::Export;
        let prior = db::query!(
            "SELECT id FROM publications WHERE edition_id={id} AND state IN ('saved','unverified')
            AND target={target} AND local={local} AND ((local=0 AND destination={destination}) OR (local=1 AND digest={digest})) ORDER BY id DESC LIMIT 1"
        )
        .scalar::<i64>()
        .await?;
        if let Save::Replace(requested) = save
            && prior != Some(requested)
        {
            return Err(Error::Invalid(
                "Review the latest saved version before replacing it.",
            ));
        }
        let Some(prior) = prior else { return Ok(None) };
        let mut old = Record::get(prior).await?;
        if !old.verify_saved().await? {
            if old.previous.is_some() {
                return Err(Error::Invalid(
                    "The copy was removed. Use Undo to restore its backup before saving.",
                ));
            }
            db::query!("UPDATE publications SET state='undone', detail='The copy was removed outside Reelign.' WHERE id={prior}")
                .update().await?;
            return Ok(None);
        }
        if old.state == "unverified" {
            db::query!("UPDATE publications SET state='saved', detail=NULL WHERE id={prior}")
                .update()
                .await?;
            old.state = "saved".into();
        }
        Ok(Some(old))
    }

    /// The first free name beside the video, unless a copy for this language is there already.
    async fn beside(&self, target: &str, paths: [PathBuf; 2]) -> Result<PathBuf, Error> {
        let id = self.approval.id;
        let saved = db::query!(
            "SELECT destination FROM publications WHERE edition_id={id} AND target={target}
            AND local=0 AND state IN ('saved','unverified') ORDER BY id DESC"
        )
        .select()
        .await?;
        for row in saved {
            let copy = path(row.try_get("destination")?);
            if paths.contains(&copy) {
                return Ok(copy);
            }
        }
        let [usual, second] = paths;
        let taken = files::exists(&usual)
            || files::check_video_name(&self.root, &self.video, &usual).is_err();
        Ok(if taken { second } else { usual })
    }

    async fn intent(&self, save: Save, detail: Option<String>) -> Result<Record, Error> {
        let Approval { id, generation, .. } = self.approval;
        let target = serde_json::to_string(&self.target)?;
        let token = uuid::Uuid::new_v4().simple().to_string();
        let local = save == Save::Export;

        let output = if local {
            let folder = fs::canonicalize(&laravel::config().app.base_path)?.join("exports");
            fs::create_dir_all(&folder)?;
            self.target
                .sidecar_path(&folder.join(export_name(&self.video, &token)))
        } else {
            let paths = self.target.copy_paths(&self.video);
            let alternate = self.source.alternate_path(&self.video, self.target);
            match save {
                Save::Alternate => alternate,
                Save::Replace(prior) => {
                    let old = Record::get(prior).await?;
                    if !paths
                        .iter()
                        .chain([&alternate])
                        .any(|path| path == old.path())
                    {
                        return Err(Error::Invalid(
                            "Review the destination again before replacing this copy.",
                        ));
                    }
                    old.path().to_owned()
                }
                _ => self.beside(&target, paths).await?,
            }
        };
        let destination = output.as_os_str().as_bytes();
        let digest = sha256(&self.bytes).to_vec();
        let source = self.source.receipt()?;
        let proposal = serde_json::to_string(&self.proposal)?;
        let revision = serde_json::to_string(&self.revision)?;
        let old = self.prior(&target, save, &digest, destination).await?;
        let previous = match (save, old) {
            (_, Some(old)) if old.digest == digest => return Ok(old),
            (Save::Replace(_), Some(old)) => Some(old.id),
            (Save::BesideVideo | Save::Alternate, Some(_)) => {
                return Err(Error::Invalid(
                    "A verified copy already exists. Review replacement or export locally.",
                ));
            }
            _ => None,
        };
        let plex_item = if local {
            None
        } else {
            self.plex_item.as_deref()
        };
        let row = db::query!("INSERT INTO publications (edition_id,generation,target,source,revision,
            destination,digest,token,previous,state,local,detail,plex_item,proposal)
            SELECT {id},{generation},{target},{source},{revision},{destination},{digest},{token},{previous},'writing',{local},{detail},{plex_item},{proposal}
            FROM current_checks WHERE id={id} AND generation={generation} AND revision={revision}
            RETURNING id").update_returning().await?.ok_or(Error::Invalid("This check expired."))?;
        Record::get(row.try_get("id")?).await
    }
}

// Copies of different videos share this folder. Part of the token keeps equal names apart.
fn export_name(video: &Path, token: &str) -> OsString {
    let mut name = video.file_stem().unwrap_or_default().to_owned();
    // Leave room for the token and extension within the usual 255 bytes.
    if name.len() > 200 {
        name = "Subtitles".into();
    }
    name.push(format!(" {}.srt", &token[..8]));
    name
}

/// `plex` is there if refreshes are on. It hears about the copy after the save.
pub(super) async fn publish(fix: Fix, plex: Option<&dyn Plex>) -> Result<(), Error> {
    let Fix { approval, save, .. } = fix;
    recover_pending(approval.id, save == Save::Export).await?;
    let plex = if save == Save::Export { None } else { plex };
    let plan = Plan::load(fix, plex).await?;
    if plan.proposal == Proposal::Sections && save != Save::Export {
        return Err(Error::Invalid(
            "Review section estimates and export a separate local copy.",
        ));
    }
    let mut record = plan.intent(save, None).await?;
    if record.state == "saved" {
        return Ok(());
    }
    if let Err(error) = attempt(&plan, &mut record).await {
        if matches!(save, Save::BesideVideo | Save::Alternate)
            && matches!(&error, Error::Folder(e)
            if matches!(e.kind(), io::ErrorKind::AlreadyExists | io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem | io::ErrorKind::Unsupported))
        {
            plan.revision
                .verify(&plan.root, &plan.video, plan.source.path())?;
            recover_pending(approval.id, true).await?;
            let mut export = plan.intent(Save::Export, Some(error.to_string())).await?;
            if export.state != "saved" {
                attempt(&plan, &mut export).await?;
            }
            // Repeated fallback can reuse an existing export. Drop the blocked
            // attempt so it doesn't hide that export or its Undo in the history.
            let failed = record.id;
            db::query!("DELETE FROM publications WHERE id={failed} AND state='blocked'")
                .delete()
                .await?;
            return Ok(());
        }
        return Err(error);
    }
    Ok(())
}

async fn recover_pending(id: i64, local: bool) -> Result<(), Error> {
    for row in db::query!(
        "SELECT id FROM publications WHERE edition_id={id} AND local={local}
         AND state IN ('writing','undoing')"
    )
    .select()
    .await?
    {
        reconcile(Record::get(row.try_get("id")?).await?).await?;
    }
    Ok(())
}

async fn attempt(plan: &Plan, record: &mut Record) -> Result<(), Error> {
    if let Err(error) = install(plan, record).await {
        // A failed rename or sync may still have installed the file. Never send
        // an uncertain write down the fallback path.
        if record.identity.is_some() {
            let current = Record::get(record.id).await?;
            if current.state == "saved"
                || reconcile(current).await.map_err(|_| {
                    Error::Invalid("The write may have completed. Verify the interrupted save.")
                })? == SaveState::Saved
            {
                return Ok(());
            }
        } else {
            record.blocked(&error.to_string()).await?;
        }
        return Err(error);
    }
    Ok(())
}

/// The names beside the video that hold copies of this title.
async fn own_names(id: i64) -> Result<Vec<PathBuf>, Error> {
    let mut own = vec![];
    for row in db::query!(
        "SELECT destination FROM publications WHERE edition_id={id} AND local=0
        AND state IN ('writing','undoing','saved','unverified')"
    )
    .select()
    .await?
    {
        own.push(path(row.try_get("destination")?));
    }
    Ok(own)
}

fn note(
    results: &mut [super::Outcome],
    root: &Path,
    video: &Path,
    own: &[PathBuf],
    videos: &Videos,
) {
    let closed = video.parent().is_none_or(files::closed);
    for result in results {
        let taken = |path: PathBuf| {
            closed
                // Undo frees the name of an own copy. Until then the catalog knows about it.
                || files::exists(&path) && !own.contains(&path)
                || videos.check(root, video, &path).is_err()
        };
        result.taken = result.target.copy_paths(video).map(taken);
    }
}

/// Note which names beside the video the copy for each result could not have.
pub(super) async fn note_names(
    id: i64,
    root: PathBuf,
    video: PathBuf,
    mut results: Vec<super::Outcome>,
) -> Result<Vec<super::Outcome>, Error> {
    let own = own_names(id).await?;
    let noted = tokio::task::spawn_blocking(move || {
        note(&mut results, &root, &video, &own, &Videos::default());
        results
    });
    Ok(noted.await.map_err(io::Error::other)?)
}

/// A promised name can be gone by the time of a scan. A second video may claim it now.
pub(super) async fn refresh_names(root_id: i64, root: &Path) -> Result<(), Error> {
    let mut titles = vec![];
    for row in db::query!(
        "SELECT id, path, generation, results FROM editions
        WHERE root_id = {root_id} AND unavailable = 0 AND state = 'done'
        AND EXISTS (SELECT 1 FROM json_each(results)
            WHERE value ->> '$.verdict.Fix' IS NOT NULL OR value ->> '$.verdict.Review' = 'Choice')"
    )
    .select()
    .await?
    {
        let (id, generation) = (row.try_get("id")?, row.try_get::<i64>("generation")?);
        let video = path(row.try_get("path")?);
        let stored = row.try_get::<String>("results")?;
        titles.push((id, generation, video, stored, own_names(id).await?));
    }
    let root = root.to_owned();
    let noted = tokio::task::spawn_blocking(move || {
        let videos = Videos::default();
        let noted = inputs::at_once(&titles, |(_, _, video, stored, own)| {
            let mut results = serde_json::from_str::<Vec<_>>(stored)?;
            note(&mut results, &root, video, own, &videos);
            serde_json::to_string(&results)
        });
        titles.into_iter().zip(noted).collect::<Vec<_>>()
    });
    for ((id, generation, _, stored, _), results) in noted.await.map_err(io::Error::other)? {
        let results = results?;
        if results == stored {
            continue;
        }
        // A check that began meanwhile has another generation.
        db::query!(
            "UPDATE editions SET results = {results}
            WHERE id = {id} AND generation = {generation}"
        )
        .update()
        .await?;
    }
    Ok(())
}

/// Saved copies are not candidates, so a deleted one would settle its title forever.
/// A deleted replacement still has a backup that Undo can restore.
pub(super) async fn release_deleted(root: i64) -> Result<(), Error> {
    for row in db::query!(
        "SELECT p.id, p.destination FROM publications p JOIN editions e ON e.id = p.edition_id
        WHERE e.root_id = {root} AND e.unavailable = 0 AND p.state = 'saved'
        AND p.id NOT IN (SELECT previous FROM publications WHERE state = 'writing' AND previous IS NOT NULL)"
    )
    .select()
    .await?
    {
        let copy = path(row.try_get("destination")?);
        if fs::symlink_metadata(copy).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            let id = row.try_get::<i64>("id")?;
            db::query!(
                "UPDATE publications SET detail='The copy was removed outside Reelign.',
                state=CASE WHEN previous IS NULL THEN 'undone' ELSE 'unverified' END
                WHERE id={id} AND state='saved'"
            )
            .update()
            .await?;
        }
    }
    Ok(())
}

pub(super) async fn retry_refresh(id: i64, plex: Option<&dyn Plex>) -> Result<(), Error> {
    let plex = plex.ok_or(Error::Invalid(
        "Reconnect the verified Plex server to retry.",
    ))?;
    let Err(error) = refresh::request(id, plex).await else {
        return Ok(());
    };
    // The background may have told Plex first. Then there is nothing left to do.
    let sent =
        db::query!("SELECT 1 FROM publications WHERE id={id} AND state='saved' AND refresh='sent'");
    sent.scalar::<i64>().await?.map(|_| ()).ok_or(error)
}

async fn install(plan: &Plan, record: &mut Record) -> Result<(), Error> {
    let old = record.backup().await?;
    let dir = record.dir()?;
    let name = record.name()?.to_owned();
    if let Some(old) = &old {
        dir.verify(old, &name)?;
    } else if dir.exists(&name)? {
        return Err(
            io::Error::new(io::ErrorKind::AlreadyExists, "This name is already in use.").into(),
        );
    }
    if !record.local {
        files::check_video_name(&plan.root, &plan.video, record.path())?;
    }
    let identity = dir.stage(record, &plan.bytes)?;
    let id = record.id;
    record.identity = Some(identity.clone());
    db::query!("UPDATE publications SET identity={identity} WHERE id={id} AND state='writing'")
        .update()
        .await?;

    // Reserve the SQLite writer across the final generation check and rename.
    let mut tx = db::begin().await?;
    let edition = record.edition_id;
    let generation = record.generation;
    let revision = &record.revision;
    let downloaded = plan.revision.download_digest.is_some();
    let current = db::query!(
        tx,
        "UPDATE editions SET generation=generation WHERE id={edition}
        AND EXISTS (SELECT 1 FROM current_checks WHERE id={edition}
                    AND generation={generation} AND revision={revision})
        RETURNING title,season,episode,plex_edition,CASE WHEN {downloaded} THEN previews END AS previews"
    )
    .update_returning()
    .await?
    .ok_or(Error::Invalid("Stale check. Inspect a new result."))?;
    if downloaded {
        plan.revision.verify_download(
            &current,
            &plan.video,
            &current.try_get::<Vec<u8>>("previews")?,
        )?;
    }
    plan.revision
        .verify(&plan.root, &plan.video, plan.source.path())?;
    if !record.local {
        files::check_video_name(&plan.root, &plan.video, record.path())?;
    }
    if let Some(old) = &old {
        dir.move_owned(old, &name, record.hidden("backup").as_ref())?;
    }
    dir.move_owned(record, record.hidden("stage").as_ref(), &name)?;
    // Check that the original path still resolves to the pinned directory.
    record.dir()?.verify(record, &name)?;
    saved(&mut tx, record).await?;
    tx.commit().await?;
    Ok(())
}

async fn saved(tx: &mut db::Transaction<'_>, record: &Record) -> Result<(), Error> {
    let id = record.id;
    if let Some(previous) = record.previous {
        db::query!(
            tx,
            "UPDATE publications SET state='backup' WHERE id={previous} AND state='saved'"
        )
        .update()
        .await?;
    }
    db::query!(
        tx,
        "UPDATE publications SET state='saved',
        refresh=CASE WHEN plex_item IS NOT NULL THEN 'pending' END WHERE id={id} AND state='writing'"
    )
    .update()
    .await?;
    Ok(())
}

pub(super) async fn recover(id: i64) -> Result<(), Error> {
    reconcile(Record::get(id).await?).await.map(|_| ())
}

async fn reconcile(record: Record) -> Result<SaveState, Error> {
    if record.state == "undoing" {
        finish_undo(record).await?;
        return Ok(SaveState::Undone);
    }
    if record.state != "writing" {
        return Err(Error::Invalid("No interrupted publication to verify."));
    }
    let dir = record.dir()?;
    let name = record.name()?;
    let backup = record.hidden("backup");
    let verification = if record.identity.is_some() && dir.exists(name)? {
        Some(dir.verify(&record, name))
    } else {
        None
    };
    if matches!(verification, Some(Ok(()))) {
        if let Some(old) = record.backup().await? {
            dir.verify(&old, backup.as_ref())?;
        }
        dir.discard(&record, "stage")?;
        let mut tx = db::begin().await?;
        saved(&mut tx, &record).await?;
        tx.commit().await?;
        return Ok(SaveState::Saved);
    }
    if let Some(Err(error)) = verification
        && !dir.exists(record.hidden("stage").as_ref())?
    {
        if error.kind() == io::ErrorKind::InvalidData && !dir.exists(backup.as_ref())? {
            record
                .blocked("The destination changed after staging. The file was left in place.")
                .await?;
            return Ok(SaveState::Blocked);
        }
        return Err(error.into());
    }
    if dir.exists(backup.as_ref())?
        && let Some(old) = record.backup().await?
    {
        dir.move_owned(&old, backup.as_ref(), name)?;
    }
    if let Err(error) = dir.discard(&record, "stage") {
        if record.identity.is_some() {
            return Err(error.into());
        }
        // A crash before recording the inode can leave an incomplete stage.
        // Preserve unverified bytes without blocking future saves for the edition.
        record
            .blocked(&format!(
                "An unfinished file needs inspection. {}",
                record.hidden("stage")
            ))
            .await?;
        return Ok(SaveState::Blocked);
    }
    record
        .blocked("The write was not verified. Check the destination and try again.")
        .await?;
    Ok(SaveState::Blocked)
}

pub(super) async fn undo(id: i64) -> Result<(), Error> {
    let record = Record::get(id).await?;
    if record.state == "undone" {
        return Ok(());
    }
    if record.state == "undoing" {
        return finish_undo(record).await;
    }
    if !matches!(record.state.as_str(), "saved" | "unverified") {
        return Err(Error::Invalid("Only verified publications can be undone."));
    }
    // During replacement the missing output may be the only copy in the backup slot.
    if db::query!("SELECT 1 FROM publications WHERE previous={id} AND state='writing'")
        .scalar::<i64>()
        .await?
        .is_some()
    {
        return Err(Error::Invalid(
            "Verify the interrupted replacement before undoing this copy.",
        ));
    }
    record.verify_saved().await?;
    if db::query!(
        "UPDATE publications SET state='undoing' WHERE id={id} AND state IN ('saved','unverified')"
    )
    .update()
    .await?
        != 1
    {
        return Err(Error::Invalid("This publication changed."));
    }
    finish_undo(record).await
}

async fn finish_undo(record: Record) -> Result<(), Error> {
    let id = record.id;
    let old = record.backup().await?;
    let dir = record.dir()?;
    let name = record.name()?;
    let trash = record.hidden("undo");
    let backup = record.hidden("backup");
    if !dir.exists(trash.as_ref())?
        && dir.exists(name)?
        && (old.is_none() || dir.exists(backup.as_ref())?)
    {
        dir.move_owned(&record, name, trash.as_ref())?;
    }
    if let Some(old) = &old {
        if dir.exists(backup.as_ref())? {
            dir.move_owned(old, backup.as_ref(), name)?;
        }
        dir.verify(old, name)?;
    }
    dir.discard(&record, "undo")?;
    let mut tx = db::begin().await?;
    if let Some(previous) = record.previous {
        db::query!(
            tx,
            "UPDATE publications SET state='saved' WHERE id={previous} AND state='backup'"
        )
        .update()
        .await?;
    }
    db::query!(
        tx,
        "UPDATE publications SET state='undone', detail=NULL WHERE id={id} AND state='undoing'"
    )
    .update()
    .await?;
    tx.commit().await?;
    Ok(())
}
