//! What the library looks like to the user: rows of titles and the decisions they need.

use std::collections::{BTreeMap, HashMap, HashSet};

use reelign_app::{
    Catalog, Change, Doubt, Edition, EditionState, Fix, Gap, Item, Needs, Outcome, Problem, Save,
    SaveState, Target, Verdict,
};

/// A film series keeps its films apart. A show treats a season as one release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    Show,
    Series,
    Film,
}

/// Identifies a row across snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Key {
    Show(String),
    /// TV files without an episode number.
    Loose,
    Series(String),
    Film(i64),
}

pub(super) struct Row {
    pub key: Key,
    pub name: String,
    /// Item positions by season. Films use one group.
    pub groups: Vec<(Option<u16>, Vec<usize>)>,
}

impl Row {
    pub fn kind(&self) -> Kind {
        match self.key {
            Key::Show(_) | Key::Loose => Kind::Show,
            Key::Series(_) => Kind::Series,
            Key::Film(_) => Kind::Film,
        }
    }

    pub fn items(&self) -> impl Iterator<Item = usize> {
        self.groups.iter().flat_map(|(_, items)| items).copied()
    }
}

/// How an item appears on the map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mark {
    Waiting,
    Checking,
    /// Waits for a decision.
    Decide,
    /// Nothing to work with: no subtitles, or the check failed.
    Stuck,
    Fine,
    /// The user needs no subtitles for it.
    Skipped,
    /// The last scan could not find the file.
    Gone,
}

impl Mark {
    pub fn needs_user(self) -> bool {
        matches!(self, Self::Decide | Self::Stuck)
    }
}

/// Whether a file that takes part in checks is in one of these states.
fn any_in(item: &Item, states: &[EditionState]) -> bool {
    let mut files = item.editions.iter().filter(|e| e.wanted());
    files.any(|e| states.contains(&e.state))
}

pub(super) fn mark(item: &Item) -> Mark {
    if item.editions.iter().all(|e| e.unavailable) {
        return Mark::Gone;
    }
    // Results of one copy wait while another copy is in the current run.
    if any_in(item, &[EditionState::Checking]) {
        return Mark::Checking;
    }
    if any_in(item, &[EditionState::Queued, EditionState::Paused]) {
        return Mark::Waiting;
    }
    match item.editions.iter().flat_map(Edition::problems).next() {
        Some(Problem::Blocked | Problem::Result(_, Verdict::Missing | Verdict::Blocked)) => {
            Mark::Stuck
        }
        Some(_) => Mark::Decide,
        None if any_in(item, &[EditionState::Idle]) => Mark::Waiting,
        None if !item.editions.iter().any(Edition::wanted) => Mark::Skipped,
        None => Mark::Fine,
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Count {
    /// Titles that take part in checks.
    pub total: usize,
    /// Titles that need no subtitles.
    pub skipped: usize,
    pub waiting: usize,
    pub checking: usize,
    pub decide: usize,
    pub stuck: usize,
    pub fine: usize,
}

impl Count {
    fn add(&mut self, mark: Mark) {
        let slot = match mark {
            Mark::Waiting => &mut self.waiting,
            Mark::Checking => &mut self.checking,
            Mark::Decide => &mut self.decide,
            Mark::Stuck => &mut self.stuck,
            Mark::Fine => &mut self.fine,
            Mark::Skipped => {
                self.skipped += 1;
                return;
            }
            Mark::Gone => return,
        };
        *slot += 1;
        self.total += 1;
    }

    pub fn done(&self) -> usize {
        self.total - self.waiting - self.checking
    }

    /// Every title whose file is there.
    pub fn all(&self) -> usize {
        self.total + self.skipped
    }

    pub fn needs_user(&self) -> usize {
        self.decide + self.stuck
    }
}

/// One problem of one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Case {
    pub item: usize,
    pub edition: usize,
    pub problem: Problem,
}

/// One file, and the language a decision about it concerns. It outlives a snapshot.
pub(super) type Subject = (i64, Option<Target>);

/// Cases one answer settles. Episodes of a season with the same problem share a decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Decision {
    pub kind: Kind,
    pub cases: Vec<Case>,
}

