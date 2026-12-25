use std::{
    collections::{HashMap, HashSet},
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::Arc,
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
    pub files: Vec<(Found, Inputs)>,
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
            .or_insert_with(|| Arc::new(Sidecars::read(parent)));
        let inputs = collect(&file.path, sidecars.clone())?;
        files.push((file, inputs));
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
    sidecars: Arc<Sidecars>,
}

pub(super) fn current(path: &Path) -> io::Result<Inputs> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Invalid video path"))?;
    collect(path, Arc::new(Sidecars::read(parent)))
}

impl Inputs {
    /// Path, size and modification time of the video alone.
    pub fn video_stamp(&self) -> &[u8] {
        let mut rest = self.stamp.as_slice();
        take_file(&mut rest);
        &self.stamp[..self.stamp.len() - rest.len()]
    }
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
    inputs: &Inputs,
    video_policy: VideoPolicy,
) -> Result<(), &'static str> {
    let mut current = inputs.stamp.as_slice();
    let video = take_file(&mut old).ok_or("Invalid saved video metadata.")?;
    let found = take_file(&mut current).ok_or("Invalid current video metadata.")?;
    if found != video && matches!(video_policy, VideoPolicy::RequireMatch) {
        return Err(
            "The video changed. Reconnect the original, or look for new videos in Settings and remove the old entry there.",
        );
    }
    // Older fingerprints may include a sequel that no longer matches.
    // Check presence separately from eligibility before dropping such a path.
    while !old.is_empty() {
        let (path, _) = take_file(&mut old).ok_or("Invalid saved subtitle metadata.")?;
        if !inputs
            .sidecars
            .contains(Path::new(std::ffi::OsStr::from_bytes(path)))
        {
            return Err(
                "A subtitle file is missing. Reconnect it, or look for new videos in Settings and remove the old entry there.",
            );
        }
    }
    Ok(())
}

// Record cheap metadata for all inputs. Reading whole videos during a share scan is prohibitive.
fn collect(video: &Path, sidecars: Arc<Sidecars>) -> io::Result<Inputs> {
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
    Ok(Inputs {
        stamp,
        candidates,
        sidecars,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_previous_prefix_match_can_be_excluded_only_after_confirming_its_presence() -> io::Result<()>
    {
        let root = tempfile::tempdir()?;
        let movie = root.path().join("Film.mkv");
        let sequel = root.path().join("Film 2.en.srt");
        fs::write(&movie, [])?;
        fs::write(&sequel, [])?;
        let inputs = current(&movie)?;
        assert!(inputs.candidates.is_empty());
        let mut old = inputs.stamp.clone();
        old.extend(sequel.as_os_str().as_bytes());
        old.push(0);
        old.extend([0; size_of::<FileStamp>()]);
        assert!(check_sources(&old, &inputs, VideoPolicy::RequireMatch).is_ok());
        fs::remove_file(sequel)?;
        let disconnected = current(&movie)?;
        assert!(check_sources(&old, &disconnected, VideoPolicy::RequireMatch).is_err());
        assert!(check_sources(&old, &disconnected, VideoPolicy::RefreshUnchecked).is_err());
        Ok(())
    }

    #[test]
    fn a_copy_saved_by_this_app_does_not_stand_in_for_a_missing_subtitle() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let movie = root.path().join("Film.mkv");
        let subtitle = root.path().join("Film.en.srt");
        fs::write(&movie, [])?;
        fs::write(&subtitle, [])?;
        let old = current(&movie)?.stamp;
        rustix::fs::setxattr(
            &subtitle,
            "user.reelign.publication",
            &[b'a'; 32],
            rustix::fs::XattrFlags::CREATE,
        )?;
        let replaced = current(&movie)?;
        assert!(check_sources(&old, &replaced, VideoPolicy::RequireMatch).is_err());
        Ok(())
    }
}
