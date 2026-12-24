use super::{
    library::{close, spoken_episode},
    *,
};
use crate::{
    Command, EditionState, Fix, Proposal, Save, Verdict, boot,
    catalog::{execute, inspect, run_pending},
};

#[tokio::test]
#[ignore = "requires FFmpeg, Python 3 and eSpeak NG"]
async fn one_online_request_uses_folder_identity_and_only_the_chosen_language() -> Test {
    let data = tempfile::tempdir()?;
    let root = data.path();
    let (media, movie) = spoken_episode(root).await?;
    let season = media.join("Show/Season 02");
    fs::create_dir_all(&season)?;
    let video = season.join("E04.mp4");
    fs::rename(movie, &video)?;
    let late = fs::read(root.join("late.srt"))?;
    let server = Server::serve(|url| {
        vec![
            response("503 Offline", ""),
            open_hit(),
            ok(json!({"link":format!("{url}ticket"), "file_name":"Show.S02E04.en.srt"})),
            response("200 OK", &late),
            ok(json!({"data":[]})),
        ]
    })
    .await?;
    let sources = || -> Result<_, Box<dyn Error>> {
        Ok(Arc::new(LibrarySources {
            automatic: false,
            sources: Ok(Some(
                server.sources(json!({"opensubtitles":true,"languages":["it"]}))?,
            )),
            revision: Default::default(),
            discovery: Default::default(),
        }))
    };
    let app = boot(root.join("reelign"))
        .await
        .map_err(crate::Error::from)?;
    let id = app
        .scope(async || {
            execute(Command::Targets(vec![Target::English, Target::French])).await?;
            let catalog = execute(Command::Add(vec![media])).await?;
            let id = catalog.items[0].editions[0].id;
            execute(Command::Check {
                editions: vec![id],
                recheck: false,
            })
            .await?;
            run_pending(sources()?).await?;
            let done = execute(Command::List).await?;
            let episode = &done.items[0].editions[0];
            assert_eq!(episode.results.len(), 2);
            assert!(
                episode
                    .results
                    .iter()
                    .all(|o| o.verdict == Verdict::Missing)
            );
            assert!(server.requests().is_empty());
            let question = episode.question(Some(Target::English));
            assert!(
                execute(Command::Search(episode.question(Some(Target::Italian))))
                    .await
                    .is_err()
            );
            execute(Command::Search(question)).await?;
            assert!(execute(Command::Search(question)).await.is_err());
            execute(Command::Cancel).await?;
            run_pending(sources()?).await?;
            assert!(server.requests().is_empty());
            Ok::<_, Box<dyn Error>>(id)
        })
        .await?;
    drop(app);
    let app = boot(root.join("reelign"))
        .await
        .map_err(crate::Error::from)?;
    app.scope(async || {
        execute(Command::Resume).await?;
        run_pending(sources()?).await?;
        let failed = execute(Command::List).await?;
        let episode = &failed.items[0].editions[0];
        // Nobody searched for French, so that answer stands.
        let expected = [Verdict::Blocked, Verdict::Missing];
        assert!(episode.results.iter().map(|r| r.verdict).eq(expected));
        assert_eq!(server.requests().len(), 1);
        let retry = episode.question(Some(Target::English));
        execute(Command::Search(retry)).await?;
        run_pending(sources()?).await?;
        let checked = execute(Command::List).await?;
        let episode = &checked.items[0].editions[0];
        assert!(episode.current && episode.search_target.is_none());
        assert_eq!(inspect(id).await?.files[0].proposal, Proposal::Offset);
        execute(Command::Search(episode.question(Some(Target::French)))).await?;
        run_pending(sources()?).await?;
        let sent = server.requests();
        assert_eq!(sent.len(), 5);
        assert_eq!(sent[0], sent[1]);
        assert!(
            sent[0]
                .contains("episode_number=4&languages=en&query=show&season_number=2&type=episode")
        );
        assert!(
            sent[4]
                .contains("episode_number=4&languages=fr&query=show&season_number=2&type=episode")
        );
        let file = inspect(id).await?.files.remove(0);
        let output = video.with_extension("en.srt");
        assert!(!output.exists() && file.downloaded());
        let saved = execute(Command::Publish(vec![Fix {
            approval: file.approval.ok_or("missing download")?,
            save: Save::BesideVideo,
            target: Target::English,
            shift_ms: 0,
        }]))
        .await?;
        let actual = reelign_core::parse_srt(&fs::read_to_string(&output)?)?;
        let truth: Vec<(u32, u32)> = serde_json::from_slice(&fs::read(root.join("times.json"))?)?;
        assert_eq!(actual.len(), truth.len());
        for (i, (cue, (start, end))) in actual.iter().zip(truth).enumerate() {
            assert!(close(&cue.timing, start, end), "{cue:?}");
            assert_eq!(cue.text, format!("Line {}\n对白", i + 1));
        }
        execute(Command::Undo(vec![
            saved.items[0].editions[0].publications[0].id,
        ]))
        .await?;
        assert!(!output.exists());
        execute(Command::Check {
            editions: vec![id],
            recheck: true,
        })
        .await?;
        run_pending(sources()?).await?;
        assert_eq!(server.requests().len(), 5);
        let current = execute(Command::List).await?;
        let request = current.items[0].editions[0].question(Some(Target::English));
        execute(Command::Search(request)).await?;
        let mut changed = sources()?;
        Arc::get_mut(&mut changed)
            .ok_or("unexpected shared worker")?
            .revision[0] = Some((3, 1, 1));
        run_pending(changed).await?;
        let failed = execute(Command::List).await?;
        let blocked = &failed.items[0].editions[0];
        assert_eq!(blocked.state, EditionState::Checked);
        assert_eq!(blocked.results[0].verdict, Verdict::Blocked);
        assert!(
            blocked
                .source_summary
                .as_ref()
                .is_some_and(|text| text.contains("Source settings changed"))
        );
        execute(Command::Check {
            editions: vec![id],
            recheck: true,
        })
        .await?;
        run_pending(sources()?).await?;
        assert_eq!(server.requests().len(), 5);
        assert!(!output.exists());
        // A local check cannot repeat the search, so it cannot call English missing.
        let local = execute(Command::List).await?;
        let results = &local.items[0].editions[0].results;
        assert!(results.iter().map(|r| r.verdict).eq(expected));
        // Without any source there is no search left to repeat.
        let removed = LibrarySources {
            automatic: false,
            sources: Ok(None),
            revision: Default::default(),
            discovery: Default::default(),
        };
        execute(Command::Check {
            editions: vec![id],
            recheck: true,
        })
        .await?;
        run_pending(Arc::new(removed)).await?;
        let local = execute(Command::List).await?;
        let mut results = local.items[0].editions[0].results.iter();
        assert!(results.all(|r| r.verdict == Verdict::Missing));
        Ok(())
    })
    .await
}