impl Decision {
    /// Its titles, each once.
    pub fn items(&self) -> Vec<usize> {
        let mut items: Vec<_> = self.cases.iter().map(|case| case.item).collect();
        items.dedup();
        items
    }
}

/// Decisions of the same nature, in the order the summary lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Topic {
    Unconfirmed,
    Shift,
    Speed,
    Copy,
    Look,
    /// Chinese was asked for in the first form and found in the second.
    Only(Target, Target),
    /// No subtitles in this language, and the user has not said whether they need them.
    Ask(Target),
    Missing(Target),
    /// `None` for whole files, or when only one language was requested.
    Blocked(Option<Target>),
}

impl Topic {
    /// `language` is given when more than one was requested.
    pub fn headline(self, n: usize, language: Option<&str>) -> String {
        let one = n == 1;
        let subtitles =
            language.map_or_else(|| "subtitles".into(), |name| format!("{name} subtitles"));
        let n = number(n);
        match self {
            Self::Unconfirmed => format!(
                "{n} {} unconfirmed",
                if one { "save is" } else { "saves are" }
            ),
            Self::Shift => format!("{n} {} early or late", if one { "is" } else { "are" }),
            Self::Speed if one => format!("{n} drifts as it plays"),
            Self::Speed => format!("{n} drift as they play"),
            Self::Copy => format!(
                "{n} {} be copied without shifting the timing",
                if one { "file can" } else { "files can" }
            ),
            Self::Look => format!("{n} {} a closer look", if one { "needs" } else { "need" }),
            Self::Only(asked, found) => format!(
                "{n} {} {} instead of {}",
                if one { "has" } else { "have" },
                found.label(),
                asked.label()
            ),
            Self::Ask(_) => format!(
                "{n} {} no {subtitles}. Do you need {}?",
                if one { "has" } else { "have" },
                if one { "any" } else { "them" }
            ),
            Self::Missing(_) => {
                format!("{n} still need{} {subtitles}", if one { "s" } else { "" })
            }
            Self::Blocked(None) => format!("{n} couldn’t be checked"),
            Self::Blocked(Some(_)) => format!("{n} couldn’t be checked for {subtitles}"),
        }
    }
}

#[derive(Default)]
pub(super) struct Shelf {
    pub catalog: Catalog,
    pub rows: Vec<Row>,
    /// In the order of the rows, so working through them moves down the map.
    pub decisions: Vec<Decision>,
    pub count: Count,
}

impl Shelf {
    pub fn new(catalog: Catalog) -> Self {
        let rows = rows(&catalog.items);
        let mut shelf = Self {
            catalog,
            rows,
            ..Self::default()
        };
        shelf.count = shelf.tally(0..shelf.catalog.items.len());
        shelf.decisions = shelf
            .rows
            .iter()
            .flat_map(|row| shelf.decide(row))
            .collect();
        shelf
    }

    pub fn tally(&self, items: impl IntoIterator<Item = usize>) -> Count {
        let mut count = Count::default();
        for item in items {
            count.add(mark(&self.catalog.items[item]));
        }
        count
    }

    fn decide(&self, row: &Row) -> Vec<Decision> {
        let mut found: Vec<Decision> = vec![];
        for (_, items) in &row.groups {
            let start = found.len();
            for &item in items {
                for (edition, file) in self.catalog.items[item].editions.iter().enumerate() {
                    for problem in file.problems() {
                        let case = Case {
                            item,
                            edition,
                            problem,
                        };
                        let shared = found[start..].iter_mut().find(|decision| {
                            matches!(row.key, Key::Show(_)) && self.alike(decision.cases[0], case)
                        });
                        match shared {
                            Some(decision) => decision.cases.push(case),
                            None => found.push(Decision {
                                kind: row.kind(),
                                cases: vec![case],
                            }),
                        }
                    }
                }
            }
        }
        found
    }

