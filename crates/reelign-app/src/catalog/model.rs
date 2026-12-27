use std::{
    collections::{BTreeMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
};

use reelign_core::{EditionState, LibraryRoot};
use serde::{Deserialize, Serialize};

use super::{
    publication::{Approval, Proposal, Provenance, Publication, Save, SaveState},
    scan,
    series::Series,
    targets::{Reading, Target},
};
use crate::text::{Script, Timed, script};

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
    /// Check these editions again. AI timing asks OpenAI anew instead of using the answers it kept.
    AskAgain(Vec<i64>),
    /// Search the configured providers once for this edition and target.
    Search(Question),
    /// Save each accepted candidate. One failure leaves the other saves in place.
    Publish(Vec<Fix>),
    /// Remove unchanged outputs and restore their backups, if any.
    Undo(Vec<i64>),
    /// Accept these results without a change until the next check.
    Leave(Vec<Question>),
    /// Ask about these results again.
    Reopen(Vec<Question>),
    /// Replace the user's answers for these files.
    Need(Vec<(i64, Needs)>),
    /// Show the films of this series separately, or together again.
    GroupFilms {
        /// Series name as shown in the catalog.
        series: String,
        /// Whether the films belong together.
        together: bool,
    },
    /// Check the result of an interrupted operation without approving a new write.
    Recover(i64),
    /// Retry a pending refresh without retrying the write.
    RetryRefresh(i64),
    /// Stop unfinished checks and keep completed results.
    Cancel,
    /// Continue checks explicitly stopped by the user.
    Resume,
    /// Give AI timing another try with everything it could not finish.
    StartAi,
}

impl Command {
    pub(crate) fn needs_folder_lock(&self) -> bool {
        matches!(
            self,
            Self::Add(_)
                | Self::Rescan(_)
                | Self::Forget(_)
                | Self::RemoveUnavailable(_)
                | Self::Publish(_)
                | Self::Recover(_)
                | Self::RetryRefresh(_)
                | Self::Undo(_)
        )
    }
}

/// One candidate accepted by the reviewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fix {
    /// Opaque selection issued with the current check.
    pub approval: Approval,
    /// Language or combination confirmed by the reviewer.
    pub target: Target,
    /// Destination and replacement policy.
    pub save: Save,
    /// Milliseconds the reviewer added to every proposed time.
    pub shift_ms: i64,
}

/// A result of one specific check that waits for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Question {
    /// Edition that was checked.
    pub edition: i64,
    /// Check that produced the result. A newer check asks again.
    pub generation: i64,
    /// Affected target, or `None` for a problem of the whole file.
    pub target: Option<Target>,
}

/// What the user said about needing subtitles. It outlives the check that raised the question.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Needs {
    /// No subtitles in any language.
    pub nothing: bool,
    /// Answers about single languages.
    pub languages: BTreeMap<Target, bool>,
}

impl Needs {
    /// The answers once the user says that they need subtitles in these languages.
    pub fn with(&self, languages: &[Target]) -> Self {
        let mut needs = self.clone();
        needs.nothing = false;
        needs
            .languages
            .extend(languages.iter().map(|&target| (target, true)));
        needs
    }

    /// The answers once the user says that they need no subtitles at all.
    pub fn without_any(&self) -> Self {
        Self {
            nothing: true,
            languages: self.languages.clone(),
        }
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
    /// At least one edition is queued, being checked or on its way through AI timing.
    pub active: bool,
    /// At least one edition is queued or being checked, and its folder is there.
    pub checking: bool,
    /// At least one unfinished edition was canceled.
    pub paused: bool,
    /// Why AI timing cannot go on, while it is on.
    pub ai_stopped: Option<String>,
    /// A check or AI timing can only go on with at least one title once its video is back.
    pub away: bool,
}

impl Catalog {
    /// If AI timing is on, it needs its speech model by now. While everything is paused,
    /// the download waits too.
    pub fn wants_speech_model(&self) -> bool {
        self.ai_stopped.is_none() && (self.active || !self.paused)
    }

