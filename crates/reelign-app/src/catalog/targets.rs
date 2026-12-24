use std::{ffi::OsStr, path::Path};

use serde::{Deserialize, Serialize};

use crate::text::{Timed, chinese, language};

/// Independent subtitle requests. A tag in a file name is a hint, never proof of its language.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Target {
    /// English.
    English,
    /// Simplified Chinese.
    Simplified,
    /// Traditional Chinese.
    Traditional,
    /// One file containing both Chinese and English.
    Bilingual,
    /// A single track, preferring Simplified Chinese over a bilingual fallback.
    PreferSimplified,
    /// Spanish.
    Spanish,
    /// French.
    French,
    /// German.
    German,
    /// Japanese.
    Japanese,
    /// Korean.
    Korean,
    /// Portuguese.
    Portuguese,
    /// Italian.
    Italian,
}

impl Target {
    /// Available requests in display order.
    pub const ALL: &'static [Self] = &[
        Self::English,
        Self::Simplified,
        Self::Traditional,
        Self::Bilingual,
        Self::PreferSimplified,
        Self::Spanish,
        Self::French,
        Self::German,
        Self::Japanese,
        Self::Korean,
        Self::Portuguese,
        Self::Italian,
    ];

    /// Human-readable request.
    pub fn label(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Simplified => "Simplified Chinese",
            Self::Traditional => "Traditional Chinese",
            Self::Bilingual => "Chinese + English",
            Self::PreferSimplified => "Simplified or bilingual",
            Self::Spanish => "Spanish",
            Self::French => "French",
            Self::German => "German",
            Self::Japanese => "Japanese",
            Self::Korean => "Korean",
            Self::Portuguese => "Portuguese",
            Self::Italian => "Italian",
        }
    }

    pub(crate) fn languages(self) -> &'static [&'static str] {
        match self {
            Self::English => &["en"],
            Self::Simplified => &["zh-cn"],
            Self::Traditional => &["zh-tw"],
            Self::Bilingual => &["zh-cn", "zh-tw"],
            Self::PreferSimplified => &["zh-cn"],
            Self::Spanish => &["es"],
            Self::French => &["fr"],
            Self::German => &["de"],
            Self::Japanese => &["ja"],
            Self::Korean => &["ko"],
            Self::Portuguese => &["pt"],
            Self::Italian => &["it"],
        }
    }

    /// Whether this asks for a form of Chinese, which the text of a file can show.
    pub fn chinese(self) -> bool {
        matches!(
            self,
            Self::Simplified | Self::Traditional | Self::Bilingual | Self::PreferSimplified
        )
    }

    /// Whether the language is written in the Latin alphabet, so that a short text could be in
    /// another one of these.
    pub fn latin(self) -> bool {
        !self.chinese() && !matches!(self, Self::Japanese | Self::Korean)
    }

    /// The language a single file stands for when it answers this request.
    pub(super) fn preferred(self) -> Self {
        if self == Self::PreferSimplified {
            Self::Simplified
        } else {
            self
        }
    }

    /// How closely a tag matches this request, best first. `None` rules the file out.
    pub(crate) fn rank(self, hint: &Hint) -> Option<u8> {
        match hint {
            Hint::Tagged(tag) if *tag == self.preferred() => Some(0),
            Hint::Tagged(Self::Bilingual) if self == Self::PreferSimplified => Some(1),
            Hint::Unknown => Some(2),
            Hint::Chinese => self.chinese().then_some(2),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hint {
    Tagged(Target),
    Chinese,
    Unknown,
    Other,
    Forced,
}

impl Hint {
    pub(super) fn chinese(&self) -> bool {
        matches!(self, Self::Chinese) || matches!(self, Self::Tagged(t) if t.chinese())
    }

    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Tagged(target) => target.label(),
            Self::Chinese => "Chinese, unclear which kind",
            Self::Other => "Other language",
            Self::Unknown => "Language unknown",
            Self::Forced => "Forced track excluded",
        }
    }
}

/// What a file's name and its text say about the language. Characters tell the forms of
/// Chinese apart, so a request for Chinese goes by the text. Any other goes by the name, or
/// by the text if the name has no language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Reading {
    pub name: Hint,
    /// The form of Chinese, or `Hint::Other` if it is not Chinese. For a name without a
    /// language it can also be another language, or unknown.
    pub text: Hint,
    /// The check read this file but could not settle its timing.
    pub untimed: bool,
}

