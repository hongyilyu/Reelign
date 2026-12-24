//! Only source choices belong in sources.json. Changing a save preference
//! must not invalidate completed searches or change provider credentials.
use std::{
    fs::File,
    io::{self, Write},
    num::NonZeroU16,
    os::unix::fs::MetadataExt,
    path::Path,
};

use rustix::{
    fs::{Mode, OFlags, open},
    process::geteuid,
};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use super::config::{self, Config, private_file, secret};
use crate::{Backend, Command, Error};

/// Preferred action to offer at review. No choice authorizes a write.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavePreference {
    /// Save beside the checked video.
    #[default]
    BesideVideo,
    /// Save an alternate copy beside the subtitle, or video for a download.
    Alternate,
    /// Export a local copy.
    Export,
    /// Review replacement of a verified managed copy.
    Replace,
}

/// Saving, review and AI timing preferences persisted in workflow.json.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkflowSettings {
    /// Preferred destination at review.
    pub destination: SavePreference,
    /// Prepare one unambiguous candidate for confirmation.
    pub prepare: bool,
    /// Request refresh of the verified Plex item after saving.
    pub refresh: bool,
    /// Try AI timing when a check cannot fix the timing.
    pub ai: bool,
    /// Films AI timing works on at once.
    pub ai_films: NonZeroU16,
}

impl Default for WorkflowSettings {
    fn default() -> Self {
        Self {
            destination: SavePreference::default(),
            prepare: false,
            refresh: false,
            ai: false,
            ai_films: NonZeroU16::MIN,
        }
    }
}

/// Editable flags in sources.json. The desktop never receives the server URL or tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SourceChoices {
    /// Include configured services in queued library checks.
    pub library: bool,
    /// Use OpenSubtitles.
    pub opensubtitles: bool,
    /// Use SubDL.
    pub subdl: bool,
}

/// Key availability when reading Settings, or explicit replacements when saving.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProviderKeys<T> {
    /// The OpenSubtitles key.
    pub opensubtitles: T,
    /// The SubDL key.
    pub subdl: T,
    /// The OpenAI key. It has no part in searches, so a check can go on while it changes.
    pub openai: T,
}

/// Desktop settings and the source revision from which the editor started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SettingsSnapshot {
    /// Independent preferences from workflow.json.
    pub workflow: WorkflowSettings,
    /// Unavailable if sources.json is unreadable or malformed.
    pub sources: Option<SourceChoices>,
    /// Whether a Plex configuration exists.
    pub plex: bool,
    /// Whether each owner-only key is available.
    pub keys: ProviderKeys<bool>,
    revision: config::Revision,
}

/// An explicitly supplied replacement. Omit it to leave the key untouched.
#[derive(Clone)]
pub struct ProviderKey(SecretString);

impl ProviderKey {
    /// Accept a single printable API key, without retaining clipboard whitespace.
    pub fn parse(text: String) -> Result<Self, Error> {
        config::parse_secret(text)
            .map(Self)
            .map_err(|_| Error::Invalid("Copy one API key without spaces, then paste it again."))
    }
}

/// Guidance when the library worker is using the current sources.
pub const PAUSE_BEFORE_CHANGING_SOURCES: &str = "Pause the check and wait for the worker \
    to finish before changing sources. Save your changes, then resume.";

const INVALID: Error = Error::Invalid(
    "Check the format and owner-only permissions of workflow.json, then reopen Settings.",
);
const BAD_SOURCES: Error = Error::Invalid(
    "Check the format and owner-only permissions of sources.json before changing sources.",
);
const CHANGED: Error = Error::Invalid("Settings changed. Reopen Settings before saving.");
const WORKFLOW: &str = "workflow.json";
const SOURCES: &str = "sources.json";
const OPEN: &str = "opensubtitles.key";
const SUBDL: &str = "subdl.key";
const OPENAI: &str = "openai.key";

fn preferences(dir: &Path) -> Result<WorkflowSettings, Error> {
    match config::object(&dir.join(WORKFLOW)) {
        Ok(json) => serde_json::from_str(&json).map_err(|_| INVALID),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(WorkflowSettings::default()),
        Err(_) => Err(INVALID),
    }
}

pub(crate) fn refresh_enabled(dir: &Path) -> bool {
    preferences(dir).is_ok_and(|settings| settings.refresh)
}

/// How many films AI timing may work on at once, while it is on.
pub(crate) fn ai_films(dir: &Path) -> Option<NonZeroU16> {
    let settings = preferences(dir).ok()?;
    settings.ai.then_some(settings.ai_films)
}

pub(crate) fn openai_key(dir: &Path) -> Option<SecretString> {
    secret(dir, OPENAI).ok()
}

fn read(dir: &Path) -> Result<SettingsSnapshot, Error> {
    let workflow = preferences(dir)?;
    let revision = config::revision(dir);
    let sources = Config::load(dir, false).ok();
    let settings = SettingsSnapshot {
        workflow,
        plex: sources.as_ref().is_some_and(|s| s.plex.is_some()),
        sources: sources.map(|s| SourceChoices {
            library: s.library,
            opensubtitles: s.opensubtitles,
            subdl: s.subdl,
        }),
        keys: ProviderKeys {
            opensubtitles: secret(dir, OPEN).is_ok(),
            subdl: secret(dir, SUBDL).is_ok(),
            openai: openai_key(dir).is_some(),
        },
        revision,
    };
    if config::revision(dir) != revision {
        return Err(CHANGED);
    }
    Ok(settings)
}