    /// Episodes from one release are off by nearly the same amount. Each keeps its own measurement.
    fn alike(&self, a: Case, b: Case) -> bool {
        match (a.problem, b.problem) {
            (Problem::Blocked | Problem::Result(_, Verdict::Blocked), _) => {
                a.problem == b.problem
                    && self.edition(a).search_target.is_none()
                    && self.edition(b).search_target.is_none()
                    && self.edition(a).error == self.edition(b).error
                    && self.gaps(a) == self.gaps(b)
            }
            (Problem::Result(x, Verdict::Missing), Problem::Result(y, Verdict::Missing)) => {
                x == y && self.topic(a) == self.topic(b)
            }
            (
                Problem::Result(x, one @ Verdict::Review(Doubt::Only { .. })),
                Problem::Result(y, two),
            ) => (x, one) == (y, two) && !self.needs_own_look(a) && !self.needs_own_look(b),
            (Problem::Result(x, Verdict::Fix(one)), Problem::Result(y, Verdict::Fix(two))) => {
                let taken = |case| self.edition(case).outcome(x).map(|o| o.name_taken);
                x == y
                    && !self.needs_own_look(a)
                    && !self.needs_own_look(b)
                    && taken(a) == taken(b)
                    && match (one, two) {
                        (Change::Copy, Change::Copy) | (Change::Encode, Change::Encode) => true,
                        (Change::Shift(a), Change::Shift(b)) => {
                            a.signum() == b.signum() && (a - b).abs() <= 300
                        }
                        (
                            Change::Speed { scale_ppm: a, .. },
                            Change::Speed { scale_ppm: b, .. },
                        ) => a.abs_diff(b) <= 1_000,
                        _ => false,
                    }
            }
            _ => false,
        }
    }

    pub fn outcome(&self, case: Case) -> Option<&Outcome> {
        self.edition(case).outcome(case.problem.target()?)
    }

    pub fn downloaded(&self, case: Case) -> bool {
        self.outcome(case).is_some_and(|o| o.downloaded)
    }

    /// The reader has to see the lines before answering: a download, a guessed language, or
    /// another form of Chinese that does not play or hides an unreadable file.
    pub fn needs_own_look(&self, case: Case) -> bool {
        let unasked = |o: &Outcome| match o.verdict {
            Verdict::Review(Doubt::Only { ready, .. }) => {
                !ready || o.gaps.iter().any(|gap| !gap.is_search())
            }
            _ => false,
        };
        self.outcome(case)
            .is_some_and(|o| o.downloaded || o.guess || unasked(o))
    }

    pub fn gaps(&self, case: Case) -> &[Gap] {
        self.outcome(case).map_or(&[], |outcome| &outcome.gaps)
    }

    pub fn topic(&self, case: Case) -> Topic {
        match case.problem {
            Problem::Unconfirmed(_) => Topic::Unconfirmed,
            Problem::Blocked => Topic::Blocked(None),
            Problem::Result(target, Verdict::Blocked) => {
                Topic::Blocked(self.language(case).map(|_| target))
            }
            Problem::Result(target, Verdict::Missing) => {
                match self.edition(case).needs.languages.get(&target) {
                    None => Topic::Ask(target),
                    Some(_) => Topic::Missing(target),
                }
            }
            Problem::Result(target, Verdict::Review(Doubt::Only { found, .. })) => {
                Topic::Only(target, found)
            }
            Problem::Result(_, Verdict::Review(_) | Verdict::InSync) => Topic::Look,
            Problem::Result(_, Verdict::Fix(change)) => match change {
                Change::Shift(_) => Topic::Shift,
                Change::Speed { .. } => Topic::Speed,
                Change::Copy | Change::Encode => Topic::Copy,
            },
        }
    }