impl Reading {
    pub fn new<'a>(name: Hint, cues: impl Iterator<Item = Timed<'a>> + Clone) -> Self {
        // A file named in another language only answers for Chinese if it has both.
        let text = match chinese(cues.clone()) {
            _ if name == Hint::Forced => Hint::Other,
            text @ Hint::Tagged(Target::Bilingual) => text,
            Hint::Other if name == Hint::Unknown => language(cues),
            text if name.chinese() || name == Hint::Unknown => text,
            _ => Hint::Other,
        };
        Self {
            name,
            text,
            untimed: false,
        }
    }

    /// The part that decides about this request.
    pub fn hint(&self, target: Target) -> Hint {
        match self.text {
            text if self.name == Hint::Unknown && text != Hint::Unknown && !text.chinese() => text,
            _ if !target.chinese() => self.name,
            Hint::Unknown => Hint::Other,
            // Only its form is unclear. It has no translation.
            Hint::Chinese if target == Target::Bilingual => Hint::Other,
            text => text,
        }
    }

    pub fn rank(&self, target: Target) -> Option<u8> {
        target.rank(&self.hint(target))
    }

    pub fn label(&self) -> &'static str {
        if self.text.chinese() || self.name.chinese() || self.name == Hint::Unknown {
            self.text.label()
        } else {
            self.name.label()
        }
    }
}

pub(crate) fn language_tag(part: &str) -> Hint {
    use Target::*;
    Hint::Tagged(match part {
        "forced" | "signs" => return Hint::Forced,
        "zh" | "zho" | "chi" | "chinese" | "中文" => return Hint::Chinese,
        "hans" | "simplified" | "chs" | "简体" | "简体中文" | "简中" | "簡體" | "簡體中文"
        | "sc" => Simplified,
        "hant" | "traditional" | "cht" | "繁體" | "繁體中文" | "繁体" | "繁体中文" | "繁中"
        | "tc" => Traditional,
        "zheng" | "chseng" | "chteng" | "中英" | "简英" | "簡英" | "繁英" | "双语" | "雙語"
        | "中英双语" | "中英雙語" | "简英双语" | "簡英雙語" | "繁英双语" | "繁英雙語"
        | "双语字幕" | "中英字幕" => Bilingual,
        "en" | "eng" | "english" | "英文" | "英语" | "英語" => English,
        "es" | "spa" | "spanish" => Spanish,
        "fr" | "fre" | "fra" | "french" => French,
        "de" | "deu" | "ger" | "german" => German,
        "ja" | "jpn" | "japanese" => Japanese,
        "ko" | "kor" | "korean" => Korean,
        "pt" | "por" | "portuguese" => Portuguese,
        "it" | "ita" | "italian" => Italian,
        "nor" | "nno" | "nob" | "nb" | "nn" | "norwegian" | "dut" | "nld" | "nl" | "dutch"
        | "swe" | "sv" | "dan" | "da" | "fin" | "fi" | "rus" | "ru" | "pol" | "pl" | "ara"
        | "ar" | "hin" | "heb" | "he" | "tur" | "tr" | "tha" | "th" | "vie" | "vi" | "ukr"
        | "uk" | "hun" | "hu" | "cze" | "ces" | "cs" => return Hint::Other,
        _ => return Hint::Unknown,
    })
}

/// Region and role tags that can follow a subtitle language, and tags for Japanese and Chinese
/// in one file, which answers for both.
pub(crate) fn subtitle_qualifier(part: &str) -> bool {
    matches!(
        part,
        "default"
            | "sdh"
            | "cc"
            | "hi"
            | "full"
            | "hearing"
            | "impaired"
            | "dub"
            | "foreign"
            | "und"
            | "latam"
            | "ca"
            | "au"
            | "mx"
            | "us"
            | "gb"
            | "br"
            | "cn"
            | "hk"
            | "sg"
            | "tw"
            | "jpsc"
            | "jptc"
            | "简日"
            | "繁日"
            | "简日双语"
            | "繁日双语"
    )
}