fn save(
    dir: &Path,
    saved: SettingsSnapshot,
    draft: SettingsSnapshot,
    keys: ProviderKeys<Option<ProviderKey>>,
) -> Result<SettingsSnapshot, Error> {
    let directory = File::from(
        open(
            dir,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| Error::Invalid("Check access to the Reelign settings folder."))?,
    );
    let meta = directory.metadata()?;
    if meta.uid() != geteuid().as_raw() || meta.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "To save settings, make sure you own the Reelign data folder “{}” \
                 and set its permissions to 0700 (only you have access).",
                dir.display()
            ),
        )
        .into());
    }
    directory.try_lock().map_err(|_| CHANGED)?;
    let result = write_settings(&directory, dir, saved, draft, keys);
    // Unlock explicitly because a forked decoder can hold the descriptor until exec.
    directory.unlock()?;
    result
}

fn write_settings(
    directory: &File,
    dir: &Path,
    saved: SettingsSnapshot,
    draft: SettingsSnapshot,
    keys: ProviderKeys<Option<ProviderKey>>,
) -> Result<SettingsSnapshot, Error> {
    if read(dir)? != saved {
        return Err(CHANGED);
    }
    // A worker keeps its sources for the entire batch, including after a desktop exits.
    let _worker =
        if saved.sources != draft.sources || keys.opensubtitles.is_some() || keys.subdl.is_some() {
            if saved.sources.is_none() || draft.sources.is_none() {
                return Err(BAD_SOURCES);
            }
            let lock = crate::worker_file(&dir.join("worker.lock"))?;
            Some(crate::try_lock(lock)?.ok_or(Error::Invalid(PAUSE_BEFORE_CHANGING_SOURCES))?)
        } else {
            None
        };
    let mut pending = Vec::new();
    let mut stage = |name, data: &[u8]| -> Result<(), Error> {
        if data.len() > config::MAX_BYTES {
            return Err(Error::Invalid("The settings file is too large."));
        }
        let path = dir.join(name);
        let exists = match private_file(&path) {
            Ok(_) => true,
            Err(err) if err.kind() == io::ErrorKind::NotFound => false,
            Err(_) => {
                return Err(Error::Invalid(
                    "Check the owner-only permissions of the existing settings and keys.",
                ));
            }
        };
        let mut file = NamedTempFile::new_in(dir)?;
        file.write_all(data)?;
        file.as_file().sync_all()?;
        pending.push((file, path, exists));
        Ok(())
    };
    if let Some(key) = keys.opensubtitles {
        stage(OPEN, key.0.expose_secret().as_bytes())?;
    }
    if let Some(key) = keys.subdl {
        stage(SUBDL, key.0.expose_secret().as_bytes())?;
    }
    if let Some(key) = keys.openai {
        stage(OPENAI, key.0.expose_secret().as_bytes())?;
    }
    if saved.workflow != draft.workflow {
        stage(WORKFLOW, &serde_json::to_vec_pretty(&draft.workflow)?)?;
    }
    if saved.sources != draft.sources {
        let choices = draft.sources.ok_or(BAD_SOURCES)?;
        let mut json: serde_json::Map<String, serde_json::Value> =
            match private_file(&dir.join(SOURCES)) {
                Ok(text) => serde_json::from_str(&text).map_err(|_| BAD_SOURCES)?,
                Err(err) if err.kind() == io::ErrorKind::NotFound => serde_json::Map::new(),
                Err(_) => return Err(BAD_SOURCES),
            };
        json.insert("library".into(), choices.library.into());
        json.insert("opensubtitles".into(), choices.opensubtitles.into());
        json.insert("subdl".into(), choices.subdl.into());
        stage(SOURCES, &serde_json::to_vec_pretty(&json)?)?;
    }
    if read(dir)? != saved {
        return Err(CHANGED);
    }
    for (file, path, exists) in pending {
        if exists {
            file.persist(path)
        } else {
            file.persist_noclobber(path)
        }
        .map_err(|_| {
            Error::Invalid("Could not finish saving. Reopen Settings to check the saved values.")
        })?;
    }
    directory.sync_all()?;
    read(dir)
}

impl Backend {
    /// Read current private source choices and review preferences.
    pub fn workflow_settings(
        &self,
    ) -> impl Future<Output = Result<SettingsSnapshot, Error>> + use<> {
        self.settings_operation(read)
    }

    /// Persist a Settings edit if its original values are still current.
    /// Turning AI timing on or giving it another key starts it.
    pub fn set_workflow_settings(
        &self,
        saved: SettingsSnapshot,
        draft: SettingsSnapshot,
        keys: ProviderKeys<Option<ProviderKey>>,
    ) -> impl Future<Output = Result<SettingsSnapshot, Error>> + use<> {
        let start = draft.workflow.ai && (!saved.workflow.ai || keys.openai.is_some());
        let start = start.then(|| self.execute(Command::StartAi));
        let save = self.settings_operation(move |dir| save(dir, saved, draft, keys));
        async move {
            let settings = save.await?;
            if let Some(start) = start {
                start.await?;
            }
            Ok(settings)
        }
    }

    fn settings_operation<F: FnOnce(&Path) -> Result<SettingsSnapshot, Error> + Send + 'static>(
        &self,
        operation: F,
    ) -> impl Future<Output = Result<SettingsSnapshot, Error>> + use<F> {
        let sources = self.video_sources.clone();
        let task = self.runtime.spawn_blocking(move || {
            let result = operation(&sources.dir);
            sources.refresh();
            result
        });
        async move { task.await.map_err(|_| Error::Disconnected)? }
    }
}

#[cfg(test)]
mod tests;
