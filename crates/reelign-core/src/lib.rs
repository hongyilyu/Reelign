//! Subtitle cues, library concepts and check progress, independent of storage and the desktop.

#![deny(missing_docs)]

use std::path::PathBuf;

mod srt;

pub use reelign_align::{
    Alignment, Fit, ReviewReason, Section, SpeechFit, SpeechTrack, assess, compare, review_sections,
};
pub use srt::{Cue, SrtError, parse_srt};

/// A folder chosen by the user. Its record survives a disconnected mount.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryRoot {
    /// Local catalog identifier.
    pub id: i64,
    /// Absolute path on the desktop, never a remote server path.
    pub path: PathBuf,
}

/// One current check for an edition, audio track and subtitle target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    /// Work has yet to start.
    Waiting,
    /// Work is active.
    Checking,
    /// An operation failed and may need a retry.
    Blocked,
    /// All searches finished and no candidate matched.
    Missing,
    /// A timing assessment is available. Publication is a separate operation.
    Assessed(Alignment),
}

/// Mutually exclusive states for one movie or episode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemStatus {
    /// At least one check has yet to start.
    Waiting,
    /// At least one check is active.
    Checking,
    /// Work is blocked and no checks are active.
    Blocked,
    /// Every requested check has a current result.
    Checked,
}

/// Aggregate only the current checks for a single item, across editions and targets.
pub fn item_status(checks: &[Check]) -> ItemStatus {
    if checks.contains(&Check::Checking) {
        ItemStatus::Checking
    } else if checks.contains(&Check::Blocked) {
        ItemStatus::Blocked
    } else if checks.is_empty() || checks.contains(&Check::Waiting) {
        ItemStatus::Waiting
    } else {
        ItemStatus::Checked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_work_precedes_blocked_then_waiting() {
        let checks = [
            Check::Checking,
            Check::Waiting,
            Check::Blocked,
            Check::Missing,
        ];
        assert_eq!(item_status(&checks), ItemStatus::Checking);
        assert_eq!(item_status(&checks[1..]), ItemStatus::Blocked);
        assert_eq!(
            item_status(&[Check::Waiting, Check::Missing]),
            ItemStatus::Waiting
        );
        assert_eq!(item_status(&[]), ItemStatus::Waiting);
    }

    #[test]
    fn review_and_missing_are_completed_checks() {
        let review = Check::Assessed(Alignment::Review(ReviewReason::Sparse));
        assert_eq!(item_status(&[review, Check::Missing]), ItemStatus::Checked);
    }
}
