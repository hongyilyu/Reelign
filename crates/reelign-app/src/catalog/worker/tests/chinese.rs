//! Requests for Chinese go by what a file says, not by what it is called.

use super::partial::{
    FITS, FIX, LATE, VIDEO, assessment, check, failed, file, script, summary, unreadable, verdicts,
};
use super::*;
use crate::{
    Alignment, Assessment, Candidate, Change, Origin,
    services::{Outcome as Found, Report, Source, Track},
};
use Target::*;
use Verdict::{Blocked, InSync, Missing};
use std::{collections::BTreeMap, path::Path};

const SIMPLIFIED: &str = "你说什么？我们还没准备好。";
const TRADITIONAL: &str = "你說什麼？我們還沒準備好。";
const BOTH: &str = "你说什么？我们还没准备好。\nWhat did you say? We are not ready yet.";
const UNCLEAR: &str = "你好。";
const JAPANESE: &str = "東京都知事選挙に立候補する。";
const DUAL: &str = "何を言っているの？\n你说什么？\nまだ準備ができていない。\n我们还没准备好。";
const ENGLISH_TALK: &str = "Where were you last night? I waited for hours. You could have called me. I was at \
    the hospital with my brother. What happened to him? He fell off his bike. Is he all \
    right? Yes, they are keeping him until Friday. We should go and see him. I don't \
    think he";
const SPANISH_TALK: &str = "¿Dónde estabas anoche? Te esperé durante horas. Podías haberme llamado. Estaba en el \
    hospital con mi hermano. ¿Qué le ha pasado? Se cayó de la bicicleta. ¿Está bien? Sí, \
    lo tendrán allí hasta el viernes. Deberíamos ir a verlo. No creo que quiera visitas. \
    Venga, vámonos de aquí. ¿Tienes las llaves? Están";
const RUSSIAN_TALK: &str = "Где ты был вчера вечером? Я ждала тебя несколько часов. \
    Ты мог мне позвонить. \
    Я был в больнице с братом. \
    Что с ним случилось? Он упал с велосипеда. С ним всё в порядке? Да, его оставят там до пятницы. Надо его навестить. Не думаю, что он хочет гостей. Пойдём отсюда. У тебя есть ключи?";
const STATIONS: &str = "東京駅南口\n東京で降ります。\n東京電車乗場\n電車が遅れます。";

fn written(suffix: &str, alignment: Alignment, text: &str) -> Candidate {
    file(suffix, Ok(assessment(alignment, text)))
}

fn only(found: Target) -> Verdict {
    Verdict::Review(Doubt::Only { found, ready: true })
}

/// Found in another form, and late, out of reach or in an older encoding as well.
fn unready(found: Target) -> Verdict {
    Verdict::Review(Doubt::Only {
        found,
        ready: false,
    })
}

const UNSURE: Verdict = Verdict::Review(Doubt::Script);

#[test]
fn the_text_of_a_file_decides_which_chinese_request_it_answers() -> Result<(), String> {
    for (suffix, text, target, expected) in [
        ("zh.srt", SIMPLIFIED, Simplified, InSync),
        ("zh.srt", TRADITIONAL, Simplified, only(Traditional)),
        ("zh.srt", SIMPLIFIED, Traditional, only(Simplified)),
        ("zh.srt", TRADITIONAL, Traditional, InSync),
        ("zh.srt", TRADITIONAL, PreferSimplified, only(Traditional)),
        // Neither an explicit name nor a missing one changes what the file says.
        ("chs.srt", TRADITIONAL, Simplified, only(Traditional)),
        ("cht.srt", TRADITIONAL, Simplified, only(Traditional)),
        ("cht.srt", SIMPLIFIED, Simplified, InSync),
        ("srt", TRADITIONAL, Simplified, only(Traditional)),
        ("srt", TRADITIONAL, Traditional, InSync),
        ("chs.srt", BOTH, Bilingual, InSync),
        ("en.srt", BOTH, Bilingual, InSync),
        ("fr.srt", BOTH, Bilingual, InSync),
        ("ja.srt", BOTH, Bilingual, InSync),
        ("ru.srt", BOTH, Bilingual, InSync),
        ("srt", BOTH, Bilingual, InSync),
        ("chs.srt", BOTH, PreferSimplified, InSync),
        ("chs.srt", BOTH, Simplified, only(Bilingual)),
        ("zh.en.srt", SIMPLIFIED, Bilingual, only(Simplified)),
        ("双语.srt", TRADITIONAL, Bilingual, only(Traditional)),
        // A look settles what a few characters cannot.
        ("zh.srt", UNCLEAR, Simplified, UNSURE),
        ("chs.srt", UNCLEAR, Simplified, UNSURE),
        // Its form is unclear, but nothing in it is English.
        ("zh.srt", UNCLEAR, Bilingual, Missing),
        ("srt", UNCLEAR, Traditional, UNSURE),
        ("chs.srt", "Close the door.", Simplified, Missing),
        ("chs.srt", JAPANESE, Simplified, Missing),
    ] {
        let checked = check(
            vec![written(suffix, FITS, text)],
            &[target],
            Report::default(),
        )?;
        let name = format!("{suffix} {target:?} {text}");
        assert_eq!(verdicts(&checked), [expected], "{name}");
        if text == "Close the door." {
            assert!(checked.previews[0].detail.starts_with("Other language"));
        }
        let shown = expected != Missing;
        assert_eq!(checked.results[0].files.len(), usize::from(shown), "{name}");
    }
    Ok(())
}