    /// Note which saved copies Plex was told about after this was read.
    pub fn note_refreshed(&mut self, copies: &HashSet<i64>) {
        let editions = self.items.iter_mut().flat_map(|item| &mut item.editions);
        for copy in editions.flat_map(|edition| &mut edition.publications) {
            if copy.needs_refresh && copies.contains(&copy.id) {
                (copy.needs_refresh, copy.refreshed, copy.detail) = (false, true, None);
            }
        }
    }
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
    /// Films that belong together, worked out from folders and titles.
    pub series: Option<Series>,
    /// Individually checkable video files.
    pub editions: Vec<Edition>,
}

impl Item {
    /// Unnumbered files in season folders are discoverable without assigning an episode.
    pub fn is_tv(&self) -> bool {
        self.episode.is_some() || self.unnumbered_season.is_some()
    }

    /// Title without a trailing year.
    pub fn name(&self) -> &str {
        scan::split_year(&self.title).0
    }

    /// Year in the title, if any.
    pub fn year(&self) -> Option<u16> {
        scan::split_year(&self.title).1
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
    /// Target of an unfinished one-off search, including after a worker restart.
    pub search_target: Option<Target>,
    /// Last completed source attempts, including read-only Plex listings.
    pub source_summary: Option<String>,
    /// Identifies the check behind the current results.
    pub generation: i64,
    /// Whether the current results can authorize a save.
    pub current: bool,
    /// Results the user chose to leave as they are. `None` stands for a problem of the whole file.
    pub left: Vec<Option<Target>>,
    /// What the user said about needing subtitles for this file.
    pub needs: Needs,
    /// These answers rule out every requested language, so there is nothing to check or ask.
    pub skipped: bool,
    /// Where AI timing is with the languages the check could not settle, while it is on.
    pub ai: Option<AiTiming>,
}

/// Progress of AI timing for one edition. Of several copies of a film, the first of these counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AiTiming {
    /// Its speech is being recognized or its lines are being matched.
    Running,
    /// Nothing has started yet.
    Waiting,
    /// Its video is not there, for example because its drive is not connected.
    Away,
    /// Stopped by the user.
    Paused,
}

/// What an edition needs from the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// The whole file could not be checked. The edition holds the reason.
    Blocked,
    /// A save was interrupted, or its result could not be verified.
    Unconfirmed(i64),
    /// A check found something other than subtitles in sync.
    Result(Target, Verdict),
}

impl Problem {
    /// Affected language. A failed check or save concerns the whole file.
    pub fn target(self) -> Option<Target> {
        match self {
            Self::Result(target, _) => Some(target),
            Self::Blocked | Self::Unconfirmed(_) => None,
        }
    }
}

impl Edition {
    /// Takes part in checks: the file is there and the user has not ruled out subtitles.
    pub fn wanted(&self) -> bool {
        !self.unavailable && !self.skipped
    }

    /// Problems in the order they should be handled, excluding settled ones.
    /// A language that could not be checked comes after those with something to decide.
    pub fn problems(&self) -> impl Iterator<Item = Problem> {
        let checked = self.wanted() && self.state == EditionState::Checked;
        let left = self.left.contains(&None);
        let blocked = !left && self.wanted() && self.state == EditionState::Blocked;
        // One question about the whole file at a time.
        let whole = self
            .publications
            .iter()
            .find(|p| match p.state {
                SaveState::Interrupted => true,
                SaveState::Unverified => !left,
                _ => false,
            })
            .map(|p| Problem::Unconfirmed(p.id))
            .or(blocked.then_some(Problem::Blocked));
        let results = self
            .unsettled()
            .filter(|r| checked && (self.ai.is_none() || r.untimed.is_empty()))
            .map(|r| Problem::Result(r.target, r.verdict));
        let (blocked, open): (Vec<_>, Vec<_>) =
            results.partition(|p| matches!(p, Problem::Result(_, Verdict::Blocked)));
        whole.into_iter().chain(open).chain(blocked)
    }

    /// Results other than in sync that the user has not settled in some other way.
    fn unsettled(&self) -> impl Iterator<Item = &Outcome> {
        self.results.iter().filter(|r| {
            r.verdict != Verdict::InSync
                && !self.left.contains(&Some(r.target))
                && self.open(r.target)
        })
    }

