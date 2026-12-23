use std::{ops::Range, path::PathBuf};

use reelign_core::{EditionState, ItemStatus, LibraryRoot, item_status};
use serde::{Deserialize, Serialize};

use super::{
    publication::{Approval, Proposal, Publication, Save},
    targets::Target,
};

/// Catalog operations. Only explicit publication commands can modify sidecars.
#[derive(Debug)]
pub enum Command {
    /// Read the catalog without contacting the media folders.
    List,
    /// Remember and scan the selected directories.
    Add(Vec<PathBuf>),
    /// Reconcile one saved directory with the files on disk.
    Rescan(i64),
    /// Forget the folder, its checks and its cached evidence.
    Forget(i64),
    /// Remove only confirmed catalog entries that are still unavailable.
    RemoveUnavailable(Vec<i64>),
    /// Replace the independent subtitle targets for this library.
    Targets(Vec<Target>),
    /// Queue one check per selected edition, sharing its audio across targets.
    Check {
        /// Distinct video files in the requested group.
        editions: Vec<i64>,
        /// Include files with completed checks.
        recheck: bool,
    },
    /// Accept the inspected candidate for this specific target.
    Publish {
        /// Opaque selection issued with the current preview.
        approval: Approval,
        /// Language or combination confirmed by the reviewer.
        target: Target,
        /// Destination and replacement policy.
        save: Save,
    },
    /// Remove an unchanged output and restore its backup, if any.
    Undo(i64),
    /// Check the result of an interrupted operation without approving a new write.
    Recover(i64),
    /// Retry a pending refresh without retrying the write.
    RetryRefresh(i64),
    /// Stop unfinished checks and keep completed results.
    Cancel,
    /// Continue checks explicitly stopped by the user.
    Resume,
}

impl Command {
    pub(crate) fn needs_folder_lock(&self) -> bool {
        matches!(
            self,
            Self::Add(_)
                | Self::Rescan(_)
                | Self::Forget(_)
                | Self::RemoveUnavailable(_)
                | Self::Publish { .. }
                | Self::Recover(_)
                | Self::RetryRefresh(_)
                | Self::Undo(_)
        )
    }
}

/// A catalog snapshot. Large cue lists are fetched only on inspection.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Catalog {
    /// Saved directories, including unavailable shares.
    pub roots: Vec<LibraryRoot>,
    /// One entry per movie or episode.
    pub items: Vec<Item>,
    /// Requested tracks, shared across editions.
    pub targets: Vec<Target>,
    /// At least one edition is queued or being checked.
    pub active: bool,
    /// At least one unfinished edition was canceled.
    pub paused: bool,
}

/// A numbered episode. Specials belong to season zero, distinct from a missing season.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Episode {
    /// Season supplied by a tag or folder, if known.
    pub season: Option<u16>,
    /// Episode number within the season or an absolute episode number.
    pub number: u16,
}

/// One movie or episode, regardless of its number of editions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Movie or series title.
    pub title: String,
    /// Numbering, absent for a movie or an unresolved file in a season folder.
    pub episode: Option<Episode>,
    /// A known season folder with no identifiable episode number.
    pub unnumbered_season: Option<u16>,
    /// Naming hints conflict or leave this file unresolved.
    pub ambiguous: bool,
    /// Individually checkable video files.
    pub editions: Vec<Edition>,
}

impl Item {
    /// Unnumbered files in season folders are discoverable without assigning an episode.
    pub fn is_tv(&self) -> bool {
        self.episode.is_some() || self.unnumbered_season.is_some()
    }

    /// Count this item once, prioritizing active, blocked and unfinished work in order.
    pub fn status(&self) -> ItemStatus {
        item_status(
            self.editions
                .iter()
                .filter(|e| !e.unavailable)
                .map(|e| e.state),
        )
    }

    /// A completed item with at least one result requiring human review.
    pub fn review(&self) -> bool {
        self.status() == ItemStatus::Checked
            && self
                .editions
                .iter()
                .filter(|e| !e.unavailable)
                .flat_map(|e| &e.results)
                .any(|r| r.verdict == Verdict::Review)
    }

    /// A completed item with at least one missing track.
    pub fn missing(&self) -> bool {
        self.status() == ItemStatus::Checked
            && self
                .editions
                .iter()
                .filter(|e| !e.unavailable)
                .flat_map(|e| &e.results)
                .any(|r| r.verdict == Verdict::Missing)
    }
}

/// A particular file and its most recent check evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edition {
    /// Stable local identifier, never reused after removal.
    pub id: i64,
    /// Folder that owns this file.
    pub root_id: i64,
    /// Absolute path as discovered.
    pub path: PathBuf,
    /// The last inventory could not find this copy. Stored cues remain inspectable.
    pub unavailable: bool,
    /// Progress for the current edition job.
    pub state: EditionState,
    /// Last available results, retained during retries. Only checked editions count toward completion.
    pub results: Vec<Outcome>,
    /// Reason a check could not be completed.
    pub error: Option<String>,
    /// At least one stored candidate can be inspected, even after a partial failure.
    pub has_preview: bool,
    /// Publication history, independent of check progress.
    pub publications: Vec<Publication>,
    /// Audio stream used as the timing reference.
    pub audio: Option<String>,
    /// Last completed source attempts, including read-only Plex listings.
    pub source_summary: Option<String>,
}

/// Target-specific conclusion of a read-only check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    /// Requested language or combination.
    pub target: Target,
    /// Conclusion for this target.
    pub verdict: Verdict,
    /// Evidence or reason for the result.
    pub detail: String,
}

/// A successful local search can still require human review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    /// Verify the candidate's language, identity and timing.
    Review,
    /// Search completed without a candidate.
    Missing,
}

/// Persisted evidence for one candidate, available even when offline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    /// File or embedded stream identifier.
    pub source: String,
    /// Language and timing evidence, or an error.
    pub detail: String,
    /// The only operation supported by this candidate.
    #[serde(default)]
    pub proposal: Proposal,
    #[serde(default)]
    pub(crate) origin: Vec<u8>,
    /// Issued only when inspecting a current, completed check.
    #[serde(skip)]
    pub approval: Option<Approval>,
    /// Original lines in authored order.
    pub cues: Vec<Line>,
}

/// One subtitle entry, with both timelines expressed in milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    /// Original entry time.
    pub original: Range<u32>,
    /// Suggested entry time, if available.
    pub proposed: Option<Range<u32>>,
    /// Text including authored line breaks.
    pub text: String,
}
