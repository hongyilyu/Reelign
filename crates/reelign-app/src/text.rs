//! What the bytes and characters of a subtitle say, whatever the file is called.

use std::{borrow::Cow, sync::LazyLock};

use encoding_rs::{BIG5, Encoding, GB18030, UTF_16BE, UTF_16LE};

pub(crate) struct Decoded<'a> {
    /// Borrowed if the file was UTF-8 already.
    pub text: Cow<'a, str>,
    /// GBK or Big5.
    pub legacy: bool,
}

/// Unicode, or an older Chinese encoding if the result reads like Chinese. Nearly any bytes
/// are valid GBK, so validity alone would turn other languages into random characters.
pub(crate) fn decode(bytes: &[u8]) -> Option<Decoded<'_>> {
    let strict = |encoding: &'static Encoding, bytes| {
        encoding.decode_without_bom_handling_and_without_replacement(bytes)
    };
    let unicode = match bytes {
        [0xff, 0xfe, ..] => Some(strict(UTF_16LE, bytes)?),
        [0xfe, 0xff, ..] => Some(strict(UTF_16BE, bytes)?),
        _ => str::from_utf8(bytes).ok().map(Cow::Borrowed),
    };
    if let Some(text) = unicode {
        return Some(Decoded {
            text,
            legacy: false,
        });
    }
    let mut readings = [GB18030, BIG5]
        .into_iter()
        .filter_map(|encoding| strict(encoding, bytes));
    let text = readings.find(|text| reads_as_chinese(text))?;
    Some(Decoded { text, legacy: true })
}

/// About half of all characters in dialogue are among these. In text decoded with the
/// wrong encoding, hardly any are.
fn reads_as_chinese(text: &str) -> bool {
    const EVERYDAY: &str = "的我你是不了一他在有好人要們们那這这么麼什就到去想上看能道可個个來来她很吧\
        知得事子以會会生都下嗎吗也沒没大說说裡里真天和怎出做啊起為为小但把只多家如些回意過过走對对還还快自所心";
    let (mut everyday, mut all) = (0, 0);
    for c in text.lines().flat_map(dialogue).filter(|&c| han(c)) {
        all += 1;
        everyday += usize::from(EVERYDAY.contains(c));
    }
    everyday >= 10 && everyday * 5 >= all
}

/// The letters of a line, without the tags, overrides and comments around them.
fn dialogue(line: &str) -> impl Iterator<Item = char> {
    let mut inside = false;
    line.chars().filter(move |&c| {
        inside = matches!(c, '{' | '<') || inside && !matches!(c, '}' | '>');
        !inside && c.is_alphabetic()
    })
}

/// A styled script can draw shapes with commands made of letters, as in `{\p1}m 0 0 l 9 9`.
fn drawing(cue: &str) -> bool {
    let mut commands = cue.split(r"\p").skip(1);
    commands.any(|rest| rest.starts_with(|c| matches!(c, '1'..='9')))
}

fn han(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{9fff}')
}

fn kana(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}')
}

fn hangul(c: char) -> bool {
    matches!(c, '\u{ac00}'..='\u{d7af}')
}

/// What the characters alone say about a language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Script {
    Simplified,
    Traditional,
    /// Chinese with an English translation.
    Bilingual,
    /// Chinese, but too short or too mixed to say which of these.
    Chinese,
    Kana,
    Hangul,
    Other,
}

impl Script {
    pub fn of<'a>(cues: impl Iterator<Item = &'a str>) -> Self {
        let letters = Letters::count(cues);
        match () {
            () if letters.much(letters.hangul) => Self::Hangul,
            () if letters.much(letters.kana) => Self::Kana,
            () => letters.chinese().unwrap_or(Self::Other),
        }
    }

    /// Judge the Chinese lines alone. Chinese releases often add Japanese or Korean lyrics.
    pub fn of_chinese<'a>(cues: impl Iterator<Item = &'a str>) -> Option<Self> {
        Letters::count(cues).chinese()
    }
}

#[derive(Default)]
struct Letters {
    total: usize,
    kana: usize,
    hangul: usize,
    latin: usize,
    /// Only in lines without kana or hangul. Japanese also uses these characters.
    han: usize,
    simplified: usize,
    traditional: usize,
}

