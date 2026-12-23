use std::path::Path;

use serde::{Deserialize, Serialize};

use super::model::{Doubt, Outcome, Verdict};

/// Independent subtitle requests. Tags are hints, never proof of language or script.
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

    pub(super) fn languages(self) -> &'static [&'static str] {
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

    /// How closely a tag matches this request, best first. `None` rules the file out.
    pub(super) fn rank(self, hint: &Hint) -> Option<u8> {
        let preferred = if self == Self::PreferSimplified {
            Self::Simplified
        } else {
            self
        };
        match hint {
            Hint::Tagged(tag) if *tag == preferred => Some(0),
            Hint::Tagged(Self::Bilingual) if self == Self::PreferSimplified => Some(1),
            Hint::Unknown => Some(2),
            Hint::Chinese => matches!(
                self,
                Self::Simplified | Self::PreferSimplified | Self::Traditional | Self::Bilingual
            )
            .then_some(2),
            _ => None,
        }
    }

    pub(super) fn outcome(self, hints: &[(Hint, String)]) -> Outcome {
        let candidate = hints
            .iter()
            .filter_map(|hint| Some((self.rank(&hint.0)?, hint)))
            .min_by_key(|(rank, _)| *rank)
            .map(|(_, hint)| hint);
        Outcome {
            target: self,
            verdict: if candidate.is_some() {
                Verdict::Review(Doubt::Timing)
            } else {
                Verdict::Missing
            },
            detail: candidate.map_or_else(
                || "No matching subtitle".into(),
                |(_, name)| format!("Verify language and timing · {name}"),
            ),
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
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Tagged(target) => target.label(),
            Self::Chinese => "Chinese, script unknown",
            Self::Other => "Other language",
            Self::Unknown => "Language unknown",
            Self::Forced => "Forced track excluded",
        }
    }
}

pub(crate) fn language_tag(part: &str) -> Hint {
    use Target::*;
    Hint::Tagged(match part {
        "forced" | "signs" => return Hint::Forced,
        "zh" | "zho" | "chi" | "chinese" => return Hint::Chinese,
        "hans" | "simplified" | "chs" | "简体" | "简体中文" | "简中" | "sc" => Simplified,
        "hant" | "traditional" | "cht" | "繁體" | "繁體中文" | "繁体" | "繁体中文" | "繁中"
        | "tc" => Traditional,
        "zheng" | "chseng" | "chteng" | "中英" => Bilingual,
        "en" | "eng" | "english" => English,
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

pub(crate) fn bilingual_filename(path: &Path) -> bool {
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let suffix = stem
        .rsplit(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .take_while(|part| {
            language_tag(part) != Hint::Unknown
                || matches!(*part, "cn" | "tw" | "hk" | "sg" | "sdh")
        })
        .collect::<Vec<_>>();
    language_hint(&suffix.join(".")) == Hint::Tagged(Target::Bilingual)
}

pub(super) fn hint(video: &Path, path: &Path) -> Hint {
    let stem = |p: &Path| {
        p.file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
    };
    let name = stem(path);
    let video = stem(video);
    language_hint(name.strip_prefix(&video).unwrap_or(&name))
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

pub(super) fn language_hint(suffix: &str) -> Hint {
    use Target::*;
    let mut tags = Vec::new();
    let mut chinese = false;
    let mut forced = false;
    let mut other = false;
    for part in tag_parts(suffix) {
        // A matching episode may have a different release suffix. Ignore words in its title.
        if part
            .strip_prefix('s')
            .and_then(|tag| tag.split_once('e'))
            .is_some_and(|(s, e)| s.parse::<u16>().is_ok() && e.parse::<u16>().is_ok())
        {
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
    if tags.contains(&English)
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
    use super::{Hint, Target::*, Verdict, hint};
    use std::path::Path;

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
    fn independent_targets_can_have_different_results_for_one_edition() {
        let mut hints = vec![
            (Hint::Tagged(Bilingual), "both".into()),
            (Hint::Forced, "forced".into()),
            (Hint::Other, "dutch".into()),
        ];
        assert_eq!(English.outcome(&hints).verdict, Verdict::Missing);
        assert_ne!(Bilingual.outcome(&hints).verdict, Verdict::Missing);
        assert!(PreferSimplified.outcome(&hints).detail.contains("both"));
        hints.push((Hint::Tagged(Simplified), "preferred".into()));
        assert!(
            PreferSimplified
                .outcome(&hints)
                .detail
                .contains("preferred")
        );
        hints.push((Hint::Unknown, "uncertain".into()));
        assert_ne!(Traditional.outcome(&hints).verdict, Verdict::Missing);
    }
}
