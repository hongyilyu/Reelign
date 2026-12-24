//! What lists, headlines and sentences call things.

use std::path::PathBuf;

use reelign_app::{
    AiTiming, Change, Doubt, Gap, Item, Outcome, Place, Problem, Publication, Save, SavePreference,
    SaveState, Verdict,
};

use super::{Case, Mark, Shelf, mark};

impl Shelf {
    /// Where a fix will go. The original always stays as it is.
    pub fn destination(
        &self,
        case: Case,
        save: Save,
        many: bool,
        chosen: SavePreference,
    ) -> String {
        if matches!(
            case.problem,
            Problem::Result(_, Verdict::Review(Doubt::Cut))
        ) {
            return "Check the lines around each cut first. The copy goes to Reelign’s exports folder."
                .into();
        }
        let name = |path: PathBuf| {
            let name = path.file_name().unwrap_or_default();
            name.to_string_lossy().into_owned()
        };
        let place = match (save, self.place(case)) {
            (Save::Alternate, _) => {
                return "Keeps an alternate beside the subtitle or, for downloads, the video. \
                        An occupied name sends the copy to exports."
                    .into();
            }
            (Save::Export, _) if chosen == SavePreference::Export => {
                return "Saves to Reelign’s exports folder as selected in Settings.".into();
            }
            (_, Place::Usual(_)) if many => "Saves a new file next to each video.".into(),
            (_, Place::Usual(path)) => format!("Saves {} next to the video.", name(path)),
            (_, Place::Second(_)) if many => {
                "The names a player looks for are taken, so each copy gets another name next to its video.".into()
            }
            (_, Place::Second(path)) => format!(
                "The name a player looks for is taken, so this saves {} next to the video.",
                name(path)
            ),
            (_, Place::Exports) if many => {
                "The copies can’t go next to these videos, so they go to Reelign’s exports folder.".into()
            }
            (_, Place::Exports) => {
                "The copy can’t go next to this video, so it goes to Reelign’s exports folder.".into()
            }
        };
        format!("{place} Your files stay as they are.")
    }

    /// Where the copies of a save are. Each belongs to the file with this number.
    pub fn saved(&self, copies: &[(i64, &Publication)]) -> String {
        const EXPORTS: &str = "in Reelign’s exports folder";
        let place = |&(id, copy): &(i64, &Publication)| {
            let video = self.find(id).and_then(|(_, edition)| edition.path.parent());
            match copy.state {
                SaveState::Exported => EXPORTS,
                _ if copy.path.parent() == video => "next to the video",
                _ => "next to the subtitle",
            }
        };
        let files = copies.iter().map(|&(id, _)| id).collect();
        let mut text = format!("Saved {}", self.names(&files));
        let places: Vec<_> = copies.iter().map(place).collect();
        let exported = places.iter().filter(|&&place| place == EXPORTS).count();
        match places.as_slice() {
            [place, others @ ..] if others.iter().all(|other| other == place) => {
                let many = if exported == 0 && !others.is_empty() {
                    "s"
                } else {
                    ""
                };
                text.push_str(&format!(" {place}{many}."));
            }
            _ if exported == 0 => text.push('.'),
            _ => text.push_str(&format!(
                ". {} went to Reelign’s exports folder.",
                number(exported)
            )),
        }
        if copies.iter().any(|(_, copy)| copy.needs_refresh) {
            text.push_str(" Plex refresh pending. Retry from the saved copy.");
        }
        text
    }
}

pub(in crate::library) fn season_name(season: Option<u16>) -> String {
    match season {
        Some(0) => "Specials".into(),
        Some(n) => format!("Season {n}"),
        None => "No season number".into(),
    }
}

pub(in crate::library) fn item_name(item: &Item) -> String {
    match item.episode {
        Some(e) => match e.season {
            Some(0) => format!("{}, special {}", item.title, e.number),
            Some(season) => format!("{}, season {season}, episode {}", item.title, e.number),
            None => format!("{}, episode {}", item.title, e.number),
        },
        None => item.title.clone(),
    }
}

/// The language of a result, and whether that is a guess.
pub(in crate::library) fn label(result: &Outcome) -> String {
    let label = result.target.label();
    if result.guess {
        format!("{label} (a guess)")
    } else {
        label.to_owned()
    }
}

/// Only the text is in question, because the file plays already or is not on disk yet.
pub(in crate::library) fn text_only(verdict: Verdict, online: bool) -> bool {
    match verdict {
        Verdict::Review(Doubt::Script) => true,
        Verdict::Review(Doubt::Only { ready, .. }) => ready || online,
        _ => false,
    }
}

/// Which language this is about. Some problems with Chinese already say so.
pub(super) fn about(result: &Outcome, what: String) -> String {
    match result.verdict {
        Verdict::Review(Doubt::Only { .. } | Doubt::Script) => what,
        _ => format!("{} {what}", label(result)),
    }
}