// Read trailing tags or a language with qualifiers alone, as in fr-CA.srt.
// A title like "It" in It.en.srt can also be a language code.
pub(crate) fn download_language(path: &Path, language: &str) -> Option<Hint> {
    use Target::*;
    let declared = language_hint(&language.to_lowercase());
    let name = path.file_stem()?.to_string_lossy().to_lowercase();
    let Some((_, suffix)) = name.split_once(['.', ' ', '_', '-', '[', '(']) else {
        return Some(declared);
    };
    let mut parts = tag_parts(&name);
    let language_only = parts.next().is_some_and(|part| {
        matches!(
            language_tag(part),
            Hint::Tagged(_) | Hint::Chinese | Hint::Other
        )
    }) && parts.all(subtitle_qualifier);
    let tags: Vec<_> = tag_parts(if language_only { &name } else { suffix }).collect();
    let start = tags
        .iter()
        .rposition(|part| language_tag(part) == Hint::Unknown && !subtitle_qualifier(part))
        .map_or(0, |i| i + 1);
    let suffix = &tags[start..];
    if !suffix
        .iter()
        .any(|part| language_tag(part) != Hint::Unknown)
    {
        return Some(declared);
    }
    let tagged = language_hint(&suffix.join("."));
    if suffix.iter().any(|part| match language_tag(part) {
        Hint::Other | Hint::Forced => true,
        Hint::Chinese => !matches!(
            tagged,
            Hint::Chinese | Hint::Tagged(Simplified | Traditional | Bilingual)
        ),
        Hint::Tagged(t) if tagged == Hint::Tagged(Bilingual) => {
            !matches!(t, English | Simplified | Traditional | Bilingual)
        }
        _ => false,
    }) {
        return None;
    }
    match (&tagged, &declared) {
        (Hint::Other | Hint::Forced | Hint::Unknown, _) => None,
        (Hint::Tagged(Bilingual), Hint::Tagged(English)) => Some(tagged),
        // The text tells which form it is.
        _ if tagged.chinese() && declared.chinese() => Some(tagged),
        _ if tagged == declared => Some(declared),
        _ => None,
    }
}

/// Reject conflicting local names. If a name has no language, the text or the reader decides.
pub(crate) fn local_name(video: &Path, source: &Path) -> bool {
    let srt = |ext: &OsStr| ext.eq_ignore_ascii_case("srt");
    let suffix = suffix(video, source);
    let parts: Vec<_> = tag_parts(&suffix).collect();
    // Words before the episode number are the title.
    let start = parts.iter().rposition(|part| episode_tag(part));
    let unclear = language_hint(&suffix) == Hint::Unknown;
    source.extension().is_some_and(srt)
        && !parts[start.map_or(0, |i| i + 1)..].iter().any(|part| {
            let year = matches!(part.parse::<u16>(), Ok(1888..=2099));
            match language_tag(part) {
                // tr-DE describes a region. It does not establish a German track.
                Hint::Other => true,
                Hint::Tagged(_) | Hint::Chinese => unclear,
                _ => year,
            }
        })
}

/// What a file adds to the name of its video, or its whole name if it starts differently.
fn suffix(video: &Path, path: &Path) -> String {
    let stem = |p: &Path| {
        let stem = p.file_stem().unwrap_or_default();
        stem.to_string_lossy().to_lowercase()
    };
    let name = stem(path);
    match name.strip_prefix(&stem(video)) {
        Some(rest) => rest.to_owned(),
        None => name,
    }
}

pub(crate) fn same_name(video: &Path, path: &Path) -> bool {
    suffix(video, path).is_empty()
}

pub(crate) fn hint(video: &Path, path: &Path) -> Hint {
    language_hint(&suffix(video, path))
}

fn episode_tag(part: &str) -> bool {
    let numbers = part.strip_prefix('s').and_then(|tag| tag.split_once('e'));
    numbers.is_some_and(|(s, e)| s.parse::<u16>().is_ok() && e.parse::<u16>().is_ok())
}