    /// What to remember once the user has said whether they need the missing subtitles.
    pub fn answered(&self, cases: &[Case], needed: bool) -> Vec<(i64, Needs)> {
        let mut answers = BTreeMap::<i64, Needs>::new();
        for &case in cases {
            let edition = self.edition(case);
            let needs = answers
                .entry(edition.id)
                .or_insert_with(|| edition.needs.clone());
            needs
                .languages
                .extend(case.problem.target().map(|t| (t, needed)));
        }
        answers.into_iter().collect()
    }

    /// Answers for files with a changed tick: no subtitles at all, or every requested language.
    pub fn ticked(&self, changed: &HashMap<i64, bool>) -> Vec<(i64, Needs)> {
        let answer = |e: &Edition| {
            let needs = match changed.get(&e.id)? {
                true => e.needs.without_any(),
                false => e.needs.with(&self.catalog.targets),
            };
            Some((e.id, needs))
        };
        self.editions().filter_map(answer).collect()
    }

    /// Requested languages the user has ruled out for any of these files.
    pub fn refused(&self, editions: &[&Edition]) -> Vec<Target> {
        let refused = |e: &Edition, target: &Target| {
            e.skipped || e.needs.languages.get(target) == Some(&false)
        };
        let mut languages = self.catalog.targets.clone();
        languages.retain(|target| editions.iter().any(|e| refused(e, target)));
        languages
    }

    pub fn item(&self, case: Case) -> &Item {
        &self.catalog.items[case.item]
    }

    pub fn edition(&self, case: Case) -> &Edition {
        &self.item(case).editions[case.edition]
    }

    pub fn subject(&self, case: Case) -> Subject {
        (self.edition(case).id, case.problem.target())
    }

    /// The decision about this subject, or else the first one about the same file.
    pub fn decision_for(&self, subject: Subject) -> Option<usize> {
        self.position(|s| s == subject)
            .or_else(|| self.position(|s| s.0 == subject.0))
    }

    pub fn position(&self, about: impl Fn(Subject) -> bool) -> Option<usize> {
        let cases = |d: &Decision| d.cases.iter().any(|&case| about(self.subject(case)));
        self.decisions.iter().position(cases)
    }

    /// The title before or after this file's title in the order of the rows, or the first one.
    pub fn beside(&self, edition: Option<i64>, after: bool) -> Option<Subject> {
        let order: Vec<_> = self.rows.iter().flat_map(Row::items).collect();
        let items = &self.catalog.items;
        let holds = |&i: &usize| items[i].editions.iter().any(|e| Some(e.id) == edition);
        let next = match order.iter().position(holds) {
            Some(at) if after => at + 1,
            Some(at) => at.checked_sub(1)?,
            None => 0,
        };
        order.get(next).map(|&i| subject(&items[i]))
    }

    pub fn find(&self, edition: i64) -> Option<(&Item, &Edition)> {
        self.catalog.items.iter().find_map(|item| {
            let edition = item.editions.iter().find(|e| e.id == edition)?;
            Some((item, edition))
        })
    }

    pub fn row(&self, key: &Key) -> Option<&Row> {
        self.rows.iter().find(|row| row.key == *key)
    }

    pub fn titles(&self, decision: &Decision) -> usize {
        decision.items().len()
    }

    pub fn title(&self, decision: &Decision) -> String {
        let item = self.item(decision.cases[0]);
        match item.episode {
            Some(episode) if self.titles(decision) > 1 => {
                format!(
                    "{}, {}",
                    item.title,
                    season_name(episode.season).to_lowercase()
                )
            }
            _ => item_name(item),
        }
    }

