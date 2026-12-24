use std::{
    collections::HashSet,
    fs::File,
    io::{self, Read},
    ops::Range,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{Alignment, Cue, Fit, ReviewReason, discovery::Name, review::Guide};
use crate::{
    Gap, Target,
    services::{Failure, Outcome, Report},
};
use reelign_core::{SpeechFit, SpeechTrack};

#[cfg(test)]
mod tests;

const MIB: u64 = 1024 * 1024;
pub(super) const FILE_LIMIT: u64 = 4 * MIB;
pub(super) const COMPARISON_LIMIT: u64 = 16 * MIB;

/// Timing evidence for the selected files, with no automatic winner.
#[derive(Clone)]
pub struct Comparison {
    speech: Option<Arc<Analysis>>,
    pub(crate) report: Report,
    pub(crate) one_time: Option<OneTime>,
    /// A failed local analysis can be retried with the downloaded tracks.
    pub analysis_error: Option<String>,
    /// The selected video or subtitle reference.
    pub reference: PathBuf,
    /// File results in evidence order, preserving selection order within ties.
    pub candidates: Vec<Candidate>,
}

/// A search for one language says nothing about the others.
#[derive(Clone)]
pub(crate) struct OneTime {
    pub target: Target,
    /// What earlier searches for the others left open.
    pub others: Vec<(Target, Gap)>,
}

impl std::fmt::Debug for Comparison {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Comparison")
            .field("reference", &self.reference)
            .field("candidates", &self.candidates)
            .finish_non_exhaustive()
    }
}

/// How to interpret a candidate's path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A readable local file.
    File,
    /// An extracted text track with its container stream index.
    Embedded(u32),
    /// Index of the retrieved track in this comparison’s source report.
    Download(usize),
}

/// The outcome for one selected subtitle file.
#[derive(Clone, Debug)]
pub struct Candidate {
    /// Local path or a display name derived from the local video.
    pub path: PathBuf,
    /// Where the bytes were read.
    pub origin: Origin,
    /// Provider and file identifiers, including duplicates matching local cues.
    pub sources: Vec<String>,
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
    /// One-based cue and its error in ms, or no measurement if speech edges are indistinct.
    pub(crate) fn disputed_boundary(self) -> Option<(usize, Option<u32>)> {
        const MAX_ERROR_MS: u32 = 100;
        let Self::Speech(fit) = self else { return None };
        if let Some((line, error)) = fit.worst_boundary
            && error > MAX_ERROR_MS
        {
            return Some((line, Some(error)));
        }
        fit.unmatched.map(|line| (line, None))
    }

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
#[derive(Clone, Debug)]
pub struct Assessment {
    /// Timing relative to the reference.
    pub timing: Result<Evidence, ReviewReason>,
    /// Original candidate times and text in authored order.
    pub cues: Vec<Cue>,
    /// Read-only ASS/SSA script, including styles, comments and event metadata.
    pub script: Option<String>,
    /// Optional human-only adjustments, separate from automatic timing.
    pub review: Option<crate::Review>,
}

impl Assessment {
    /// Global preview map. A disputed line still requires a reviewed export.
    pub fn alignment(&self) -> Alignment {
        self.timing
            .map_or_else(Alignment::Review, Evidence::alignment)
    }

