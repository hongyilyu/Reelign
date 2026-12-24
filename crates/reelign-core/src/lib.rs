//! Subtitle cues, library concepts and check progress, independent of storage and the desktop.

#![deny(missing_docs)]

use std::path::PathBuf;

mod ass;
mod srt;

pub use ass::{AssError, parse_ass};
pub use reelign_align::{
    Alignment, Fit, Placement, ReviewReason, STEP_MS, Section, SpeechFit, SpeechTrack, assess,
    compare, place, review_sections,
};
pub use srt::{Cue, SrtError, parse_srt, without_tags};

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