    /// Language of the problem, when more than one was requested.
    pub fn language(&self, case: Case) -> Option<&'static str> {
        let target = case.problem.target()?;
        (self.catalog.targets.len() > 1).then(|| target.label())
    }

    /// Language to name before the sentence, unless the sentence is sure to name it.
    pub fn prefix(&self, case: Case) -> Option<&'static str> {
        match self.topic(case) {
            Topic::Only(..) | Topic::Ask(_) => None,
            _ => self.language(case),
        }
    }

    /// Rows of this kind and how many of their titles take part in checks.
    pub fn wanted(&self, kind: Kind) -> Vec<(&Row, usize)> {
        let rows = self.rows.iter().filter(|row| row.kind() == kind);
        rows.map(|row| (row, self.tally(row.items()).total))
            .filter(|&(_, titles)| titles > 0)
            .collect()
    }

    /// Two or three words for lists.
    pub fn brief(&self, decision: &Decision) -> String {
        let case = decision.cases[0];
        let mut what = brief(case.problem);
        if self.language(case).is_some()
            && let Some(result) = self.outcome(case)
        {
            what = about(result, what);
        }
        match self.titles(decision) {
            1 => what,
            n => format!("{}, {what}", plural(n, "episode")),
        }
    }

    pub fn sentence(&self, decision: &Decision) -> String {
        let case = decision.cases[0];
        let shifts = decision.cases.iter().filter_map(|case| match case.problem {
            Problem::Result(_, Verdict::Fix(Change::Shift(ms))) => Some(ms),
            _ => None,
        });
        let varied = shifts.clone().min() != shifts.max();
        match case.problem {
            Problem::Result(target, verdict) => match verdict {
                Verdict::Fix(Change::Shift(ms)) => format!(
                    "Subtitles appear {}{} {}.",
                    if varied { "about " } else { "" },
                    seconds(rounded(ms)),
                    if ms < 0 { "late" } else { "early" }
                ),
                Verdict::Fix(Change::Speed { scale_ppm, .. }) => format!(
                    "Subtitles run {} and drift further off.",
                    if scale_ppm > 1_000_000 { "fast" } else { "slow" }
                ),
                Verdict::Fix(Change::Copy) if self.downloaded(case) => {
                    "The download needs a file for playback. Check the text and timing before copying.".into()
                }
                Verdict::Fix(Change::Copy) => {
                    "The subtitle is stored separately. Check it before copying without a shift.".into()
                }
                Verdict::Fix(Change::Encode) => {
                    "The timing fits, but some players can’t read this text format. A new copy fixes that."
                        .into()
                }
                Verdict::Missing => {
                    if matches!(self.topic(case), Topic::Ask(_)) {
                        let language = self.language(case);
                        let what = language.map_or_else(String::new, |name| format!("{name} "));
                        format!("No matching subtitle file. Do you need {what}subtitles?")
                    } else {
                        "Still no matching subtitle file. Add one beside this video or check your sources."
                            .into()
                    }
                }
                Verdict::Review(doubt) => match doubt {
                    Doubt::Choice => "More than one subtitle file fits. Pick the one you want.",
                    Doubt::Cut => "The subtitles were made for a different cut. Parts of the video need different shifts.",
                    Doubt::Timing => "Check the timing against the video before using this track.",
                    Doubt::ReadOnly => "This track is embedded, styled or lacks verified source text. Open the video to work with it.",
                    Doubt::Identity => "The file name doesn’t say clearly which title this is. Open the video to check it yourself.",
                    Doubt::Script => "The text is too short or too mixed to tell which kind of Chinese it is. Read the lines before you use it.",
                    Doubt::Only { found, ready } => {
                        let rest = if ready { "" } else { ", and that file can’t be used as it is" };
                        let (found, asked) = (found.label(), target.label());
                        return format!("{found} was found instead of {asked}{rest}.");
                    }
                }
                .into(),
                Verdict::Blocked => {
                    let mut text = reasons(self.gaps(case));
                    let results = self.edition(case).results.iter();
                    let fine = results.filter(|r| r.verdict == Verdict::InSync);
                    let fine: Vec<_> = fine.map(label).collect();
                    if !fine.is_empty() && decision.cases.len() == 1 {
                        let verb = if fine.len() == 1 { "is" } else { "are" };
                        text.push_str(&format!(" {} {verb} available for playback.", list(&fine)));
                    }
                    text
                }
                Verdict::InSync => String::new(),
            },
            Problem::Blocked => self
                .edition(case)
                .error
                .clone()
                .unwrap_or_else(|| "The check could not finish.".into()),
            Problem::Unconfirmed(id) => match self
                .edition(case)
                .publications
                .iter()
                .find(|p| p.id == id)
            {
                Some(copy) if copy.state == SaveState::Interrupted => {
                    "Reelign stopped while saving this file. Check what is on disk before trying again."
                        .into()
                }
                Some(copy) => copy
                    .detail
                    .clone()
                    .unwrap_or_else(|| "The saved copy could not be verified.".into()),
                None => String::new(),
            },
        }
    }

    /// Everything needed to save a case. `picked` replaces the best file.
    pub fn fix(&self, case: Case, picked: Option<usize>, shift_ms: i64) -> Option<Fix> {
        let Problem::Result(target, verdict) = case.problem else {
            return None;
        };
        let edition = self.edition(case);
        let outcome = edition.outcome(target)?;
        let save = match verdict {
            Verdict::Fix(_) | Verdict::Review(Doubt::Choice) if !outcome.name_taken => {
                Save::BesideVideo
            }
            // Players would keep showing the file that holds the name.
            Verdict::Fix(Change::Encode) => Save::Alternate,
            Verdict::Fix(_) | Verdict::Review(Doubt::Choice | Doubt::Cut) => Save::Export,
            _ => return None,
        };
        let file = picked.or_else(|| outcome.files.first().copied())?;
        Some(Fix {
            approval: edition.approval(file)?,
            target,
            save,
            shift_ms,
        })
    }

    /// "10 episodes of Harbor, an episode of Meridian Line and 2 Lantern Street films"
    pub fn describe(&self, items: &[usize]) -> String {
        // Shows and film series go by their name once.
        let name = |i: usize| {
            let item = &self.catalog.items[i];
            match (&item.episode, &item.series) {
                (Some(_), _) => (item.title.as_str(), true),
                (None, Some(series)) => (series.name.as_str(), false),
                (None, None) => (item.name(), false),
            }
        };
        let mut groups: Vec<(usize, usize)> = vec![];
        for &i in items {
            match groups.iter_mut().find(|(first, _)| name(*first) == name(i)) {
                Some((_, count)) => *count += 1,
                None => groups.push((i, 1)),
            }
        }
        let more = groups.len().saturating_sub(4);
        let shown = if more > 0 { 3 } else { groups.len() };
        let mut names: Vec<_> = groups[..shown]
            .iter()
            .map(|&(first, count)| match (name(first), count) {
                ((show, true), 1) => format!("an episode of {show}"),
                ((show, true), n) => format!("{} of {show}", plural(n, "episode")),
                (_, 1) => self.catalog.items[first].name().to_owned(),
                ((series, false), n) => format!("{} {series} films", number(n)),
            })
            .collect();
        if more > 0 {
            names.push(format!("{} more", number(groups.len() - shown)));
        }
        let mut text = list(&names);
        if let Some(first) = text.get(..1) {
            text.replace_range(..1, &first.to_uppercase());
        }
        text
    }

    /// Titles with an available file in one of these states. A title can have copies in several.
    pub fn titles_in(&self, states: &[EditionState]) -> usize {
        let items = self.catalog.items.iter();
        items.filter(|item| any_in(item, states)).count()
    }

    /// Files whose check has not been requested.
    pub fn unchecked(&self) -> Vec<i64> {
        self.editions()
            .filter(|e| e.wanted() && e.state == EditionState::Idle)
            .map(|e| e.id)
            .collect()
    }

    pub fn has_results(&self) -> bool {
        self.editions().any(|e| !e.results.is_empty())
    }

    pub fn editions(&self) -> impl Iterator<Item = &Edition> {
        self.catalog.items.iter().flat_map(|item| &item.editions)
    }

    /// The title these files belong to, or how many titles.
    pub fn names(&self, files: &HashSet<i64>) -> String {
        let holds = |item: &&Item| item.editions.iter().any(|e| files.contains(&e.id));
        let mut items = self.catalog.items.iter().filter(holds);
        match (items.next(), items.count()) {
            (Some(only), 0) => item_name(only),
            (first, more) => plural(usize::from(first.is_some()) + more, "title"),
        }
    }
}

