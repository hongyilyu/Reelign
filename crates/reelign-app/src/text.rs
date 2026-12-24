//! What the bytes and characters of a subtitle say, whatever the file is called.

use std::{borrow::Cow, ops::Range, sync::LazyLock};

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{BIG5, Encoding, GB18030, GBK, UTF_16BE, UTF_16LE};
use whichlang::{Lang, detect_language};

use crate::catalog::targets::{Hint, Target};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Utf8,
    Utf16,
    /// GBK or Big5.
    OldChinese,
}

/// Unicode, or an older Chinese encoding. Nearly any bytes are valid GBK, so a browser's
/// detector decides whether they are Chinese at all.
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
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    detector.feed(bytes, true);
    let text = match detector.guess(None, Utf8Detection::Deny) {
        found if found == GBK || found == BIG5 => strict(found)?,
        _ => return None,
    };
    // A Western file with a single symbol can pass for one Chinese character.
    let enough = text.chars().filter(|&c| han(c)).nth(ENOUGH - 1).is_some();
    enough.then_some((text, Format::OldChinese))
}

/// Fewer Chinese characters than this prove nothing.
const ENOUGH: usize = 10;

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

/// The time and the text of a cue.
pub(crate) type Timed<'a> = (&'a Range<u32>, &'a str);

/// The writing that most of a text uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Script {
    Han,
    Kana,
    Hangul,
    Other,
}

pub(crate) fn script<'a>(cues: impl Iterator<Item = Timed<'a>>) -> Script {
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

/// The language of a text that is not Chinese. `Hint::Other` if nobody can ask for it,
/// `Hint::Unknown` if there is too little text or it leaves a doubt.
pub(crate) fn language<'a>(cues: impl Iterator<Item = Timed<'a>> + Clone) -> Hint {
    match script(cues.clone()) {
        Script::Kana => return Hint::Tagged(Target::Japanese),
        Script::Hangul => return Hint::Tagged(Target::Korean),
        Script::Han => return Hint::Unknown,
        Script::Other => {}
    }
    let text: String = cues
        .flat_map(|(_, cue)| dialogue(cue).chain([" "]))
        .collect();
    let words: Vec<_> = text.split_whitespace().collect();
    // The detector always names one of the few languages it knows. For another one, such as
    // Romanian, that changes from one stretch of the text to the next.
    let (stretches, _) = words.as_chunks::<10>();
    let found: Vec<_> = (stretches.iter())
        .map(|words| detect_language(&words.join(" ")))
        .collect();
    let clear = |language: &&Lang| {
        let same = found.iter().filter(|other| other == language).count();
        found.len() >= 5 && same * 10 >= found.len() * 9
    };
    match found.iter().find(clear) {
        None => Hint::Unknown,
        Some(Lang::Eng) => Hint::Tagged(Target::English),
        Some(Lang::Spa) => Hint::Tagged(Target::Spanish),
        Some(Lang::Fra) => Hint::Tagged(Target::French),
        Some(Lang::Deu) => Hint::Tagged(Target::German),
        Some(Lang::Por) => Hint::Tagged(Target::Portuguese),
        Some(Lang::Ita) => Hint::Tagged(Target::Italian),
        Some(_) => Hint::Other,
    }
}

/// The form of Chinese in a text, `Hint::Chinese` if it is unclear whether that is Simplified
/// or Traditional, or `Hint::Other` if it is not Chinese. Releases often add songs in Japanese
/// or Korean, so only the Chinese lines count.
pub(crate) fn chinese<'a>(cues: impl Iterator<Item = Timed<'a>>) -> Hint {
    let count = Count::of(cues);
    // Films in other languages have Chinese signs, and some Japanese lines have no kana.
    if count.chinese * 5 <= count.moments * 2 || count.kana + count.hangul > count.han * 2 {
        return Hint::Other;
    }
    // Signs in a Japanese film look like Chinese, but no dialogue does without these characters.
    if count.han < ENOUGH || count.kana + count.hangul > count.everyday * 30 {
        return Hint::Chinese;
    }
    // Most of the text comes with a translation. Other languages share the letters.
    if count.translated * 2 >= count.moments && english(&count.other) {
        return Hint::Tagged(Target::Bilingual);
    }
    let (simplified, traditional) = (count.simplified, count.traditional);
    match () {
        () if simplified + traditional < 2 => Hint::Chinese,
        () if simplified >= traditional * 4 => Hint::Tagged(Target::Simplified),
        () if traditional >= simplified * 4 => Hint::Tagged(Target::Traditional),
        () => Hint::Chinese,
    }
}

