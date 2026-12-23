//! Look only beside the selected video and in immediate subtitle folders.
//! A directory name alone never establishes which episode a file belongs to.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

pub(super) struct Name {
    stem: String,
    series: String,
    episodes: HashSet<(Option<u16>, u16)>,
}

impl Name {
    pub(super) fn parse(path: &Path) -> Self {
        let stem = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        let mut episodes = HashSet::new();
        let mut prefix = stem.len();
        let mut previous = None;
        let mut pending_season = None;
        // Keep Unicode titles intact even when the ASCII tag has no separator.
        let mut pos = 0;
        for run in stem
            .as_bytes()
            .chunk_by(|a, b| a.is_ascii_alphanumeric() == b.is_ascii_alphanumeric())
        {
            let start = pos;
            pos += run.len();
            if !run[0].is_ascii_alphanumeric() {
                continue;
            }
            let word = &stem[start..pos];
            let pending = pending_season.take();
            if let Some(season) = word.strip_prefix('s').and_then(|n| n.parse::<u16>().ok()) {
                pending_season = Some((season, start, pos));
                previous = None;
                continue;
            }
            let mut tag_start = start;
            let mut continuation = previous.take();
            if let Some((season, offset, end)) = pending
                && word.starts_with('e')
                && !stem[end..start].chars().any(char::is_alphanumeric)
            {
                tag_start = offset;
                continuation = Some((Some(season), end));
            }
            let previous_tag = continuation.map(|(season, end)| (season, &stem[end..start]));
            if let Some((season, numbers)) = episode_tag(word, previous_tag) {
                prefix = prefix.min(tag_start);
                episodes.extend(numbers.into_iter().map(|n| (season, n)));
                previous = Some((season, pos));
            }
        }
        let series = stem[..prefix]
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect();
        Self {
            stem,
            series,
            episodes,
        }
    }

    // Explicit tags can rule out a candidate, never prove its identity.
    pub(super) fn conflicts(&self, other: &Self) -> bool {
        if self.episodes.is_empty() || other.episodes.is_empty() {
            return false;
        }
        let missing = |a: &Self, b: &Self| {
            a.episodes.iter().any(|&(season, n)| {
                !b.episodes
                    .iter()
                    .any(|&(s, m)| n == m && (s == season || s.is_none() || season.is_none()))
            })
        };
        missing(self, other) || missing(other, self)
    }
}

// S01E02E03, S01E02-E03 and S01E02-03 are equivalent. A release
// revision such as v2 belongs to the tag, not to the episode number.
pub(super) fn episode_tag(
    word: &str,
    previous: Option<(Option<u16>, &str)>,
) -> Option<(Option<u16>, Vec<u16>)> {
    let tag = match word.rsplit_once('v') {
        Some((tag, version)) if version.parse::<u16>().is_ok() => tag,
        _ => word,
    };
    let (season, rest) = if let Some(tag) = tag.strip_prefix('s') {
        let (season, episodes) = tag.split_once('e')?;
        (Some(season.parse().ok()?), episodes)
    } else if let Some((season, episodes)) = tag.split_once('x') {
        if season.len() > 2
            || episodes.split('x').any(|n| n.len() > 3)
            || matches!(tag, "16x9" | "4x3" | "21x9")
        {
            return None;
        }
        (Some(season.parse().ok()?), episodes)
    } else if let Some(episodes) = tag.strip_prefix('e') {
        let season = previous
            .filter(|(_, sep)| !sep.chars().any(char::is_alphanumeric))
            .and_then(|(season, _)| season);
        (season, episodes)
    } else {
        let (season, separator) = previous?;
        if separator.trim() != "-" || !(2..=3).contains(&tag.len()) {
            return None;
        }
        (season, tag)
    };
    let numbers = rest
        .split(['e', 'x'])
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    Some((season, numbers))
}

pub(super) fn nearby(video: &Path) -> Vec<PathBuf> {
    let Some(parent) = video.parent() else {
        return Vec::new();
    };
    Sidecars::read(parent).matching(video)
}

#[derive(Default)]
pub(super) struct Sidecars {
    paths: Vec<(PathBuf, Name)>,
    pub error: Option<std::io::Error>,
}