// A region modifies the preceding language. For instance, en-IN is English
// and it-CH is Italian, while a standalone II or 2 may indicate a sequel.
pub(crate) fn tag_parts(suffix: &str) -> impl Iterator<Item = &str> {
    suffix
        .split(|c: char| !c.is_alphanumeric() && !matches!(c, '-' | '_'))
        .flat_map(|word| {
            let mut language = None;
            word.split(['-', '_']).filter(move |part| {
                if part.is_empty() {
                    language = None;
                    return false;
                }
                if let Some(previous) = language.take()
                    && is_region(previous, part)
                {
                    return false;
                }
                let tag = language_tag(part);
                if matches!(tag, Hint::Tagged(_) | Hint::Chinese | Hint::Other) {
                    language = Some(tag);
                }
                true
            })
        })
}

fn is_region(previous: Hint, part: &str) -> bool {
    // A second supported language can also be a country code. Keep both hints.
    if matches!(language_tag(part), Hint::Tagged(_) | Hint::Chinese)
        || (previous == Hint::Chinese && matches!(part, "cn" | "hk" | "sg" | "tw"))
    {
        return false;
    }
    (part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()))
        || (part.len() == 3 && part.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn language_hint(suffix: &str) -> Hint {
    use Target::*;
    let mut tags = Vec::new();
    let mut chinese = false;
    let mut forced = false;
    let mut other = false;
    for part in tag_parts(suffix) {
        // A matching episode may have a different release suffix. Ignore words in its title.
        if episode_tag(part) {
            forced = false;
            other = false;
            tags.clear();
            chinese = false;
            continue;
        }
        let tag = match part {
            "cn" | "sg" if chinese => Simplified,
            "tw" | "hk" if chinese => Traditional,
            _ => match language_tag(part) {
                Hint::Tagged(tag) => tag,
                Hint::Forced => {
                    forced = true;
                    continue;
                }
                Hint::Chinese => {
                    chinese = true;
                    continue;
                }
                Hint::Other => {
                    other = true;
                    continue;
                }
                Hint::Unknown => continue,
            },
        };
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    if forced {
        return Hint::Forced;
    }
    let half = |tag: &Target| matches!(tag, English | Simplified | Traditional | Bilingual);
    if tags.contains(&Bilingual) && tags.iter().all(half)
        || tags.contains(&English)
            && (chinese || tags.contains(&Simplified) || tags.contains(&Traditional))
    {
        return Hint::Tagged(Bilingual);
    }
    match tags.as_slice() {
        [] if chinese => Hint::Chinese,
        [] if other => Hint::Other,
        [tag] => Hint::Tagged(*tag),
        _ => Hint::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::{Hint, Target::*, hint};
    use std::path::Path;

    #[test]
    fn downloaded_names_must_agree_with_the_requested_language() {
        let tag = |name: &str, code| super::download_language(Path::new(name), code);
        for name in [
            "fr.CA.srt",
            "fr-CA.srt",
            "pt-BR.SDH.srt",
            "fr_CA.hi.srt",
            "fr.SDH.srt",
            "It.SDH.srt",
            "Film.fr.HI.srt",
            "Show.S02E04.pt.BR.srt",
            "Show.S02E04.fr.CA.srt",
            "Show.S02E04.pt.BR.dub.srt",
            "Show.S02E04.fr.CA.foreign.HI.srt",
            "Show.S02E04.es.latam.und.srt",
            "Film.ru.en.srt",
            "Film.zh.en.fr.srt",
            "Film.en.ru.srt",
            "Film.fr.cc.srt",
            "Film_fr_SDH.srt",
            "Film [fr] (hearing impaired).srt",
            "Show.S01E01.fr.srt",
            "Film.en.ja.srt",
            "Film.forced.en.srt",
            "Show.ru.srt",
        ] {
            assert_eq!(tag(name, "en"), None);
        }
        assert_eq!(tag("Film.zh.fr.srt", "fr"), None);
        assert_eq!(tag("Film.fr.CA.SDH.srt", "fr"), Some(Hint::Tagged(French)));
        assert_eq!(
            tag("Film.pt.BR.dub.srt", "pt"),
            Some(Hint::Tagged(Portuguese))
        );
        assert_eq!(tag("Film.en.HI.srt", "en"), Some(Hint::Tagged(English)));
        assert_eq!(tag("It.en.srt", "en"), Some(Hint::Tagged(English)));
        assert_eq!(tag("It.srt", "en"), Some(Hint::Tagged(English)));
        assert_eq!(tag("zh-TW.srt", "zh-tw"), Some(Hint::Tagged(Traditional)));
        assert_eq!(tag("fr-CA.srt", "fr"), Some(Hint::Tagged(French)));
        assert_eq!(
            tag("Film.zh-cn.srt", "zh-tw"),
            Some(Hint::Tagged(Simplified))
        );
        assert_eq!(tag("Film.zh-cn.srt", "fr"), None);
        assert_eq!(
            tag("Film.zh.en.srt", "zh-cn"),
            Some(Hint::Tagged(Bilingual))
        );
    }

    #[test]
    fn tags_describe_the_track_and_not_the_series() {
        let video = Path::new("It.S01E01.1080p.mp4");
        for (filename, expected) in [
            ("It.S01E01.en.srt", Hint::Tagged(English)),
            ("It.S01E01.ja-JP.srt", Hint::Tagged(Japanese)),
            ("It.S01E01.ko-KR.srt", Hint::Tagged(Korean)),
            ("It.S01E01.es-419.srt", Hint::Tagged(Spanish)),
            ("It.S01E01.en-IN.srt", Hint::Tagged(English)),
            ("It.S01E01.en-ja.srt", Hint::Unknown),
            ("It.S01E01.ko_en.srt", Hint::Unknown),
            ("It.S01E01.es-ES.srt", Hint::Tagged(Spanish)),
            ("It.S01E01.pt-PT.srt", Hint::Tagged(Portuguese)),
            ("It.S01E01.nb-NO.srt", Hint::Other),
            (
                "It.S01E01.Chinese (Simplified).srt",
                Hint::Tagged(Simplified),
            ),
            ("It.S01E01.zh-CN.srt", Hint::Tagged(Simplified)),
            ("It.S01E01.zh-Hant.srt", Hint::Tagged(Traditional)),
            ("It.S01E01.zh.en.srt", Hint::Tagged(Bilingual)),
            ("It.S01E01.chs-en.srt", Hint::Tagged(Bilingual)),
            ("It.S01E01.en_zh.srt", Hint::Tagged(Bilingual)),
            ("It.S01E01.双语.srt", Hint::Tagged(Bilingual)),
            ("It.S01E01.简英.srt", Hint::Tagged(Bilingual)),
            ("It.S01E01.JPSC.srt", Hint::Unknown),
            ("It.S01E01.简体&英文.srt", Hint::Tagged(Bilingual)),
            ("It.S01E01.chs.双语.srt", Hint::Tagged(Bilingual)),
            ("It.S01E01.ja.双语.srt", Hint::Unknown),
            ("It.S01E01.中文.srt", Hint::Chinese),
            ("It.S01E01.1080p.eng.track-3.srt", Hint::Tagged(English)),
            ("It.S01E01.en.forced.srt", Hint::Forced),
            ("It.S01E01.srt", Hint::Unknown),
            ("It.S01E01.HI.srt", Hint::Unknown),
            ("It.S01E01.dut.srt", Hint::Other),
            ("It.S01E01.1080p.nor.track-5.srt", Hint::Other),
        ] {
            assert_eq!(hint(video, Path::new(filename)), expected);
        }
    }

    #[test]
    fn only_a_conflict_after_the_episode_number_prevents_a_save() {
        let video = Path::new("Show.2019.S01E01.1080p.mkv");
        for (tail, expected) in [
            ("srt", true),
            ("YYeTs.srt", true),
            ("en.SRT", true),
            ("1080p.YYeTs.srt", true),
            ("en.ass", false),
            ("en-ja.srt", false),
            ("ru.en.srt", false),
            ("2020.en.srt", false),
        ] {
            let path = format!("Show.2019.S01E01.{tail}");
            assert_eq!(
                super::local_name(video, Path::new(&path)),
                expected,
                "{tail}"
            );
        }
    }

    #[test]
    fn independent_targets_can_have_different_results_for_one_edition() {
        let both = Hint::Tagged(Bilingual);
        for tag in [both, Hint::Forced, Hint::Other] {
            assert_eq!(English.rank(&tag), None);
        }
        assert_eq!(Bilingual.rank(&both), Some(0));
        assert_eq!(PreferSimplified.rank(&both), Some(1));
        assert_eq!(PreferSimplified.rank(&Hint::Tagged(Simplified)), Some(0));
        assert_eq!(Traditional.rank(&Hint::Chinese), Some(2));
    }
}