fn english(text: &str) -> bool {
    // Pinyin can resemble English, but every word in it ends in a vowel, n, g or r.
    let pinyin = |word: &str| word.ends_with(|c: char| "aeioungr".contains(c.to_ascii_lowercase()));
    let words = text.split_whitespace();
    let other = words.clone().filter(|word| !pinyin(word)).count();
    other * 10 >= words.count() && detect_language(text) == Lang::Eng
}

#[derive(Default)]
struct Count {
    letters: usize,
    kana: usize,
    hangul: usize,
    /// Characters outside lines with kana or hangul. Japanese also uses Han characters.
    han: usize,
    simplified: usize,
    traditional: usize,
    /// Everyday characters of Chinese that Japanese does not use.
    everyday: usize,
    /// Times with text on screen, those with Chinese, and those with a translation of it.
    moments: usize,
    chinese: usize,
    translated: usize,
    /// What could be a translation.
    other: String,
}

impl Count {
    fn of<'a>(cues: impl Iterator<Item = Timed<'a>>) -> Self {
        let mut cues: Vec<_> = cues.collect();
        cues.sort_by_key(|(time, _)| time.start);
        let mut all = Self::default();
        // Scripts often keep the translation in an entry of its own at the same time.
        for moment in cues.chunk_by(|(a, _), (b, _)| b.start < a.start.midpoint(a.end)) {
            all.add(moment.iter().map(|(_, text)| dialogue(text).collect()));
        }
        all
    }

    fn add(&mut self, cues: impl Iterator<Item = String>) {
        let (mut chinese, mut latin, mut translated) = (false, false, false);
        for cue in cues {
            for line in cue.split('\n').flat_map(|line| line.split(r"\N")) {
                self.letters += line.chars().filter(|c| c.is_alphabetic()).count();
                let kana = line.chars().filter(|&c| kana(c)).count();
                let hangul = line.chars().filter(|&c| hangul(c)).count();
                self.kana += kana;
                self.hangul += hangul;
                if kana + hangul > 0 {
                    continue;
                }
                let mut characters = 0;
                for c in line.chars().filter(|&c| han(c)) {
                    characters += 1;
                    self.everyday += usize::from("你们們这這吗嗎吧呢么麼沒她很说說".contains(c));
                    match SETS[c as usize - FIRST_HAN] {
                        IN_GB2312 => self.simplified += 1,
                        IN_BIG5 => self.traditional += 1,
                        _ => {}
                    }
                }
                self.han += characters;
                chinese |= characters > 0;
                let letter = |c: char| c.is_alphabetic() && !han(c) || c == '\'';
                let words: Vec<_> = line
                    .split(|c| !letter(c))
                    .filter(|word| !word.is_empty())
                    .collect();
                latin |= !words.is_empty();
                // A Chinese line often has a name in it. A translation has more words.
                if !words.is_empty() && words.len() * 4 >= characters {
                    translated = true;
                    for word in words {
                        self.other += word;
                        self.other.push(' ');
                    }
                }
            }
        }
        self.moments += usize::from(chinese || latin);
        self.chinese += usize::from(chinese);
        self.translated += usize::from(chinese && translated);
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

    /// One cue a second, with an empty line between cues.
    fn timed(text: &str) -> Vec<(Range<u32>, &str)> {
        let cues = (0..).step_by(1000).zip(text.split("\n\n"));
        cues.map(|(start, cue)| (start..start + 900, cue)).collect()
    }

    fn read(text: &str) -> Hint {
        chinese(timed(text).iter().map(|(time, text)| (time, *text)))
    }

    fn writing(text: &str) -> Script {
        script(timed(text).iter().map(|(time, text)| (time, *text)))
    }

    #[test]
    fn enough_text_shows_its_language() {
        let spoken = |text: &str| language(timed(text).iter().map(|(time, text)| (time, *text)));
        for (text, expected) in [
            (
                "Where were you last night? I waited for hours. You could have called me. I was at the hospital with my brother. What happened to him? He fell off his bike. Is he all right? Yes, they are keeping him until Friday. We should go and see him. I don't think he wants visitors. Come on, let's get out of here. Do",
                Hint::Tagged(Target::English),
            ),
            (
                "¿Dónde estabas anoche? Te esperé durante horas. Podías haberme llamado. Estaba en el hospital con mi hermano. ¿Qué le ha pasado? Se cayó de la bicicleta. ¿Está bien? Sí, lo tendrán allí hasta el viernes. Deberíamos ir a verlo. No creo que quiera visitas. Venga, vámonos de aquí. ¿Tienes las llaves? Están en la mesa. Gracias por todo. Eso no importa ahora,",
                Hint::Tagged(Target::Spanish),
            ),
            (
                "Où étais-tu hier soir ? Je t'ai attendu pendant des heures. Tu aurais pu m'appeler. J'étais à l'hôpital avec mon frère. Qu'est-ce qui lui est arrivé ? Il est tombé de vélo. Il va bien ? Oui, ils le gardent jusqu'à vendredi. On devrait aller le voir. Je ne crois pas qu'il veuille des visites. Allez, partons d'ici. Tu as les clés",
                Hint::Tagged(Target::French),
            ),
            (
                "Wo warst du gestern Abend? Ich habe stundenlang gewartet. Du hättest mich anrufen können. Ich war mit meinem Bruder im Krankenhaus. Was ist ihm passiert? Er ist vom Fahrrad gefallen. Geht es ihm gut? Ja, sie behalten ihn bis Freitag dort. Wir sollten ihn besuchen. Ich glaube nicht, dass er Besuch will. Komm, lass uns hier verschwinden. Hast du die Schlüssel? Sie",
                Hint::Tagged(Target::German),
            ),
            (
                "Dov'eri ieri sera? Ti ho aspettato per ore. Potevi chiamarmi. Ero in ospedale con mio fratello. Che cosa gli è successo? È caduto dalla bicicletta. Sta bene? Sì, lo tengono lì fino a venerdì. Dovremmo andare a trovarlo. Non credo che voglia visite. Dai, andiamocene da qui. Hai le chiavi? Sono sul tavolo. Grazie di tutto. Adesso non importa, dobbiamo sbrigarci.",
                Hint::Tagged(Target::Italian),
            ),
            (
                "Onde você estava ontem à noite? Eu esperei por horas. Você podia ter me ligado. Eu estava no hospital com meu irmão. O que aconteceu com ele? Ele caiu da bicicleta. Ele está bem? Sim, vão ficar com ele até sexta-feira. Devíamos ir vê-lo. Não acho que ele queira visitas. Vamos, vamos sair daqui. Você tem as chaves? Estão na mesa. Obrigado",
                Hint::Tagged(Target::Portuguese),
            ),
            (
                "Var var du i går kväll? Jag väntade i timmar. Du kunde ha ringt mig. Jag var på sjukhuset med min bror. Vad har hänt honom? Han ramlade av cykeln. Mår han bra? Ja, de behåller honom till på fredag. Vi borde hälsa på honom. Jag tror inte att han vill ha besök. Kom nu, så går vi härifrån. Har du nycklarna?",
                Hint::Other,
            ),
            (
                "Unde ai fost aseară? Te-am așteptat ore întregi. Puteai să mă suni. Am fost la spital cu fratele meu. Ce s-a întâmplat cu el? A căzut de pe bicicletă. Este bine? Da, îl țin acolo până vineri. Ar trebui să mergem să-l vedem. Nu cred că vrea vizitatori. Haide, să plecăm de aici. Ai cheile? Sunt pe masă. Mulțumesc pentru tot. Nu",
                Hint::Unknown,
            ),
            (
                "On eres ahir a la nit? Et vaig esperar hores. Em podies haver trucat. Era a l'hospital amb el meu germà. Què li ha passat? Va caure de la bicicleta. Està bé? Sí, el tindran allà fins divendres. Hauríem d'anar a veure'l. No crec que vulgui visites. Va, marxem d'aquí. Tens les claus? Són a la taula. Gràcies per tot. Ara això",
                Hint::Unknown,
            ),
            (
                "Где ты был вчера вечером? Я ждала тебя несколько часов. Ты мог мне позвонить. Я был в больнице с братом. Что с ним случилось? Он упал с велосипеда. С ним всё в порядке? Да, его оставят там до пятницы. Надо его навестить. Не думаю, что он хочет гостей. Пойдём отсюда. У тебя есть ключи? Они на столе. Спасибо за всё.",
                Hint::Other,
            ),
            // Too little of it.
            ("Close the door. Where were you last night?", Hint::Unknown),
            ("문을 닫아.", Hint::Tagged(Target::Korean)),
            ("何を言っているの？", Hint::Tagged(Target::Japanese)),
            (SIMPLIFIED, Hint::Unknown),
        ] {
            assert_eq!(spoken(text), expected, "{text}");
        }
    }

    #[test]
    fn older_chinese_encodings_decode_to_the_same_text() {
        // Read as GBK, these are full of common characters too.
        let repeated = "陛下還沒有打電話來。\n「陛下。」\n是的，陛下。\n".repeat(9);
        let court = "陛下。\n我懷疑他會參加。\n子爵也不參加嗎？\n他一心向善。\n我懂了。\n\
            你打算怎麼辦？\n我頗有疑問。\n我們沒有子嗣。\n徹查此案。\n連夜審辦。\n你徹底辦妥了嗎？\n";
        for (text, encoding) in [
            (SIMPLIFIED, GB18030),
            (TRADITIONAL, GB18030),
            (TRADITIONAL, BIG5),
            (&repeated, BIG5),
            (court, BIG5),
        ] {
            let bytes = encode(encoding, text);
            let expected = Some((text.into(), Format::OldChinese));
            assert_eq!(decode(&bytes), expected, "{}", encoding.name());
        }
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
        // Read as GBK, many of these syllables are everyday characters.
        let korean = "누가 봤어?\n우리 둘이 봤어.\n혼자였어?\n응, 혼자였어.\n몸은 어때?\n걸을 수 있어.\n\
            청소는 끝났어?\n내가 할게.\n죄가 없잖아.\n법이 그래.\n왜 소리를 질러?\n이거 놔.\n";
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
            (
                "one symbol",
                encode(WINDOWS_1252, "It was -23 ºC last night."),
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
            ("好的，我知道了，你先走，我自己回来。".into(), Hint::Chinese),
            (format!("{SIMPLIFIED}{TRADITIONAL}"), Hint::Chinese),
            (
                format!("{SIMPLIFIED}你說什麼？我們還沒準備。"),
                Hint::Chinese,
            ),
            ("東京都知事選挙に立候補する。".into(), Hint::Other),
            ("문을 닫아.".into(), Hint::Other),
            ("What did you say?".into(), Hint::Other),
            // Chinese signs in an English film, and English signs in a Chinese one.
            (
                "Close the door.\n\nWait here.\n\n出口在左边。\n\n".repeat(6),
                Hint::Other,
            ),
            ("Studio Nine\n\n我们还没准备好。\n\n".repeat(6), simplified),
            ("♪ 1999".into(), Hint::Other),
        ] {
            assert_eq!(read(&text), expected, "{text}");
        }
    }

    #[test]
    fn a_bilingual_text_shows_most_lines_with_an_english_translation() {
        let simplified = Hint::Tagged(Target::Simplified);
        let bilingual = Hint::Tagged(Target::Bilingual);
        let chinese = ["你听明白了吗？", "不要再往前走了。", "快点让开！", "谁？"];
        let pairs = |lines: [&str; 4], between: &str| {
            let pairs = chinese.iter().zip(lines);
            let cues: Vec<_> = pairs.map(|(a, b)| format!("{a}{between}{b}")).collect();
            cues.join("\n\n")
        };
        let english = [
            "Do you understand?",
            "Don't go any further.",
            "Get back!",
            "Who's there?",
        ];
        let spanish = ["¿Lo entiendes?", "No sigas.", "¡Quítate!", "¿Quién es?"];
        let brief = ["Clear?", "Careful!", "Quiet!", "Thanks."];
        let pinyin = ["Ni you shijian ma?", "Bie zou.", "Rang kai!", "Shei?"];
        for (text, expected) in [
            (pairs(english, "\n"), bilingual),
            (pairs(english, r"\N"), bilingual),
            (pairs(english, " / "), bilingual),
            (pairs(brief, "\n"), bilingual),
            (pairs(english, "\n\n"), simplified),
            (pairs(["Got it?", "", "", ""], "\n"), simplified),
            (pairs(spanish, "\n"), simplified),
            (pairs(pinyin, "\n"), simplified),
            // An English text that shows Chinese now and then.
            (
                pairs(english, "\n") + &"\n\nDon't go any further.".repeat(5),
                simplified,
            ),
            ("Tom，走。".into(), Hint::Chinese),
            // Mixing in a word or two is not a translation either.
            (
                "你 get 到我的意思了吗？\n\n大家 go 吧，别等我了。\n\n我 just 想问问他们。".into(),
                simplified,
            ),
            (
                "我给你发 WhatsApp。\n\n他们都在用 FaceTime。\n\n你上网查 Google 吧。".into(),
                simplified,
            ),
        ] {
            assert_eq!(read(&text), expected, "{text}");
        }
    }

    #[test]
    fn a_translation_can_have_an_entry_of_its_own() {
        let bilingual = Hint::Tagged(Target::Bilingual);
        let lines = [
            "别过来，我们还没准备好。",
            "Stay back. We are not ready yet.",
        ];
        let at = |second: Range<u32>| {
            let times = [0..2000, second];
            chinese(times.iter().zip(lines))
        };
        assert_eq!(at(0..2000), bilingual);
        assert_eq!(at(400..2100), bilingual);
        assert_eq!(at(1900..3900), Hint::Tagged(Target::Simplified));
        // Scripts can list one language after the other.
        let times = [4000..5000, 0..900, 4000..5000, 0..900];
        let lines = ["谁在外面敲门？", "快点走开！", "Who's there?", "Get out!"];
        assert_eq!(chinese(times.iter().zip(lines)), bilingual);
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
        assert_eq!(writing(&format!("{shape}大丈夫ですか")), Script::Kana);
        let font = format!(r"{{\fn{}}}", "方正綜藝簡體".repeat(10));
        let styled = format!("{font}{}", SIMPLIFIED.replace('\n', &format!("\n{font}")));
        let decoded = decode(&encode(GB18030, &styled)).map(|(text, _)| text == styled);
        assert_eq!(decoded, Some(true));
    }

    #[test]
    fn japanese_lines_do_not_hide_the_chinese_ones() {
        let lyrics = "何を言っているの？\nまだ準備ができていない。";
        for between in ["\n", r"\N"] {
            let text = format!("{SIMPLIFIED}\n{lyrics}").replace('\n', between);
            assert_eq!(writing(&text), Script::Kana);
            assert_eq!(read(&text), Hint::Tagged(Target::Simplified));
        }
        assert_eq!(
            read(&format!("{lyrics}\n{lyrics}\n大丈夫、了解")),
            Hint::Other
        );
    }
}
