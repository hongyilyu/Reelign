//! After AI timing, a request for Chinese ends as it would after a check.

use super::*;
use crate::ai::stand_in::listed;

const SIMPLIFIED: &str = "你说什么？我们还没准备好。";
const TRADITIONAL: &str = "你說什麼？我們還沒準備好。";
const UNCLEAR: &str = "你好。";

type Files<'a> = &'a [(&'a str, &'a str, u32, Proposal)];

/// A film with these subtitles: the end of the name, the words, how late they are and
/// what the check made of them. AI timing gets those the check could not settle.
async fn film(
    library: &Library,
    target: Target,
    files: Files<'_>,
    gbk: bool,
) -> Result<i64, Error> {
    let id = (library.film("Harbor", 3_000).await).map_err(|_| Error::Invalid("no film"))?;
    let video = library.media.path().join("Harbor.mkv");
    fs::remove_file(video.with_extension("en.srt"))?;
    let mut result = edition(&library.send(Command::List).await?, id).results[0].clone();
    let mut previews = library.previews(id).await?;
    let blank = previews.remove(0);
    for &(suffix, text, late, proposal) in files {
        let mut cues = subtitles(late);
        for line in &mut cues {
            line.text = text.into();
        }
        let path = video.with_extension(suffix);
        match gbk {
            true => fs::write(&path, encoding_rs::GBK.encode(&srt(&cues)).0)?,
            false => fs::write(&path, srt(&cues))?,
        }
        previews.push(Preview {
            source: suffix.into(),
            origin: path.into(),
            proposal,
            cues,
            ..blank.clone()
        });
    }
    let open = |&i: &usize| files[i].3 == Proposal::Inspect;
    result.target = target;
    result.untimed = (0..files.len())
        .filter(open)
        .map(|file| Untimed { file, guess: false })
        .collect();
    let checked = async || library.checked(&video, &previews, &[result.clone()]).await;
    library.app.scope(checked).await
}

/// The first line belongs to the first phrase, and so on.
fn in_order(body: &str) -> Vec<u8> {
    let lines = listed(body, 'L').into_iter();
    matches(lines.map(|(line, _)| (line, line)))
}

#[tokio::test]
async fn an_older_encoding_becomes_unicode_even_if_the_times_fit() -> Test {
    for (late, change, save) in [(400, Change::Encode, 400), (3_000, Change::Matched, 0)] {
        let service = Service::start(|_, body| in_order(body)).await?;
        let mut library = Library::new(&service).await?;
        library
            .send(Command::Targets(vec![Target::Simplified]))
            .await?;
        let files = [("chs.srt", SIMPLIFIED, late, Proposal::Inspect)];
        let id = film(&library, Target::Simplified, &files, true).await?;
        let catalog = library.finish().await?;
        let film = edition(&catalog, id);
        assert_eq!(film.results[0].verdict, Verdict::Fix(change));
        assert!(film.results[0].ai && !film.results[0].guess);
        // OpenAI gets readable text.
        assert!(service.requests()[1].1.contains(SIMPLIFIED));
        let fix = crate::Fix {
            approval: film.approval(0).ok_or("no approval")?,
            target: Target::Simplified,
            save: Save::Export,
            shift_ms: 0,
        };
        let saved = library.send(Command::Publish(vec![fix])).await?;
        let mut expected = subtitles(save);
        for line in &mut expected {
            line.text = SIMPLIFIED.into();
        }
        let copy = &edition(&saved, id).publications[0];
        assert_eq!(fs::read_to_string(&copy.path)?, srt(&expected));
    }
    Ok(())
}

#[tokio::test]
async fn a_name_without_a_language_leaves_it_to_the_text_or_the_reader() -> Test {
    use Target::{English, Simplified};
    let fixed = Verdict::Fix(Change::Matched);
    for (target, text, late, verdict, guess) in [
        (Simplified, SIMPLIFIED, 400, Verdict::InSync, false),
        (Simplified, SIMPLIFIED, 3_000, fixed, false),
        (Simplified, UNCLEAR, 3_000, fixed, true),
        (English, "Good morning, my friend.", 3_000, fixed, false),
        (English, "Hello?", 3_000, fixed, true),
        (English, "Hello?", 400, Verdict::InSync, false),
    ] {
        let service = Service::start(|_, body| in_order(body)).await?;
        let mut library = Library::new(&service).await?;
        let files = [("YYeTs.srt", text, late, Proposal::Inspect)];
        let id = film(&library, target, &files, false).await?;
        let catalog = library.finish().await?;
        let result = &edition(&catalog, id).results[0];
        assert_eq!((result.verdict, result.guess), (verdict, guess), "{text}");
    }
    Ok(())
}