async fn search_after_restart(
    root: &Path,
    server: &Server,
    config: serde_json::Value,
    target: Target,
) -> Result<Vec<crate::Preview>, Box<dyn Error>> {
    let app = boot(root.join("reelign"))
        .await
        .map_err(crate::Error::from)?;
    app.scope(async || {
        let sources = Arc::new(LibrarySources {
            automatic: false,
            sources: Ok(Some(server.sources(config)?)),
            revision: Default::default(),
            discovery: Default::default(),
        });
        if execute(Command::List).await?.items.is_empty() {
            execute(Command::Targets(vec![Target::English, Target::French])).await?;
            let catalog = execute(Command::Add(vec![root.join("TV")])).await?;
            execute(Command::Check {
                editions: vec![catalog.items[0].editions[0].id],
                recheck: false,
            })
            .await?;
            run_pending(sources.clone()).await?;
            assert!(server.requests().is_empty());
        }
        let catalog = execute(Command::List).await?;
        let edition = &catalog.items[0].editions[0];
        execute(Command::Search(edition.question(Some(target)))).await?;
        run_pending(sources).await?;
        let done = execute(Command::List).await?;
        let checked = &done.items[0].editions[0];
        assert!(checked.current, "{checked:?}");
        let files = inspect(checked.id).await?.files;
        if checked
            .results
            .iter()
            .all(|result| result.verdict == Verdict::Missing)
        {
            assert_eq!(files[0].proposal, Proposal::Inspect);
            assert!(
                execute(Command::Publish(vec![Fix {
                    approval: checked.approval(0).ok_or("not current")?,
                    target,
                    save: Save::BesideVideo,
                    shift_ms: 0,
                }]))
                .await
                .is_err()
            );
        }
        assert_eq!(fs::read_dir(root.join("TV"))?.count(), 1);
        Ok(files)
    })
    .await
}

#[tokio::test]
#[ignore = "requires FFmpeg, Python 3 and eSpeak NG"]
async fn fresh_search_can_replace_a_mislabeled_archive() -> Test {
    let data = tempfile::tempdir()?;
    let root = data.path();
    let (media, movie) = spoken_episode(root).await?;
    fs::rename(movie, media.join("Film (2025).mp4"))?;
    let mut replies = vec![];
    for name in ["Film.fr.CA.srt", "fr-CA.srt", "It.en.srt"] {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(name, zip::write::SimpleFileOptions::default())?;
        zip.write_all(&fs::read(root.join("late.srt"))?)?;
        replies.push(ok(
            json!({"status":true,"results":[{"type":"movie","name":"Film","year":2025}],
            "subtitles":[{"url":"/subtitle/43-50.zip","language":"EN"}]}),
        ));
        replies.push(response("200 OK", zip.finish()?.into_inner()));
    }
    let server = Server::serve(|_| replies).await?;
    for pass in 1..=3 {
        let files =
            search_after_restart(root, &server, json!({"subdl":true}), Target::English).await?;
        assert_eq!(server.requests().len(), pass * 2);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].approval.is_some(), pass == 3);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires FFmpeg, Python 3 and eSpeak NG"]
