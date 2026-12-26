//! Pin the directory while writing. A digest alone cannot establish ownership.

use std::{
    collections::HashMap,
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use rustix::fs::{
    Access, AtFlags, Mode, OFlags, RenameFlags, XattrFlags, fgetxattr, fsetxattr, openat,
    renameat_with, unlinkat,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Preview, Record, inputs};
use crate::{catalog::scan::is_video, comparison::FILE_LIMIT, discovery::Name};

pub(in crate::catalog) const STALE: &str = "The files changed since the last check. Look for new videos in Settings, then check this title again.";
pub(super) const CHANGED: &str =
    "This file changed or belongs to someone else. It was left in place.";
const MARK: &str = "user.reelign.publication";
const READ: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK);

pub(crate) fn marked(path: &Path) -> bool {
    let mut value = [0; 32];
    rustix::fs::lgetxattr(path, MARK, &mut value[..])
        .is_ok_and(|n| n == value.len() && value.iter().all(u8::is_ascii_hexdigit))
}

pub(in crate::catalog) fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn read(file: &File) -> io::Result<Vec<u8>> {
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Expected a regular subtitle file."));
    }
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err(io::Error::other("Subtitle exceeds 4 MiB."));
    }
    Ok(bytes)
}

pub(super) fn subtitle(path: &Path) -> io::Result<Vec<u8>> {
    read(&File::from(rustix::fs::open(path, READ, Mode::empty())?))
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::catalog) struct Revision {
    #[serde(flatten)]
    media: MediaRevision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) download_digest: Option<[u8; 32]>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct MediaRevision {
    video: Vec<u8>,
    root: (u64, u64),
    folder: (u64, u64),
    video_identity: String,
    #[cfg(target_os = "linux")]
    mount: u64,
    inputs: Vec<u8>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    subtitle_folders: Vec<SubtitleFolder>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SubtitleFolder {
    path: Vec<u8>,
    identity: (u64, u64),
    #[cfg(target_os = "linux")]
    mount: u64,
}

pub(super) fn download_digest(
    lookup: &crate::services::Lookup,
    previews: &[u8],
    item: Option<&str>,
) -> Result<[u8; 32], serde_json::Error> {
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(&(lookup, item))?);
    hash.update(previews);
    Ok(hash.finalize().into())
}

