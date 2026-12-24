//! What a partial or unclear check can save, run by the real worker.

use super::{
    library::{about, close, spoken_episode},
    *,
};
use crate::{
    Catalog, Change, Command, Edition, Fix, Gap, Problem, Proposal, Save, Verdict, boot,
    catalog::{execute, inspect, run_pending},
};

const LATE: Verdict = Verdict::Fix(Change::Shift(-2700));

fn check(id: i64) -> Command {
    Command::Check {
        editions: vec![id],
        recheck: true,
    }
}

fn save(edition: &Edition, target: Target) -> Result<Command, Box<dyn Error>> {
    let outcome = edition.outcome(target).ok_or("missing result")?;
    let approval = outcome.files.first().and_then(|&i| edition.approval(i));
    Ok(Command::Publish(vec![Fix {
        approval: approval.ok_or("this check cannot save")?,
        target,
        save: Save::BesideVideo,
        shift_ms: 0,
    }]))
}

fn episode(catalog: &Catalog) -> &Edition {
    &catalog.items[0].editions[0]
}

fn verdicts(edition: &Edition) -> Vec<Verdict> {
    edition.results.iter().map(|r| about(r.verdict)).collect()
}

fn sources(
    server: &Server,
    config: serde_json::Value,
) -> Result<Arc<LibrarySources>, Box<dyn Error>> {
    Ok(Arc::new(LibrarySources {
        automatic: false,
        sources: Ok(Some(server.sources(config)?)),
        revision: Default::default(),
        discovery: Default::default(),
    }))
}

