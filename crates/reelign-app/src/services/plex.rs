use std::{
    collections::{BTreeSet, HashMap},
    path::{Component, Path, PathBuf},
};

use reqwest::{Client, Method, RequestBuilder, Url};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::{Failure, Lookup, Outcome, Remote, Report, Source, Track, config, http};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    url: String,
    mappings: Vec<Mapping>,
    #[serde(default)]
    search: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mapping {
    local: PathBuf,
    server: PathBuf,
    section: u32,
    kind: Kind,
    #[serde(skip)]
    index: Mutex<Option<PartIndex>>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Movie,
    Episode,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct PartId {
    pub rating_key: u64,
    pub media: u64,
    pub part: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Edition {
    // Older discovery caches can be read, but missing bindings cannot authorize refresh.
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub section: u32,
    #[serde(default)]
    pub remote: PathBuf,
    pub id: PartId,
    pub series_key: Option<u64>,
    pub edition_title: Option<String>,
    pub lookup: Lookup,
}

pub(super) struct PlexClient {
    origin: Url,
    pub(super) cooldown: super::Cooldown,
    /// Plex asks other services for its offers. It can be fine while they are silent.
    pub(super) offers: super::Cooldown,
    token: SecretString,
    mappings: Vec<Mapping>,
    search: bool,
}

type PartIndex = HashMap<PathBuf, Remote<PartId>>;

struct Metadata {
    edition: Edition,
    section_reported: bool,
    streams: Option<Vec<Stream>>,
}

fn absolute(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|c| c == Component::ParentDir)
}

pub(crate) struct RefreshClient {
    dir: PathBuf,
    revision: config::Revision,
    client: Client,
    pub(super) plex: PlexClient,
}

impl RefreshClient {
    pub(crate) fn load(dir: &Path) -> Remote<Self> {
        let revision = config::revision(dir);
        let settings = config::Config::load(dir, false)?
            .plex
            .ok_or(Failure::Configuration)?;
        Ok(Self {
            dir: dir.to_owned(),
            revision,
            client: http::client()?,
            plex: PlexClient::new(settings, config::secret(dir, "plex.token")?)?,
        })
    }

    fn enabled(&self) -> bool {
        super::refresh_enabled(&self.dir) && self.revision == config::revision(&self.dir)
    }

    pub(crate) async fn verify(&self, video: &Path, checked: &Edition) -> Remote<()> {
        let (mapping, remote) = self.plex.mapping(video)?;
        if !self.enabled()
            || self.plex.origin.origin().ascii_serialization() != checked.server
            || mapping.section != checked.section
            || remote != checked.remote
            || matches!(mapping.kind, Kind::Episode) != checked.lookup.episode.is_some()
            || checked.id.rating_key == 0
        {
            return Err(Failure::Unmapped);
        }
        self.plex.cooldown.end_pause();
        let current = self
            .plex
            .metadata(&self.client, mapping, &remote, checked.id)
            .await?;
        if current.edition != *checked {
            return Err(Failure::PlexConflict);
        }
        // Some servers omit the section from both the container and the item.
        if !current.section_reported {
            if !self.enabled() {
                return Err(Failure::Configuration);
            }
            let index = self.plex.index(&self.client, mapping).await?;
            if index.get(&remote) != Some(&Ok(checked.id)) {
                return Err(Failure::Unmapped);
            }
        }
        Ok(())
    }

    pub(crate) async fn refresh(&self, rating_key: u64) -> Remote<()> {
        if !self.enabled() {
            return Err(Failure::Configuration);
        }
        let path = format!("/library/metadata/{rating_key}/refresh");
        let response = self
            .plex
            .request(&self.client, Method::PUT, &path)?
            .send()
            .await
            .map_err(|_| Failure::Unavailable)?;
        if !response.status().is_success() {
            return Err(Failure::Unavailable);
        }
        Ok(())
    }
}

impl PlexClient {
    pub fn new(settings: Settings, token: SecretString) -> Remote<Self> {
        let origin = Url::parse(&settings.url).map_err(|_| Failure::Configuration)?;
        if !http::origin(&origin)
            || settings.mappings.is_empty()
            || settings
                .mappings
                .iter()
                .any(|m| !absolute(&m.local) || !absolute(&m.server) || m.section == 0)
        {
            return Err(Failure::Configuration);
        }
        Ok(Self {
            origin,
            cooldown: Default::default(),
            offers: Default::default(),
            token,
            mappings: settings.mappings,
            search: settings.search,
        })
    }

    fn request(&self, client: &Client, method: Method, path: &str) -> Remote<RequestBuilder> {
        self.cooldown.check()?;
        let url = self.origin.join(path).map_err(|_| Failure::Configuration)?;
        Ok(client
            .request(method, url)
            .header("X-Plex-Token", http::header_value(&self.token)?)
            .header("X-Plex-Product", "Reelign")
            .header("X-Plex-Version", env!("CARGO_PKG_VERSION"))
            .header("X-Plex-Client-Identifier", "reelign-desktop"))
    }

    fn get(&self, client: &Client, path: &str) -> Remote<RequestBuilder> {
        self.request(client, Method::GET, path)
    }

    pub fn covers(&self, path: &Path) -> bool {
        self.mappings.iter().any(|m| path.starts_with(&m.local))
    }

    fn mapping(&self, path: &Path) -> Remote<(&Mapping, PathBuf)> {
        let mut matching = self.mappings.iter().filter_map(|m| {
            path.strip_prefix(&m.local)
                .ok()
                .map(|relative| (m, m.server.join(relative)))
        });
        let mapped = matching.next().ok_or(Failure::OutsideMapping)?;
        if !absolute(path) || matching.next().is_some() {
            return Err(Failure::Ambiguous);
        }
        Ok(mapped)
    }

    pub async fn discover(
        &self,
        client: &Client,
        path: &Path,
        local: Option<&Lookup>,
        languages: &BTreeSet<String>,
        report: &mut Report,
    ) {
        let (mapping, remote) = match self.mapping(path) {
            Ok(pair) => pair,
            Err(err) => {
                report.record(Source::PlexSelected, "", Err(err));
                return;
            }
        };
        if !report.reusable(Source::PlexSelected, "") {
            let refresh = report.attempts.iter().any(|a| {
                a.source == Source::PlexSelected
                    && matches!(a.result, Err(Failure::Unmapped | Failure::PlexConflict))
            });
            let previous = report.edition.take();
            let selected = match self.resolve(client, mapping, &remote, refresh).await {
                Ok((edition, streams))
                    if crate::discovery::Name::parse(path)
                        .matches_episode(edition.lookup.episode)
                        && local.is_none_or(|hint| {
                            hint.episode == edition.lookup.episode
                                && hint
                                    .year
                                    .zip(edition.lookup.year)
                                    .is_none_or(|(a, b)| a == b)
                        }) =>
                {
                    let changed = match previous.as_ref() {
                        Some(old) => *old != edition,
                        None => local.is_some_and(|lookup| *lookup != edition.lookup),
                    };
                    if changed {
                        report.attempts.clear();
                    }
                    report.edition = Some(edition);
                    self.selected(client, streams).await
                }
                Ok(_) | Err(Failure::Ambiguous) => {
                    report.attempts.clear();
                    Err(Failure::PlexConflict)
                }
                Err(err) => {
                    if err == Failure::Unmapped && previous.is_some() {
                        // Nothing found through the old match stands without it.
                        report.attempts.clear();
                    } else {
                        report.edition = previous;
                    }
                    let result = Err(err);
                    self.cooldown.observe(&result);
                    report.record(Source::PlexSelected, "", result);
                    return;
                }
            };
            self.cooldown.observe(&selected);
            report.record(Source::PlexSelected, "", selected);
        }
        let Some(rating_key) = report.edition.as_ref().map(|e| e.id.rating_key) else {
            return;
        };
        if self.search {
            if languages.is_empty() {
                report.record(Source::PlexSearch, "", Err(Failure::Configuration));
            }
            let languages: BTreeSet<_> = languages
                .iter()
                .filter_map(|s| s.split('-').next())
                .collect();
            // Offers in one language can hang while Plex answers for the next.
            let paused = self.offers.check().err();
            for lang in languages {
                if !report.reusable(Source::PlexSearch, lang) {
                    let result = match paused {
                        Some(err) => Err(err),
                        None => self.list(client, rating_key, lang).await,
                    };
                    self.cooldown.observe(&result);
                    report.record(Source::PlexSearch, lang, result);
                }
            }
        }
    }

    // A section page can omit streams. Recheck the exact part on the full metadata
    // response before using the connected user's current selection.
    async fn resolve(
        &self,
        client: &Client,
        mapping: &Mapping,
        remote: &Path,
        refresh: bool,
    ) -> Remote<(Edition, Vec<Stream>)> {
        let id = {
            let mut index = mapping.index.lock().await;
            if index.is_none() || refresh {
                *index = Some(self.index(client, mapping).await?);
            }
            index
                .as_ref()
                .and_then(|parts| parts.get(remote))
                .copied()
                .ok_or(Failure::Unmapped)??
        };
        let metadata = self.metadata(client, mapping, remote, id).await?;
        Ok((
            metadata.edition,
            metadata.streams.ok_or(Failure::InvalidResponse)?,
        ))
    }

    async fn metadata(
        &self,
        client: &Client,
        mapping: &Mapping,
        remote: &Path,
        id: PartId,
    ) -> Remote<Metadata> {
        let path = format!("/library/metadata/{}", id.rating_key);
        let body: Container = http::json(&self.cooldown, self.get(client, &path)?).await?;
        let [item] = body.data.metadata.as_slice() else {
            return Err(Failure::Ambiguous);
        };
        if body.data.size != 1
            || !body.data.in_section(mapping.section)
            || item.rating_key.parse() != Ok(id.rating_key)
        {
            return Err(Failure::Unmapped);
        }
        let mut parts = item
            .media
            .iter()
            .flat_map(|m| m.parts.iter().map(move |p| (m.id, p)))
            .filter(|(media, p)| p.file == remote || (*media == id.media && p.id == id.part));
        let (media, part) = parts.next().ok_or(Failure::Unmapped)?;
        if media != id.media || part.id != id.part || part.file != remote {
            return Err(Failure::Unmapped);
        }
        if parts.next().is_some() {
            return Err(Failure::Ambiguous);
        }
        let lookup = match (item.kind.as_deref(), mapping.kind) {
            (Some("episode"), Kind::Episode) => Lookup {
                title: item
                    .grandparent_title
                    .clone()
                    .ok_or(Failure::InvalidResponse)?,
                year: None,
                episode: Some(
                    item.parent_index
                        .zip(item.index)
                        .ok_or(Failure::InvalidResponse)?,
                ),
            },
            (Some("movie"), Kind::Movie) => Lookup {
                title: item.title.clone().ok_or(Failure::InvalidResponse)?,
                year: item.year,
                episode: None,
            },
            _ => return Err(Failure::Ambiguous),
        };
        if lookup.title.trim().is_empty() || lookup.title.contains(['/', '\\', '\n', '\r']) {
            return Err(Failure::InvalidResponse);
        }
        let edition = Edition {
            server: self.origin.origin().ascii_serialization(),
            section: mapping.section,
            remote: remote.to_owned(),
            id,
            series_key: item
                .grandparent_rating_key
                .as_ref()
                .and_then(|s| s.parse().ok()),
            edition_title: item.edition_title.clone(),
            lookup,
        };
        Ok(Metadata {
            edition,
            section_reported: body.data.section.is_some() || item.section.is_some(),
            streams: part.streams.clone(),
        })
    }

    async fn index(&self, client: &Client, mapping: &Mapping) -> Remote<PartIndex> {
        let path = format!("/library/sections/{}/all", mapping.section);
        let kind = match mapping.kind {
            Kind::Movie => "1",
            Kind::Episode => "4",
        };
        let mut result = HashMap::new();
        let mut start = 0usize;
        loop {
            let page: Container = http::json(
                &self.cooldown,
                self.get(client, &path)?
                    .query(&[("type", kind)])
                    .header("X-Plex-Container-Start", start)
                    .header("X-Plex-Container-Size", 100),
            )
            .await?;
            let data = page.data;
            if data.offset.unwrap_or(0) != start
                || data.size != data.metadata.len()
                || !data.in_section(mapping.section)
            {
                return Err(Failure::InvalidResponse);
            }
            for item in data.metadata {
                let rating_key = item
                    .rating_key
                    .parse()
                    .map_err(|_| Failure::InvalidResponse)?;
                for media in item.media {
                    for part in media.parts {
                        if absolute(&part.file) && part.file.starts_with(&mapping.server) {
                            let id = PartId {
                                rating_key,
                                media: media.id,
                                part: part.id,
                            };
                            result
                                .entry(part.file)
                                .and_modify(|entry| {
                                    if *entry != Ok(id) {
                                        *entry = Err(Failure::Ambiguous);
                                    }
                                })
                                .or_insert(Ok(id));
                        }
                    }
                }
            }
            start += data.size;
            if start >= data.total_size.unwrap_or(data.size) {
                break;
            }
            if data.size == 0 || start > 1_000_000 {
                return Err(Failure::InvalidResponse);
            }
        }
        Ok(result)
    }

    async fn selected(&self, client: &Client, streams: Vec<Stream>) -> Remote<Outcome> {
        let mut selected = streams
            .into_iter()
            .filter(|s| s.kind == 3 && s.selected.yes() && !s.forced.yes());
        let Some(stream) = selected.next() else {
            return Ok(Outcome::Empty);
        };
        if selected.next().is_some() {
            return Err(Failure::PlexConflict);
        }
        if matches!(
            stream.codec.as_deref(),
            Some(
                "pgs" | "hdmv_pgs_subtitle" | "dvdsub" | "dvd_subtitle" | "vobsub" | "dvb_subtitle"
            )
        ) {
            return Ok(Outcome::ImageOnly);
        }
        if stream.key.is_none()
            && matches!(
                stream.codec.as_deref(),
                Some("srt" | "subrip" | "ass" | "ssa" | "mov_text" | "webvtt" | "tx3g")
            )
        {
            return stream.index.map(Outcome::Embedded).ok_or(Failure::Expired);
        }
        let extension = match stream.codec.as_deref() {
            Some("subrip" | "srt") => "srt",
            Some("ass") => "ass",
            Some("ssa") => "ssa",
            _ => return Err(Failure::Unsupported),
        };
        let id = stream.id.ok_or(Failure::InvalidResponse)?;
        let path = format!("/library/streams/{id}.{extension}");
        let data = http::download(
            &self.cooldown,
            self.get(client, &path)?
                .query(&[("autoAdjustSubtitle", "0")]),
        )
        .await?;
        let language = stream
            .language_code
            .as_deref()
            .filter(|s| s.len() <= 12 && s.bytes().all(|b| b.is_ascii_alphabetic()))
            .unwrap_or("und");
        Track::read(
            &format!("selected.{extension}"),
            id.to_string(),
            language,
            data,
        )
    }

    // Search keys are temporary. Installing one changes Plex's selection, so the
    // only evidence we retain is the number of offers, never a stream or key.
    async fn list(&self, client: &Client, rating_key: u64, language: &str) -> Remote<Outcome> {
        let path = format!("/library/metadata/{rating_key}/subtitles");
        let query = [
            ("language", language),
            ("forced", "0"),
            ("hearingImpaired", "0"),
        ];
        let request = self.get(client, &path)?.query(&query);
        let page: Container = http::json(&self.offers, request).await?;
        let rows = page.data.streams;
        if page.data.size != rows.len() || rows.iter().any(|s| s.kind != 3) {
            return Err(Failure::InvalidResponse);
        }
        if rows.is_empty() {
            Ok(Outcome::Empty)
        } else {
            Ok(Outcome::Listings(rows.len()))
        }
    }
}

#[derive(Deserialize)]
struct Container {
    #[serde(rename = "MediaContainer")]
    data: Data,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Data {
    size: usize,
    total_size: Option<usize>,
    offset: Option<usize>,
    #[serde(rename = "librarySectionID")]
    section: Option<u32>,
    #[serde(rename = "Metadata", default)]
    metadata: Vec<Item>,
    #[serde(rename = "Stream", default)]
    streams: Vec<Stream>,
}

impl Data {
    fn in_section(&self, section: u32) -> bool {
        self.section
            .into_iter()
            .chain(self.metadata.iter().filter_map(|item| item.section))
            .all(|id| id == section)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    rating_key: String,
    #[serde(rename = "librarySectionID")]
    section: Option<u32>,
    #[serde(rename = "type")]
    kind: Option<String>,
    title: Option<String>,
    year: Option<u16>,
    grandparent_title: Option<String>,
    grandparent_rating_key: Option<String>,
    parent_index: Option<u16>,
    index: Option<u16>,
    edition_title: Option<String>,
    #[serde(rename = "Media")]
    media: Vec<Media>,
}

#[derive(Deserialize)]
struct Media {
    id: u64,
    #[serde(rename = "Part")]
    parts: Vec<Part>,
}

#[derive(Deserialize)]
struct Part {
    id: u64,
    file: PathBuf,
    #[serde(rename = "Stream")]
    streams: Option<Vec<Stream>>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(untagged)]
enum Flag {
    #[default]
    Absent,
    Bool(bool),
    Number(u8),
}
impl Flag {
    fn yes(&self) -> bool {
        matches!(self, Self::Bool(true) | Self::Number(1))
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stream {
    #[serde(rename = "streamType")]
    kind: u8,
    id: Option<u64>,
    index: Option<u32>,
    key: Option<String>,
    codec: Option<String>,
    language_code: Option<String>,
    #[serde(default)]
    selected: Flag,
    #[serde(default)]
    forced: Flag,
}