/// What a click on a title opens: its first problem, or its first file.
pub(super) fn subject(item: &Item) -> Subject {
    let problem = item
        .editions
        .iter()
        .find_map(|e| Some((e.id, e.problems().next()?.target())));
    problem.unwrap_or((item.editions[0].id, None))
}

fn rows(items: &[Item]) -> Vec<Row> {
    let mut shows = BTreeMap::<&str, BTreeMap<Option<u16>, Vec<usize>>>::new();
    let mut series = BTreeMap::<&str, Vec<usize>>::new();
    let mut loose = BTreeMap::<Option<u16>, Vec<usize>>::new();
    let mut films = vec![];
    let mut names = HashMap::<&str, usize>::new();
    for (i, item) in items.iter().enumerate() {
        if let Some(episode) = item.episode {
            shows
                .entry(&item.title)
                .or_default()
                .entry(episode.season)
                .or_default()
                .push(i);
        } else if item.is_tv() {
            loose.entry(item.unnumbered_season).or_default().push(i);
        } else if let Some(place) = &item.series {
            series.entry(&place.name).or_default().push(i);
        } else {
            *names.entry(item.name()).or_default() += 1;
            films.push(i);
        }
    }
    let mut rows: Vec<Row> = shows
        .into_iter()
        .map(|(name, seasons)| Row {
            key: Key::Show(name.into()),
            name: name.into(),
            groups: seasons.into_iter().collect(),
        })
        .collect();
    rows.sort_by_cached_key(|row| sort_name(&row.name));
    if !loose.is_empty() {
        rows.push(Row {
            key: Key::Loose,
            name: "No episode number".into(),
            groups: loose.into_iter().collect(),
        });
    }
    let position = |&i: &usize| items[i].series.as_ref().map(|place| place.position);
    let mut grouped: Vec<Row> = series
        .into_iter()
        .map(|(name, mut films)| {
            films.sort_by_key(position);
            Row {
                key: Key::Series(name.into()),
                name: name.into(),
                groups: vec![(None, films)],
            }
        })
        .collect();
    grouped.sort_by_cached_key(|row| sort_name(&row.name));
    rows.extend(grouped);
    let mut single: Vec<Row> = films
        .into_iter()
        .map(|i| {
            let item = &items[i];
            let shared = names.get(item.name()).is_some_and(|&n| n > 1);
            Row {
                key: Key::Film(item.editions[0].id),
                name: if shared { &item.title } else { item.name() }.to_owned(),
                groups: vec![(None, vec![i])],
            }
        })
        .collect();
    single.sort_by_cached_key(|row| sort_name(&row.name));
    rows.extend(single);
    rows
}