#[test]
fn other_languages_still_go_by_the_name() -> Result<(), String> {
    for (suffix, text, target, expected) in [
        ("en.srt", BOTH, English, InSync),
        ("en.srt", SIMPLIFIED, English, InSync),
        ("chs.srt", BOTH, English, Missing),
        ("zh.en.srt", BOTH, English, Missing),
        ("srt", TRADITIONAL, English, Missing),
        ("ja.srt", JAPANESE, Japanese, InSync),
        ("ja.srt", TRADITIONAL, Japanese, InSync),
        ("ja.srt", TRADITIONAL, Traditional, Missing),
        ("srt", JAPANESE, Japanese, InSync),
        ("srt", JAPANESE, Traditional, Missing),
        // Signs without kana look like Traditional Chinese.
        ("srt", STATIONS, Traditional, UNSURE),
        // Many releases show each line in both languages.
        ("srt", DUAL, Simplified, InSync),
        ("jpsc.srt", DUAL, Simplified, InSync),
        ("srt", DUAL, Japanese, InSync),
        ("srt", STATIONS, Japanese, InSync),
        ("fr.srt", SIMPLIFIED, Simplified, Missing),
        ("fr.srt", "Fermez la porte.", French, InSync),
        ("fr.srt", BOTH, French, InSync),
        ("forced.srt", BOTH, Bilingual, Missing),
        ("srt", "문을 닫아.", Korean, InSync),
    ] {
        let checked = check(
            vec![written(suffix, FITS, text)],
            &[target],
            Report::default(),
        )?;
        assert_eq!(verdicts(&checked), [expected], "{suffix} {target:?} {text}");
    }
    Ok(())
}

