use std::{
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use super::{Error, files};
use crate::{
    Origin,
    catalog::targets::{self, Hint},
    services::{Outcome, Report, Source},
};
use serde::{Deserialize, Serialize};

// Older previews store local paths as byte arrays. A downloaded display name
// must never be interpreted as a path, even when it resembles a real sidecar.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Provenance {
    File(Vec<u8>),
    Download(Box<Download>),
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Download {
    receipt: Receipt,
    text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Receipt {
    provider: Source,
    id: String,
    language: String,
    bilingual: bool,
    digest: [u8; 32],
}

impl From<PathBuf> for Provenance {
    fn from(path: PathBuf) -> Self {
        Self::File(path.into_os_string().into_encoded_bytes())
    }
}

impl Provenance {
    pub(in crate::catalog) fn checked(origin: Origin, path: PathBuf, report: &Report) -> Self {
        let index = match origin {
            Origin::File => return path.into(),
            Origin::Embedded(_) => return Self::Unknown,
            Origin::Download(index) => index,
        };
        let Some(attempt) = report.attempts.get(index) else {
            return Self::Unknown;
        };
        let Ok(Outcome::Track(track)) = &attempt.result else {
            return Self::Unknown;
        };
        if track.language_conflict
            || track.extension != "srt"
            || !matches!(
                attempt.source,
                Source::OpenSubtitles | Source::SubDl | Source::PlexSelected
            )
            || (attempt.source != Source::PlexSelected && attempt.language != track.language)
        {
            return Self::Unknown;
        }
        Self::Download(Box::new(Download {
            receipt: Receipt {
                provider: attempt.source,
                id: track.id.clone(),
                language: track.language.clone(),
                bilingual: track.bilingual,
                digest: files::sha256(track.text.as_bytes()),
            },
            text: track.text.clone(),
        }))
    }

    pub(crate) fn path(&self) -> Option<&Path> {
        match self {
            Self::File(path) => Some(Path::new(OsStr::from_bytes(path))),
            _ => None,
        }
    }

    pub(in crate::catalog) fn hint(&self, video: &Path) -> Hint {
        match self {
            Self::Download(download) if download.receipt.bilingual => {
                Hint::Tagged(super::Target::Bilingual)
            }
            Self::Download(download) => {
                targets::language_hint(&download.receipt.language.to_lowercase())
            }
            Self::File(path) => targets::hint(video, Path::new(OsStr::from_bytes(path))),
            Self::Unknown => Hint::Unknown,
        }
    }

    pub(super) fn original(&self) -> Result<Vec<u8>, Error> {
        match self {
            Self::File(path) => Ok(files::subtitle(Path::new(OsStr::from_bytes(path)))?),
            Self::Download(download) => Ok(download.text.as_bytes().to_vec()),
            Self::Unknown => Err(Error::Invalid(
                "Cannot verify the subtitle source. Recheck this edition.",
            )),
        }
    }

    pub(super) fn receipt(&self) -> Result<Vec<u8>, Error> {
        match self {
            Self::File(path) => Ok(path.clone()),
            Self::Download(download) => Ok(serde_json::to_vec(&download.receipt)?),
            Self::Unknown => Err(Error::Invalid("Missing subtitle source.")),
        }
    }
}