#[tokio::test]
#[ignore = "requires FFmpeg, Python 3 and eSpeak NG"]
async fn a_fix_is_saved_while_the_file_for_another_language_is_unreadable() -> Test {
    let data = tempfile::tempdir()?;
    let root = data.path();
    let (media, video) = spoken_episode(root).await?;
    let late = fs::read_to_string(root.join("late.srt"))?.replace("Line", "台词");
    let english = video.with_extension("en.srt");
    fs::write(video.with_extension("chs.srt"), &late)?;
    // Saved by a Windows editor.
    let broken = b"1\r\n00:00:01,000 --> 00:00:02,000\r\nIt\x92s late.\r\n";
    fs::write(&english, broken)?;
    let output = video.with_extension("zh.srt");
    let empty = ok(json!({"status":true, "results":[], "subtitles":[]}));
    let server = Server::serve(|_| vec![empty]).await?;
    let sources = sources(&server, json!({"subdl":true}))?;
    let app = boot(root.join("reelign"))
        .await
        .map_err(crate::Error::from)?;
    app.scope(async || {
        let targets = [Target::English, Target::Simplified, Target::French];
        execute(Command::Targets(targets.into())).await?;
        let added = execute(Command::Add(vec![media])).await?;
        let id = episode(&added).id;
        execute(check(id)).await?;
        run_pending(sources.clone()).await?;
        let checked = execute(Command::List).await?;
        let edition = episode(&checked);
        // Languages with something to decide come first.
        let open = [
            Problem::Result(Target::French, Verdict::Missing),
            Problem::Result(Target::English, Verdict::Blocked),
        ];
        let mut problems = edition.problems();
        let Some(Problem::Result(Target::Simplified, verdict)) = problems.next() else {
            return Err("Simplified should come first".into());
        };
        assert_eq!(about(verdict), LATE);
        assert!(problems.eq(open));
        assert!(matches!(&edition.results[0].gaps[..], [Gap::File(r)] if r.contains("en.srt")));
        assert!(save(edition, Target::English).is_err());
        let saved = execute(save(edition, Target::Simplified)?).await?;
        let truth: Vec<(u32, u32)> = serde_json::from_slice(&fs::read(root.join("times.json"))?)?;
        let copy = reelign_core::parse_srt(&fs::read_to_string(&output)?)?;
        let on_time =
            |(line, (start, end)): (&reelign_core::Cue, _)| close(&line.timing, start, end);
        assert!(copy.len() == truth.len() && copy.iter().zip(truth).all(on_time));
        assert_eq!(fs::read(&english)?, broken);
        assert!(episode(&saved).problems().eq(open));
        let copy = episode(&saved).publications[0].id;
        execute(Command::Undo(vec![copy])).await?;
        assert!(!output.exists());

        // Repairing the English file makes the check stale for both languages.
        fs::write(
            &english,
            late.replace("台词", "Line").replace("对白", "Talk"),
        )?;
        assert!(execute(save(edition, Target::Simplified)?).await.is_err());
        assert!(!output.exists());
        // Any new check reads it, even one that searches for another language.
        let search = Command::Search(edition.question(Some(Target::French)));
        let queued = execute(search).await?;
        // Until then, only what was found is still worth showing.
        assert_eq!(verdicts(episode(&queued)), [LATE]);
        run_pending(sources).await?;
        let repaired = execute(Command::List).await?;
        assert_eq!(verdicts(episode(&repaired)), [LATE, LATE, Verdict::Missing]);
        assert!(episode(&repaired).results.iter().all(|r| r.gaps.is_empty()));
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires FFmpeg, Python 3 and eSpeak NG"]
async fn searches_for_two_languages_fail_and_recover_on_their_own() -> Test {
    let data = tempfile::tempdir()?;
    let root = data.path();
    let (media, _) = spoken_episode(root).await?;
    let late = fs::read(root.join("late.srt"))?;
    let empty = || ok(json!({"status":true, "results":[], "subtitles":[]}));
    let server = Server::serve(|url| {
        vec![
            open_hit(),
            ok(json!({"link":format!("{url}ticket"), "file_name":"Show.S02E04.en.srt"})),
            response("200 OK", &late),
            response("503 Offline", ""),
            ok(json!({"data":[]})),
            empty(),
            empty(),
        ]
    })
    .await?;
    let config = || json!({"opensubtitles":true, "subdl":true});
    let app = boot(root.join("reelign"))
        .await
        .map_err(crate::Error::from)?;
    app.scope(async || {
        execute(Command::Targets(vec![Target::English, Target::French])).await?;
        let added = execute(Command::Add(vec![media])).await?;
        let id = episode(&added).id;
        execute(check(id)).await?;
        run_pending(sources(&server, config())?).await?;
        let search = async |target| -> Result<Catalog, Box<dyn Error>> {
            let current = execute(Command::List).await?;
            execute(Command::Search(episode(&current).question(Some(target)))).await?;
            run_pending(sources(&server, config())?).await?;
            Ok(execute(Command::List).await?)
        };
        // One source finds English and the other fails. The text is usable.
        let first = search(Target::English).await?;
        assert_eq!(verdicts(episode(&first)), [LATE, Verdict::Missing]);
        assert!(matches!(
            episode(&first).results[0].gaps[..],
            [Gap::Search(_)]
        ));
        assert_eq!(server.requests().len(), 4);
        // A search for French asks both sources and leaves English as it was.
        let second = search(Target::French).await?;
        assert_eq!(episode(&second).results, episode(&first).results);
        assert_eq!(server.requests().len(), 6);
        // A retry for English only asks the source that failed.
        let third = search(Target::English).await?;
        assert_eq!(verdicts(episode(&third)), [LATE, Verdict::Missing]);
        assert!(episode(&third).results.iter().all(|r| r.gaps.is_empty()));
        assert_eq!(server.requests().len(), 7);
        let files = inspect(id).await?.files;
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].proposal, Proposal::Offset);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires FFmpeg, Python 3 and eSpeak NG"]
async fn an_unclear_title_never_authorizes_a_save() -> Test {
    let data = tempfile::tempdir()?;
    let root = data.path();
    let (media, movie) = spoken_episode(root).await?;
    // The name reads as a film, or as season 10, episode 10.
    let video = media.join("10x10.2018.mp4");
    fs::rename(movie, &video)?;
    fs::create_dir(media.join("Subs"))?;
    fs::copy(root.join("late.srt"), media.join("Subs/10x10.2018.en.srt"))?;
    let server = Server::serve(|_| vec![]).await?;
    let sources = sources(&server, json!({"subdl":true}))?;
    let app = boot(root.join("reelign"))
        .await
        .map_err(crate::Error::from)?;
    app.scope(async || {
        let added = execute(Command::Add(vec![media])).await?;
        assert!(!added.items[0].ambiguous);
        execute(check(episode(&added).id)).await?;
        run_pending(sources).await?;
        let checked = execute(Command::List).await?;
        let edition = episode(&checked);
        assert_eq!(verdicts(edition), [Verdict::Review(crate::Doubt::Identity)]);
        assert!(!edition.current);
        let files = inspect(edition.id).await?.files;
        assert_eq!(files[0].proposal, Proposal::Offset);
        assert!(files[0].approval.is_none());
        Ok(())
    })
    .await
}