#[test]
fn a_name_without_a_language_leaves_it_to_the_text_or_the_reader() -> Result<(), String> {
    const SHORT: &str = "Cierra la puerta.";
    for (suffix, text, alignment, targets, expected, guess) in [
        ("YYeTs.srt", SIMPLIFIED, LATE, &[Simplified][..], FIX, false),
        (
            "YYeTs.srt",
            SIMPLIFIED,
            LATE,
            &[PreferSimplified],
            FIX,
            false,
        ),
        ("YYeTs.srt", SIMPLIFIED, FITS, &[Simplified], InSync, false),
        (
            "YYeTs.srt",
            TRADITIONAL,
            LATE,
            &[Simplified],
            unready(Traditional),
            false,
        ),
        ("YYeTs.srt", UNCLEAR, LATE, &[Simplified], FIX, true),
        ("YYeTs.srt", JAPANESE, LATE, &[Japanese], FIX, false),
        ("YYeTs.srt", ENGLISH_TALK, LATE, &[English], FIX, false),
        (
            "YYeTs.srt",
            ENGLISH_TALK,
            LATE,
            &[English, Spanish],
            FIX,
            false,
        ),
        (
            "YYeTs.srt",
            SPANISH_TALK,
            LATE,
            &[Spanish, English],
            FIX,
            false,
        ),
        // It is clear that this is not English, but one that plays already stays as it was.
        ("YYeTs.srt", SPANISH_TALK, LATE, &[English], Missing, false),
        ("YYeTs.srt", SPANISH_TALK, FITS, &[English], InSync, false),
        (
            "YYeTs.srt",
            SPANISH_TALK,
            FITS,
            &[Spanish, English],
            InSync,
            false,
        ),
        ("YYeTs.srt", RUSSIAN_TALK, LATE, &[English], Missing, false),
        ("YYeTs.srt", RUSSIAN_TALK, FITS, &[English], InSync, false),
        ("srt", RUSSIAN_TALK, LATE, &[English], Missing, false),
        ("YYeTs.srt", SHORT, LATE, &[English], FIX, true),
        ("YYeTs.srt", SHORT, FITS, &[English], InSync, false),
        // The name of the video alone was always enough.
        ("srt", SHORT, LATE, &[English], FIX, false),
        (
            "YYeTs.forced.srt",
            ENGLISH_TALK,
            LATE,
            &[English],
            Missing,
            false,
        ),
        (
            "en-ja.srt",
            ENGLISH_TALK,
            LATE,
            &[English],
            Verdict::Review(Doubt::ReadOnly),
            false,
        ),
    ] {
        let files = vec![written(suffix, alignment, text)];
        let checked = check(files, targets, Report::default())?;
        let result = &checked.results[0];
        let name = format!("{suffix} {targets:?} {text}");
        assert_eq!((result.verdict, result.guess), (expected, guess), "{name}");
        assert!(checked.results[1..].iter().all(|r| r.verdict == Missing));
    }
    let files = vec![written("YYeTs.srt", FITS, SPANISH_TALK)];
    let checked = check(files, &[English, Spanish], Report::default())?;
    assert_eq!(verdicts(&checked), [Missing, InSync]);
    let files = vec![written("YYeTs.srt", LATE, RUSSIAN_TALK)];
    let checked = check(files, &[English], Report::default())?;
    assert!(checked.previews[0].detail.starts_with("Other language"));
    let files = vec![written("YYeTs.srt", LATE, SPANISH_TALK)];
    let checked = check(files, &[English, Spanish], Report::default())?;
    let languages = checked.previews[0].languages(Path::new(VIDEO), &[English, Spanish]);
    assert_eq!(languages, [(Spanish, true)]);
    Ok(())
}

#[test]
fn a_clear_text_counts_beside_a_file_with_the_language_in_its_name() -> Result<(), String> {
    let doubtful = || {
        let mut file = written("en.srt", FITS, ENGLISH_TALK);
        if let Ok(a) = &mut file.result {
            a.timing = Err(crate::ReviewReason::SpeechMismatch);
        }
        file
    };
    let late = || written("en.srt", Alignment::Offset(-900), ENGLISH_TALK);
    let group = |text| written("YYeTs.srt", LATE, text);
    let fitting = || written("YYeTs.srt", FITS, ENGLISH_TALK);
    let earlier = Verdict::Fix(Change::Shift(-900));
    let doubt = Verdict::Review(Doubt::Timing);
    for (labeled, other, expected, files) in [
        (doubtful(), group(ENGLISH_TALK), FIX, [1]),
        (doubtful(), group(SPANISH_TALK), doubt, [0]),
        (doubtful(), group("Yes."), doubt, [0]),
        // The name settles which of two fixes is meant.
        (late(), group(ENGLISH_TALK), earlier, [0]),
        // Its text says more than a name without a language and a text that shows none.
        (written("srt", LATE, "Yes."), group(ENGLISH_TALK), FIX, [1]),
        // One that plays already needs nothing.
        (
            group(ENGLISH_TALK),
            written("srt", FITS, "Yes."),
            InSync,
            [1],
        ),
        (group(ENGLISH_TALK), fitting(), InSync, [1]),
        // Unless it is clearly in another language.
        (
            group(ENGLISH_TALK),
            written("srt", FITS, SPANISH_TALK),
            FIX,
            [0],
        ),
        (
            group(ENGLISH_TALK),
            written("srt", FITS, RUSSIAN_TALK),
            FIX,
            [0],
        ),
        (
            group("Yes."),
            written("srt", FITS, SPANISH_TALK),
            InSync,
            [1],
        ),
        // But a player shows the one with the language in its name.
        (late(), fitting(), earlier, [0]),
    ] {
        let checked = check(vec![labeled, other], &[English], Report::default())?;
        assert_eq!(verdicts(&checked), [expected]);
        assert_eq!(checked.results[0].files, files);
    }
    // The unclear one could still be in the other language.
    let files = vec![fitting(), written("srt", LATE, "Yes.")];
    let checked = check(files, &[English, French], Report::default())?;
    assert_eq!(verdicts(&checked), [InSync, FIX]);
    assert!(checked.results[1].guess);
    // To pick one of these, the reader has to see the lines.
    let files = vec![
        written("YYeTs.srt", LATE, "Yes."),
        written("WiKi.srt", LATE, "No."),
    ];
    let result = &check(files, &[English], Report::default())?.results[0];
    assert_eq!(result.verdict, Verdict::Review(Doubt::Choice));
    assert!(result.guess);
    Ok(())
}