#[tokio::test]
async fn a_file_that_fits_but_cannot_be_saved_is_not_missing() -> Test {
    // This name says two languages, so only the player can use it.
    for (gbk, late, verdict, detail) in [
        (false, 400, Verdict::InSync, "AI matched"),
        (false, 3_000, Verdict::Review(Doubt::ReadOnly), "AI matched"),
        (true, 3_000, Verdict::Review(Doubt::ReadOnly), "AI matched"),
        (
            true,
            400,
            Verdict::Review(Doubt::ReadOnly),
            "wrong characters",
        ),
    ] {
        let service = Service::start(|_, body| in_order(body)).await?;
        let mut library = Library::new(&service).await?;
        let files = [("en-ja.srt", SIMPLIFIED, late, Proposal::Inspect)];
        let id = film(&library, Target::Simplified, &files, gbk).await?;
        let catalog = library.finish().await?;
        let result = &edition(&catalog, id).results[0];
        assert_eq!((result.verdict, &result.files[..]), (verdict, &[0][..]));
        let shown = &library.previews(id).await?[0].detail;
        assert!(shown.contains(detail), "{shown}");
    }
    // Another file that can be saved comes first.
    let service = Service::start(|_, body| in_order(body)).await?;
    let mut library = Library::new(&service).await?;
    let files = [
        ("en-ja.srt", SIMPLIFIED, 3_000, Proposal::Inspect),
        ("chs.srt", SIMPLIFIED, 3_000, Proposal::Inspect),
    ];
    let id = film(&library, Target::Simplified, &files, false).await?;
    let catalog = library.finish().await?;
    let result = &edition(&catalog, id).results[0];
    let fix = Verdict::Fix(Change::Matched);
    assert_eq!((result.verdict, &result.files[..]), (fix, &[1][..]));

    // It does not hide that OpenAI never looked at one that could be saved.
    let service = Service::start(|_, body| match body.contains("L1 | 0:29.0") {
        true => reply("200 OK", r#"{"status":"incomplete","output":[]}"#),
        false => in_order(body),
    })
    .await?;
    let mut library = Library::new(&service).await?;
    let files = [
        ("chs.srt", SIMPLIFIED, 9_000, Proposal::Inspect),
        ("en-ja.srt", SIMPLIFIED, 3_000, Proposal::Inspect),
    ];
    let id = film(&library, Target::Simplified, &files, false).await?;
    let catalog = library.finish().await?;
    let result = &edition(&catalog, id).results[0];
    assert_eq!(result.gaps, [Gap::Ai(UNUSABLE.into())]);
    Ok(())
}

#[tokio::test]
async fn an_unclear_kind_of_chinese_still_needs_a_look() -> Test {
    for (late, verdict, guess) in [
        (400, Verdict::Review(Doubt::Script), false),
        (3_000, Verdict::Fix(Change::Matched), true),
    ] {
        let service = Service::start(|_, body| in_order(body)).await?;
        let mut library = Library::new(&service).await?;
        let files = [("zh.srt", UNCLEAR, late, Proposal::Inspect)];
        let id = film(&library, Target::Simplified, &files, false).await?;
        let catalog = library.finish().await?;
        let result = &edition(&catalog, id).results[0];
        assert_eq!((result.verdict, result.guess), (verdict, guess));
    }
    Ok(())
}

#[tokio::test]
async fn another_form_of_chinese_is_named_if_nothing_else_fits() -> Test {
    for (proposal, ready) in [(Proposal::InSync, true), (Proposal::Offset, false)] {
        let nothing =
            |body: &str| matches(listed(body, 'L').into_iter().map(|(line, _)| (line, 0)));
        let service = Service::start(move |_, body| nothing(body)).await?;
        let mut library = Library::new(&service).await?;
        let files = [
            ("chs.srt", SIMPLIFIED, 3_000, Proposal::Inspect),
            ("cht.srt", TRADITIONAL, 0, proposal),
        ];
        let id = film(&library, Target::Simplified, &files, false).await?;
        let catalog = library.finish().await?;
        let result = &edition(&catalog, id).results[0];
        let found = Target::Traditional;
        assert_eq!(
            result.verdict,
            Verdict::Review(Doubt::Only { found, ready })
        );
        assert_eq!((&result.files[..], result.ai), (&[1][..], true));
    }
    Ok(())
}