    /// The user neither saved a copy for this language nor ruled it out.
    fn open(&self, target: Target) -> bool {
        self.needs.languages.get(&target) != Some(&false)
            && !self.publications.iter().any(|p| {
                p.target == target && !matches!(p.state, SaveState::Blocked | SaveState::Undone)
            })
    }

    /// Languages AI timing can still settle.
    pub fn untimed(&self) -> impl Iterator<Item = Target> {
        let current = self.wanted() && self.current;
        self.unsettled()
            .filter(move |r| current && !r.untimed.is_empty())
            .map(|r| r.target)
    }

    /// AI timing has settled a language and would take it up again after a new check. What the
    /// last check found online is gone by then, unless every check searches `online`.
    pub fn can_ask_again(&self, online: bool) -> bool {
        self.wanted()
            && self.state == EditionState::Checked
            && self.ai != Some(AiTiming::Running)
            && (online || self.source_summary.is_none())
            && self.results.iter().any(|r| r.ai && self.open(r.target))
    }

    /// Result of the last check for this target.
    pub fn outcome(&self, target: Target) -> Option<&Outcome> {
        self.results.iter().find(|r| r.target == target)
    }

    /// Where a new copy for this language goes, unless the user chose another place.
    pub fn place(&self, target: Target) -> Place {
        let taken = self
            .outcome(target)
            .map_or([true; 2], |result| result.taken);
        let ours = |path: &Path| {
            let mut copies = self.publications.iter();
            copies.any(|p| {
                p.path == path && !matches!(p.state, SaveState::Blocked | SaveState::Undone)
            })
        };
        let [usual, second] = target.copy_paths(&self.path);
        match taken {
            [false, _] if !ours(&usual) => Place::Usual(usual),
            [_, false] if !ours(&second) => Place::Second(second),
            _ => Place::Exports,
        }
    }

    /// Permission to save this candidate, while its check is current.
    pub fn approval(&self, candidate: usize) -> Option<Approval> {
        self.current.then_some(Approval {
            id: self.id,
            generation: self.generation,
            index: candidate,
        })
    }

    /// Refer to one of this edition's current results.
    pub fn question(&self, target: Option<Target>) -> Question {
        Question {
            edition: self.id,
            generation: self.generation,
            target,
        }
    }
}

/// Where a copy goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// Beside the video, under the name a player looks for.
    Usual(PathBuf),
    /// Beside the video, under another name.
    Second(PathBuf),
    /// Nothing can be saved beside the video.
    Exports,
}

/// Target-specific conclusion of a read-only check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    /// Requested language or combination.
    pub target: Target,
    /// Conclusion for this target.
    pub verdict: Verdict,
    /// Positions of the previews behind the verdict, best first.
    pub files: Vec<usize>,
    /// Which names a copy beside the video cannot have: the one a player looks for, and the
    /// second one for when that is taken. The end of a check finds out. Until then, neither.
    pub taken: [bool; 2],
    /// A proposed file comes from a provider and needs individual review.
    #[serde(default)]
    pub downloaded: bool,
    /// What the check could not cover for this language. It could change the result.
    #[serde(default)]
    pub gaps: Vec<Gap>,
    /// Nothing shows that the file is in this language, so its lines have to be read first.
    #[serde(default)]
    pub guess: bool,
    /// Files whose timing the check could not settle but AI timing might, best first.
    #[serde(default)]
    pub untimed: Vec<Untimed>,
    /// AI timing reached this result after the check could not.
    #[serde(default)]
    pub ai: bool,
    /// Evidence or reason for the result.
    pub detail: String,
}

/// A readable file with uncertain timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Untimed {
    /// Position of its preview.
    pub file: usize,
    /// It could be in another requested language too.
    pub guess: bool,
}

/// A part of the check that failed for one language, with the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Gap {
    /// A subtitle file is unreadable, and nothing else settles the language.
    File(String),
    /// An online source failed.
    Search(String),
    /// Plex offers a subtitle without its text, and nothing else was found.
    Listing(String),
    /// AI timing could not finish.
    Ai(String),
}

impl Gap {
    /// A new online search could close it.
    pub fn is_search(&self) -> bool {
        matches!(self, Self::Search(_) | Self::Listing(_))
    }

