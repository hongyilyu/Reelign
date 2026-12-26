//! Catalog hints come from filenames. Each file keeps its own path and edition.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use super::{
    Episode,
    inputs::{at_once, identity},
};

/// Videos seen by the current scan. The folder lock allows one scan at a time.
pub(crate) static FOUND: AtomicUsize = AtomicUsize::new(0);

pub(super) struct Found {
    pub(super) path: PathBuf,
    pub(super) title: String,
    pub(super) season: Option<u16>,
    pub(super) episode: Option<u16>,
    pub(super) ambiguous: bool,
}

/// What is in a folder, without hidden files and what a system keeps for itself.
fn entries(folder: &Path) -> io::Result<Vec<(OsString, fs::FileType)>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(b".")
            || matches!(
                name.to_str(),
                Some(
                    "@eaDir"
                        | "#recycle"
                        | "#snapshot"
                        | "$RECYCLE.BIN"
                        | "__MACOSX"
                        | "lost+found"
                )
            )
        {
            continue;
        }
        entries.push((name, entry.file_type()?));
    }
    Ok(entries)
}

pub(super) fn walk(
    root: &Path,
    visited: &mut HashSet<(u64, u64)>,
    preferred: &HashSet<PathBuf>,
) -> io::Result<Vec<Found>> {
    let mut folders = BTreeSet::from([(false, root.to_owned())]);
    let mut listed = HashMap::new();
    let mut found = Vec::new();
    // Never return a partial inventory if a share fails during traversal.
    while let Some((_, folder)) = folders.first().cloned() {
        let Some(listing) = listed.remove(&folder) else {
            // Ask about the folders after it too. Their answers wait until it is their turn.
            let next: Vec<_> = folders
                .iter()
                .take(32)
                .map(|(_, folder)| folder.clone())
                .filter(|folder| !listed.contains_key(folder))
                .collect();
            let answers = at_once(&next, |folder| {
                identity(folder).map(|id| (id, entries(folder)))
            });
            listed.extend(next.into_iter().zip(answers));
            continue;
        };
        folders.pop_first();
        let (identity, entries) = listing?;
        let mut files = Vec::new();
        // Bind mounts can expose an already visited subtree under another path.
        if !visited.insert(identity) {
            if preferred.contains(&folder) {
                return Err(io::Error::other(format!(
                    "Two previously scanned subfolders now overlap at {}. Restore the original folders and rescan.",
                    folder.display()
                )));
            }
            continue;
        }
        let context =
            |err: io::Error| io::Error::new(err.kind(), format!("{} ({err})", folder.display()));
        for (name, kind) in entries.map_err(context)? {
            let path = folder.join(&name);
            if kind.is_dir() {
                if !["System Volume Information", "VIDEO_TS", "BDMV"]
                    .iter()
                    .any(|s| name.eq_ignore_ascii_case(s))
                {
                    folders.insert((!preferred.contains(&path), path));
                }
            } else if kind.is_file()
                && is_video(Path::new(&name))
                && !Path::new(&name)
                    .file_stem()
                    .is_some_and(|s| s.eq_ignore_ascii_case("sample"))
            {
                files.push(path);
                FOUND.fetch_add(1, Ordering::Relaxed);
            }
        }
        if !files.is_empty() {
            classify(&folder, root, files, &mut found);
        }
    }
    found.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

pub(crate) fn is_video(path: &Path) -> bool {
    const VIDEO: &[&str] = &[
        "mkv", "mp4", "m4v", "mov", "avi", "webm", "ts", "mts", "m2ts", "mpg", "mpeg", "vob",
        "wmv", "flv", "ogv", "3gp",
    ];
    path.extension()
        .is_some_and(|ext| VIDEO.iter().any(|s| ext.eq_ignore_ascii_case(s)))
}

/// Hints supplied by a single directory name.
struct Folder {
    title: String,
    scope: PathBuf,
    season: Option<u16>,
    pack_episode: Option<u16>,
}

// Generic names such as "trailer" recur in unrelated movie folders.
pub(super) fn movie_scope(title: &str, episode: Option<Episode>, file: &Path) -> Option<PathBuf> {
    file.parent()
        .filter(|_| episode.is_none() && !dated(title))
        .map(PathBuf::from)
}

fn dated(name: &str) -> bool {
    without_year(name) != name
}

struct SeasonMarker {
    start: usize,
    season: u16,
    episode: Option<u16>,
    range: bool,
}

impl SeasonMarker {
    fn read(name: &str, parts: &[&str], i: usize) -> Option<Self> {
        let word = parts[i];
        let label = word.to_ascii_lowercase();
        let (end, season, episode) = match label.as_str() {
            "specials" if i == 0 => (i, 0, None),
            "season" | "seasons" | "staffel" | "series" => {
                if label == "series"
                    && (i != 0
                        || (parts.len() != 2
                            && !parts.get(2).is_some_and(|p| season_number(p).is_some())))
                {
                    return None;
                }
                let number = *parts.get(i + 1)?;
                // A parenthesized year dates a film. An unadorned Season 2003 is a TV season.
                if (is_year(number) && between(name, word, number).contains('('))
                    || (i > 0 && parts[i + 2..].iter().any(|w| is_year(w)))
                {
                    return None;
                }
                (i + 1, number.parse().ok()?, None)
            }
            _ => match season_number(word) {
                Some(n) => (i, n, None),
                None => {
                    let (s, e, _) = episode_tag(word)?;
                    (i, s, Some(e))
                }
            },
        };
        let range = parts.get(end + 1).is_some_and(|next| {
            between(name, parts[end], next).trim() == "-"
                && next.parse::<u16>().is_ok_and(|other| other != season)
        });
        if label == "seasons" && !range {
            return None;
        }
        Some(Self {
            start: i,
            season,
            episode,
            range,
        })
    }
}

impl Folder {
    fn read(path: &Path, parent: Option<&Self>) -> Self {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let parts = words(&name);
        let mut markers = (0..parts.len()).filter_map(|i| SeasonMarker::read(&name, &parts, i));
        let (prefix, season, pack_episode) = match markers.next() {
            Some(first) => {
                // Repeated labels such as Season 2 (S02) agree. A range supplies only a title.
                if first.range || markers.any(|other| other.range || other.season != first.season) {
                    (first.start, None, None)
                } else {
                    (first.start, Some(first.season), first.episode)
                }
            }
            None => (parts.len(), None, None),
        };
        let (scope, title) = match parent {
            Some(parent) if prefix == 0 && !parts.is_empty() => {
                (parent.scope.clone(), parent.title.clone())
            }
            _ => (path.to_owned(), title(&parts[..prefix])),
        };
        Self {
            title,
            season,
            scope,
            pack_episode,
        }
    }

    fn wrapper(&self) -> bool {
        let key = series_key(&self.title);
        matches!(key.as_str(), "extras" | "featurettes" | "complete")
            || ["disc", "disk", "cd"].iter().any(|prefix| {
                key.strip_prefix(prefix)
                    .is_some_and(|s| s.parse::<u16>().is_ok())
            })
    }

    fn collection(&self) -> bool {
        let key = series_key(without_year(&self.title));
        matches!(
            key.as_str(),
            "" | "tv"
                | "tvshows"
                | "shows"
                | "series"
                | "television"
                | "movies"
                | "movie"
                | "films"
                | "video"
                | "videos"
                | "library"
                | "media"
                | "episodes"
                | "incoming"
                | "downloads"
                | "anime"
                | "kidstv"
                | "nas"
        ) || ["disk", "drive"].iter().any(|prefix| {
            key.strip_prefix(prefix)
                .is_some_and(|v| v.parse::<u16>().is_ok())
        })
    }
}

struct Parsed {
    path: PathBuf,
    file_title: String,
    tag: Option<EpisodeHint>,
    lossy: bool,
}

impl Parsed {
    fn read(path: PathBuf, context: &Context) -> Self {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let parts = words(&stem);
        let tag = episode_hint(&stem, &parts, context);
        let file_title = title(&parts[..tag.as_ref().map_or(parts.len(), |hint| hint.prefix)]);
        let lossy = stem.contains(char::REPLACEMENT_CHARACTER);
        Self {
            path,
            file_title,
            tag,
            lossy,
        }
    }
}

enum Identity<'a> {
    Title(&'a str),
    Disputed(&'a str),
    Isolated,
}

struct Context {
    folder: Folder,
    ancestors: Vec<String>,
    direct_season: bool,
    conflicting_folders: bool,
    collection: bool,
    can_infer_title: bool,
}

impl Context {
    fn new(dir: &Path, root: &Path) -> Self {
        // Resolve titleless season folders from the parsed pack and series names
        // inside the selected tree. Keep each directory's own numbering evidence.
        let paths: Vec<_> = dir
            .ancestors()
            .skip(1)
            .take_while(|p| p.starts_with(root))
            .collect();
        let mut parents = Vec::with_capacity(paths.len());
        for path in paths.into_iter().rev() {
            parents.push(Folder::read(path, parents.last()));
        }
        let mut folder = Folder::read(dir, parents.last());
        // Only the immediate season directory licenses bare numbers. Explicit
        // tags still inherit season context through discs and extras.
        let direct_season = folder.season.is_some();
        let mut conflicting_folders = false;
        let mut ancestors = Vec::new();
        for parent in parents.into_iter().rev() {
            if folder.season.is_none() && folder.wrapper() {
                folder = parent;
                continue;
            }
            if let Some(season) = parent.season {
                conflicting_folders |= folder.season.is_some_and(|n| n != season);
                folder.season.get_or_insert(season);
                folder.pack_episode = folder.pack_episode.or(parent.pack_episode);
                if !parent.collection()
                    && !folder.collection()
                    && series_key(without_year(&parent.title))
                        != series_key(without_year(&folder.title))
                    && !extends_title(&folder.title, &parent.title)
                {
                    conflicting_folders = true;
                }
            }
            ancestors.push(parent.title);
        }
        Self {
            folder,
            ancestors,
            direct_season,
            conflicting_folders,
            collection: false,
            can_infer_title: false,
        }
    }

    fn consider_siblings(&mut self, files: &[Parsed]) {
        let folder = &self.folder;
        let series: HashSet<_> = files
            .iter()
            .filter(|f| f.tag.is_some() && !f.file_title.is_empty())
            .map(|f| series_key(without_year(&f.file_title)))
            .collect();
        // If a sibling confirms this is a show directory, a different title is still a conflict.
        let confirmed = series.contains(&series_key(without_year(&folder.title)));
        self.collection = folder.collection()
            || (folder.wrapper() && !confirmed)
            || (folder.season.is_none() && series.len() > 1 && !confirmed);
        self.can_infer_title =
            !self.collection && (folder.season.is_some() || series.is_empty() || confirmed);
    }

    fn resolve<'a>(&'a self, file: &'a Parsed) -> Identity<'a> {
        let folder = &self.folder;
        match &file.tag {
            Some(tag)
                if tag.ambiguous
                    || folder.pack_episode.is_some_and(|n| n != tag.numbers.number) =>
            {
                return Identity::Isolated;
            }
            None if folder.season.is_some() => return Identity::Isolated,
            _ => {}
        }
        let name = if !file.file_title.is_empty() {
            file.file_title.as_str()
        } else if self.can_infer_title {
            &folder.title
        } else {
            return Identity::Isolated;
        };
        let key = series_key(without_year(name));
        if file.lossy || key.is_empty() || name.contains(char::REPLACEMENT_CHARACTER) {
            return Identity::Isolated;
        }
        // A release folder can repeat the title but omit its parent's year.
        let hints = std::iter::once(&folder.title)
            .chain(&self.ancestors)
            .map(String::as_str)
            .filter(|hint| series_key(without_year(hint)) == key);
        let matched = hints.clone().next();
        let mut dates = std::iter::once(name)
            .chain(hints)
            .filter(|name| dated(name));
        let dated_title = dates.next();
        if let Some(first) = dated_title
            && dates.any(|hint| series_key(hint) != series_key(first))
        {
            return Identity::Isolated;
        }
        let name = dated_title.or(matched).unwrap_or(name);
        if file.tag.is_some()
            && (self.conflicting_folders
                || (matched.is_none() && !self.collection && !extends_title(name, &folder.title)))
        {
            return Identity::Disputed(name);
        }
        Identity::Title(name)
    }
}

fn classify(dir: &Path, root: &Path, files: Vec<PathBuf>, found: &mut Vec<Found>) {
    let mut context = Context::new(dir, root);
    let files: Vec<_> = files
        .into_iter()
        .map(|file| Parsed::read(file, &context))
        .collect();
    context.consider_siblings(&files);
    let base = root.parent().unwrap_or(root);
    for file in files {
        let episode = file.tag.as_ref().map(|tag| tag.numbers);
        let (title, ambiguous) = match context.resolve(&file) {
            Identity::Title(name) => (name.to_owned(), false),
            // Preserve full scope for disputed titles in roots with identical basenames.
            Identity::Disputed(name) => {
                (format!("{name} · {}", context.folder.scope.display()), true)
            }
            Identity::Isolated => (
                file.path
                    .strip_prefix(base)
                    .unwrap_or(&file.path)
                    .with_extension("")
                    .to_string_lossy()
                    .into_owned(),
                true,
            ),
        };
        found.push(Found {
            path: file.path,
            title,
            season: episode.and_then(|e| e.season).or(context.folder.season),
            episode: episode.map(|e| e.number),
            ambiguous,
        });
    }
}

// A file can add a translated title or subtitle. Retain the complete title so
// two different series under the same prefix remain distinct.
fn extends_title(file: &str, folder: &str) -> bool {
    without_year(folder) == folder
        && file
            .to_lowercase()
            .strip_prefix(&folder.to_lowercase())
            .is_some_and(|rest| rest.starts_with(' '))
}

pub(super) fn series_key(name: &str) -> String {
    name.to_lowercase()
        .replace('&', "and")
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn without_year(name: &str) -> &str {
    split_year(name).0
}

pub(crate) fn filename_title(stem: &str) -> String {
    title(&words(stem))
}

pub(crate) fn split_year(name: &str) -> (&str, Option<u16>) {
    if let Some((title, suffix)) = name.rsplit_once(" (")
        && let Some(year) = suffix.strip_suffix(')').filter(|year| is_year(year))
    {
        return (title, year.parse().ok());
    }
    (name, None)
}

fn words(s: &str) -> Vec<&str> {
    let s = s
        .to_ascii_lowercase()
        .find("{edition-")
        .map_or(s, |i| &s[..i]);
    let mut words: Vec<_> = s
        .split(|c: char| c.is_whitespace() || "._-+=()[]{}".contains(c))
        .filter(|part| !part.is_empty())
        .collect();
    // Plex and Jellyfin read ids such as {tvdb-1234} and [imdbid=tt1234]. They are no title.
    const IDS: &[&str] = &[
        "anidb", "anidbid", "imdb", "imdbid", "tmdb", "tmdbid", "tvdb", "tvdbid", "tvmaze",
        "tvmazeid",
    ];
    while let Some(i) = words.windows(2).position(|pair| {
        let id = pair[1].strip_prefix("tt").unwrap_or(pair[1]);
        IDS.iter().any(|name| pair[0].eq_ignore_ascii_case(name))
            && id.bytes().all(|b| b.is_ascii_digit())
    }) {
        words.drain(i..i + 2);
    }
    words
}

fn short_episode(word: &str) -> Option<u16> {
    let number = word.split(['v', 'V']).next()?;
    if number.len() > 3 || !number.as_bytes().first()?.is_ascii_digit() {
        return None;
    }
    let (_, numbers) =
        crate::discovery::episode_tag(&format!("e{}", word.to_ascii_lowercase()), None)?;
    match numbers.as_slice() {
        [number] => Some(*number),
        _ => None,
    }
}

struct EpisodeHint {
    prefix: usize,
    numbers: Episode,
    ambiguous: bool,
}

fn season_number(word: &str) -> Option<u16> {
    word.strip_prefix(['s', 'S'])?.parse().ok()
}

// The same number can occur more than once. Use the positions of the original tokens.
fn between<'a>(stem: &'a str, left: &str, right: &str) -> &'a str {
    let Some(left) = stem.substr_range(left) else {
        return "";
    };
    let Some(right) = stem.substr_range(right) else {
        return "";
    };
    stem.get(left.end..right.start).unwrap_or_default()
}

fn episode_range(stem: &str, parts: &[&str], i: usize) -> bool {
    let Some(&next) = parts.get(i + 1) else {
        return false;
    };
    let separator = between(stem, parts[i], next);
    if !matches!(separator.trim(), "-" | "+") || short_episode(next).is_none() {
        return false;
    }
    // " - 12 Angry Fish" is a title. " - 12 - Pilot" and " - 12v2 Pilot" are ranges.
    !(separator.trim() == "-"
        && separator.starts_with(char::is_whitespace)
        && next.bytes().all(|b| b.is_ascii_digit())
        && parts.get(i + 2).is_some_and(|after| {
            let gap = between(stem, next, after);
            gap.starts_with(char::is_whitespace) && !gap.trim_start().starts_with('-')
        })
        && !title(&parts[i + 2..]).is_empty())
}

fn episode_label(parts: &[&str], i: usize) -> Option<EpisodeHint> {
    let word = parts[i].to_ascii_lowercase();
    let label = i > 0
        && (parts[i - 1].eq_ignore_ascii_case("episode")
            || parts[i - 1].eq_ignore_ascii_case("ep"));
    let mut prefix = i - usize::from(label);
    let (mut season, number, ambiguous) =
        if let Some((season, numbers)) = crate::discovery::episode_tag(&word, None) {
            (season, *numbers.first()?, numbers.len() > 1)
        } else if label {
            (None, short_episode(&word)?, false)
        } else {
            return None;
        };
    if season.is_none() && prefix > 0 {
        season = season_number(parts[prefix - 1]);
        if season.is_some() {
            prefix -= 1;
        }
    }
    Some(EpisodeHint {
        prefix,
        numbers: Episode { season, number },
        ambiguous,
    })
}

fn episode_hint(stem: &str, parts: &[&str], context: &Context) -> Option<EpisodeHint> {
    let season = context.folder.season;
    let mut labels = parts.iter().enumerate().filter_map(|(i, part)| {
        let mut hint = episode_label(parts, i)?;
        // A leading NxM followed by a year may be a movie title.
        if i == 0
            && season.is_none()
            && part.contains(['x', 'X'])
            && parts.get(1).is_some_and(|p| is_year(p))
        {
            return None;
        }
        hint.ambiguous |= episode_range(stem, parts, i);
        Some((i, hint))
    });
    let Some((i, mut first)) = labels.next() else {
        // Only a direct season folder licenses an otherwise unlabeled leading number.
        if !context.direct_season {
            return None;
        }
        return Some(EpisodeHint {
            prefix: 0,
            numbers: Episode {
                season,
                number: short_episode(parts.first()?)?,
            },
            ambiguous: episode_range(stem, parts, 0),
        });
    };
    // Compact and separated labels can occur together. Agreement is harmless,
    // but a second season or episode must never become an edition of the first.
    for (_, hint) in labels {
        first.ambiguous |= hint.ambiguous
            || first.numbers.number != hint.numbers.number
            || first
                .numbers
                .season
                .zip(hint.numbers.season)
                .is_some_and(|(a, b)| a != b);
        first.numbers.season = first.numbers.season.or(hint.numbers.season);
    }
    let explicit = first.numbers.season;
    if explicit.is_none()
        && season.is_none()
        && !first.ambiguous
        && i > 0
        && parts[i - 1].eq_ignore_ascii_case("episode")
        && parts[i + 1..].iter().any(|word| is_year(word))
        && series_key(&title(&parts[..first.prefix]))
            != series_key(without_year(&context.folder.title))
    {
        return None;
    }
    first.ambiguous |= explicit.zip(season).is_some_and(|(a, b)| a != b);
    first.numbers.season = explicit.or(season);
    Some(first)
}

fn episode_tag(word: &str) -> Option<(u16, u16, bool)> {
    let (season, numbers) = crate::discovery::episode_tag(&word.to_ascii_lowercase(), None)?;
    Some((season?, *numbers.first()?, numbers.len() > 1))
}

fn is_year(word: &str) -> bool {
    word.len() == 4 && matches!(word.parse::<u16>(), Ok(1888..=2099))
}

/// The part of a name before details of the release, such as 1080p or BluRay.
pub(crate) fn before_release(name: &str) -> &str {
    let parts = words(name);
    let release = parts.get(release_start(&parts));
    let start = release.and_then(|word| name.substr_range(word));
    start.map_or(name, |range| &name[..range.start])
}

fn release_start(parts: &[&str]) -> usize {
    const RESOLUTIONS: &[&str] = &["480p", "720p", "1080p", "1080i", "2160p", "4k"];
    const RELEASES: &[&str] = &[
        "bluray", "bdrip", "webrip", "webdl", "hdtv", "x264", "x265", "hevc", "remux",
    ];
    // Keep release-like words in a title when there is a year after them.
    let start = parts.iter().rposition(|p| is_year(p)).map_or(0, |i| i + 1);
    let release = (start..parts.len())
        .find(|&i| {
            let next = parts.get(i + 1).copied().unwrap_or_default();
            match parts[i].to_ascii_lowercase().as_str() {
                "imax" | "576p" | "ac3" | "ac3d" | "brrip" | "criterion" | "dd51" | "divx"
                | "dts" | "dvdrip" | "eac3" | "h264" | "h265" | "hdrip" | "sdtv" | "xvid" => {
                    start > 0
                }
                "web" => next.eq_ignore_ascii_case("dl"),
                "blu" => next.eq_ignore_ascii_case("ray"),
                "directors" | "director's" | "director’s" | "final" => {
                    next.eq_ignore_ascii_case("cut")
                }
                "special" | "ultimate" => next.eq_ignore_ascii_case("edition"),
                "theatrical" | "extended" | "remastered" | "unrated" | "uncut" | "edition" => {
                    start > 0
                        || next.is_empty()
                        || next.eq_ignore_ascii_case("cut")
                        || next.eq_ignore_ascii_case("edition")
                        || RESOLUTIONS.iter().any(|r| next.eq_ignore_ascii_case(r))
                }
                "1280x720" | "1920x1080" | "3840x2160" => true,
                other => RESOLUTIONS.contains(&other) || RELEASES.contains(&other),
            }
        })
        .unwrap_or(parts.len());
    // A title can hold these too, as in "2010 - Step Up 3D". They count only after a title and
    // its year, with nothing else before the release. Codes of languages are missing because of
    // titles like "World Cup 2022 FRA ENG".
    let detail = |part: &&str| match part.to_ascii_lowercase().as_str() {
        "3d" | "10bit" | "aac" | "amzn" | "audio" | "bd" | "complete" | "dl" | "dovi" | "dsnp"
        | "dual" | "dubbed" | "dv" | "dvd" | "hdr" | "hdr10" | "hmax" | "hybrid" | "internal"
        | "limited" | "multi" | "nf" | "proper" | "repack" | "rerip" | "subbed" | "truefrench"
        | "uhd" | "vff" | "vostfr" | "web" | "cantonese" | "chinese" | "danish" | "dutch"
        | "english" | "finnish" | "french" | "german" | "hindi" | "italian" | "japanese"
        | "korean" | "mandarin" | "norwegian" | "polish" | "portuguese" | "russian" | "spanish"
        | "swedish" | "thai" | "turkish" => start > 1,
        _ => false,
    };
    if parts[start..release].iter().all(detail) {
        start
    } else {
        release
    }
}

fn title(parts: &[&str]) -> String {
    match &parts[..release_start(parts)] {
        [name @ .., year] if !name.is_empty() && is_year(year) => {
            format!("{} ({year})", name.join(" "))
        }
        other => other.join(" "),
    }
}

#[cfg(test)]
mod tests;
