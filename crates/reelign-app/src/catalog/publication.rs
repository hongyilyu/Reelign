//! The journal is committed before staging. Recovery can recognize an installed
//! file, but cannot turn a check or an abandoned stage into permission to save.

mod files;
mod proposal;
use proposal::render;
mod refresh;
pub(super) use refresh::Plex;
#[cfg(test)]
mod tests;

use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use files::Directory;
pub(super) use files::Revision;
pub(crate) use files::marked;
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
    /// Copy the external candidate byte for byte.
    Unchanged,
    /// Change every cue by the same delay.
    Offset,
    /// Correct a constant speed difference.
    Drift,
    /// A human-only section estimate.
    Sections,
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
    /// Only install a new file next to the video.
    BesideVideo,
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
}

impl Publication {
    /// A disconnected library copy can be reviewed again after reconnecting.
    /// The writer verifies ownership and bytes before moving it to backup.
    pub fn can_replace(&self, video: &Path, target: Target) -> bool {
        self.target == target
            && matches!(self.state, SaveState::Saved | SaveState::Unverified)
            && self.path == target.sidecar_path(video)
    }
}

pub(super) async fn history(
    tx: &mut db::Transaction<'_>,
) -> Result<HashMap<i64, Vec<Publication>>, Error> {
    let mut history = HashMap::<_, Vec<_>>::new();
    for row in db::query!(
        tx,
        "SELECT id,edition_id,target,destination,state,local,detail,refresh FROM publications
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
        history
            .entry(row.try_get::<i64>("edition_id")?)
            .or_default()
            .push(Publication {
                id: row.try_get("id")?,
                target: serde_json::from_str(&row.try_get::<String>("target")?)?,
                path: path(row.try_get("destination")?),
                state,
                detail: row.try_get("detail")?,
                needs_refresh: state == SaveState::Saved
                    && matches!(
                        row.try_get::<Option<String>>("refresh")?.as_deref(),
                        Some("failed" | "pending")
                    ),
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
    source: Vec<u8>,
    proposal: Proposal,
    bytes: Vec<u8>,
    plex_item: Option<String>,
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
            "SELECT e.path, e.revision, e.previews, e.plex_edition, r.path AS root
            FROM current_checks e JOIN library_roots r ON r.id=e.root_id
            WHERE e.id={id} AND e.generation={generation}"
        )
        .select_one()
        .await?
        .ok_or(Error::Invalid("This check is stale. Inspect a new result."))?;
        let targets = db::query!("SELECT targets FROM preferences")
            .scalar::<String>()
            .await?
            .ok_or(Error::Invalid("Missing targets."))?;
        let previews: Vec<Preview> = serde_json::from_slice(&row.try_get::<Vec<u8>>("previews")?)?;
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
        revision.verify(&root, &video, &file.origin)?;
        let checked: Option<String> = row.try_get("plex_edition")?;
        let plex_item = match (plex, checked) {
            (Some(client), Some(item))
                if client.verified_item(&video)
                    == Some(serde_json::from_str::<refresh::Item>(&item)?) =>
            {
                Some(item)
            }
            _ => None,
        };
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
    ) -> Result<Option<Record>, Error> {
        let id = self.approval.id;
        let local = save == Save::Export;
        let prior = db::query!(
            "SELECT id FROM publications WHERE edition_id={id} AND state IN ('saved','unverified')
            AND target={target} AND local={local} AND (local=0 OR digest={digest}) ORDER BY id DESC LIMIT 1"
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
            self.target.sidecar_path(&self.video)
        };
        let destination = output.as_os_str().as_bytes();
        let digest = files::digest(&self.bytes);
        let source = &self.source;
        let proposal = serde_json::to_string(&self.proposal)?;
        let revision = serde_json::to_string(&self.revision)?;
        let old = self.prior(&target, save, &digest).await?;
        let previous = match (save, old) {
            (_, Some(old)) if old.digest == digest => return Ok(old),
            (Save::Replace(_), Some(old)) => Some(old.id),
            (Save::BesideVideo, Some(_)) => {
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
        if save == Save::BesideVideo
            && matches!(&error, Error::Folder(e)
            if matches!(e.kind(), io::ErrorKind::AlreadyExists | io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem | io::ErrorKind::Unsupported))
        {
            plan.revision
                .verify(&plan.root, &plan.video, &plan.source)?;
            recover_pending(approval.id, true).await?;
            let mut export = plan.intent(Save::Export, Some(error.to_string())).await?;
            if export.state != "saved" {
                attempt(&plan, &mut export).await?;
            }
            return Ok(());
        }
        return Err(error);
    }
    if let Some(client) = plex
        && plan.plex_item.is_some()
    {
        refresh::request(record.id, client).await?;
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

/// Saved copies are not candidates, so a deleted one would settle its title forever.
/// A deleted replacement still has a backup that Undo can restore.
pub(super) async fn release_deleted(root: i64) -> Result<(), Error> {
    for row in db::query!(
        "SELECT p.id, p.destination FROM publications p JOIN editions e ON e.id = p.edition_id
        WHERE e.root_id = {root} AND e.unavailable = 0 AND p.state = 'saved'
        AND NOT EXISTS (SELECT 1 FROM publications w WHERE w.previous = p.id AND w.state = 'writing')"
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
    refresh::request(
        id,
        plex.ok_or(Error::Invalid(
            "Reconnect the verified Plex server to retry.",
        ))?,
    )
    .await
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
    if db::query!(
        tx,
        "UPDATE editions SET generation=generation WHERE id={edition}
        AND EXISTS (SELECT 1 FROM current_checks WHERE id={edition}
                    AND generation={generation} AND revision={revision})"
    )
    .update()
    .await?
        != 1
    {
        return Err(Error::Invalid("Stale check. Inspect a new result."));
    }
    plan.revision
        .verify(&plan.root, &plan.video, &plan.source)?;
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
