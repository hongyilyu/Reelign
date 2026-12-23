use super::{Error, Preview, Proposal, Target, files};
use crate::catalog::targets::{Hint, hint, language_tag, tag_parts};
use crate::{comparison::FILE_LIMIT, export::time};
use std::{ffi::OsStr, io::Write, os::unix::ffi::OsStrExt, path::Path};

fn language(target: Target) -> &'static str {
    match target {
        Target::English => "en",
        Target::Simplified | Target::Traditional | Target::Bilingual | Target::PreferSimplified => {
            "zh"
        }
        Target::Spanish => "es",
        Target::French => "fr",
        Target::German => "de",
        Target::Japanese => "ja",
        Target::Korean => "ko",
        Target::Portuguese => "pt",
        Target::Italian => "it",
    }
}

impl Target {
    /// Plex-compatible library destination displayed for review and used at installation.
    pub fn sidecar_path(self, video: &Path) -> std::path::PathBuf {
        video.with_extension(format!("{}.srt", language(self)))
    }
}

impl Preview {
    /// A configured target may still be inconsistent with this particular candidate.
    pub fn supports_target(&self, video: &Path, target: Target) -> bool {
        let source = Path::new(OsStr::from_bytes(&self.origin));
        if !source
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("srt"))
        {
            return false;
        }
        let Some(name) = source.file_stem().and_then(OsStr::to_str) else {
            return false;
        };
        let stem = video
            .file_stem()
            .and_then(OsStr::to_str)
            .unwrap_or_default();
        let name = name.to_lowercase();
        let suffix = name.strip_prefix(&stem.to_lowercase()).unwrap_or(&name);
        // tr-DE describes a region. It does not establish a German track.
        if tag_parts(suffix).any(|part| {
            language_tag(part) == Hint::Other || matches!(part.parse::<u16>(), Ok(1888..=2099))
        }) {
            return false;
        }
        match hint(video, source) {
            Hint::Tagged(tag) => {
                tag == target
                    || (target == Target::PreferSimplified
                        && matches!(tag, Target::Simplified | Target::Bilingual))
            }
            Hint::Chinese => matches!(
                target,
                Target::Simplified
                    | Target::Traditional
                    | Target::PreferSimplified
                    | Target::Bilingual
            ),
            Hint::Unknown => suffix.is_empty(),
            Hint::Forced | Hint::Other => false,
        }
    }

    /// A filename hint can prompt the reviewer but cannot authorize a save.
    pub fn tagged_for(&self, video: &Path, target: Target) -> bool {
        let source = Path::new(OsStr::from_bytes(&self.origin));
        hint(video, source) == Hint::Tagged(target)
    }

    /// Move every proposed time by the reviewer's adjustment.
    pub(super) fn shift(&mut self, ms: i64) -> Result<(), Error> {
        if ms == 0 {
            return Ok(());
        }
        let shifted = |time: u32| {
            i64::from(time)
                .checked_add(ms)
                .and_then(|time| u32::try_from(time).ok())
                .ok_or(Error::Invalid("This shift moves a line outside the video."))
        };
        for range in self
            .cues
            .iter_mut()
            .filter_map(|line| line.proposed.as_mut())
        {
            *range = shifted(range.start)?..shifted(range.end)?;
        }
        if self.proposal == Proposal::Unchanged {
            self.proposal = Proposal::Offset;
        }
        Ok(())
    }

    /// A candidate already at the destination can only be exported separately.
    pub fn occupies_destination(&self, video: &Path, target: Target) -> bool {
        let output = target.sidecar_path(video);
        output.as_os_str().as_bytes() == self.origin
    }
}

pub(super) fn render(file: &Preview) -> Result<Vec<u8>, Error> {
    let original = files::subtitle(Path::new(OsStr::from_bytes(&file.origin)))?;
    let cues = str::from_utf8(&original)
        .ok()
        .and_then(|text| reelign_core::parse_srt(text).ok())
        .ok_or(Error::Invalid("Cannot read the inspected source."))?;
    if cues.len() != file.cues.len()
        || cues
            .iter()
            .zip(&file.cues)
            .any(|(a, b)| a.timing != b.original || a.text != b.text)
    {
        return Err(Error::Invalid("Source cues changed. Recheck the edition."));
    }
    let mut bytes = Vec::new();
    if file.proposal == Proposal::Unchanged {
        bytes = original;
    } else {
        for (index, cue) in file.cues.iter().enumerate() {
            let range = cue
                .proposed
                .as_ref()
                .ok_or(Error::Invalid("Incomplete timing proposal."))?;
            writeln!(
                bytes,
                "{}\n{} --> {}\n{}\n",
                index + 1,
                time(range.start),
                time(range.end),
                cue.text
            )?;
        }
    }
    let invalid = Error::Invalid("The output does not match the inspected cues.");
    let parsed = str::from_utf8(&bytes)
        .ok()
        .and_then(|text| reelign_core::parse_srt(text).ok())
        .ok_or(invalid)?;
    if bytes.len() as u64 > FILE_LIMIT
        || parsed.len() != file.cues.len()
        || parsed
            .iter()
            .zip(&file.cues)
            .any(|(a, b)| Some(&a.timing) != b.proposed.as_ref() || a.text != b.text)
    {
        return Err(Error::Invalid(
            "Cannot preserve the proposed timeline and text.",
        ));
    }
    Ok(bytes)
}