    /// Explanation for the user.
    pub fn reason(&self) -> &str {
        match self {
            Self::File(reason)
            | Self::Search(reason)
            | Self::Listing(reason)
            | Self::Ai(reason) => reason,
        }
    }
}

/// Conclusion for one target. Only an explicit request can turn a fix into a save.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    /// A track the player can already use follows the speech.
    InSync,
    /// Exactly one result can be proposed for review.
    Fix(Change),
    /// The candidates leave a decision to the reviewer.
    Review(Doubt),
    /// Search completed without a candidate.
    Missing,
    /// No candidate, but the check has gaps that could have held one.
    Blocked,
}

/// A change that keeps every line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    /// Copy the file next to the video without retiming it.
    Copy,
    /// Save a copy as UTF-8 without retiming it, so that players show the right characters.
    Encode,
    /// Add this signed number of milliseconds.
    Shift(i64),
    /// Multiply by parts per million, then shift.
    Speed {
        /// Full multiplier. 1,000,000 keeps the speed.
        scale_ppm: u32,
        /// Milliseconds added after scaling.
        offset_ms: i64,
    },
    /// Give every line a time of its own. Parts of the file, or single lines, need different
    /// shifts.
    Matched,
}

/// Why a check cannot offer one fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Doubt {
    /// Several files fit with different text or timing.
    Choice,
    /// Parts of the file need different shifts.
    Cut,
    /// The speech does not confirm any timing.
    Timing,
    /// The fitting track has no supported writable source.
    ReadOnly,
    /// The file name does not identify one title or episode.
    Identity,
    /// The text is Chinese, but too short or too mixed to tell its form.
    Script,
    /// Only another form of Chinese was found.
    Only {
        /// What the text says it is.
        found: Target,
        /// The player can use it as it is.
        ready: bool,
    },
}

/// Stored evidence of an edition's last check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspection {
    /// Voice in each tenth of a second, from 0 to 10. Empty without decoded audio.
    pub speech: Vec<u8>,
    /// At least one candidate, in evidence order.
    pub files: Vec<Preview>,
}

/// Persisted evidence for one candidate, available even when offline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    /// File or embedded stream identifier.
    pub source: String,
    /// The text came from a provider, and no file holds it yet.
    #[serde(default)]
    pub online: bool,
    /// Language and timing evidence, or an error.
    pub detail: String,
    /// The only operation supported by this candidate.
    #[serde(default)]
    pub proposal: Proposal,
    #[serde(default)]
    pub(crate) origin: Provenance,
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

impl Preview {
    pub(super) fn script(&self) -> Script {
        script(self.timed())
    }

    pub(super) fn reading(&self, video: &Path) -> Reading {
        Reading::new(self.origin.hint(video), self.timed())
    }

    fn timed(&self) -> impl Iterator<Item = Timed<'_>> + Clone {
        self.cues
            .iter()
            .map(|line| (&line.original, line.text.as_str()))
    }

    /// The single change this candidate needs, if the check found one it can save.
    pub fn change(&self) -> Option<Change> {
        // The first lines can come from before the start of the film. They cannot move all the way.
        let middle = self.cues.get(self.cues.len().checked_sub(1)? / 2)?;
        let last = self.cues.last()?;
        let shift = |line: &Line| {
            Some(i64::from(line.proposed.as_ref()?.start) - i64::from(line.original.start))
        };
        match self.proposal {
            Proposal::Unchanged => Some(Change::Copy),
            Proposal::Encoded => Some(Change::Encode),
            Proposal::Matched => Some(Change::Matched),
            Proposal::Offset => shift(last).map(Change::Shift),
            Proposal::Drift => {
                let original = i64::from(last.original.start) - i64::from(middle.original.start);
                let proposed = i64::from(last.proposed.as_ref()?.start)
                    - i64::from(middle.proposed.as_ref()?.start);
                let scale = proposed.checked_mul(1_000_000)?.checked_div(original)?;
                let start = i64::from(middle.original.start) * scale / 1_000_000;
                Some(Change::Speed {
                    scale_ppm: scale.try_into().ok()?,
                    offset_ms: i64::from(middle.proposed.as_ref()?.start) - start,
                })
            }
            Proposal::Inspect | Proposal::InSync | Proposal::Sections => None,
        }
    }
}