async fn fresh_search_rechecks_selection_and_keeps_other_languages() -> Test {
    let data = tempfile::tempdir()?;
    let root = data.path();
    let (media, movie) = spoken_episode(root).await?;
    fs::rename(movie, media.join("Show.S02E04.mkv"))?;
    let late = fs::read(root.join("late.srt"))?;
    let server = Server::serve(|_| {
        let mut replies = vec![];
        for (id, language) in [(81, "eng"), (81, "eng"), (84, "fra")] {
            let selected = metadata(vec![item("10",json!({"streamType":3,"codec":"srt",
                "languageCode":language,"selected":1,"id":id,"key":format!("/library/streams/{id}")}))]);
            replies.extend([selected.clone(), selected, response("200 OK", &late)]);
        }
        replies
    }).await?;
    let mut config = plex_config(&server.url, false);
    config["plex"]["mappings"][0]["local"] = json!(media);
    for (pass, target) in [Target::English, Target::French, Target::French]
        .into_iter()
        .enumerate()
    {
        let files = search_after_restart(root, &server, config.clone(), target).await?;
        assert_eq!(server.requests().len(), (pass + 1) * 3);
        assert_eq!(files.len(), if pass == 2 { 2 } else { 1 });
        assert!(files.iter().all(|file| file.approval.is_some()));
        assert!(files.iter().any(|file| file.source.contains("eng #81")));
        assert_eq!(
            files.iter().any(|file| file.source.contains("fra #84")),
            pass == 2
        );
    }
    assert!(server.requests().iter().all(|r| r.starts_with("GET ")));
    Ok(())
}

#[test]
fn an_earlier_download_is_kept_for_the_language_of_its_text() -> Test {
    let text = "1\n00:00:01,000 --> 00:00:02,000\n你說什麼？我們還沒準備好。\n";
    let track = Track::read("Film.srt", "1".into(), "zh-cn", text.into());
    for (language, kept) in [(Target::Traditional, true), (Target::Simplified, false)] {
        let mut report = Report::default();
        report.record(Source::SubDl, "zh-cn", track.clone());
        report.carry_tracks(|reading| reading.rank(language).is_some());
        assert_eq!(report.downloaded(), kept, "{language:?}");
    }
    // A new answer to a request for Simplified does not replace a Traditional text.
    let mut report = Report::default();
    report.record(Source::SubDl, "zh-cn", track);
    report.carry_tracks(|_| true);
    report.drop_replaced(|reading| reading.rank(Target::Simplified).is_some());
    assert!(report.downloaded());
    report.drop_replaced(|reading| reading.rank(Target::Traditional).is_some());
    assert!(!report.downloaded());
    Ok(())
}

#[test]
fn a_new_plex_track_replaces_only_a_text_in_the_same_form() -> Test {
    let track = |id: &str, line: &str| {
        let text = format!("1\n00:00:01,000 --> 00:00:02,000\n{line}\n");
        Track::read("selected.srt", id.into(), "chi", text.into())
    };
    let traditional = "你說什麼？我們還沒準備好。";
    for (line, kept) in [("你说什么？我们还没准备好。", 2), (traditional, 1)] {
        let mut report = Report::default();
        report.record(Source::PlexSelected, "", track("1", traditional));
        report.carry_tracks(|_| true);
        report.record(Source::PlexSelected, "", track("2", line));
        assert_eq!(report.attempts.len(), kept, "{line}");
    }
    Ok(())
}

#[test]
fn shared_provider_codes_retain_text_without_claiming_a_fresh_lookup() -> Test {
    let mut report = Report::default();
    let source = Source::SubDl;
    let track = |name, id: &str| Track::read(name, id.into(), "zh-cn", SRT.as_bytes().to_vec());
    report.record(source, "zh-cn", track("Film.zh-cn.srt", "1"));
    assert!(report.reusable(source, "zh-cn"));
    report.carry_tracks(|reading| reading.name == Hint::Tagged(Target::Simplified));
    let mut report: Report = serde_json::from_slice(&serde_json::to_vec(&report)?)?;
    assert!(!report.reusable(source, "zh-cn"));
    report.record(source, "zh-cn", Err(Failure::Throttled(http::now() + 600)));
    assert!(report.reusable(source, "zh-cn"));
    assert!(report.downloaded());
    report.record(source, "zh-cn", track("Film.zh.en.srt", "2"));
    assert_eq!(report.attempts.len(), 2);
    assert!(report.summary().contains("earlier download · zh-cn #1"));
    assert!(report.summary().contains("zh-cn #2"));
    Ok(())
}
