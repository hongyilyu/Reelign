use super::{Error, Preview, Proposal, Provenance, Target};
use crate::catalog::targets::{Hint, local_name, same_name};
use crate::{
    comparison::FILE_LIMIT,
    export::time,
    text::{Format, decode},
};
use std::{
    io::Write,
    path::{Path, PathBuf},
};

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
    /// The name a player looks for, beside the video.
    pub fn sidecar_path(self, video: &Path) -> PathBuf {
        video.with_extension(format!("{}.srt", language(self)))
    }

    /// A distinct name beside the video, for when another file has the usual one.
    pub fn alternate_path(self, video: &Path) -> PathBuf {
        video.with_extension(format!("reelign.{}.srt", language(self)))
    }

    /// Both names for a copy beside the video, in this order.
    pub(in crate::catalog) fn copy_paths(self, video: &Path) -> [PathBuf; 2] {
        [self.sidecar_path(video), self.alternate_path(video)]
    }
}

impl Provenance {
    pub(super) fn alternate_path(&self, video: &Path, target: Target) -> PathBuf {
        let mut path = target.alternate_path(video);
        if let Some(folder) = self.path().and_then(Path::parent)
            && let Some(name) = path.file_name()
        {
            path = folder.join(name);
        }
        path
    }
}

impl Preview {
    /// The one-based line that needs review, if it exists in the stored preview.
    pub fn disputed_line(&self) -> Option<usize> {
        match self.proposal {
            Proposal::Conflict(line) if (1..=self.cues.len()).contains(&line) => Some(line),
            _ => None,
        }
    }

    /// Whether this preview is backed by a verified provider response.
    pub fn downloaded(&self) -> bool {
        matches!(self.origin, Provenance::Download(_))
    }

    /// The alternate keeps the original in place, including in a subtitle subfolder.
    pub fn alternate_path(&self, video: &Path, target: Target) -> PathBuf {
        self.origin.alternate_path(video, target)
    }

    /// A configured target may still be inconsistent with this particular candidate.
    pub fn supports_target(&self, video: &Path, target: Target) -> bool {
        !self.languages(video, &[target]).is_empty()
    }

    /// Neither the name nor the text shows that a file is in this language, so somebody has to
    /// read it before it is saved. A file with just the name of its video needs no such look.
    pub(in crate::catalog) fn unproven(&self, video: &Path, target: Target) -> bool {
        let named = |path| !same_name(video, path);
        self.origin.path().is_some_and(named)
            && matches!(
                self.reading(video).hint(target),
                Hint::Unknown | Hint::Chinese
            )
            && self.language() != Some(target)
    }

    /// The targets this candidate can be saved for, after reading its text once. `true` marks
    /// a language that can be suggested to the reviewer. It cannot authorize a save.
    pub fn languages(&self, video: &Path, targets: &[Target]) -> Vec<(Target, bool)> {
        let reading = self.reading(video);
        let local = self
            .origin
            .path()
            .is_some_and(|path| local_name(video, path));
        if !local && !self.downloaded() {
            return vec![];
        }
        let supports = |&target: &Target| {
            reading.rank(target).is_some() && (local || reading.hint(target) != Hint::Unknown)
        };
        let mut shown = reading;
        if reading.name == Hint::Unknown
            && let Some(language) = self.language()
        {
            shown.name = Hint::Tagged(language);
        }
        let suggest = |target| (target, shown.hint(target) == Hint::Tagged(target));
        let targets = targets.iter().copied();
        targets.filter(supports).map(suggest).collect()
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
        if matches!(self.proposal, Proposal::Unchanged | Proposal::Encoded) {
            self.proposal = Proposal::Offset;
        }
        Ok(())
    }

    /// Whether the candidate already occupies the primary sidecar path.
    pub fn occupies_destination(&self, video: &Path, target: Target) -> bool {
        let output = target.sidecar_path(video);
        self.origin.path() == Some(output.as_path())
    }
}

/// Read the subtitle again. It must still hold the lines that were checked.
pub(in crate::catalog) fn read_checked(file: &Preview) -> Result<(String, Format), Error> {
    let original = file.origin.original()?;
    let unreadable = || Error::Invalid("Cannot read the inspected source.");
    let (source, format) = decode(&original).ok_or_else(unreadable)?;
    let cues = reelign_core::parse_srt(&source).map_err(|_| unreadable())?;
    if cues.len() != file.cues.len()
        || cues
            .iter()
            .zip(&file.cues)
            .any(|(a, b)| a.timing != b.original || a.text != b.text)
    {
        return Err(Error::Invalid("Source cues changed. Recheck the edition."));
    }
    Ok((source.into_owned(), format))
}

pub(super) fn render(file: &Preview) -> Result<Vec<u8>, Error> {
    let (source, _) = read_checked(file)?;
    let mut bytes = Vec::new();
    if matches!(file.proposal, Proposal::Unchanged | Proposal::Encoded) {
        bytes = source.into_bytes();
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
