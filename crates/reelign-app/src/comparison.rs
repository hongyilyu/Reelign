use std::{
    collections::HashSet,
    fs::File,
    io::{self, Read},
    ops::Range,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use super::{Alignment, Cue, Fit, ReviewReason, discovery::Name, review::Guide};
use reelign_core::{SpeechFit, SpeechTrack};

#[cfg(test)]
mod tests;

const MIB: u64 = 1024 * 1024;
pub(super) const FILE_LIMIT: u64 = 4 * MIB;
pub(super) const COMPARISON_LIMIT: u64 = 16 * MIB;

/// Timing evidence for the selected files, with no automatic winner.
#[derive(Debug)]
pub struct Comparison {
    /// The selected video or subtitle reference.
    pub reference: PathBuf,
    /// File results in evidence order, preserving selection order within ties.
    pub candidates: Vec<Candidate>,
}

/// The outcome for one selected subtitle file.
#[derive(Debug)]
pub struct Candidate {
    /// The first selected path to this file.
    pub path: PathBuf,
    /// Whether the displayed name represents a stream inside the selected video.
    pub embedded: bool,
    /// Timing evidence or the reason this file could not be assessed.
    pub result: Result<Assessment, String>,
}

/// The measurement supporting a proposal depends on the timing source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Evidence {
    /// Local agreement with speech in the chosen audio track.
    Speech(SpeechFit),
    /// Exact boundary comparison with another subtitle track.
    Subtitles(Fit),
}

impl Evidence {
    fn alignment(self) -> Alignment {
        match self {
            Self::Speech(fit) => fit.alignment,
            Self::Subtitles(fit) => fit.alignment,
        }
    }

    fn error_ms(self) -> u32 {
        match self {
            Self::Speech(fit) => fit.max_lag_ms,
            Self::Subtitles(fit) => fit.worst_error_ms,
        }
    }
}

/// The proposed timing map or reason for review, alongside the original subtitles.
#[derive(Debug)]
pub struct Assessment {
    /// Timing relative to the reference.
    pub timing: Result<Evidence, ReviewReason>,
    /// Original candidate times and text in authored order.
    pub cues: Vec<Cue>,
    /// Optional human-only adjustments, separate from automatic timing.
    pub review: Option<crate::Review>,
}

impl Assessment {
    /// Preview map, or the reason no suggestion is safe.
    pub fn alignment(&self) -> Alignment {
        self.timing
            .map_or_else(Alignment::Review, Evidence::alignment)
    }
}

pub(super) fn compare(reference: PathBuf, paths: Vec<PathBuf>) -> Result<Comparison, String> {
    let mut remaining = COMPARISON_LIMIT;
    let reference_error = |err| format!("Cannot read reference {} ({err})", reference.display());
    let (file, id) = open_subtitle(&reference).map_err(reference_error)?;
    let times = timings(&read_subtitle(file, &mut remaining).map_err(reference_error)?);

    let mut batch = compare_files(reference, id, paths, &mut remaining, |candidate| {
        reelign_core::assess(&times, candidate).map(Evidence::Subtitles)
    });
    sort(&mut batch.candidates);
    Ok(batch)
}

pub(super) fn from_speech(
    video: crate::Video,
    id: (u64, u64),
    paths: Vec<PathBuf>,
    track: SpeechTrack,
    extra: crate::video::subtitles::Embedded,
    stop: tokio_util::sync::CancellationToken,
) -> Comparison {
    let paths = paths.into_iter().take_while(|_| !stop.is_cancelled());
    let assess = |candidate: &[Range<u32>]| track.assess(candidate).map(Evidence::Speech);
    let mut remaining = COMPARISON_LIMIT;
    let mut batch = compare_files(video.path().to_owned(), id, paths, &mut remaining, assess);
    for (path, bytes) in extra.files {
        if stop.is_cancelled() {
            break;
        }
        let result = bytes
            .and_then(|bytes| parse(&bytes, &mut remaining).map_err(|e| e.to_string()))
            .map(|cues| {
                let timing = assess(&timings(&cues));
                Assessment {
                    timing,
                    cues,
                    review: None,
                }
            });
        batch.candidates.push(Candidate {
            path,
            result,
            embedded: true,
        });
    }
    // Only speech-verified streams can guide a rejected text track. A track
    // therefore cannot corroborate itself, even for two embedded candidates.
    let mut guides: Vec<_> = batch
        .candidates
        .iter()
        .filter(|c| c.embedded)
        .filter_map(|c| c.result.as_ref().ok())
        .filter_map(text_guide)
        .collect();
    guides.extend(extra.guides);
    guides.sort_by(|a, b| {
        b.starts
            .len()
            .cmp(&a.starts.len())
            .then_with(|| a.starts.cmp(&b.starts))
            .then_with(|| a.ends.cmp(&b.ends))
            .then_with(|| a.label.cmp(&b.label))
    });
    for file in &mut batch.candidates {
        if stop.is_cancelled() {
            break;
        }
        if let Ok(a) = &mut file.result
            && let Err(reason) = a.timing
            && reason != ReviewReason::EpisodeMismatch
        {
            if guides.is_empty() && reason == ReviewReason::SpeechMismatch {
                a.review = crate::Review::speech(&a.cues, &track, video.duration_ms);
            }
            a.review
                .get_or_insert_with(|| crate::Review::new(&a.cues, &guides, video.duration_ms));
        }
    }
    sort(&mut batch.candidates);
    batch
}

