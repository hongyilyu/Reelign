//! What the bytes and characters of a subtitle say, whatever the file is called.

use std::{borrow::Cow, collections::HashSet, sync::LazyLock};

use encoding_rs::{BIG5, Encoding, GB18030, UTF_16BE, UTF_16LE};

use crate::catalog::targets::{Hint, Target};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Utf8,
    Utf16,
    /// GBK or Big5.
    OldChinese,
}

/// Unicode, or an older Chinese encoding if the result reads like Chinese. Nearly any bytes
/// are valid GBK, so validity alone would turn other languages into random characters.
pub(crate) fn decode(bytes: &[u8]) -> Option<(Cow<'_, str>, Format)> {
    let strict = |encoding: &'static Encoding| {
        encoding.decode_without_bom_handling_and_without_replacement(bytes)
    };
    match bytes {
        [0xff, 0xfe, ..] => return Some((strict(UTF_16LE)?, Format::Utf16)),
        [0xfe, 0xff, ..] => return Some((strict(UTF_16BE)?, Format::Utf16)),
        _ => {}
    }
    if let Ok(text) = str::from_utf8(bytes) {
        return Some((text.into(), Format::Utf8));
    }
    let mut readings = [GB18030, BIG5].into_iter().filter_map(strict);
    let text = readings.find(|text| reads_as_chinese(text))?;
    Some((text, Format::OldChinese))
}

/// Fewer Chinese characters than this prove nothing.
const ENOUGH: usize = 10;

/// About half of all characters in dialogue are among these. In text decoded with the wrong
/// encoding hardly any are, although one of them can repeat in every line.
fn reads_as_chinese(text: &str) -> bool {
    const EVERYDAY: &str = "的我你是不了一他在有好人要們们那這这么麼什就到去想上看能道可個个來来她很吧\
        知得事子以會会生都下嗎吗也沒没大說说裡里真天和怎出做啊起為为小但把只多家如些回意過过走對对還还快自所心";
    let (mut everyday, mut different, mut all) = (0, HashSet::new(), 0);
    for c in text
        .lines()
        .flat_map(dialogue)
        .flat_map(str::chars)
        .filter(|&c| han(c))
    {
        all += 1;
        if EVERYDAY.contains(c) {
            everyday += 1;
            different.insert(c);
        }
    }
    different.len() >= ENOUGH && everyday * 5 >= all
}

/// The words of a cue, without its tags, overrides and comments. A styled script can also
/// draw shapes with letters, as in `{\p1}m 0 0 l 9 9{\p0}`.
fn dialogue(cue: &str) -> impl Iterator<Item = &str> {
    let mut parts = cue.split(['{', '<']);
    let mut drawing = false;
    parts
        .next()
        .into_iter()
        .chain(parts.filter_map(move |part| {
            let (tag, text) = part.split_once(['}', '>'])?;
            let level = |code: &str| code.chars().next()?.to_digit(10);
            if let Some(level) = tag.split(r"\p").skip(1).filter_map(level).last() {
                drawing = level > 0;
            }
            (!drawing).then_some(text)
        }))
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

/// The writing that most of a text uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Script {
    Han,
    Kana,
    Hangul,
    Other,
}

pub(crate) fn script<'a>(cues: impl Iterator<Item = &'a str>) -> Script {
    let count = Count::of(cues);
    // Names and signs in a second script are common. A tenth of the text is not.
    let much = |letters: usize| letters * 10 > count.letters;
    match () {
        () if much(count.hangul) => Script::Hangul,
        () if much(count.kana) => Script::Kana,
        () if much(count.han) => Script::Han,
        () => Script::Other,
    }
}