    /// One-based line to review and its difference from speech in ms, if measurable.
    pub fn disputed_boundary(&self) -> Option<(usize, Option<u32>)> {
        self.timing.ok()?.disputed_boundary()
    }
}

pub(super) fn compare(reference: PathBuf, paths: Vec<PathBuf>) -> Result<Comparison, String> {
    let mut remaining = COMPARISON_LIMIT;
    let reference_error = |err| format!("Cannot read reference {} ({err})", reference.display());
    let (file, id) = open_subtitle(&reference).map_err(reference_error)?;
    let times = timings(
        &read_subtitle(&reference, file, &mut remaining)
            .map_err(reference_error)?
            .cues,
    );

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
    for (index, path, bytes) in extra.files {
        if stop.is_cancelled() {
            break;
        }
        let result = bytes
            .and_then(|bytes| parse(&path, &bytes, &mut remaining).map_err(|e| e.to_string()))
            .map(|Parsed { cues, script }| {
                let timing = assess(&timings(&cues));
                Assessment {
                    timing,
                    cues,
                    script,
                    review: None,
                }
            });
        batch.candidates.push(Candidate {
            path,
            result,
            origin: Origin::Embedded(index),
            sources: vec![],
        });
    }
    // Only speech-verified streams can guide a rejected text track. A track
    // therefore cannot corroborate itself, even for two embedded candidates.
    let mut guides: Vec<_> = batch
        .candidates
        .iter()
        .filter(|c| matches!(c.origin, Origin::Embedded(_)))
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
    let analysis = Analysis {
        track,
        guides,
        duration: video.duration_ms,
    };
    for file in &mut batch.candidates {
        if stop.is_cancelled() {
            break;
        }
        if let Ok(a) = &mut file.result {
            analysis.prepare_review(a);
        }
    }
    sort(&mut batch.candidates);
    batch.speech = Some(Arc::new(analysis));
    batch
}

impl Comparison {
    /// Speech activity for display. Empty without decoded audio.
    pub(crate) fn speech_levels(&self) -> Vec<u8> {
        self.speech
            .as_ref()
            .map_or_else(Vec::new, |analysis| analysis.track.levels())
    }
}

struct Analysis {
    track: SpeechTrack,
    guides: Vec<Guide>,
    duration: Option<u32>,
}

impl Analysis {
    fn prepare_review(&self, a: &mut Assessment) {
        if a.script.is_some() {
            return;
        }
        if let Some((line, _)) = a.disputed_boundary() {
            a.review = crate::Review::disputed(a.alignment(), line, a.cues.len(), self.duration);
        } else if let Err(reason) = a.timing
            && reason != ReviewReason::EpisodeMismatch
        {
            if self.guides.is_empty() && reason == ReviewReason::SpeechMismatch {
                a.review = crate::Review::speech(&a.cues, &self.track, self.duration);
            }
            a.review
                .get_or_insert_with(|| crate::Review::new(&a.cues, &self.guides, self.duration));
        }
    }
}

fn text_guide(a: &Assessment) -> Option<Guide> {
    let evidence = a.timing.ok()?;
    if evidence.disputed_boundary().is_some() {
        return None;
    }
    let alignment = evidence.alignment();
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
            Ok((file, _)) => {
                read_subtitle(&path, file, remaining).map(|Parsed { cues, script }| {
                    let timing = if name.conflicts(&Name::parse(&path)) {
                        Err(ReviewReason::EpisodeMismatch)
                    } else {
                        assess(&timings(&cues))
                    };
                    Assessment {
                        timing,
                        cues,
                        script,
                        review: None,
                    }
                })
            }
            Err(err) => Err(err),
        };
        candidates.push(Candidate {
            path,
            origin: Origin::File,
            sources: vec![],
            result: result.map_err(|err| err.to_string()),
        });
    }
    Comparison {
        speech: None,
        report: Report::default(),
        one_time: None,
        analysis_error: None,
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

struct Parsed {
    pub cues: Vec<Cue>,
    pub script: Option<String>,
}

fn read_subtitle(path: &Path, file: File, remaining: &mut u64) -> io::Result<Parsed> {
    let mut input = Vec::new();
    file.take(FILE_LIMIT.min(*remaining) + 1)
        .read_to_end(&mut input)?;
    parse(path, &input, remaining)
}

fn decode_script(input: &[u8]) -> io::Result<String> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Expected a UTF-8 or BOM-marked UTF-16 script",
        )
    };
    let decode = match input {
        [0xff, 0xfe, ..] => u16::from_le_bytes,
        [0xfe, 0xff, ..] => u16::from_be_bytes,
        _ => {
            return str::from_utf8(input)
                .map(str::to_owned)
                .map_err(|_| invalid());
        }
    };
    let (words, remainder) = input.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(invalid());
    }
    char::decode_utf16(words.iter().copied().map(decode))
        .collect::<Result<String, _>>()
        .map_err(|_| invalid())
}

fn parse(path: &Path, input: &[u8], remaining: &mut u64) -> io::Result<Parsed> {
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
    let parsed = if crate::discovery::styled(path) {
        let text = decode_script(input)?;
        let mut cues = reelign_core::parse_ass(&text)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        // Scripts often group signs or speakers. Players go by time alone.
        cues.sort_by_key(|cue| cue.timing.start);
        Parsed {
            cues,
            script: Some(text),
        }
    } else {
        let text = str::from_utf8(input)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Expected a UTF-8 subtitle"))?;
        Parsed {
            cues: reelign_core::parse_srt(text)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?,
            script: None,
        }
    };
    *remaining -= bytes;
    Ok(parsed)
}

impl Comparison {
    pub(crate) fn empty(reference: PathBuf) -> Self {
        Self {
            reference,
            candidates: vec![],
            speech: None,
            report: Report::default(),
            one_time: None,
            analysis_error: None,
        }
    }

    /// Whether any optional source has been checked for this video.
    pub fn searched(&self) -> bool {
        !self.report.attempts.is_empty()
    }