impl Revision {
    pub(in crate::catalog) fn capture(
        root: &Path,
        video: &Path,
        files: &inputs::Inputs,
    ) -> io::Result<Self> {
        let parent = video
            .parent()
            .ok_or_else(|| io::Error::other("Invalid edition path"))?;
        if !video.starts_with(root) || fs::canonicalize(parent)? != parent {
            return Err(io::Error::other("The library path changed."));
        }
        let folder = File::open(parent)?;
        let mut subtitle_folders = Vec::new();
        for dir in files
            .candidates
            .iter()
            .filter_map(|p| p.parent())
            .filter(|p| *p != parent)
        {
            if subtitle_folders
                .last()
                .is_some_and(|last: &SubtitleFolder| last.path == dir.as_os_str().as_bytes())
            {
                continue;
            }
            let file = File::open(dir)?;
            subtitle_folders.push(SubtitleFolder {
                path: dir.as_os_str().as_bytes().to_owned(),
                identity: (filesystem(&file)?, file.metadata()?.ino()),
                #[cfg(target_os = "linux")]
                mount: mount_id(&file)?,
            });
        }
        let mut hash = Sha256::new();
        hash.update(&files.stamp);
        for path in std::iter::once(video).chain(files.candidates.iter().map(|p| p.as_path())) {
            let meta = fs::symlink_metadata(path)?;
            if !meta.is_file() {
                return Err(io::Error::other("A source changed."));
            }
            #[cfg(target_os = "linux")]
            {
                use rustix::fs::{CWD, StatxFlags, statx};
                let mount = statx(CWD, path, AtFlags::SYMLINK_NOFOLLOW, StatxFlags::MNT_ID)?;
                hash.update(mount.stx_mnt_id.to_le_bytes());
            }
            hash.update(meta.dev().to_le_bytes());
            hash.update(meta.ino().to_le_bytes());
            hash.update(meta.ctime().to_le_bytes());
            hash.update(meta.ctime_nsec().to_le_bytes());
            if path != video && meta.len() <= FILE_LIMIT {
                match subtitle(path) {
                    Ok(bytes) => hash.update(sha256(&bytes)),
                    // The comparison still needs to retain the other candidates' previews.
                    Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                        hash.update(b"unreadable")
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(Self {
            download_digest: None,
            media: MediaRevision {
                video: video.as_os_str().as_bytes().to_vec(),
                root: inputs::identity(root)?,
                folder: (filesystem(&folder)?, folder.metadata()?.ino()),
                video_identity: identity(&File::from(rustix::fs::open(
                    video,
                    READ,
                    Mode::empty(),
                )?))?,
                #[cfg(target_os = "linux")]
                mount: mount_id(&folder)?,
                inputs: hash.finalize().to_vec(),
                subtitle_folders,
            },
        })
    }

    /// Tie downloaded text to the edition it was found for.
    pub(in crate::catalog) fn pin_downloads(
        &mut self,
        previews: &[Preview],
        json: &[u8],
        lookup: Option<&crate::services::Lookup>,
        item: Option<&str>,
    ) -> Result<(), serde_json::Error> {
        if let Some(lookup) = lookup.filter(|_| previews.iter().any(Preview::downloaded)) {
            self.download_digest = Some(download_digest(lookup, json, item)?);
        }
        Ok(())
    }

    pub(super) fn verify_video(&self, video: &Path) -> io::Result<()> {
        let file = File::from(rustix::fs::open(video, READ, Mode::empty())?);
        if self.media.video != video.as_os_str().as_bytes()
            || self.media.video_identity != identity(&file)?
        {
            return Err(io::Error::other("The checked video changed."));
        }
        Ok(())
    }

    pub(super) fn verify(
        &self,
        root: &Path,
        video: &Path,
        source: Option<&Path>,
    ) -> io::Result<()> {
        let files = inputs::current(video)?;
        let live = Self::capture(root, video, &files)?;
        if source.is_some_and(|source| !files.candidates.iter().any(|p| p == source))
            || self.media != live.media
        {
            return Err(io::Error::other(STALE));
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn mount_id(dir: &File) -> io::Result<u64> {
    use rustix::fs::{StatxFlags, statx};
    Ok(statx(dir, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)?.stx_mnt_id)
}

/// The videos in a folder, read one by one.
fn videos(folder: &Path) -> io::Result<impl Iterator<Item = io::Result<(PathBuf, Name)>>> {
    Ok(fs::read_dir(folder)?.filter_map(|entry| match entry {
        Ok(entry) => {
            let path = entry.path();
            is_video(&path).then(|| Ok((path.clone(), Name::parse(&path))))
        }
        Err(error) => Some(Err(error)),
    }))
}

/// Whether another video could claim the name of a subtitle. Reads the folders as they are now.
pub(super) fn check_video_name(
    root: &Path,
    video: &Path,
    output: &Path,
) -> Result<(), crate::Error> {
    check_name(root, video, output, |folder, claims| {
        for found in videos(folder)? {
            if claims(&found?) {
                return Ok(true);
            }
        }
        Ok(false)
    })
}

type Listed = Arc<Mutex<Option<Vec<(PathBuf, Name)>>>>;

/// The videos of each folder listed so far, for notes about many titles at once.
#[derive(Default)]
pub(super) struct Videos(Mutex<HashMap<PathBuf, Listed>>);

impl Videos {
    /// Like `check_video_name`, but reads each folder only once. A failed read is not kept.
    pub(super) fn check(
        &self,
        root: &Path,
        video: &Path,
        output: &Path,
    ) -> Result<(), crate::Error> {
        check_name(root, video, output, |folder, claims| {
            let mut folders = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let listed = folders.entry(folder.to_owned()).or_default().clone();
            drop(folders);
            let mut listed = listed.lock().unwrap_or_else(|e| e.into_inner());
            let listed = match &mut *listed {
                Some(listed) => listed,
                none => none.insert(videos(folder)?.collect::<io::Result<_>>()?),
            };
            Ok(listed.iter().any(claims))
        })
    }
}

fn check_name(
    root: &Path,
    video: &Path,
    output: &Path,
    mut claimed: impl FnMut(&Path, &dyn Fn(&(PathBuf, Name)) -> bool) -> io::Result<bool>,
) -> Result<(), crate::Error> {
    use crate::discovery::subtitle_folder;
    let parent = video
        .parent()
        .ok_or(crate::Error::Invalid("Missing video folder."))?;
    let output_name = Name::parse(output);
    let video_name = Name::parse(video);
    let destination = output
        .parent()
        .ok_or(crate::Error::Invalid("Missing output folder."))?;
    // Discovery also looks down one level into Subs and Subtitles.
    let above = destination
        .parent()
        .filter(|dir| subtitle_folder(destination) && *dir != parent);
    let other = (destination != parent).then_some(destination);
    let claims = |(path, name): &(PathBuf, Name)| {
        path != video && name.could_claim(&video_name, &output_name)
    };
    for folder in std::iter::once(parent).chain(other).chain(above) {
        if !folder.starts_with(root) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Cannot check video names outside the library folder.",
            )
            .into());
        }
        if claimed(folder, &claims)? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Another video can use this subtitle name.",
            )
            .into());
        }
    }
    Ok(())
}