impl Sidecars {
    pub fn read(parent: &Path) -> Self {
        let mut list = Self::default();
        let mut folders = vec![parent.to_owned()];
        while let Some(dir) = folders.pop() {
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(err) => {
                    list.error = Some(std::io::Error::new(
                        err.kind(),
                        format!("{} ({err})", dir.display()),
                    ));
                    continue;
                }
            };
            for entry in entries {
                let (file, kind) = match entry.and_then(|file| Ok((file.path(), file.file_type()?)))
                {
                    Ok(pair) => pair,
                    Err(err) => {
                        list.error = Some(std::io::Error::new(
                            err.kind(),
                            format!("{} ({err})", dir.display()),
                        ));
                        continue;
                    }
                };
                if file
                    .file_name()
                    .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
                {
                    continue;
                }
                if kind.is_dir()
                    && dir == parent
                    && file.file_name().is_some_and(|name| {
                        name.eq_ignore_ascii_case("subs") || name.eq_ignore_ascii_case("subtitles")
                    })
                {
                    folders.push(file);
                } else if kind.is_file()
                    && file
                        .extension()
                        .is_some_and(|s| s.eq_ignore_ascii_case("srt"))
                {
                    let name = Name::parse(&file);
                    list.paths.push((file, name));
                }
            }
        }
        list.paths.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        list
    }

    pub fn matching(&self, video: &Path) -> Vec<PathBuf> {
        let name = Name::parse(video);
        let mut found = Vec::new();
        for (path, candidate) in &self.paths {
            if candidate.stem.ends_with(".synced")
                || candidate.stem.ends_with(".reviewed")
                || name.conflicts(candidate)
            {
                continue;
            }
            let same_name = candidate
                .stem
                .strip_prefix(&name.stem)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with(['.', ' ', '-', '_']));
            let same_episode = !name.episodes.is_empty()
                && name.episodes.iter().all(|(s, _)| s.is_some())
                && name.episodes == candidate.episodes
                && (candidate.series == name.series || candidate.series.is_empty());
            if same_name || same_episode {
                found.push(path.clone());
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recognizes_episode_sets_without_confusing_release_names() {
        let name = |text: &str| Name::parse(Path::new(text));
        let pair = name("剧名S01E02-E03.mkv");
        assert_eq!(pair.series, "剧名");
        assert_eq!(pair.episodes, name("剧名.s1e2e3.en.srt").episodes);
        let single = name("剧名.S01E02.srt");
        assert!(pair.conflicts(&single));
        for file in [
            "S01E02-03.srt",
            "S01E02-E03v2.srt",
            "S01E02.E03.srt",
            "1x02-03.srt",
            "1x02x03.srt",
            "S01E02 - 03v2.srt",
        ] {
            assert_eq!(name(file).episodes, pair.episodes, "{file}");
        }
        for file in [
            "S01E03v2.srt",
            "S01 E03.srt",
            "S01-E03.srt",
            "S01.E03.srt",
            "E03.srt",
            "1x02x03.srt",
        ] {
            assert!(name(file).conflicts(&single), "{file}");
        }
        let news = name("News.S2024E02.mkv");
        assert!(news.conflicts(&name("News.S2023 E02.srt")));
        assert!(news.conflicts(&name("News.E03.srt")));
        assert!(!news.conflicts(&name("News.E02.srt")));
        assert_eq!(news.episodes, name("News.S2024 E02.srt").episodes);
        assert!(name("S01E02-03-04.srt").conflicts(&pair));
        for file in [
            "S01E02-1080p.srt",
            "S01E02-2024.srt",
            "S01E02.720p.srt",
            "S01E02-5.1.srt",
            "S01E02.16x9.srt",
        ] {
            assert_eq!(name(file).episodes, single.episodes);
        }
        assert!(name("1920x1080.srt").episodes.is_empty());
        assert!(name("News2e1080p.srt").episodes.is_empty());
    }

    #[test]
    fn limits_search_to_this_movie_or_episode() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let p = dir.path();
        fs::create_dir(p.join("SuBs"))?;
        fs::create_dir(p.join("Subtitles"))?;
        for name in [
            "Show S01E01 Pilot.zh.SRT",
            "._Show.S01E01.en.srt",
            "SuBs/Show.S01E01.en.srt",
            "Subtitles/S01E01.zh.srt",
            "Show S01E01 Pilot.zh.synced.srt",
            "Show S01E01 Pilot.S02E03.srt",
            "Show S01E02.srt",
            "Show S01E01-E02.srt",
            "Show S01E01-02.srt",
            "Show S01E01-E02v2.srt",
            "Show S01E01E02.srt",
            "Other S01E01.srt",
            "Film.srt",
            "Film2.srt",
            "Film.zh.srt",
        ] {
            fs::write(p.join(name), "")?;
        }
        assert_eq!(
            nearby(&p.join("Show S01E01 Pilot.mkv")),
            [
                "Show S01E01 Pilot.zh.SRT",
                "SuBs/Show.S01E01.en.srt",
                "Subtitles/S01E01.zh.srt"
            ]
            .map(|s| p.join(s))
        );
        assert_eq!(
            nearby(&p.join("Film.mkv")),
            [p.join("Film.srt"), p.join("Film.zh.srt")]
        );
        Ok(())
    }
}
