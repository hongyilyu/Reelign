use std::{
    collections::BTreeMap,
    io::{Cursor, Read},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use reqwest::{Client, Url};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;

use super::{Attempt, Cooldown, Failure, Lookup, Outcome, Remote, Source, Track, held, http};
use crate::{
    comparison::FILE_LIMIT,
    discovery::{Name, supported},
};

pub(super) struct Providers {
    pub open: Option<Remote<SecretString>>,
    pub subdl: Option<Remote<SecretString>>,
    pub open_api: Url,
    pub subdl_api: Url,
    pub subdl_download: Url,
    pub open_quota: AtomicU64,
    pub cooldowns: [Cooldown; 2],
}

#[derive(Deserialize)]
struct Results {
    data: Vec<Hit>,
}

#[derive(Deserialize)]
struct Hit {
    attributes: Attributes,
}

#[derive(Deserialize)]
struct Attributes {
    language: String,
    #[serde(default)]
    foreign_parts_only: bool,
    feature_details: Feature,
    files: Vec<SubtitleFile>,
}

#[derive(Deserialize)]
struct Feature {
    feature_id: Option<u64>,
    parent_feature_id: Option<u64>,
    feature_type: String,
    title: Option<String>,
    parent_title: Option<String>,
    season_number: Option<u16>,
    episode_number: Option<u16>,
    year: Option<u16>,
}

#[derive(Deserialize)]
struct SubtitleFile {
    file_id: u64,
    file_name: String,
}

#[derive(Deserialize)]
struct Download {
    link: String,
    file_name: String,
}

impl Providers {
    pub async fn opensubtitles(
        &self,
        client: &Client,
        lookup: &Lookup,
        language: &str,
        earlier: &[Attempt],
    ) -> Remote<Outcome> {
        let key = self
            .open
            .as_ref()
            .ok_or(Failure::Configuration)?
            .as_ref()
            .map_err(|e| *e)?;
        let [cooldown, _] = &self.cooldowns;
        let api = |path| self.open_api.join(path).map_err(|_| Failure::Configuration);
        let mut query = lookup.query("query", "episode");
        query.insert("languages", language.to_owned());
        let results: Results = http::json(
            cooldown,
            client
                .get(api("subtitles")?)
                .header("api-key", http::header_value(key)?)
                .query(&query),
        )
        .await?;
        let mut chosen = None;
        for Hit { attributes: hit } in results.data {
            let feature = hit.feature_details;
            if hit.foreign_parts_only
                || !hit.language.eq_ignore_ascii_case(language)
                || !lookup.matches(
                    &feature.feature_type,
                    "episode",
                    feature.year,
                    feature.season_number,
                    feature.episode_number,
                )
            {
                continue;
            }
            let title = if lookup.episode.is_some() {
                feature.parent_title.as_deref()
            } else {
                feature.title.as_deref()
            }
            .filter(|s| !s.trim().is_empty())
            .ok_or(Failure::Ambiguous)?;
            if !lookup.title_matches(title) {
                continue;
            }
            let Some(file) = hit
                .files
                .into_iter()
                .find(|file| Name::accepts_release(&file.file_name, lookup.episode))
            else {
                continue;
            };
            let identity = (feature.feature_id, feature.parent_feature_id);
            if let Some((previous, _)) = chosen {
                if identity != previous || identity == (None, None) {
                    return Err(Failure::Ambiguous);
                }
            } else {
                chosen = Some((identity, file.file_id));
            }
        }
        let Some((_, file_id)) = chosen else {
            return Ok(Outcome::Empty);
        };
        let id = file_id.to_string();
        if let Some(text) = held(earlier, Source::OpenSubtitles, language, &id) {
            return Ok(text);
        }
        // A used-up day stops downloads only. A search still tells which titles have no match.
        let until = self.open_quota.load(Ordering::Relaxed);
        if until > http::now() {
            return Err(Failure::Quota(until));
        }
        let download: Remote<Download> = http::ticket(
            cooldown,
            client
                .post(api("download")?)
                .header("api-key", http::header_value(key)?)
                .json(&serde_json::json!({ "file_id": file_id })),
        )
        .await;
        if let Err(Failure::Quota(until)) = download {
            self.open_quota.store(until, Ordering::Relaxed);
        }
        let download = download?;
        let link = Url::parse(&download.link).map_err(|_| Failure::InvalidResponse)?;
        let provider = link.scheme() == "https"
            && link.port().is_none()
            && link.domain().is_some_and(|domain| {
                domain == "opensubtitles.com" || domain.ends_with(".opensubtitles.com")
            });
        if !provider && link.origin() != self.open_api.origin() {
            return Err(Failure::InvalidResponse);
        }
        if !lookup.accepts(&download.file_name)
            || !link.username().is_empty()
            || link.password().is_some()
        {
            return Err(Failure::InvalidResponse);
        }
        let bytes = http::download(cooldown, client.get(link)).await?;
        Track::read(&download.file_name, id, language, bytes)
    }

    pub async fn subdl(
        &self,
        client: &Client,
        lookup: &Lookup,
        language: &str,
        earlier: &[Attempt],
    ) -> Remote<Outcome> {
        let key = self
            .subdl
            .as_ref()
            .ok_or(Failure::Configuration)?
            .as_ref()
            .map_err(|e| *e)?;
        let [_, cooldown] = &self.cooldowns;
        let mut query = lookup.query("film_name", "tv");
        let code = match language {
            "zh-cn" => "ZH".to_owned(),
            "zh-tw" => "ZH_BG".to_owned(),
            other => other.to_ascii_uppercase(),
        };
        query.insert("languages", code.clone());
        query.insert("full_season", "0".into());
        let response: Subdl = http::json(
            cooldown,
            client
                .get(self.subdl_api.clone())
                .query(&query)
                .query(&[("api_key", key.expose_secret())]),
        )
        .await?;
        if !response.status {
            return Err(Failure::Unavailable);
        }
        let subtitles = response.subtitles.ok_or(Failure::InvalidResponse)?;
        let Some(first) = response.results.as_deref().and_then(|r| r.first()) else {
            return if subtitles.is_empty() {
                Ok(Outcome::Empty)
            } else {
                Err(Failure::InvalidResponse)
            };
        };
        if !first
            .name
            .as_deref()
            .is_some_and(|title| lookup.title_matches(title))
            || response
                .results
                .as_ref()
                .is_some_and(|titles| titles.len() > 1)
        {
            return Err(Failure::Ambiguous);
        }
        for entry in subtitles {
            if entry.full_season
                || !code.eq_ignore_ascii_case(&entry.language)
                || !lookup.matches(
                    &first.kind,
                    "tv",
                    first.year,
                    entry.season,
                    entry.episode.or(entry.episode_from),
                )
                || entry
                    .episode_from
                    .zip(entry.episode_end)
                    .is_some_and(|(a, b)| a != b)
            {
                continue;
            }
            let id = entry
                .url
                .strip_prefix("/subtitle/")
                .and_then(|s| s.strip_suffix(".zip"))
                .filter(|s| {
                    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
                .ok_or(Failure::InvalidResponse)?;
            if let Some(text) = held(earlier, Source::SubDl, language, id) {
                return Ok(text);
            }
            let url = self
                .subdl_download
                .join(&entry.url)
                .map_err(|_| Failure::InvalidResponse)?;
            let bytes = http::download(cooldown, client.get(url)).await?;
            let lookup = lookup.clone();
            let id = id.to_owned();
            let language = language.to_owned();
            return tokio::task::spawn_blocking(move || unzip(&lookup, &id, &language, bytes))
                .await
                .map_err(|_| Failure::InvalidResponse)?;
        }
        Ok(Outcome::Empty)
    }
}

impl Lookup {
    fn query(&self, field: &'static str, episode_type: &str) -> BTreeMap<&'static str, String> {
        let mut params = BTreeMap::from([(field, self.title.to_lowercase())]);
        if let Some((season, episode)) = self.episode {
            params.insert("type", episode_type.to_owned());
            params.insert("season_number", season.to_string());
            params.insert("episode_number", episode.to_string());
        } else {
            params.insert("type", "movie".to_owned());
            if let Some(year) = self.year {
                params.insert("year", year.to_string());
            }
        }
        params
    }

    fn matches(
        &self,
        kind: &str,
        episode_type: &str,
        year: Option<u16>,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> bool {
        if let Some(numbers) = self.episode {
            kind.eq_ignore_ascii_case(episode_type) && season.zip(episode) == Some(numbers)
        } else {
            kind.eq_ignore_ascii_case("movie") && self.year.zip(year).is_none_or(|(a, b)| a == b)
        }
    }

    fn title_matches(&self, title: &str) -> bool {
        let normalize = |s: &str| {
            s.to_lowercase()
                .chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
        };
        !title.trim().is_empty() && normalize(title) == normalize(&self.title)
    }

    fn accepts(&self, name: &str) -> bool {
        supported(Path::new(name)) && Name::accepts_release(name, self.episode)
    }
}

#[derive(Deserialize)]
struct Subdl {
    status: bool,
    subtitles: Option<Vec<Archive>>,
    results: Option<Vec<Title>>,
}

#[derive(Deserialize)]
struct Title {
    #[serde(rename = "type")]
    kind: String,
    name: Option<String>,
    year: Option<u16>,
}

#[derive(Deserialize)]
struct Archive {
    url: String,
    language: String,
    season: Option<u16>,
    episode: Option<u16>,
    episode_from: Option<u16>,
    episode_end: Option<u16>,
    #[serde(default)]
    full_season: bool,
}

fn unzip(lookup: &Lookup, id: &str, language: &str, bytes: Vec<u8>) -> Remote<Outcome> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| Failure::InvalidResponse)?;
    if archive.len() > 128 {
        return Err(Failure::TooLarge);
    }
    let mut chosen = None;
    for i in 0..archive.len() {
        let file = archive.by_index(i).map_err(|_| Failure::InvalidResponse)?;
        let Some(path) = file.enclosed_name() else {
            continue;
        };
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !file.is_file() || !lookup.accepts(name) || name.starts_with('.') {
            continue;
        }
        if chosen.is_some() {
            return Err(Failure::Ambiguous);
        }
        chosen = Some((i, name.to_owned()));
    }
    let (index, name) = chosen.ok_or(Failure::InvalidResponse)?;
    let mut data = Vec::new();
    archive
        .by_index(index)
        .map_err(|_| Failure::InvalidResponse)?
        .take(FILE_LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(|_| Failure::InvalidResponse)?;
    Track::read(&name, id.to_owned(), language, data)
}
