use std::{
    fs::File,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::Path,
};

use rustix::{
    fs::{Mode, OFlags, open},
    process::geteuid,
};
use secrecy::SecretString;
use serde::Deserialize;

use super::{Failure, Remote, plex};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Config {
    pub library: bool,
    pub opensubtitles: bool,
    pub subdl: bool,
    pub plex: Option<plex::Settings>,
    pub languages: std::collections::BTreeSet<String>,
}

// Serde also accepts positional arrays for named structs. Settings must have field names.
pub(super) fn object(path: &Path) -> io::Result<String> {
    let json = private_file(path)?;
    if !json.trim_start().starts_with('{') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Expected a JSON object.",
        ));
    }
    Ok(json)
}

impl Config {
    pub fn load(dir: &Path, library_only: bool) -> Remote<Self> {
        #[derive(Deserialize)]
        struct Scope {
            #[serde(default)]
            library: bool,
        }
        match object(&dir.join("sources.json")) {
            Ok(json) => {
                if library_only
                    && matches!(serde_json::from_str(&json), Ok(Scope { library: false }))
                {
                    return Ok(Self::default());
                }
                serde_json::from_str(&json).map_err(|_| Failure::Configuration)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(_) => Err(Failure::Configuration),
        }
    }
}

pub(super) fn secret(dir: &Path, name: &str) -> Remote<SecretString> {
    parse_secret(private_file(&dir.join(name)).map_err(|_| Failure::Configuration)?)
}

pub(super) const MAX_BYTES: usize = 65536;

pub(super) fn parse_secret(mut value: String) -> Remote<SecretString> {
    value.truncate(value.trim_end().len());
    if value.len() > MAX_BYTES || value.is_empty() || !value.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Failure::Configuration);
    }
    Ok(SecretString::from(value))
}

// Verify the opened descriptor, including for the file that chooses the Plex token's destination.
pub(super) fn private_file(path: &Path) -> io::Result<String> {
    let file = File::from(open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != geteuid().as_raw() || metadata.mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut input = String::new();
    file.take(MAX_BYTES as u64 + 1).read_to_string(&mut input)?;
    if input.len() > MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(input)
}

// A retry belongs to one configuration and set of credential files. Keep file revisions, never credentials.
pub(crate) type Revision = [Option<(u64, i64, i64)>; 4];

pub(crate) fn revision(dir: &Path) -> Revision {
    [
        "sources.json",
        "plex.token",
        "opensubtitles.key",
        "subdl.key",
    ]
    .map(|name| {
        std::fs::symlink_metadata(dir.join(name))
            .ok()
            .map(|m| (m.ino(), m.ctime(), m.ctime_nsec()))
    })
}
