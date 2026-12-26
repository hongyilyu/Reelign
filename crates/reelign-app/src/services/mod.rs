//! Optional sources. A successful lookup with no tracks and an incomplete lookup
//! have different retry and catalog semantics.
pub(crate) mod config;
pub(crate) mod http;
pub(crate) mod plex;
mod providers;
mod settings;
pub use settings::{
    PAUSE_BEFORE_CHANGING_SOURCES, ProviderKey, ProviderKeys, SavePreference, SettingsSnapshot,
    SourceChoices, WorkflowSettings,
};
pub(crate) use settings::{ai_films, openai_key, refresh_enabled};
#[cfg(test)]
mod tests;

use reqwest::{Client, RequestBuilder, Response, Url};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use crate::{
    Gap, Target,
    catalog::targets::{self, Hint, Reading},
    comparison::{COMPARISON_LIMIT, FILE_LIMIT},
    text::decode,
};
use config::{Config, secret};
use plex::PlexClient;
use providers::Providers;

type Remote<T> = Result<T, Failure>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub(crate) enum Failure {
    #[error("Check private source settings and try again")]
    Configuration,
    #[error("Source settings changed. Start a new check.")]
    SettingsChanged,
    #[error("Service unavailable")]
    Unavailable,
    #[error("Access denied. Check credentials and try again")]
    Access,
    #[error("Rate limited. Retry after {}", http::retry_time(*.0))]
    Throttled(u64),
    #[error("Daily downloads used up. Retry after {}", http::retry_time(*.0))]
    Quota(u64),
    #[error("Subtitle expired. Search again")]
    Expired,
    #[error("Ambiguous match. Check identity or mappings")]
    Ambiguous,
    #[error("Ambiguous match in Plex. Check the server and retry")]
    PlexConflict,
    #[error("Selected subtitle format is unsupported")]
    Unsupported,
    #[error("This video is outside the configured Plex folders")]
    OutsideMapping,
    #[error("No exact Plex part. Verify path mapping")]
    Unmapped,
    #[error("Unreadable service response or subtitle")]
    InvalidResponse,
    #[error("Unknown text encoding in the subtitle")]
    UnknownEncoding,
    #[error("Subtitle or response exceeds the size limit")]
    TooLarge,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Lookup {
    pub title: String,
    pub year: Option<u16>,
    pub episode: Option<(u16, u16)>,
}

impl Lookup {
    pub fn from_title(title: &str, episode: Option<(u16, u16)>) -> Option<Self> {
        let (name, year) = crate::catalog::scan::split_year(title);
        if name.trim().is_empty()
            || name.contains(['/', '\\', '\n', '\r', char::REPLACEMENT_CHARACTER])
        {
            return None;
        }
        Some(Self {
            title: name.to_owned(),
            year,
            episode,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Source {
    Settings,
    PlexSelected,
    PlexSearch,
    OpenSubtitles,
    SubDl,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Self::Settings => "Source settings",
            Self::PlexSelected => "Plex selection",
            Self::PlexSearch => "Plex on-demand",
            Self::OpenSubtitles => "OpenSubtitles",
            Self::SubDl => "SubDL",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Track {
    pub id: String,
    pub language: String,
    pub extension: String,
    pub bilingual: bool,
    #[serde(default)]
    pub language_conflict: bool,
    pub text: String,
}

impl Track {
    pub fn hint(&self) -> Hint {
        if self.language_conflict {
            Hint::Other
        } else if self.bilingual {
            Hint::Tagged(Target::Bilingual)
        } else {
            targets::language_hint(&self.language.to_lowercase())
        }
    }

    fn cues(&self) -> Option<Vec<crate::Cue>> {
        if matches!(self.extension.as_str(), "ass" | "ssa") {
            reelign_core::parse_ass(&self.text).ok()
        } else {
            reelign_core::parse_srt(&self.text).ok()
        }
    }

    pub fn reading(&self) -> Reading {
        let cues = self.cues().unwrap_or_default();
        let cues = cues.iter().map(|cue| (&cue.timing, cue.text.as_str()));
        Reading::new(self.hint(), cues)
    }

    pub fn label(&self, source: Source) -> String {
        let mut label = format!("{} · {} #{}", source.label(), self.language, self.id);
        if self.language_conflict {
            label.push_str(" · Language tags disagree");
        }
        label
    }

    fn read(name: &str, id: String, language: &str, bytes: Vec<u8>) -> Remote<Outcome> {
        if bytes.len() as u64 > FILE_LIMIT {
            return Err(Failure::TooLarge);
        }
        let path = Path::new(name);
        let (text, _) = decode(&bytes).ok_or(Failure::UnknownEncoding)?;
        let tag = targets::download_language(path, language);
        let track = Self {
            id,
            language: language.to_owned(),
            bilingual: tag == Some(Hint::Tagged(Target::Bilingual)),
            language_conflict: tag.is_none(),
            extension: path
                .extension()
                .and_then(|e| e.to_str())
                .ok_or(Failure::InvalidResponse)?
                .to_ascii_lowercase(),
            text: text.into_owned(),
        };
        track.cues().ok_or(Failure::InvalidResponse)?;
        Ok(Outcome::Track(track))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum Outcome {
    Empty,
    Track(Track),
    Embedded(u32),
    ImageOnly,
    Listings(usize),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Attempt {
    pub source: Source,
    pub language: String,
    pub result: Remote<Outcome>,
    #[serde(default)]
    carried: bool,
}

impl Attempt {
    // A Plex selection and the settings have no language. Plex lists Chinese without a script.
    fn concerns(&self, target: Target) -> bool {
        let mut codes = target.languages().iter();
        codes.any(|code| code.starts_with(&self.language))
    }
}

/// The text of this file if the last check had it, whatever changed since then.
/// Providers count every download.
fn held(earlier: &[Attempt], source: Source, language: &str, id: &str) -> Option<Outcome> {
    earlier
        .iter()
        .filter(|a| a.source == source && a.language == language)
        .filter_map(|a| a.result.as_ref().ok())
        .find(|outcome| matches!(outcome, Outcome::Track(track) if track.id == id))
        .cloned()
}

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub(crate) struct Report {
    pub edition: Option<plex::Edition>,
    pub(crate) revision: config::Revision,
    #[serde(default)]
    inputs: Option<[u8; 32]>,
    pub attempts: Vec<Attempt>,
}

impl Report {
    /// What the search left open for this target. A listing only matters if nothing was found.
    pub fn gap(&self, target: Target) -> Option<Gap> {
        let concerned = || self.attempts.iter().filter(|a| a.concerns(target));
        let failed = concerned().find_map(|a| {
            let error = a.result.as_ref().err()?.to_string();
            let (source, error) = (a.source.label(), error.trim_end_matches('.'));
            Some(Gap::Search(format!(
                "The online search is incomplete. {source}: {error}."
            )))
        });
        let listed = concerned().any(|a| matches!(a.result, Ok(Outcome::Listings(_))));
        failed.or(listed.then(|| {
            Gap::Listing(
                "Plex offers are listings only. Add a text subtitle or try a direct provider."
                    .into(),
            )
        }))
    }

    pub fn summary(&self) -> String {
        let mut rows = Vec::new();
        if let Some(edition) = &self.edition {
            let mut name = edition.lookup.title.clone();
            if let Some((s, e)) = edition.lookup.episode {
                name.push_str(&format!(" S{s:02}E{e:02}"));
            } else if let Some(year) = edition.lookup.year {
                name.push_str(&format!(" ({year})"));
            }
            if let Some(title) = &edition.edition_title {
                name.push_str(&format!(" · {title}"));
            }
            rows.push(format!("Plex · {name} · part {}", edition.id.part));
        }
        rows.extend(self.attempts.iter().map(|a| {
            let result = match &a.result {
                Ok(Outcome::Track(track)) if track.language_conflict => {
                    "language tags disagree, inspection only".to_string()
                }
                Ok(Outcome::Track(track)) => format!("{} #{}", track.language, track.id),
                Ok(Outcome::Embedded(index)) => format!("embedded track {index}"),
                Ok(Outcome::Listings(n)) => format!("{n} listed in Plex, text unavailable"),
                Ok(Outcome::ImageOnly) => "selected image subtitle, no text".into(),
                Ok(Outcome::Empty) => "no match".to_owned(),
                Err(err) => err.to_string(),
            };
            let source = a.source.label();
            if a.carried {
                format!("{source} · earlier download · {result}")
            } else if a.language.is_empty() {
                format!("{source} · {result}")
            } else {
                format!("{source} {} · {result}", a.language)
            }
        }));
        rows.join("\n")
    }

    pub fn downloaded(&self) -> bool {
        self.attempts
            .iter()
            .any(|a| matches!(a.result, Ok(Outcome::Track(_))))
    }

    fn resume_library(&mut self) {
        // The match and the selection can change in Plex at any time, so read them again.
        // A fresh queue worker builds one current section index for the batch. Old misses
        // must not trigger another full index read on every edition.
        self.attempts.retain_mut(|a| {
            if a.source != Source::PlexSelected {
                return true;
            }
            a.carried = matches!(a.result, Ok(Outcome::Track(_)));
            a.carried || matches!(a.result, Err(Failure::Throttled(_)))
        });
    }

    /// Drop the answers a retry should ask for again. An empty one stays only while its
    /// language has a failure or a listing, so the retry repeats just that.
    pub(crate) fn forget_answers(&mut self) {
        let open: Vec<_> = self
            .attempts
            .iter()
            .filter(|a| matches!(a.result, Err(_) | Ok(Outcome::Listings(_))))
            .map(|a| a.language.clone())
            .collect();
        self.attempts.retain(|a| match a.result {
            Err(_) | Ok(Outcome::Track(_)) => true,
            Ok(Outcome::Empty) => open
                .iter()
                .any(|code| a.language.starts_with(code) || code.starts_with(&a.language)),
            Ok(_) => false,
        });
    }

    /// Carried text in the languages asked for only stands in for a source that fails now.
    fn drop_replaced(&mut self, asked: impl Fn(Reading) -> bool) {
        let failed: Vec<_> = self
            .attempts
            .iter()
            .filter(|a| a.result.is_err())
            .map(|a| (a.source, a.language.clone()))
            .collect();
        self.attempts.retain(|a| match &a.result {
            Ok(Outcome::Track(track)) if a.carried && asked(track.reading()) => {
                failed.contains(&(a.source, a.language.clone()))
            }
            _ => true,
        });
    }

    // Keep useful text without suppressing a new request for the same provider key.
    pub(crate) fn carry_tracks(&mut self, useful: impl Fn(Reading) -> bool) {
        self.attempts.retain_mut(|a| {
            a.carried = true;
            matches!(&a.result, Ok(Outcome::Track(track)) if useful(track.reading()))
        });
    }

    fn reusable(&self, source: Source, language: &str) -> bool {
        self.attempts.iter().any(|a| {
            !a.carried
                && a.source == source
                && a.language == language
                && match a.result {
                    Ok(_) => true,
                    Err(Failure::Throttled(until) | Failure::Quota(until)) => until > http::now(),
                    Err(_) => false,
                }
        })
    }

    pub(crate) fn record(&mut self, source: Source, language: &str, mut result: Remote<Outcome>) {
        self.attempts.retain(|a| {
            if a.source != source || a.language != language {
                return true;
            }
            if !a.carried {
                return false;
            }
            // Plex selections share one request key, as do some Chinese targets.
            match (&a.result, &result) {
                (Ok(Outcome::Track(old)), Ok(Outcome::Track(new))) => {
                    old.id != new.id && old.reading() != new.reading()
                }
                _ => true,
            }
        });
        if let Ok(Outcome::Track(track)) = &result {
            let used: usize = self
                .attempts
                .iter()
                .filter_map(|a| match &a.result {
                    Ok(Outcome::Track(t)) => Some(t.text.len()),
                    _ => None,
                })
                .sum();
            if track.text.len() + used > COMPARISON_LIMIT as usize {
                result = Err(Failure::TooLarge);
            }
        }
        self.attempts.push(Attempt {
            source,
            language: language.to_owned(),
            result,
            carried: false,
        });
    }
}

/// A request that fails sooner was refused, not lost.
const LOST: Duration = Duration::from_secs(1);
/// The longest time without a new try to reach a silent service.
const PAUSE: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Cooldown {
    throttled: AtomicU64,
    silence: Mutex<Silence>,
}

/// Counts titles, because one title can lose several requests.
#[derive(Default)]
struct Silence {
    /// Titles in a row that got no answer, without the current one.
    before: u32,
    /// The same with the current one.
    lost: u32,
    last: Option<Instant>,
    /// Titles that did not ask since then.
    skipped: u32,
}

impl Cooldown {
    async fn send(&self, request: RequestBuilder) -> Remote<Response> {
        let start = Instant::now();
        let response = request.send().await;
        let mut silence = self.silence();
        if response.is_err() && start.elapsed() >= LOST {
            silence.lost = silence.before + 1;
            silence.last = Some(Instant::now());
            silence.skipped = 0;
        } else {
            *silence = Silence::default();
        }
        response.map_err(|_| Failure::Unavailable)
    }

    fn silence(&self) -> MutexGuard<'_, Silence> {
        self.silence.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn end_pause(&self) {
        *self.silence() = Silence::default();
    }

    /// Whether the next title can ask. A silent service would cost every title of a library the
    /// whole time limit, so after two such titles in a row the next ones go without it. Each
    /// further one doubles their number, so that a short outage does not fail a whole library.
    fn check(&self) -> Remote<()> {
        let until = self.throttled.load(Ordering::Relaxed);
        if until > http::now() {
            return Err(Failure::Throttled(until));
        }
        let mut silence = self.silence();
        if silence.lost > 1
            && silence.skipped < 2u32.saturating_pow(silence.lost)
            && silence.last.is_some_and(|time| time.elapsed() < PAUSE)
        {
            silence.skipped += 1;
            return Err(Failure::Unavailable);
        }
        silence.before = silence.lost;
        Ok(())
    }

    fn observe(&self, outcome: &Remote<Outcome>) {
        if let Err(Failure::Throttled(until)) = outcome {
            self.throttled.fetch_max(*until, Ordering::Relaxed);
        }
    }
}

type SourceSnapshot = (config::Revision, Arc<Remote<Option<Sources>>>);

pub(crate) struct VideoSources {
    pub dir: PathBuf,
    snapshot: Mutex<SourceSnapshot>,
}

impl VideoSources {
    pub fn new(dir: PathBuf) -> Self {
        let snapshot = Mutex::new(Self::load(&dir));
        Self { dir, snapshot }
    }

    fn load(dir: &Path) -> SourceSnapshot {
        let revision = config::revision(dir);
        let sources = Sources::load(dir).map(|opt| opt.map(|s| s.guard(dir, revision)));
        (revision, Arc::new(sources))
    }

    pub fn enabled(&self) -> bool {
        let cache = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        !matches!(cache.1.as_ref(), Ok(None))
    }

    pub fn refresh(&self) {
        self.current();
    }

    pub fn current(&self) -> SourceSnapshot {
        let mut cache = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        if cache.0 != config::revision(&self.dir) {
            *cache = Self::load(&self.dir);
        }
        cache.clone()
    }
}

// Consent for one language under the source settings at the time of the click.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct SearchRequest {
    pub target: Target,
    pub revision: config::Revision,
}

pub(crate) struct LibrarySources {
    automatic: bool,
    sources: Remote<Option<Sources>>,
    revision: config::Revision,
    discovery: tokio::sync::Mutex<()>,
}

/// The user may have asked for each title of a batch this small, so all of them get requests.
const ASKED_ONE_BY_ONE: usize = 10;

impl LibrarySources {
    pub fn load(dir: &Path) -> Self {
        let revision = config::revision(dir);
        let config = Config::load(dir, true);
        let automatic = config.as_ref().map_or(true, |c| c.library);
        let sources = if automatic {
            config.and_then(|config| Sources::configured(dir, config))
        } else {
            Sources::load(dir)
        };
        Self {
            automatic,
            sources: sources.map(|opt| opt.map(|s| s.guard(dir, revision))),
            revision,
            discovery: Default::default(),
        }
    }

    pub fn start_batch(&self, titles: usize) {
        if let Ok(Some(sources)) = &self.sources {
            let one_by_one = titles <= ASKED_ONE_BY_ONE;
            sources.always_ask.store(one_by_one, Ordering::Relaxed);
        }
    }

    /// Whether a request could search for this video, even if regular checks stay local.
    pub fn covers(&self, path: &Path) -> bool {
        match &self.sources {
            Ok(Some(sources)) => sources.plex_covers(path) || sources.has_providers(),
            Ok(None) => false,
            Err(_) => true,
        }
    }

    // Acquire only for opted-in remote work. The job checks its claim again
    // after admission, before consuming this permit to start any requests.
    pub async fn admit<'a>(
        &'a self,
        path: &'a Path,
        lookup: Option<&'a Lookup>,
        request: Option<SearchRequest>,
    ) -> Search<'a> {
        let mut report = Report::default();
        if let Some(request) = request {
            if request.revision != self.revision {
                report.record(Source::Settings, "", Err(Failure::SettingsChanged));
                return Search::Offline(report);
            }
        } else if !self.automatic {
            return Search::Offline(report);
        }
        match &self.sources {
            Ok(Some(sources)) if self.covers(path) => {
                if let Some(lookup) = lookup {
                    let permit = self.discovery.lock().await;
                    if request.is_some() || sources.always_ask.load(Ordering::Relaxed) {
                        sources.end_pauses();
                    }
                    return Search::Online {
                        _permit: permit,
                        sources,
                        path,
                        lookup,
                        revision: self.revision,
                        only: request.map(|request| request.target),
                    };
                }
                report.record(Source::Settings, "", Err(Failure::Ambiguous));
            }
            Err(err) => report.record(Source::Settings, "", Err(*err)),
            Ok(Some(_)) if request.is_some() => {
                report.record(Source::PlexSelected, "", Err(Failure::OutsideMapping))
            }
            _ if request.is_some() => {
                report.record(Source::Settings, "", Err(Failure::Configuration))
            }
            _ => {}
        }
        Search::Offline(report)
    }
}

pub(crate) enum Search<'a> {
    Offline(Report),
    Online {
        _permit: tokio::sync::MutexGuard<'a, ()>,
        sources: &'a Sources,
        path: &'a Path,
        lookup: &'a Lookup,
        revision: config::Revision,
        only: Option<Target>,
    },
}

impl Search<'_> {
    pub async fn run(
        self,
        languages: &BTreeSet<String>,
        inputs: [u8; 32],
        retry: Option<&[u8]>,
    ) -> Report {
        let (sources, path, lookup, revision, only, _permit) = match self {
            Self::Offline(report) => return report,
            Self::Online {
                sources,
                path,
                lookup,
                revision,
                only,
                _permit,
            } => (sources, path, lookup, revision, only, _permit),
        };
        let mut report = Report::default();
        let mut earlier = vec![];
        if let Some(saved) = retry.and_then(|data| serde_json::from_slice::<Report>(data).ok()) {
            earlier = saved.attempts.clone();
            if saved.revision == revision && saved.inputs == Some(inputs) {
                report = saved;
                report.resume_library();
            }
        }
        report.inputs = Some(inputs);
        report.revision = revision;
        let mut report = sources
            .discover(path, Some(lookup), languages, report, &earlier)
            .await;
        report.drop_replaced(|reading| only.is_none_or(|target| reading.rank(target).is_some()));
        report
    }
}

pub(crate) struct Sources {
    client: Client,
    pub languages: BTreeSet<String>,
    plex: Option<Remote<PlexClient>>,
    providers: Providers,
    settings: Option<(PathBuf, config::Revision)>,
    /// Whether titles ask even after a service was silent.
    always_ask: AtomicBool,
}

impl Sources {
    pub(crate) fn load(dir: &Path) -> Remote<Option<Self>> {
        Self::configured(dir, Config::load(dir, false)?)
    }

    fn configured(dir: &Path, config: Config) -> Remote<Option<Self>> {
        if config.plex.is_none() && !config.opensubtitles && !config.subdl {
            return Ok(None);
        }
        if config.languages.len() > 12
            || config.languages.iter().any(|lang| {
                !(matches!(lang.as_str(), "zh-cn" | "zh-tw")
                    || lang.len() == 2 && lang.bytes().all(|c| c.is_ascii_lowercase()))
            })
        {
            return Err(Failure::Configuration);
        }
        let parse = |url| Url::parse(url).map_err(|_| Failure::Configuration);
        let providers = Providers {
            open: config
                .opensubtitles
                .then(|| secret(dir, "opensubtitles.key")),
            subdl: config.subdl.then(|| secret(dir, "subdl.key")),
            open_api: parse("https://api.opensubtitles.com/api/v1/")?,
            subdl_api: parse("https://api.subdl.com/api/v1/subtitles")?,
            subdl_download: parse("https://dl.subdl.com/")?,
            open_quota: Default::default(),
            cooldowns: Default::default(),
        };
        Ok(Some(Self {
            client: http::client()?,
            languages: config.languages,
            plex: config
                .plex
                .map(|settings| PlexClient::new(settings, secret(dir, "plex.token")?)),
            providers,
            settings: None,
            always_ask: Default::default(),
        }))
    }

    fn guard(mut self, dir: &Path, revision: config::Revision) -> Self {
        self.settings = Some((dir.to_owned(), revision));
        self
    }

    fn changed(&self) -> bool {
        self.settings
            .as_ref()
            .is_some_and(|(dir, revision)| config::revision(dir) != *revision)
    }

    fn has_providers(&self) -> bool {
        self.providers.open.is_some() || self.providers.subdl.is_some()
    }

    fn plex_covers(&self, path: &Path) -> bool {
        self.plex.as_ref().is_some_and(|plex| match plex {
            Ok(plex) => plex.covers(path),
            Err(_) => true,
        })
    }

    /// A search that the user asks for always gets its requests.
    pub(crate) fn end_pauses(&self) {
        let plex = self.plex.iter().flatten();
        let plex = plex.flat_map(|plex| [&plex.cooldown, &plex.offers]);
        for service in self.providers.cooldowns.iter().chain(plex) {
            service.end_pause();
        }
    }

    pub(crate) async fn discover(
        &self,
        path: &Path,
        local: Option<&Lookup>,
        languages: &BTreeSet<String>,
        report: Report,
        earlier: &[Attempt],
    ) -> Report {
        // A search can issue more requests after awaiting a listing or ticket.
        // Stop before resuming one with an obsolete token, key or opt-in.
        let mut search = std::pin::pin!(self.search(path, local, languages, report, earlier));
        std::future::poll_fn(|cx| {
            if self.changed() {
                let mut error = Report::default();
                error.record(Source::Settings, "", Err(Failure::SettingsChanged));
                return std::task::Poll::Ready(error);
            }
            search.as_mut().poll(cx)
        })
        .await
    }

    async fn search(
        &self,
        path: &Path,
        local: Option<&Lookup>,
        languages: &BTreeSet<String>,
        mut report: Report,
        earlier: &[Attempt],
    ) -> Report {
        if let Some(plex) = &self.plex {
            match plex {
                Ok(plex) if !plex.covers(path) && self.has_providers() => {}
                Ok(plex) => {
                    plex.discover(&self.client, path, local, languages, &mut report)
                        .await
                }
                Err(err) => report.record(Source::PlexSelected, "", Err(*err)),
            }
        }
        if languages.is_empty() && self.has_providers() {
            report.record(Source::Settings, "", Err(Failure::Configuration));
        }
        let conflict = report.attempts.iter().any(|a| {
            a.source == Source::PlexSelected
                && matches!(a.result, Err(Failure::Ambiguous | Failure::PlexConflict))
        });
        let lookup = report
            .edition
            .as_ref()
            .map(|e| &e.lookup)
            .or(local.filter(|_| !conflict))
            .cloned();
        for ((source, enabled), cooldown) in [
            (Source::OpenSubtitles, self.providers.open.is_some()),
            (Source::SubDl, self.providers.subdl.is_some()),
        ]
        .into_iter()
        .zip(&self.providers.cooldowns)
        {
            if !enabled {
                continue;
            }
            let mut paused = cooldown.check().err();
            for lang in languages {
                if report.reusable(source, lang) {
                    continue;
                }
                let result = match (paused, &lookup) {
                    (Some(err), _) => Err(err),
                    (_, None) => Err(Failure::Ambiguous),
                    (_, Some(query)) if source == Source::OpenSubtitles => {
                        self.providers
                            .opensubtitles(&self.client, query, lang, earlier)
                            .await
                    }
                    (_, Some(query)) => {
                        self.providers
                            .subdl(&self.client, query, lang, earlier)
                            .await
                    }
                };
                if let Err(err @ (Failure::Throttled(_) | Failure::Access | Failure::Unavailable)) =
                    result
                {
                    cooldown.observe(&result);
                    paused = Some(err);
                }
                report.record(source, lang, result);
            }
        }
        report
    }
}