#[test]
fn another_form_is_only_mentioned_if_nothing_else_answers_for_it() -> Result<(), String> {
    let traditional = |alignment| written("zh.srt", alignment, TRADITIONAL);
    let simplified = |alignment| written("chs.srt", alignment, SIMPLIFIED);
    for (files, targets, expected) in [
        (
            vec![traditional(FITS)],
            &[Simplified, Traditional][..],
            &[Missing, InSync][..],
        ),
        (
            vec![traditional(FITS), simplified(LATE)],
            &[Simplified],
            &[FIX],
        ),
        // Accepting it as it is would leave the title out of time.
        (
            vec![traditional(LATE)],
            &[Simplified],
            &[unready(Traditional)],
        ),
        // The one that plays today counts, wherever it is in the list.
        (
            vec![written("cht.srt", LATE, TRADITIONAL), traditional(FITS)],
            &[Simplified],
            &[only(Traditional)],
        ),
    ] {
        let checked = check(files, targets, Report::default())?;
        assert_eq!(verdicts(&checked), expected);
    }
    let files = vec![
        written("cht.srt", LATE, TRADITIONAL),
        traditional(FITS),
        written("双语.srt", LATE, BOTH),
    ];
    let checked = check(files, &[Simplified], Report::default())?;
    assert_eq!(checked.results[0].files, [1, 0]);
    Ok(())
}

#[test]
fn what_was_found_stays_visible_next_to_what_failed() -> Result<(), String> {
    let mut listed = Report::default();
    listed.record(Source::PlexSearch, "zh", Ok(Found::Listings(3)));
    let traditional = || written("zh.srt", FITS, TRADITIONAL);
    for (files, report, gaps) in [
        // An unreadable file could hold any form, whatever it is called.
        (
            vec![traditional(), unreadable("cht.srt")],
            Report::default(),
            1,
        ),
        (
            vec![traditional(), unreadable("en.srt")],
            Report::default(),
            0,
        ),
        (
            vec![traditional()],
            failed(&[(Source::OpenSubtitles, "zh-cn")]),
            1,
        ),
        (vec![traditional()], listed, 0),
    ] {
        let checked = check(files, &[Simplified], report)?;
        assert_eq!(verdicts(&checked), [only(Traditional)]);
        assert_eq!(checked.results[0].gaps.len(), gaps);
    }
    let checked = check(vec![unreadable("chs.srt")], &[Bilingual], Report::default())?;
    assert_eq!(verdicts(&checked), [Blocked]);
    Ok(())
}

#[test]
fn simplified_or_bilingual_takes_whichever_is_usable() -> Result<(), String> {
    let both = |alignment| written("chs&eng.srt", alignment, BOTH);
    let another = || written("双语.srt", Alignment::Offset(-1_900), BOTH);
    let simplified = |alignment| written("chs.srt", alignment, SIMPLIFIED);
    let unusable = || {
        let mut file = simplified(FITS);
        if let Ok(a) = &mut file.result {
            a.timing = Err(crate::ReviewReason::SpeechMismatch);
        }
        file
    };
    let doubt = Verdict::Review(Doubt::Timing);
    for (files, target, expected, best) in [
        (vec![unusable(), both(FITS)], PreferSimplified, InSync, 1),
        (vec![unusable(), both(LATE)], PreferSimplified, FIX, 1),
        (
            vec![unusable(), both(LATE), another()],
            PreferSimplified,
            Verdict::Review(Doubt::Choice),
            1,
        ),
        (vec![unusable(), both(FITS)], Simplified, doubt, 0),
        (vec![unusable()], PreferSimplified, doubt, 0),
        // A title that plays what was asked for needs no decision.
        (
            vec![simplified(LATE), both(FITS)],
            PreferSimplified,
            InSync,
            1,
        ),
        // Otherwise Simplified comes first.
        (vec![both(LATE), simplified(LATE)], PreferSimplified, FIX, 1),
        (
            vec![both(FITS), simplified(FITS)],
            PreferSimplified,
            InSync,
            1,
        ),
    ] {
        let checked = check(files, &[target], Report::default())?;
        assert_eq!(verdicts(&checked), [expected]);
        assert_eq!(checked.results[0].files[0], best);
    }
    Ok(())
}