fn sort_name(name: &str) -> String {
    let name = name.to_lowercase();
    ["the ", "a ", "an "]
        .iter()
        .find_map(|article| name.strip_prefix(article))
        .unwrap_or(&name)
        .to_owned()
}

pub(super) fn season_name(season: Option<u16>) -> String {
    match season {
        Some(0) => "Specials".into(),
        Some(n) => format!("Season {n}"),
        None => "No season number".into(),
    }
}

pub(super) fn item_name(item: &Item) -> String {
    match item.episode {
        Some(e) => match e.season {
            Some(0) => format!("{}, special {}", item.title, e.number),
            Some(season) => format!("{}, season {season}, episode {}", item.title, e.number),
            None => format!("{}, episode {}", item.title, e.number),
        },
        None => item.title.clone(),
    }
}

/// A failed search in a title with nothing left to decide, one at a time since a retry
/// covers one. Files and details lists them all.
pub(super) fn open_search(item: &Item) -> Option<(&Edition, &Outcome)> {
    let settled = mark(item) == Mark::Fine;
    let wanted = item.editions.iter().filter(|e| settled && e.wanted());
    let mut results = wanted.flat_map(|e| e.results.iter().map(move |r| (e, r)));
    results.find(|(edition, result)| {
        result.gaps.iter().any(Gap::is_search)
            && edition.needs.languages.get(&result.target) != Some(&false)
    })
}