/// The form of Chinese in a text, `Hint::Chinese` if it is unclear whether that is Simplified
/// or Traditional, or `Hint::Other` if it is not Chinese. Releases often add songs in Japanese
/// or Korean, so only the Chinese lines count.
pub(crate) fn chinese<'a>(cues: impl Iterator<Item = &'a str>) -> Hint {
    let count = Count::of(cues);
    // Some Japanese lines have no kana either.
    if count.han_lines * 10 <= count.lines || count.kana + count.hangul > count.han * 2 {
        return Hint::Other;
    }
    // Nearly every line has a translation, or nearly none. Other languages share the letters.
    if count.latin_lines * 2 >= count.han_lines && count.english * 20 >= count.words {
        return Hint::Tagged(Target::Bilingual);
    }
    let (simplified, traditional) = (count.simplified, count.traditional);
    match () {
        () if count.han < ENOUGH || simplified + traditional < 2 => Hint::Chinese,
        () if simplified >= traditional * 4 => Hint::Tagged(Target::Simplified),
        () if traditional >= simplified * 4 => Hint::Tagged(Target::Traditional),
        () => Hint::Chinese,
    }
}

#[derive(Default)]
struct Count {
    letters: usize,
    kana: usize,
    hangul: usize,
    lines: usize,
    /// Characters and lines without kana or hangul nearby. Japanese also uses Han characters.
    han: usize,
    han_lines: usize,
    simplified: usize,
    traditional: usize,
    /// Lines that could be a translation, and the words in them.
    latin_lines: usize,
    words: usize,
    english: usize,
}

impl Count {
    fn of<'a>(cues: impl Iterator<Item = &'a str>) -> Self {
        let mut all = Self::default();
        for cue in cues {
            let text: String = dialogue(cue).collect();
            for line in text.split('\n').flat_map(|line| line.split(r"\N")) {
                all.add(line);
            }
        }
        all
    }

    fn add(&mut self, line: &str) {
        let (mut letters, mut latin, mut foreign, mut chinese) = (0, 0, 0, 0);
        let (mut simplified, mut traditional) = (0, 0);
        for c in line.chars().filter(|c| c.is_alphabetic()) {
            letters += 1;
            if c.is_ascii() {
                latin += 1;
            } else if kana(c) {
                self.kana += 1;
                foreign += 1;
            } else if hangul(c) {
                self.hangul += 1;
                foreign += 1;
            } else if han(c) {
                chinese += 1;
                match SETS[c as usize - FIRST_HAN] {
                    IN_GB2312 => simplified += 1,
                    IN_BIG5 => traditional += 1,
                    _ => {}
                }
            }
        }
        self.letters += letters;
        self.lines += usize::from(letters > 0);
        if foreign > 0 {
            return;
        }
        self.han += chinese;
        self.han_lines += usize::from(chinese > 0);
        self.simplified += simplified;
        self.traditional += traditional;
        if latin == 0 {
            return;
        }
        let (mut words, mut english) = (0, 0);
        for word in line.split(|c: char| !c.is_ascii_alphabetic()) {
            words += usize::from(!word.is_empty());
            english += usize::from(common_in_english(word));
        }
        // A Chinese line often has a name in it.
        if words > if chinese > 0 { 2 } else { 0 } {
            self.latin_lines += 1;
            self.words += words;
            self.english += english;
        }
    }
}