    /// What the search left open for this target, or an earlier one if this
    /// one-time search did not ask for it.
    pub(crate) fn search_gap(&self, target: Target) -> Option<Gap> {
        match &self.one_time {
            Some(search) if search.target != target => {
                let mut others = search.others.iter();
                let (_, gap) = others.find(|(other, _)| *other == target)?;
                Some(gap.clone())
            }
            _ => {
                let failure = self.report.failure(target).map(Gap::Search);
                failure.or_else(|| self.report.listing(target).map(Gap::Listing))
            }
        }
    }

    /// Explain what each configured service found or why the search is incomplete.
    pub fn source_summary(&self) -> String {
        self.report.summary()
    }

    /// Whether search or local analysis can be retried with the current settings.
    pub fn retryable(&self) -> bool {
        self.analysis_error.is_some()
            || self.report.attempts.iter().any(|a| {
                matches!(
                    a.result,
                    Err(Failure::Unavailable
                        | Failure::PlexConflict
                        | Failure::Expired
                        | Failure::Unmapped
                        | Failure::InvalidResponse
                        | Failure::Throttled(_))
                )
            })
    }

    pub(crate) fn attach(&mut self, mut report: Report) {
        let mut downloads: Vec<_> = self
            .candidates
            .extract_if(.., |c| matches!(c.origin, Origin::Download(_)))
            .collect();
        for candidate in &mut self.candidates {
            candidate.sources.clear();
        }
        for index in 0..report.attempts.len() {
            let attempt = &report.attempts[index];
            if let Ok(Outcome::Embedded(stream)) = attempt.result {
                let Some(file) = self
                    .candidates
                    .iter_mut()
                    .find(|c| c.origin == Origin::Embedded(stream))
                else {
                    report.attempts[index].result = Err(Failure::Unmapped);
                    continue;
                };
                file.sources.push(attempt.source.label().to_owned());
            }
            let Ok(Outcome::Track(track)) = &attempt.result else {
                continue;
            };
            let label = track.label(attempt.source);
            let path = self.reference.with_extension(format!(
                "{}.{}.{}.{}",
                if track.bilingual {
                    "zh.en"
                } else {
                    &track.language
                },
                attempt.source.label(),
                track.id,
                track.extension
            ));
            let mut budget = FILE_LIMIT;
            let Ok(parsed) = parse(&path, track.text.as_bytes(), &mut budget) else {
                report.attempts[index].result = Err(Failure::InvalidResponse);
                continue;
            };
            let incoming = track.hint();
            if let Some(same) = self.candidates.iter_mut().find(|c| {
                use crate::catalog::targets::{hint, local_name};
                let Ok(a) = &c.result else { return false };
                if a.timing == Err(ReviewReason::EpisodeMismatch)
                    || a.cues != parsed.cues
                    || a.script != parsed.script
                {
                    return false;
                }
                // Keep a writable download if the same cues belong to an
                // ineligible sidecar or a stream that still needs correction.
                match c.origin {
                    Origin::Download(previous) => {
                        let Ok(Outcome::Track(other)) = &report.attempts[previous].result else {
                            return false;
                        };
                        other.hint() == incoming
                    }
                    Origin::File => {
                        hint(&self.reference, &c.path) == incoming
                            && (a.script.is_some()
                                || local_name(&self.reference, &c.path, incoming))
                    }
                    Origin::Embedded(_) => {
                        a.alignment() == Alignment::Unchanged
                            && a.disputed_boundary().is_none()
                            && hint(&self.reference, &c.path) == incoming
                    }
                }
            }) {
                same.sources.push(label);
                continue;
            }
            if let Some(i) = downloads.iter().position(|old| {
                old.sources.contains(&label)
                    && old
                        .result
                        .as_ref()
                        .is_ok_and(|a| a.cues == parsed.cues && a.script == parsed.script)
            }) {
                let mut retained = downloads.swap_remove(i);
                retained.origin = Origin::Download(index);
                retained.sources = vec![label];
                retained.path = path;
                self.candidates.push(retained);
                continue;
            }
            let Some(analysis) = &self.speech else {
                report.attempts[index].result = Err(Failure::InvalidResponse);
                continue;
            };
            let mut assessment = Assessment {
                timing: analysis
                    .track
                    .assess(&timings(&parsed.cues))
                    .map(Evidence::Speech),
                cues: parsed.cues,
                script: parsed.script,
                review: None,
            };
            analysis.prepare_review(&mut assessment);
            self.candidates.push(Candidate {
                path,
                origin: Origin::Download(index),
                sources: vec![label],
                result: Ok(assessment),
            });
        }
        sort(&mut self.candidates);
        self.report = report;
    }
}