#[test]
fn an_unclear_text_can_be_fixed_once_the_reader_has_seen_it() -> Result<(), String> {
    let checked = check(
        vec![written("zh.srt", LATE, UNCLEAR)],
        &[Simplified],
        Report::default(),
    )?;
    assert_eq!(verdicts(&checked), [FIX]);
    assert!(checked.results[0].guess);
    let checked = check(
        vec![written("zh.srt", LATE, SIMPLIFIED)],
        &[Simplified],
        Report::default(),
    )?;
    assert!(!checked.results[0].guess);
    Ok(())
}

#[test]
fn a_name_that_agrees_with_the_text_decides_between_two_fixes() -> Result<(), String> {
    let earlier = Alignment::Offset(-1_900);
    for (other, expected, files) in [
        ("srt", FIX, vec![1]),
        ("zh.srt", FIX, vec![1]),
        ("chs.sdh.srt", Verdict::Review(Doubt::Choice), vec![0, 1]),
    ] {
        let candidates = vec![
            written(other, earlier, SIMPLIFIED),
            written("chs.srt", LATE, SIMPLIFIED),
        ];
        let checked = check(candidates, &[Simplified], Report::default())?;
        assert_eq!(verdicts(&checked), [expected], "{other}");
        assert_eq!(checked.results[0].files, files, "{other}");
    }
    // A copy of one of them under another name does not hide it.
    let candidates = vec![
        written("chi.srt", LATE, SIMPLIFIED),
        written("chs.srt", LATE, SIMPLIFIED),
        written("chs.sdh.srt", earlier, SIMPLIFIED),
    ];
    let checked = check(candidates, &[Simplified], Report::default())?;
    assert_eq!(checked.results[0].files, [1, 2]);
    // Neither name knows more than an unclear text.
    let candidates = vec![
        written("zh.srt", earlier, UNCLEAR),
        written("chs.srt", LATE, UNCLEAR),
    ];
    let checked = check(candidates, &[Simplified], Report::default())?;
    assert_eq!(checked.results[0].files, [0, 1]);
    // The name has to agree with the text, not with the request.
    let candidates = vec![
        written("chs.srt", LATE, BOTH),
        written("双语.srt", earlier, BOTH),
    ];
    let checked = check(candidates, &[PreferSimplified], Report::default())?;
    assert_eq!(checked.results[0].files, [1]);
    Ok(())
}

#[test]
fn a_file_in_an_older_encoding_still_needs_a_copy_that_players_can_show() -> Result<(), String> {
    let legacy = |suffix, mut assessment: Assessment| {
        assessment.needs_utf8 = true;
        file(suffix, Ok(assessment))
    };
    let srt = |alignment| legacy("chs.srt", assessment(alignment, SIMPLIFIED));
    for (candidate, expected) in [
        (srt(FITS), Verdict::Fix(Change::Encode)),
        (srt(LATE), FIX),
        (
            legacy("chs.ass", script(FITS)),
            Verdict::Review(Doubt::ReadOnly),
        ),
    ] {
        let checked = check(vec![candidate], &[Simplified], Report::default())?;
        assert_eq!(verdicts(&checked), [expected]);
        let explained = checked.previews[0].detail.contains("UTF-8");
        assert_eq!(explained, expected != FIX);
    }
    // Out of the player's reach it needs a copy beside the video anyway.
    let mut elsewhere = srt(FITS);
    elsewhere.path = "/films/Subs/Film (2025).chs.srt".into();
    let checked = check(vec![elsewhere], &[Simplified], Report::default())?;
    assert_eq!(verdicts(&checked), [Verdict::Fix(Change::Copy)]);
    Ok(())
}