/// Words that English dialogue uses all the time and other languages rarely.
fn common_in_english(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "the"
            | "you"
            | "to"
            | "it"
            | "and"
            | "that"
            | "what"
            | "this"
            | "he"
            | "my"
            | "your"
            | "have"
            | "don"
            | "are"
            | "be"
            | "not"
            | "know"
            | "can"
            | "with"
            | "but"
            | "there"
            | "ll"
            | "get"
            | "just"
            | "go"
    )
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

    fn read(text: &str) -> Hint {
        chinese(std::iter::once(text))
    }

    #[test]
    fn older_chinese_encodings_decode_to_the_same_text() {
        // Read as GBK, a scene that repeats one name is full of one common character.
        let repeated = "陛下還沒有打電話來。\n「陛下。」\n是的，陛下。\n".repeat(9);
        for (text, encoding) in [
            (SIMPLIFIED, GB18030),
            (TRADITIONAL, GB18030),
            (TRADITIONAL, BIG5),
            (&format!("{TRADITIONAL}\n{repeated}"), BIG5),
        ] {
            let bytes = encode(encoding, text);
            let expected = Some((text.into(), Format::OldChinese));
            assert_eq!(decode(&bytes), expected, "{}", encoding.name());
        }
        assert_eq!(decode(&encode(BIG5, &repeated)), None);
    }

    #[test]
    fn unicode_text_is_never_reinterpreted() {
        for text in ["", "Café", "\u{feff}1\r\n", SIMPLIFIED, "きみの名前は？"] {
            let marked = format!("\u{feff}{text}");
            let wide = |bytes: fn(u16) -> [u8; 2]| -> Vec<u8> {
                marked.encode_utf16().flat_map(bytes).collect()
            };
            assert_eq!(decode(text.as_bytes()), Some((text.into(), Format::Utf8)));
            for bytes in [wide(u16::to_le_bytes), wide(u16::to_be_bytes)] {
                let expected = Some((marked.as_str().into(), Format::Utf16));
                assert_eq!(decode(&bytes), expected);
            }
        }
    }

    #[test]
    fn an_encoding_that_cannot_be_established_is_refused() {
        use encoding_rs::{EUC_JP, EUC_KR, SHIFT_JIS, WINDOWS_1251, WINDOWS_1252};
        // Read as GBK, fourteen of these syllables are different everyday characters.
        let korean = "그가 우리를 봤어요. 그는 혼자였고 몸이 아팠어요. 걸어서 소방서에 갔어요. \
            그건 법이 아니에요. 청소를 돕고 싶어요. 겉으로는 괜찮아 보여요. 죄송합니다. 흔한 일이에요. \
            내일 아침 여덟 시에 학교 앞에서 만나기로 했는데 아무도 나오지 않았습니다. \
            선생님은 그 이야기를 듣고 깊이 생각하셨습니다. 여기서 기다려 주세요.";
        let japanese = "君の名前は何ですか。明日の朝、駅の前で会いましょう。誰も本当のことを知らない。\
            先生は昨日から学校に来ていません。この手紙を彼女に渡してください。";
        for (name, bytes) in [
            (
                "French",
                encode(WINDOWS_1252, "Où étais-tu, chérie ? Je t’ai cherchée."),
            ),
            ("Spanish", encode(WINDOWS_1252, &"¿Él? ¿Ésta? ".repeat(9))),
            (
                "quotes",
                encode(WINDOWS_1252, "I don’t know what you’re talking about."),
            ),
            ("Russian", encode(WINDOWS_1251, "Где ты был вчера вечером?")),
            ("Korean", encode(EUC_KR, korean)),
            ("one Korean line", encode(EUC_KR, &"가 봤어?\n".repeat(20))),
            ("Shift_JIS", encode(SHIFT_JIS, japanese)),
            ("EUC-JP", encode(EUC_JP, japanese)),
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
            assert_eq!(decode(&bytes), None, "{name}");
        }
    }

    #[test]
    fn the_characters_tell_the_forms_of_chinese_apart() {
        let simplified = Hint::Tagged(Target::Simplified);
        let traditional = Hint::Tagged(Target::Traditional);
        for (text, expected) in [
            (SIMPLIFIED.to_owned(), simplified),
            (TRADITIONAL.to_owned(), traditional),
            // One variant character proves nothing.
            (format!("{SIMPLIFIED}囧"), simplified),
            ("把门关上。".into(), Hint::Chinese),
            ("好的，我知道了，你先走，我自己去。".into(), Hint::Chinese),
            (format!("{SIMPLIFIED}{TRADITIONAL}"), Hint::Chinese),
            (
                format!("{SIMPLIFIED}你說什麼？我們還沒準備。"),
                Hint::Chinese,
            ),
            ("東京都知事選挙に立候補する。".into(), Hint::Other),
            ("문을 닫아.".into(), Hint::Other),
            ("What did you say?".into(), Hint::Other),
            // An English text can quote a Chinese line.
            (
                format!(
                    "{}你说什么？我们还没准备好。",
                    "Close the door.\n".repeat(20)
                ),
                Hint::Other,
            ),
            ("♪ 1999".into(), Hint::Other),
        ] {
            assert_eq!(read(&text), expected, "{text}");
        }
    }

    #[test]
    fn a_bilingual_text_has_an_english_line_for_most_chinese_ones() {
        let simplified = Hint::Tagged(Target::Simplified);
        let bilingual = Hint::Tagged(Target::Bilingual);
        let chinese = [
            "你听明白了吗？",
            "不要再往前走了。",
            "快点让开！",
            "我马上回来。",
        ];
        let pairs = |lines: [&str; 4]| {
            let pairs = chinese.iter().zip(lines);
            pairs
                .map(|(a, b)| format!("{a}\n{b}\n"))
                .collect::<String>()
        };
        for (text, expected) in [
            (
                pairs([
                    "Do you understand?",
                    "Don't go any further.",
                    "Get back!",
                    "I'll be back.",
                ]),
                bilingual,
            ),
            (
                pairs(["Got it?", "Stop.", "Move!", "Be right back."]),
                bilingual,
            ),
            (pairs(["Got it?", "", "", ""]), simplified),
            (
                pairs([
                    "¿Lo entiendes?",
                    "No sigas adelante.",
                    "¡Quítate!",
                    "Ahora mismo vuelvo.",
                ]),
                simplified,
            ),
            (
                pairs([
                    "Ni ting mingbai le ma?",
                    "Buyao zai wang qian zou le.",
                    "Kuaidian rangkai!",
                    "Wo mashang huilai.",
                ]),
                simplified,
            ),
            (
                "快点！\nGet out of here before they find you!".into(),
                bilingual,
            ),
            ("快点 Get out of here now".into(), bilingual),
            ("Tom，走。".into(), Hint::Chinese),
            // Mixing in a word or two is not a translation either.
            (
                "你 get 到我的意思了吗？\n大家 go 吧，别等我了。\n我 just 想问问他们。".into(),
                simplified,
            ),
            (
                "我给你发 WhatsApp。\n他们都在用 FaceTime。\n你上网查 Google 吧。".into(),
                simplified,
            ),
        ] {
            assert_eq!(read(&text), expected, "{text}");
        }
    }

    #[test]
    fn formatting_is_not_dialogue() {
        let simplified = Hint::Tagged(Target::Simplified);
        let shape = r"{\pos(5,5)\p1}m 0 0 b 0 1 1 2 2 3 l 9 9 you get the{\p0}";
        for text in [
            SIMPLIFIED.replace('\n', "</font>\n<font face=\"you get the\">"),
            SIMPLIFIED.replace('\n', r"\N{you get the}\N{\an8\fnNoto Sans}"),
            SIMPLIFIED.replace('\n', &format!(r"\N{shape}\N")),
        ] {
            assert_eq!(read(&text), simplified, "{text}");
        }
        // The text after a shape counts, and the name of a font does not.
        assert_eq!(
            script([format!("{shape}大丈夫ですか").as_str()].into_iter()),
            Script::Kana
        );
        let font = format!(r"{{\fn{}}}", "方正綜藝簡體".repeat(10));
        let styled = format!("{font}{}", SIMPLIFIED.replace('\n', &format!("\n{font}")));
        let decoded = decode(&encode(GB18030, &styled)).map(|(text, _)| text == styled);
        assert_eq!(decoded, Some(true));
    }

    #[test]
    fn japanese_lines_do_not_hide_the_chinese_ones() {
        let lyrics = "何を言っているの？\nまだ準備ができていない。";
        let text = format!("{SIMPLIFIED}\n{lyrics}");
        assert_eq!(script(std::iter::once(text.as_str())), Script::Kana);
        assert_eq!(read(&text), Hint::Tagged(Target::Simplified));
        assert_eq!(
            read(&format!("{lyrics}\n{lyrics}\n大丈夫、了解")),
            Hint::Other
        );
    }
}
