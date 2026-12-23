//! Optional sources. A successful lookup with no tracks and an incomplete lookup
//! have different retry and catalog semantics.
mod config;
mod http;
pub(crate) mod plex;
mod providers;
#[cfg(test)]
mod tests;

use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use crate::comparison::{COMPARISON_LIMIT, FILE_LIMIT};
use config::{Config, secret};
use plex::PlexClient;
use providers::Providers;

type Remote<T> = Result<T, Failure>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub(crate) enum Failure {
    #[error("Check private source settings and restart")]
    Configuration,
    #[error("Service unavailable")]
    Unavailable,
    #[error("Access denied. Check credentials and restart")]
    Access,
    #[error("Rate limited. Retry after {}", http::retry_time(*.0))]
    Throttled(u64),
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
    pub text: String,
}

impl Track {
    pub fn label(&self, source: Source) -> String {
        format!("{} · {} #{}", source.label(), self.language, self.id)
    }

    fn read(name: &str, id: String, language: &str, bytes: Vec<u8>) -> Remote<Outcome> {
        if bytes.len() as u64 > FILE_LIMIT {
            return Err(Failure::TooLarge);
        }
        let path = Path::new(name);
        let text = String::from_utf8(bytes).map_err(|_| Failure::InvalidResponse)?;
        if crate::discovery::styled(path) {
            reelign_core::parse_ass(&text).map_err(|_| Failure::InvalidResponse)?;
        } else {
            reelign_core::parse_srt(&text).map_err(|_| Failure::InvalidResponse)?;
        }
        Ok(Outcome::Track(Self {
            id,
            language: language.to_owned(),
            bilingual: crate::catalog::targets::bilingual_filename(path),
            extension: path
                .extension()
                .and_then(|e| e.to_str())
                .ok_or(Failure::InvalidResponse)?
                .to_ascii_lowercase(),
            text,
        }))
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
}

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub(crate) struct Report {
    pub edition: Option<plex::Edition>,
    revision: config::Revision,
    pub attempts: Vec<Attempt>,
}

impl Report {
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
                Ok(Outcome::Track(track)) => format!("{} #{}", track.language, track.id),
                Ok(Outcome::Embedded(index)) => format!("embedded track {index}"),
                Ok(Outcome::Listings(n)) => format!("{n} listed in Plex, text unavailable"),
                Ok(Outcome::ImageOnly) => "selected image subtitle, no text".into(),
                Ok(Outcome::Empty) => "no match".to_owned(),
                Err(err) => err.to_string(),
            };
            let source = a.source.label();
            if a.language.is_empty() {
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
        // A fresh queue worker builds one current section index for the batch.
        // Old misses must not trigger another full index read on every edition.
        self.attempts.retain(|a| {
            !(a.source == Source::PlexSelected
                && matches!(a.result, Err(Failure::Unmapped | Failure::PlexConflict)))
        });
    }

    pub(crate) fn retry_listings(&mut self, needed: &BTreeSet<&str>) {
        self.attempts
            .retain(|attempt| match (attempt.source, &attempt.result) {
                (Source::PlexSelected, Ok(Outcome::Empty | Outcome::ImageOnly)) => false,
                (Source::PlexSearch, Ok(Outcome::Listings(_))) => {
                    !needed.contains(attempt.language.as_str())
                }
                _ => true,
            });
    }

    fn reusable(&self, source: Source, language: &str) -> bool {
        self.attempts.iter().any(|a| {
            a.source == source
                && a.language == language
                && match a.result {
                    Ok(_) => true,
                    Err(Failure::Throttled(until)) => until > http::now(),
                    Err(_) => false,
                }
        })
    }

    pub(crate) fn record(&mut self, source: Source, language: &str, mut result: Remote<Outcome>) {
        self.attempts
            .retain(|a| a.source != source || a.language != language);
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
        });
    }
}

#[derive(Default)]
struct Cooldown(AtomicU64);

impl Cooldown {
    fn check(&self) -> Remote<()> {
        let until = self.0.load(Ordering::Relaxed);
        if until > http::now() {
            return Err(Failure::Throttled(until));
        }
        Ok(())
    }

    fn observe(&self, outcome: &Remote<Outcome>) {
        if let Err(Failure::Throttled(until)) = outcome {
            self.0.fetch_max(*until, Ordering::Relaxed);
        }
    }
}

pub(crate) struct LibrarySources {
    sources: Remote<Option<Sources>>,
    revision: config::Revision,
    discovery: tokio::sync::Mutex<()>,
}

impl LibrarySources {
    pub fn load(dir: &Path) -> Self {
        let revision = config::revision(dir);
        let sources = Config::load(dir, true).and_then(|config| {
            if config.library {
                Sources::configured(dir, config)
            } else {
                Ok(None)
            }
        });
        Self {
            sources,
            revision,
            discovery: Default::default(),
        }
    }

    // Acquire only for opted-in remote work. The job checks its claim again
    // after admission, before consuming this permit to start any requests.
    pub async fn admit<'a>(&'a self, path: &'a Path, lookup: Option<&'a Lookup>) -> Search<'a> {
        let mut report = Report::default();
        match &self.sources {
            Ok(Some(sources)) if sources.plex_covers(path) || sources.has_providers() => {
                if let Some(lookup) = lookup {
                    return Search::Online {
                        _permit: self.discovery.lock().await,
                        sources,
                        path,
                        lookup,
                        revision: self.revision,
                    };
                }
                report.record(Source::Settings, "", Err(Failure::Ambiguous));
            }
            Err(err) => report.record(Source::Settings, "", Err(*err)),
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
    },
}

impl Search<'_> {
    pub async fn run(self, languages: &BTreeSet<String>, retry: Option<&[u8]>) -> Report {
        let (sources, path, lookup, revision, _permit) = match self {
            Self::Offline(report) => return report,
            Self::Online {
                sources,
                path,
                lookup,
                revision,
                _permit,
            } => (sources, path, lookup, revision, _permit),
        };
        let mut report = Report::default();
        if let Some(saved) = retry.and_then(|data| serde_json::from_slice::<Report>(data).ok())
            && saved.revision == revision
        {
            report = saved;
            report.resume_library();
        }
        report.revision = revision;
        sources
            .discover(path, Some(lookup), languages, report)
            .await
    }
}

pub(crate) struct Sources {
    client: Client,
    pub languages: BTreeSet<String>,
    plex: Option<Remote<PlexClient>>,
    providers: Providers,
    cooldowns: [Cooldown; 2],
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
        };
        Ok(Some(Self {
            client: http::client()?,
            languages: config.languages,
            plex: config
                .plex
                .map(|settings| PlexClient::new(settings, secret(dir, "plex.token")?)),
            providers,
            cooldowns: Default::default(),
        }))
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

    pub(crate) async fn discover(
        &self,
        path: &Path,
        local: Option<&Lookup>,
        languages: &BTreeSet<String>,
        mut report: Report,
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
        .zip(&self.cooldowns)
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
                            .opensubtitles(&self.client, query, lang)
                            .await
                    }
                    (_, Some(query)) => self.providers.subdl(&self.client, query, lang).await,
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