#[test]
fn the_text_and_not_the_name_suggests_a_language_for_saving() -> Result<(), String> {
    let files = vec![written("chs.srt", LATE, TRADITIONAL)];
    let checked = check(files, &[Simplified, Traditional], Report::default())?;
    let languages = checked.previews[0].languages(Path::new(VIDEO), &[Simplified, Traditional]);
    assert_eq!(languages, [(Traditional, true)]);
    // An unclear text can be saved as either, and suggests neither.
    let files = vec![written("chs.srt", LATE, UNCLEAR)];
    let checked = check(files, &[Simplified, Traditional], Report::default())?;
    let languages = checked.previews[0].languages(Path::new(VIDEO), &[Simplified, Traditional]);
    assert_eq!(languages, [(Simplified, false), (Traditional, false)]);
    Ok(())
}

#[tokio::test]
async fn another_form_of_chinese_leaves_the_search_open() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let id = queue_pair(media.path()).await?;
        for (verdict, allowed) in [(only(Traditional), true), (InSync, false)] {
            let results = serde_json::to_string(&[crate::Outcome {
                target: Simplified,
                verdict,
                files: vec![],
                taken: [false; 2],
                downloaded: false,
                gaps: vec![],
                guess: false,
                untimed: vec![],
                ai: false,
                detail: String::new(),
            }])?;
            db::query!("UPDATE editions SET state='done', results={results} WHERE id={id}")
                .update()
                .await?;
            let ready = execute(Command::List).await?;
            let question = ready.items[0].editions[0].question(Some(Simplified));
            let searched = execute(Command::Search(question)).await;
            assert_eq!(searched.is_ok(), allowed, "{verdict:?}");
        }
        Ok(())
    })
    .await
}

fn download(
    extension: &str,
    language: &str,
    alignment: Alignment,
    text: &str,
) -> (Candidate, Report) {
    let track = Track {
        id: "7".into(),
        language: language.into(),
        extension: extension.into(),
        bilingual: false,
        language_conflict: false,
        text: format!("1\n00:00:02,000 --> 00:00:03,000\n{text}\n"),
    };
    let mut report = Report::default();
    report.record(Source::SubDl, language, Ok(Found::Track(track)));
    let candidate = Candidate {
        origin: Origin::Download(0),
        ..written(&format!("{language}.{extension}"), alignment, text)
    };
    (candidate, report)
}

#[test]
fn a_download_answers_for_its_text() -> Result<(), String> {
    for (extension, text, target, expected) in [
        ("srt", SIMPLIFIED, Simplified, FIX),
        ("srt", BOTH, Bilingual, FIX),
        ("srt", TRADITIONAL, Traditional, FIX),
        ("srt", TRADITIONAL, Simplified, unready(Traditional)),
        ("ass", TRADITIONAL, Simplified, unready(Traditional)),
    ] {
        let (file, report) = download(extension, "zh-cn", LATE, text);
        let checked = check(vec![file], &[target], report)?;
        assert_eq!(verdicts(&checked), [expected], "{extension} {target:?}");
        let useful = checked.previews[0].supports_target(Path::new(VIDEO), target);
        assert_eq!(useful, expected == FIX);
    }
    Ok(())
}

#[test]
fn a_search_for_another_language_keeps_what_was_found() -> Result<(), String> {
    let nothing = BTreeMap::new();
    for (text, kept) in [(TRADITIONAL, true), ("Close the door.", false)] {
        let (file, report) = download("srt", "zh-cn", FITS, text);
        let found = summary(vec![file], &[English, Simplified], report, &nothing)?;
        assert_eq!(found.source_retry.is_some(), kept, "{text}");
        assert!(found.evidence?.previews[0].online);
    }
    Ok(())
}

#[test]
fn a_wrong_provider_label_does_not_rename_a_chinese_file() -> Result<(), String> {
    for (text, target) in [(SIMPLIFIED, Simplified), (BOTH, Bilingual)] {
        let (copy, report) = download("srt", "en", FITS, text);
        let files = vec![written("srt", FITS, text), copy];
        let checked = check(files, &[English, target], report)?;
        // The provider calls its own copy English, which still needs a look before saving.
        assert_eq!(checked.results[0].files, [1]);
        assert_eq!(checked.results[1].verdict, InSync);
        assert_eq!(checked.results[1].files, [0]);
    }
    Ok(())
}