impl Letters {
    fn count<'a>(cues: impl Iterator<Item = &'a str>) -> Self {
        let mut all = Self::default();
        for cue in cues.filter(|cue| !drawing(cue)) {
            for line in cue.split('\n').flat_map(|line| line.split(r"\N")) {
                let chinese = !dialogue(line).any(|c| kana(c) || hangul(c));
                for c in dialogue(line) {
                    all.total += 1;
                    match c {
                        _ if kana(c) => all.kana += 1,
                        _ if hangul(c) => all.hangul += 1,
                        _ if c.is_ascii() => all.latin += 1,
                        _ if chinese && han(c) => {
                            all.han += 1;
                            match SETS[c as usize - FIRST_HAN] {
                                IN_GB2312 => all.simplified += 1,
                                IN_BIG5 => all.traditional += 1,
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        all
    }

    /// Names and signs in a second script are common. A tenth of the text is not.
    fn much(&self, letters: usize) -> bool {
        letters * 10 > self.total
    }

    fn chinese(&self) -> Option<Script> {
        // Some Japanese lines have no kana either.
        if !self.much(self.han) || self.kana + self.hangul > self.han * 2 {
            return None;
        }
        let (simplified, traditional) = (self.simplified, self.traditional);
        Some(match () {
            // An English line has two to four letters for each Chinese character it translates.
            () if self.latin * 2 > self.han * 3 => Script::Bilingual,
            () if self.latin > self.han || simplified + traditional < 2 => Script::Chinese,
            () if simplified >= traditional * 4 => Script::Simplified,
            () if traditional >= simplified * 4 => Script::Traditional,
            () => Script::Chinese,
        })
    }
}

const FIRST_HAN: usize = 0x3400;
const IN_GB2312: u8 = 1;
const IN_BIG5: u8 = 2;

/// Which of the two national character sets hold each Han character. GB2312 was made for
/// Simplified Chinese and Big5 for Traditional, so a character in only one of them tells
/// the scripts apart. That is about a quarter of any Chinese text.
static SETS: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let mut sets = vec![0; 0xa000 - FIRST_HAN];
    for (encoding, set, first, second) in [
        (GB18030, IN_GB2312, 0xb0..=0xf7, 0xa1..=0xfe),
        (BIG5, IN_BIG5, 0xa4..=0xf9, 0x40..=0xfe),
    ] {
        for bytes in first.flat_map(|a: u8| second.clone().map(move |b: u8| [a, b])) {
            let (text, _) = encoding.decode_without_bom_handling(&bytes);
            for c in text.chars().filter(|&c| han(c)) {
                sets[c as usize - FIRST_HAN] |= set;
            }
        }
    }
    sets
});

#[cfg(test)]
mod tests {
    use super::*;

    const SIMPLIFIED: &str = "你说什么？我们还没准备好。\n他们都在外面等着你，我不能让你一个人去。";
    const TRADITIONAL: &str =
        "你說什麼？我們還沒準備好。\n他們都在外面等著你，我不能讓你一個人去。";

    fn encode(encoding: &'static Encoding, text: &str) -> Vec<u8> {
        let (bytes, _, failed) = encoding.encode(text);
        assert!(!failed, "{text}");
        bytes.into_owned()
    }

    fn script(text: &str) -> Script {
        Script::of(std::iter::once(text))
    }

    #[test]
    fn older_chinese_encodings_decode_to_the_same_text() {
        for (text, encoding) in [
            (SIMPLIFIED, GB18030),
            (TRADITIONAL, GB18030),
            (TRADITIONAL, BIG5),
        ] {
            let bytes = encode(encoding, text);
            let decoded = decode(&bytes).map(|d| (d.text.into_owned(), d.legacy));
            assert_eq!(
                decoded,
                Some((text.to_owned(), true)),
                "{}",
                encoding.name()
            );
        }
    }

    #[test]
    fn unicode_text_is_never_reinterpreted() {
        for text in ["", "Café", "\u{feff}1\r\n", SIMPLIFIED, "きみの名前は？"] {
            let marked = format!("\u{feff}{text}");
            let wide = |bytes: fn(u16) -> [u8; 2]| -> Vec<u8> {
                marked.encode_utf16().flat_map(bytes).collect()
            };
            for (bytes, expected) in [
                (text.as_bytes().to_vec(), text),
                (wide(u16::to_le_bytes), &marked),
                (wide(u16::to_be_bytes), &marked),
            ] {
                let decoded = decode(&bytes).map(|d| (d.text.into_owned(), d.legacy));
                assert_eq!(decoded, Some((expected.to_owned(), false)));
            }
        }
    }

    #[test]
    fn an_encoding_that_cannot_be_established_is_refused() {
        let repeat = |text: &str| text.repeat(12);
        for (name, bytes) in [
            (
                "French",
                encode(encoding_rs::WINDOWS_1252, &repeat("Où étais-tu, chérie ? ")),
            ),
            ("Spanish", encode(encoding_rs::WINDOWS_1252, "¿Él? ¿Ésta?")),
            (
                "quotes",
                encode(encoding_rs::WINDOWS_1252, &repeat("I don’t know. ")),
            ),
            (
                "Russian",
                encode(encoding_rs::WINDOWS_1251, &repeat("Где ты был? ")),
            ),
            (
                "Korean",
                encode(encoding_rs::EUC_KR, &repeat("지금 어디에 있어요? ")),
            ),
            (
                "Shift_JIS",
                encode(encoding_rs::SHIFT_JIS, &repeat("君の名前は何ですか。")),
            ),
            (
                "EUC-JP",
                encode(encoding_rs::EUC_JP, &repeat("君の名前は何ですか。")),
            ),
            ("too short", encode(GB18030, "把门关上。")),
            (
                "cut short",
                encode(BIG5, TRADITIONAL)
                    .split_last()
                    .map_or(vec![], |b| b.1.to_vec()),
            ),
            (
                "damaged",
                [encode(GB18030, SIMPLIFIED), vec![0xff]].concat(),
            ),
            ("damaged UTF-8", [SIMPLIFIED.as_bytes(), &[0xff]].concat()),
            ("odd UTF-16", vec![0xff, 0xfe, 0x41]),
        ] {
            assert!(decode(&bytes).is_none(), "{name}");
        }
    }

    #[test]
    fn the_characters_tell_the_forms_of_chinese_apart() {
        let english = "What did you say? We are not ready yet.\nThey are all waiting for you.";
        for (text, expected) in [
            (SIMPLIFIED.to_owned(), Script::Simplified),
            (TRADITIONAL.to_owned(), Script::Traditional),
            (format!("{SIMPLIFIED}\n{english}"), Script::Bilingual),
            (format!("{TRADITIONAL}\n{english}"), Script::Bilingual),
            // Names stay in English, and one variant character proves nothing.
            (format!("{SIMPLIFIED}\nTom, Mary"), Script::Simplified),
            (format!("{SIMPLIFIED}囧"), Script::Simplified),
            ("你好。".into(), Script::Chinese),
            (format!("{SIMPLIFIED}{TRADITIONAL}"), Script::Chinese),
            (
                format!("{SIMPLIFIED}\nWhat did you say? They are all waiting for you."),
                Script::Chinese,
            ),
            ("東京都知事選挙に立候補する。".into(), Script::Kana),
            ("문을 닫아.".into(), Script::Hangul),
            (english.into(), Script::Other),
            ("♪ 1999".into(), Script::Other),
        ] {
            assert_eq!(script(&text), expected, "{text}");
        }
    }

    #[test]
    fn formatting_is_not_dialogue() {
        for text in [
            r##"<font face="Noto Sans CJK" color="#ffffff">把门关上。</font>"##,
            r"{\fad(80,80)\fnNoto Sans}把门关上。\N{A note for the translator}",
        ] {
            assert_eq!(script(text), Script::Simplified, "{text}");
        }
        let shape = r"{\pos(5,5)\p1}m 0 0 b 0 1 1 2 2 3 l 9 9 l 0 9 b 0 1 1 2 2 3{\p0}";
        let drawn = Script::of([shape, "把门关上。", shape].into_iter());
        assert_eq!(drawn, Script::Simplified);
        // The name of a font does not make a text less Chinese.
        let font = format!(r"{{\fn{}}}", "方正綜藝簡體".repeat(10));
        let styled = format!("{font}{}", SIMPLIFIED.replace('\n', &format!("\n{font}")));
        assert!(decode(&encode(GB18030, &styled)).is_some_and(|d| d.text == styled));
    }

    #[test]
    fn japanese_lines_do_not_hide_the_chinese_ones() {
        let lyrics = "何を言っているの？まだ準備ができていない。";
        let text = format!("{SIMPLIFIED}\n{lyrics}");
        assert_eq!(script(&text), Script::Kana);
        let chinese = |text: &str| Script::of_chinese(std::iter::once(text));
        assert_eq!(chinese(&text), Some(Script::Simplified));
        assert_eq!(chinese(&format!("{lyrics}\n{lyrics}\n大丈夫、了解")), None);
    }
}