/// The language of a result, and whether that is a guess.
pub(super) fn label(result: &Outcome) -> String {
    let label = result.target.label();
    if result.guess {
        format!("{label} (a guess)")
    } else {
        label.to_owned()
    }
}

/// Only the text is in question, because the file plays already or is not on disk yet.
pub(super) fn text_only(verdict: Verdict, online: bool) -> bool {
    match verdict {
        Verdict::Review(Doubt::Script) => true,
        Verdict::Review(Doubt::Only { ready, .. }) => ready || online,
        _ => false,
    }
}

/// Which language this is about. Some problems with Chinese already say so.
fn about(result: &Outcome, what: String) -> String {
    match result.verdict {
        Verdict::Review(Doubt::Only { .. } | Doubt::Script) => what,
        _ => format!("{} {what}", label(result)),
    }
}

/// What the check could not cover, in full sentences.
pub(super) fn reasons(gaps: &[Gap]) -> String {
    let reasons: Vec<_> = gaps.iter().map(Gap::reason).collect();
    reasons.join(" ")
}

pub(super) fn brief(problem: Problem) -> String {
    match problem {
        Problem::Blocked => "couldn’t be checked".into(),
        Problem::Unconfirmed(_) => "save unconfirmed".into(),
        Problem::Result(_, verdict) => match verdict {
            Verdict::InSync => "available for playback".into(),
            Verdict::Missing => "no subtitles".into(),
            Verdict::Blocked => "couldn’t be checked".into(),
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

pub(super) fn brief_change(change: Change) -> String {
    match change {
        Change::Shift(ms) => format!(
            "{} s {}",
            decimal(rounded(ms)),
            if ms < 0 { "late" } else { "early" }
        ),
        Change::Speed { .. } => "drifting".into(),
        Change::Copy => "copy as is".into(),
        Change::Encode => "unusual text format".into(),
    }
}

/// What the map says about an item when the pointer reaches it.
pub(super) fn status(item: &Item) -> String {
    match mark(item) {
        Mark::Waiting => "to check".into(),
        Mark::Checking => "checking".into(),
        Mark::Gone => "not found".into(),
        Mark::Skipped => "no subtitles needed".into(),
        Mark::Fine => settled(item).into(),
        Mark::Decide | Mark::Stuck => {
            let mut editions = item.editions.iter();
            let first = editions.find_map(|e| Some((e, e.problems().next()?)));
            first.map_or_else(String::new, |(edition, problem)| {
                let result = problem.target().and_then(|t| edition.outcome(t));
                match result {
                    // The other languages can be fine.
                    Some(result) if edition.results.len() > 1 => about(result, brief(problem)),
                    _ => brief(problem),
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
fn rounded(ms: i64) -> i64 {
    let step = if ms.abs() >= 1_000 { 100 } else { 10 };
    (ms + ms.signum() * step / 2) / step * step
}

fn decimal(ms: i64) -> String {
    let text = format!("{:.2}", ms.unsigned_abs() as f64 / 1_000.);
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

pub(super) fn seconds(ms: i64) -> String {
    let value = decimal(ms);
    let unit = if value == "1" { "second" } else { "seconds" };
    format!("{value} {unit}")
}

pub(super) fn number(n: usize) -> String {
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

pub(super) fn skipping(n: usize) -> String {
    let verb = if n == 1 { "doesn’t" } else { "don’t" };
    format!("{} {verb} need subtitles", number(n))
}

pub(super) fn plural(n: usize, one: &str) -> String {
    format!("{} {one}{}", number(n), if n == 1 { "" } else { "s" })
}

pub(super) fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [only] => only.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

#[cfg(test)]
mod tests;