/// What the check could not cover, in full sentences.
pub(in crate::library) fn reasons(gaps: &[Gap]) -> String {
    let reasons: Vec<_> = gaps.iter().map(Gap::reason).collect();
    reasons.join(" ")
}

/// `ai` means that AI timing came to this result.
pub(in crate::library) fn brief(problem: Problem, ai: bool) -> String {
    match problem {
        Problem::Blocked => "couldn’t be checked".into(),
        Problem::Unconfirmed(_) => "save unconfirmed".into(),
        Problem::Result(_, verdict) => match verdict {
            Verdict::InSync => "available for playback".into(),
            Verdict::Missing if ai => "no good subtitle".into(),
            Verdict::Missing => "no subtitles".into(),
            Verdict::Blocked => "couldn’t be checked".into(),
            Verdict::Fix(Change::Matched) if ai => "AI fix ready".into(),
            Verdict::Fix(change) => brief_change(change),
            Verdict::Review(doubt) => match doubt {
                Doubt::Choice => "several files fit",
                Doubt::Cut => "different cut",
                Doubt::Timing => "timing unclear",
                Doubt::ReadOnly => "can’t save here",
                Doubt::Identity => "unclear name",
                Doubt::Script => "unclear kind of Chinese",
                Doubt::Only { found, .. } => return format!("{} instead", found.label()),
            }
            .into(),
        },
    }
}

pub(in crate::library) fn brief_change(change: Change) -> String {
    match change {
        Change::Shift(ms) => format!(
            "{} s {}",
            decimal(rounded(ms)),
            if ms < 0 { "late" } else { "early" }
        ),
        Change::Speed { .. } => "drifting".into(),
        Change::Copy => "copy as is".into(),
        Change::Encode => "unusual text format".into(),
        Change::Matched => "off by different amounts".into(),
    }
}

/// Where AI timing is with a title, for lists.
pub(in crate::library) fn progress(ai: AiTiming) -> &'static str {
    match ai {
        AiTiming::Running => "timing with AI",
        AiTiming::Waiting | AiTiming::Paused => "waiting for AI timing",
        AiTiming::Away => "waiting for its video",
    }
}

/// What the map says about an item when the pointer reaches it.
pub(in crate::library) fn status(item: &Item) -> String {
    match mark(item) {
        Mark::Waiting => "to check".into(),
        Mark::Checking => "checking".into(),
        Mark::Timing(ai) => progress(ai).into(),
        Mark::Gone => "not found".into(),
        Mark::Skipped => "no subtitles needed".into(),
        Mark::Fine => settled(item).into(),
        Mark::Decide | Mark::Stuck => {
            let mut editions = item.editions.iter();
            let first = editions.find_map(|e| Some((e, e.problems().next()?)));
            first.map_or_else(String::new, |(edition, problem)| {
                let result = problem.target().and_then(|t| edition.outcome(t));
                let brief = brief(problem, result.is_some_and(|result| result.ai));
                match result {
                    // The other languages can be fine.
                    Some(result) if edition.results.len() > 1 => about(result, brief),
                    _ => brief,
                }
            })
        }
    }
}

/// Why nothing is left to decide.
fn settled(item: &Item) -> &'static str {
    let editions = || item.editions.iter().filter(|e| !e.unavailable);
    let saved = |state| {
        editions()
            .flat_map(|e| &e.publications)
            .any(|p| p.state == state)
    };
    if saved(SaveState::Saved) {
        "fixed"
    } else if saved(SaveState::Exported) {
        "fixed copy exported"
    } else if editions().any(|e| !e.left.is_empty()) {
        "left as it was"
    } else {
        "available for playback"
    }
}

/// Nobody notices a hundredth of a second in a delay of several.
pub(super) fn rounded(ms: i64) -> i64 {
    let step = if ms.abs() >= 1_000 { 100 } else { 10 };
    (ms + ms.signum() * step / 2) / step * step
}

fn decimal(ms: i64) -> String {
    let text = format!("{:.2}", ms.unsigned_abs() as f64 / 1_000.);
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

pub(in crate::library) fn seconds(ms: i64) -> String {
    let value = decimal(ms);
    let unit = if value == "1" { "second" } else { "seconds" };
    format!("{value} {unit}")
}

pub(in crate::library) fn number(n: usize) -> String {
    let digits = n.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

pub(in crate::library) fn skipping(n: usize) -> String {
    let verb = if n == 1 { "doesn’t" } else { "don’t" };
    format!("{} {verb} need subtitles", number(n))
}

pub(in crate::library) fn plural(n: usize, one: &str) -> String {
    format!("{} {one}{}", number(n), if n == 1 { "" } else { "s" })
}

pub(in crate::library) fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [only] => only.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}
