use std::path::Path;

use serde::{Deserialize, Serialize};

use super::model::{Outcome, Verdict};

/// Independent local subtitle requests. Tags are hints, never proof of language or script.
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

    pub(super) fn outcome(self, hints: &[(Hint, String)]) -> Outcome {
        let preferred = if self == Self::PreferSimplified {
            Self::Simplified
        } else {
            self
        };
        let matches = |tag| hints.iter().find(|(hint, _)| *hint == Hint::Tagged(tag));
        let candidate = matches(preferred)
            .or_else(|| {
                (self == Self::PreferSimplified)
                    .then(|| matches(Self::Bilingual))
                    .flatten()
            })
            .or_else(|| {
                hints.iter().find(|(hint, _)| match hint {
                    Hint::Unknown => true,
                    Hint::Chinese => matches!(
                        self,
                        Self::Simplified
                            | Self::PreferSimplified
                            | Self::Traditional
                            | Self::Bilingual
                    ),
                    _ => false,
                })
            });
        Outcome {
            target: self,
            verdict: if candidate.is_some() {
                Verdict::Review
            } else {
                Verdict::Missing
            },
            detail: candidate.map_or_else(
                || "No matching local subtitle".into(),
                |(_, name)| format!("Verify language and timing · {name}"),
            ),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Hint {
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

pub(super) fn hint(video: &Path, path: &Path) -> Hint {
    use Target::*;
    let stem = |p: &Path| {
        p.file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
    };
    let name = stem(path);
    let video = stem(video);
    let suffix = name.strip_prefix(&video).unwrap_or(&name);
    let mut tags = Vec::new();
    let mut chinese = false;
    let mut forced = false;
    let mut other = false;
    for part in suffix.split(|c: char| !c.is_alphanumeric()) {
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
            "forced" | "signs" => {
                forced = true;
                continue;
            }
            "zh" | "zho" | "chi" | "chinese" => {
                chinese = true;
                continue;
            }
            "cn" | "sg" if chinese => Simplified,
            "tw" | "hk" if chinese => Traditional,
            "hans" | "chs" | "简体" | "简中" | "sc" => Simplified,
            "hant" | "cht" | "繁體" | "繁中" | "tc" => Traditional,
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
            | "uk" | "hun" | "hu" | "cze" | "ces" | "cs" => {
                other = true;
                continue;
            }
            _ => continue,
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
            ("It.S01E01.zh-CN.srt", Hint::Tagged(Simplified)),
            ("It.S01E01.zh-Hant.srt", Hint::Tagged(Traditional)),
            ("It.S01E01.zh.en.srt", Hint::Tagged(Bilingual)),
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
        assert_eq!(Bilingual.outcome(&hints).verdict, Verdict::Review);
        assert!(PreferSimplified.outcome(&hints).detail.contains("both"));
        hints.push((Hint::Tagged(Simplified), "preferred".into()));
        assert!(
            PreferSimplified
                .outcome(&hints)
                .detail
                .contains("preferred")
        );
        hints.push((Hint::Unknown, "uncertain".into()));
        assert_eq!(Traditional.outcome(&hints).verdict, Verdict::Review);
    }
}