fn text_guide(a: &Assessment) -> Option<Guide> {
    let alignment = a.timing.ok()?.alignment();
    let starts = a
        .cues
        .iter()
        .map(|c| alignment.map_ms(c.timing.start))
        .collect::<Option<_>>()?;
    let ends = a
        .cues
        .iter()
        .map(|c| alignment.map_ms(c.timing.end))
        .collect();
    Some(Guide {
        label: "Embedded text".to_owned(),
        starts,
        ends,
    })
}

fn compare_files(
    reference: PathBuf,
    id: (u64, u64),
    paths: impl IntoIterator<Item = PathBuf>,
    remaining: &mut u64,
    assess: impl Fn(&[Range<u32>]) -> Result<Evidence, ReviewReason>,
) -> Comparison {
    let mut seen_files = HashSet::from([id]);
    let name = Name::parse(&reference);
    let mut candidates = Vec::new();
    for path in paths {
        let result = match open_subtitle(&path) {
            Ok((_, id)) if !seen_files.insert(id) => continue,
            Ok((file, _)) => read_subtitle(file, remaining).map(|cues| {
                let timing = if name.conflicts(&Name::parse(&path)) {
                    Err(ReviewReason::EpisodeMismatch)
                } else {
                    assess(&timings(&cues))
                };
                Assessment {
                    timing,
                    cues,
                    review: None,
                }
            }),
            Err(err) => Err(err),
        };
        candidates.push(Candidate {
            path,
            embedded: false,
            result: result.map_err(|err| err.to_string()),
        });
    }
    Comparison {
        reference,
        candidates,
    }
}

fn sort(candidates: &mut [Candidate]) {
    candidates.sort_by_key(|candidate| {
        let Ok(assessment) = &candidate.result else {
            return (4, 0);
        };
        let tier = match assessment.alignment() {
            Alignment::Unchanged => 0,
            Alignment::Offset(_) => 1,
            Alignment::Drift { .. } => 2,
            Alignment::Review(_) => 3,
        };
        (tier, assessment.timing.map_or(0, Evidence::error_ms))
    });
}

fn timings(cues: &[Cue]) -> Vec<Range<u32>> {
    cues.iter().map(|cue| cue.timing.clone()).collect()
}

fn open_subtitle(path: &Path) -> io::Result<(File, (u64, u64))> {
    // Opening a FIFO can block even before the first read.
    let metadata = path.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("Select a regular subtitle file"));
    }
    let file = File::open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() {
        return Err(io::Error::other("Select a regular subtitle file"));
    }
    Ok((file, (opened.dev(), opened.ino())))
}

fn read_subtitle(file: File, remaining: &mut u64) -> io::Result<Vec<Cue>> {
    let mut input = Vec::new();
    file.take(FILE_LIMIT.min(*remaining) + 1)
        .read_to_end(&mut input)?;
    parse(&input, remaining)
}

fn parse(input: &[u8], remaining: &mut u64) -> io::Result<Vec<Cue>> {
    let bytes = input.len() as u64;
    if bytes > FILE_LIMIT {
        return Err(io::Error::other(format!(
            "Subtitle exceeds the {} MiB file limit",
            FILE_LIMIT / MIB
        )));
    }
    if bytes > *remaining {
        return Err(io::Error::other(format!(
            "Adding this file exceeds the {} MiB comparison limit. Choose fewer files.",
            COMPARISON_LIMIT / MIB
        )));
    }
    let text = str::from_utf8(input)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Expected a UTF-8 subtitle"))?;
    let cues = reelign_core::parse_srt(text)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string()))?;
    *remaining -= bytes;
    Ok(cues)
}
