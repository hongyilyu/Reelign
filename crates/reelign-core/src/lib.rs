//! Subtitle cues, library concepts and check progress, independent of storage and the desktop.

#![deny(missing_docs)]

use std::path::PathBuf;

mod ass;
mod srt;

pub use ass::{AssError, parse_ass};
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

/// Durable progress of a single video across its selected subtitle targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditionState {
    /// No current check requested.
    Idle,
    /// Scheduled for the worker.
    Queued,
    /// Explicitly canceled, pending user action.
    Paused,
    /// Claimed by the worker.
    Checking,
    /// An operation failed and may need a retry.
    Blocked,
    /// All targets have current results, including review and missing outcomes.
    Checked,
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

/// Count a movie or episode once, even when its editions have different states.
pub fn item_status(editions: impl Iterator<Item = EditionState>) -> ItemStatus {
    use EditionState::*;
    use ItemStatus as Status;
    let mut status = None;
    for edition in editions {
        status = Some(match (edition, status) {
            (Checking, _) => return Status::Checking,
            (Blocked, _) | (_, Some(Status::Blocked)) => Status::Blocked,
            (Idle | Paused | Queued, _) | (_, Some(Status::Waiting)) => Status::Waiting,
            (Checked, _) => Status::Checked,
        });
    }
    status.unwrap_or(Status::Waiting)
}

#[cfg(test)]
mod tests {
    use super::{EditionState::*, ItemStatus, item_status};

    #[test]
    fn active_work_precedes_blocked_then_waiting() {
        let states = [Checking, Queued, Blocked, Checked];
        assert_eq!(item_status(states.into_iter()), ItemStatus::Checking);
        assert_eq!(item_status(states.into_iter().rev()), ItemStatus::Checking);
        assert_eq!(
            item_status(states[1..].iter().copied()),
            ItemStatus::Blocked
        );
        for state in [Idle, Paused, Queued] {
            assert_eq!(
                item_status([state, Checked].into_iter()),
                ItemStatus::Waiting
            );
        }
        assert_eq!(item_status([].into_iter()), ItemStatus::Waiting);
    }

    #[test]
    fn all_editions_must_finish() {
        assert_eq!(
            item_status([Checked, Checked].into_iter()),
            ItemStatus::Checked
        );
    }
}