/// Whether anything has this name, such as a file, a link or a folder.
pub(super) fn exists(path: &Path) -> bool {
    !fs::symlink_metadata(path).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// Whether nothing can be written to this folder.
pub(super) fn closed(folder: &Path) -> bool {
    rustix::fs::access(folder, Access::WRITE_OK).is_err()
}

pub(super) struct Directory(File);

impl Directory {
    pub fn open(path: &Path, expected: Option<&Revision>) -> io::Result<Self> {
        if fs::canonicalize(path)? != path {
            return Err(io::Error::other("The destination moved."));
        }
        let dir = File::from(rustix::fs::open(
            path,
            READ | OFlags::DIRECTORY,
            Mode::empty(),
        )?);
        let meta = dir.metadata()?;
        if let Some(revision) = expected {
            let revision = &revision.media;
            let video = Path::new(OsStr::from_bytes(&revision.video));
            let identity = if video.parent() == Some(path) {
                Some(revision.folder)
            } else {
                revision
                    .subtitle_folders
                    .iter()
                    .find(|dir| dir.path == path.as_os_str().as_bytes())
                    .map(|dir| dir.identity)
            };
            if identity != Some((filesystem(&dir)?, meta.ino())) {
                return Err(io::Error::other(
                    "Reconnect the original folder before continuing.",
                ));
            }
        }
        Ok(Self(dir))
    }

    fn file(&self, name: &OsStr) -> io::Result<File> {
        Ok(openat(&self.0, name, READ, Mode::empty())?.into())
    }

    pub fn exists(&self, name: &OsStr) -> io::Result<bool> {
        match rustix::fs::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(true),
            Err(rustix::io::Errno::NOENT) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub fn stage(&self, record: &Record, bytes: &[u8]) -> io::Result<String> {
        let stage = record.hidden("stage");
        let mut file = File::from(openat(
            &self.0,
            &stage,
            OFlags::WRONLY | OFlags::CLOEXEC | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW,
            Mode::RUSR | Mode::WUSR,
        )?);
        let created = file.metadata()?;
        let result = (|| {
            fsetxattr(&file, MARK, record.token.as_bytes(), XattrFlags::CREATE)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            let identity = identity(&file)?;
            self.verify(record, stage.as_ref())?;
            self.0.sync_all()?;
            Ok(identity)
        })();
        if result.is_err()
            && self
                .file(stage.as_ref())
                .and_then(|f| f.metadata())
                .is_ok_and(|m| (m.dev(), m.ino()) == (created.dev(), created.ino()))
        {
            let _ = unlinkat(&self.0, &stage, AtFlags::empty());
        }
        result
    }

    pub fn verify(&self, record: &Record, name: &OsStr) -> io::Result<()> {
        let file = self.file(name)?;
        let meta = file.metadata()?;
        let mut value = [0; 32];
        let length = match fgetxattr(&file, MARK, &mut value[..]) {
            Ok(n) => n,
            #[cfg(target_os = "linux")]
            Err(rustix::io::Errno::NODATA) => 0,
            Err(error) => return Err(error.into()),
        };
        let actual = identity(&file)?;
        if !meta.is_file()
            || meta.nlink() != 1
            || record.identity.as_ref().is_some_and(|id| *id != actual)
            || length != value.len()
            || value != record.token.as_bytes()
            || sha256(&read(&file)?).as_slice() != record.digest
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, CHANGED));
        }
        Ok(())
    }

    pub fn move_new(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
        renameat_with(&self.0, from, &self.0, to, RenameFlags::NOREPLACE).map_err(|error| {
            match error {
                rustix::io::Errno::INVAL | rustix::io::Errno::NOSYS | rustix::io::Errno::XDEV => {
                    io::Error::new(
                        io::ErrorKind::Unsupported,
                        "This share cannot install files without overwriting.",
                    )
                }
                _ => error.into(),
            }
        })?;
        self.0.sync_all()
    }

    pub fn move_owned(&self, record: &Record, from: &OsStr, to: &OsStr) -> io::Result<()> {
        self.verify(record, from)?;
        self.move_new(from, to)?;
        if let Err(error) = self.verify(record, to) {
            self.move_new(to, from)?;
            return Err(error);
        }
        Ok(())
    }

    pub fn discard(&self, record: &Record, suffix: &str) -> io::Result<()> {
        let name = record.hidden(suffix);
        if self.exists(name.as_ref())? {
            self.verify(record, name.as_ref())?;
            unlinkat(&self.0, &name, AtFlags::empty())?;
        }
        self.0.sync_all()
    }
}

// Some filesystems expose no stable ID. A changed device number then
// prevents recovery. New installs always require the exact live mount IDs.
fn filesystem(file: &File) -> io::Result<u64> {
    #[cfg(target_os = "linux")]
    {
        let id = rustix::fs::fstatvfs(file)?.f_fsid;
        if id != 0 {
            return Ok(id);
        }
    }
    Ok(file.metadata()?.dev())
}

fn identity(file: &File) -> io::Result<String> {
    let meta = file.metadata()?;
    Ok(format!(
        "{}:{}:{}:{}:{}",
        filesystem(file)?,
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec()
    ))
}
