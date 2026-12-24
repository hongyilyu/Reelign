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
    prefix: usize,
    episodes: HashSet<(Option<u16>, u16)>,
}

impl Name {
    pub(super) fn parse(path: &Path) -> Self {
        let stem = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        Self::from_stem(stem)
    }

    fn from_stem(stem: String) -> Self {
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
            prefix,
            episodes,
        }
    }

    pub(super) fn matches_episode(&self, episode: Option<(u16, u16)>) -> bool {
        self.episodes.is_empty()
            || episode.is_some_and(|(season, number)| {
                self.episodes
                    .iter()
                    .all(|&(s, n)| n == number && s.is_none_or(|s| s == season))
            })
    }

    // OpenSubtitles search results often omit the extension, even for dotted release names.
    pub(super) fn accepts_release(name: &str, episode: Option<(u16, u16)>) -> bool {
        let name = name.to_lowercase();
        !name
            .split(|c: char| !c.is_alphanumeric())
            .any(|s| matches!(s, "forced" | "signs"))
            && Self::from_stem(name).matches_episode(episode)
    }

    pub(super) fn lookup(&self) -> Option<crate::services::Lookup> {
        if self.episodes.len() > 1 || self.stem.contains(char::REPLACEMENT_CHARACTER) {
            return None;
        }
        let title = crate::catalog::scan::filename_title(&self.stem[..self.prefix]);
        let episode = match self.episodes.iter().next() {
            Some(&(season, n)) => Some((season?, n)),
            None => None,
        };
        crate::services::Lookup::from_title(&title, episode)
    }

    fn matches_sidecar(&self, candidate: &Self) -> bool {
        if self.conflicts(candidate) {
            return false;
        }
        let same_name = candidate
            .stem
            .strip_prefix(&self.stem)
            .is_some_and(subtitle_suffix);
        let same_episode = !self.episodes.is_empty()
            && self.episodes.iter().all(|(s, _)| s.is_some())
            && self.episodes == candidate.episodes
            && (candidate.series == self.series || candidate.series.is_empty());
        same_name || same_episode
    }

    // Players may also claim any dotted suffix. Check the underlying video
    // stem separately so adding the alternate's .reelign tag cannot hide a match.
    pub(super) fn could_claim(&self, video: &Self, output: &Self) -> bool {
        output
            .stem
            .strip_prefix(&self.stem)
            .is_some_and(|tail| tail.starts_with('.'))
            || self.matches_sidecar(output)
            || self.matches_sidecar(video)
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

pub(crate) fn styled(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ass") || ext.eq_ignore_ascii_case("ssa"))
}

pub(crate) fn supported(path: &Path) -> bool {
    styled(path)
        || path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("srt"))
}

pub(super) fn nearby(video: &Path) -> Vec<PathBuf> {
    let Some(parent) = video.parent() else {
        return Vec::new();
    };
    Sidecars::read(parent).matching(video)
}

pub(super) fn subtitle_folder(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        name.eq_ignore_ascii_case("subs") || name.eq_ignore_ascii_case("subtitles")
    })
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
                if kind.is_dir() && dir == parent && subtitle_folder(&file) {
                    folders.push(file);
                } else if kind.is_file() && supported(&file) && !crate::catalog::marked(&file) {
                    let name = Name::parse(&file);
                    list.paths.push((file, name));
                }
            }
        }
        list.paths.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        list
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.paths
            .binary_search_by(|(p, _)| p.as_path().cmp(path))
            .is_ok()
    }

    pub fn matching(&self, video: &Path) -> Vec<PathBuf> {
        let name = Name::parse(video);
        let mut found = Vec::new();
        for (path, candidate) in &self.paths {
            if !candidate.stem.ends_with(".synced")
                && !candidate.stem.ends_with(".reviewed")
                && name.matches_sidecar(candidate)
            {
                found.push(path.clone());
            }
        }
        found
    }
}

// A separator can also introduce a sequel or a different movie title.
fn subtitle_suffix(tail: &str) -> bool {
    tail.is_empty()
        || tail.starts_with(['.', ' ', '-', '_'])
            && crate::catalog::targets::tag_parts(tail).all(|part| {
                use crate::catalog::targets::{Hint, language_tag, subtitle_qualifier};
                subtitle_qualifier(part) || language_tag(part) != Hint::Unknown
            })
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
    fn online_lookup_uses_only_the_basename_and_stops_at_episode_or_year() {
        let lookup = |s: &str| Name::parse(Path::new(s)).lookup();
        assert_eq!(
            lookup("/private/TV/剧名.S02E04.End.Title.1080p.mkv"),
            Some(crate::services::Lookup {
                title: "剧名".into(),
                year: None,
                episode: Some((2, 4))
            })
        );
        assert_eq!(
            lookup("/private/Films/2001.A.Space.Odyssey.(1968).1080p.mkv"),
            Some(crate::services::Lookup {
                title: "2001 a space odyssey".into(),
                year: Some(1968),
                episode: None
            })
        );
        let Some(numbered) = lookup("Harbor.2049.2017.1080p.mkv") else {
            panic!("missing numbered movie")
        };
        assert_eq!(numbered.title, "harbor 2049");
        assert_eq!(numbered.year, Some(2017));
        assert!(lookup("Film.WEB-DL.mkv").is_some_and(|query| query.title == "film"));
        assert!(lookup("S01E01.mkv").is_none());
        assert!(lookup("Show.S01E01-E02.mkv").is_none());
        assert!(lookup("Show.E01.mkv").is_none());
        assert!(lookup("Show.S01E02.S02E02.mkv").is_none());
        assert!(!Name::accepts_release("Show.E03.srt", Some((2, 4))));
        assert!(!Name::accepts_release("Show.S01E04-E05.srt", Some((1, 4))));
    }

    #[test]
    fn accepts_regional_language_tags_without_accepting_sequel_numbers() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut expected = vec![];
        for tag in [
            "ja-JP",
            "ko-KR",
            "es-419",
            "nb-NO",
            "en-IN",
            "en.US",
            "ja_JP",
            "Chinese (Simplified)",
            "Chinese (Traditional)",
            "双语",
            "雙語",
            "简英",
            "繁英",
            "中英双语",
            "简体&英文",
            "繁體.英文",
            "zh.双语",
            "JPSC",
            "简日双语",
        ] {
            let path = dir.path().join(format!("Film.{tag}.srt"));
            fs::write(&path, [])?;
            expected.push(path);
        }
        for tag in ["II.zh", "2.en", "419", "en.2", "外传.双语"] {
            fs::write(dir.path().join(format!("Film.{tag}.srt")), [])?;
        }
        expected.sort();
        assert_eq!(nearby(&dir.path().join("Film.mkv")), expected);
        Ok(())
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
            "Film.ass",
            "Film.en.SSA",
            "Film.chs&eng.ass",
            "Film.简体中文.srt",
            "Film.繁體中文.srt",
            "Film.en-CA.srt",
            "Film.vtt",
            "Film.srt",
            "Film2.srt",
            "Film 2.en.ssa",
            "Film.II.zh.srt",
            "Film - Another Movie.ass",
            "Film S01E03.srt",
            "Film (2026).en.srt",
            "._Film.zh.ass",
            "Subtitles/.Film.en.ssa",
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
            [
                "Film.ass",
                "Film.chs&eng.ass",
                "Film.en-CA.srt",
                "Film.en.SSA",
                "Film.srt",
                "Film.zh.srt",
                "Film.简体中文.srt",
                "Film.繁體中文.srt"
            ]
            .map(|s| p.join(s))
        );
        Ok(())
    }
}
