use std::{
    collections::{HashMap, HashSet},
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

use crate::discovery::Sidecars;

use super::scan::{self, Found};

fn metadata(path: &Path) -> io::Result<fs::Metadata> {
    fs::symlink_metadata(path)
        .map_err(|err| io::Error::new(err.kind(), format!("{} ({err})", path.display())))
}

pub(super) fn identity(root: &Path) -> io::Result<(u64, u64)> {
    let meta = metadata(root)?;
    if !meta.is_dir() {
        return Err(io::Error::other("The media folder is unavailable."));
    }
    Ok((meta.dev(), meta.ino()))
}

pub(super) struct Inventory {
    pub directories: HashSet<(u64, u64)>,
    pub files: Vec<(Found, Vec<u8>)>,
}

pub(super) fn inventory(root: &Path, preferred: &HashSet<PathBuf>) -> io::Result<Inventory> {
    let before = identity(root)?;
    let mut folders = HashMap::new();
    let mut files = vec![];
    let mut directories = HashSet::new();
    for file in scan::walk(root, &mut directories, preferred)? {
        let parent = file.path.parent().unwrap_or(root);
        let sidecars = folders
            .entry(parent.to_owned())
            .or_insert_with(|| Sidecars::read(parent));
        let stamp = collect(&file.path, sidecars)?.stamp;
        files.push((file, stamp));
    }
    if identity(root)? != before {
        return Err(io::Error::other(
            "The folder changed during the scan. Try again.",
        ));
    }
    Ok(Inventory { directories, files })
}

pub(super) struct Inputs {
    pub stamp: Vec<u8>,
    pub candidates: Vec<PathBuf>,
}

pub(super) fn current(path: &Path) -> io::Result<Inputs> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Invalid video path"))?;
    collect(path, &Sidecars::read(parent))
}

type FileStamp = [[u8; 8]; 3];

// Each entry starts with a null-terminated Unix path followed by fixed-size metadata.
fn take_file<'a>(stamp: &mut &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
    let end = stamp.iter().position(|&b| b == 0)?;
    let (path, rest) = stamp.split_at(end);
    let (metadata, tail) = rest.get(1..)?.split_at_checked(size_of::<FileStamp>())?;
    *stamp = tail;
    Some((path, metadata))
}

pub(super) enum VideoPolicy {
    RequireMatch,
    RefreshUnchecked,
}

// A missing sidecar can mean an independently mounted folder is disconnected,
// even when a video was still being copied at the time of the last scan.
pub(super) fn check_sources(
    mut old: &[u8],
    mut current: &[u8],
    video_policy: VideoPolicy,
) -> Result<(), &'static str> {
    let video = take_file(&mut old).ok_or("Invalid saved video metadata.")?;
    let found = take_file(&mut current).ok_or("Invalid current video metadata.")?;
    if found != video && matches!(video_policy, VideoPolicy::RequireMatch) {
        return Err(
            "The video changed. Reconnect and rescan, or use Remove unavailable after rescanning to accept a replacement.",
        );
    }
    let available: HashSet<_> = std::iter::from_fn(|| take_file(&mut current))
        .map(|(path, _)| path)
        .collect();
    while !old.is_empty() {
        let (path, _) = take_file(&mut old).ok_or("Invalid saved subtitle metadata.")?;
        if !available.contains(path) {
            return Err(
                "A subtitle is unavailable. Reconnect and rescan, or use Remove unavailable after rescanning if intentionally removed.",
            );
        }
    }
    Ok(())
}

// Record cheap metadata for all inputs. Reading whole videos during a share scan is prohibitive.
fn collect(video: &Path, sidecars: &Sidecars) -> io::Result<Inputs> {
    if let Some(err) = &sidecars.error {
        return Err(io::Error::new(err.kind(), err.to_string()));
    }
    let mut stamp = Vec::new();
    let candidates = sidecars.matching(video);
    for file in std::iter::once(video).chain(candidates.iter().map(PathBuf::as_path)) {
        let meta = metadata(file)?;
        if !meta.is_file() {
            return Err(io::Error::other("A media file was removed or replaced."));
        }
        stamp.extend(file.as_os_str().as_bytes());
        stamp.push(0);
        let fields: FileStamp = [
            meta.len().to_le_bytes(),
            meta.mtime().to_le_bytes(),
            meta.mtime_nsec().to_le_bytes(),
        ];
        stamp.extend(fields.as_flattened());
    }
    Ok(Inputs { stamp, candidates })
}
