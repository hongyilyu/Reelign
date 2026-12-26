use super::*;
use crate::{
    Command, EditionState, Gap, Problem, Target, Verdict, boot,
    catalog::{execute, inspect},
    tests::spoken,
};
use tokio::process::Command as Process;

async fn fixture(root: &Path) -> Test {
    let tv = root.join("TV");
    let films = root.join("Films");
    fs::create_dir_all(&tv)?;
    fs::create_dir_all(&films)?;
    let video = tv.join("Show.S02E04.mkv");
    assert!(
        Process::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=s=16x16:r=1:d=2",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=8000:cl=mono:d=2",
                "-c:v",
                "mpeg4",
                "-c:a",
                "pcm_s16le"
            ])
            .arg(&video)
            .status()
            .await?
            .success()
    );
    fs::copy(video, films.join("Film.mkv"))?;
    fs::write(
        films.join("Film.en.SSA"),
        "[Events]\nFormat: Start, End, Text\nDialogue: 0:00:00.10,0:00:01.20,{\\i1}Local",
    )?;
    fs::write(films.join("._Film.en.ass"), "bad")?;
    fs::write(films.join("Film 2.en.ass"), "bad")?;
    Ok(())
}

fn worker(root: &Path) -> Result<Process, Box<dyn Error>> {
    let mut process = Process::new(std::env::var("REELIGN_BIN")?);
    process
        .env("XDG_DATA_HOME", root)
        .args(["queue:work", "--stop-when-empty"])
        .kill_on_drop(true);
    Ok(process)
}

fn configure(root: &Path, url: &Url, library: bool) -> Test {
    let dir = root.join("reelign");
    let mut config = plex_config(url, true);
    config["plex"]["mappings"][0]["local"] = json!(root.join("TV"));
    config["library"] = json!(library);
    config["languages"] = json!(["fr"]);
    private(&dir, "sources.json", &config.to_string())?;
    private(&dir, "plex.token", "private-test-token")?;
    Ok(())
}

fn selected() -> Vec<u8> {
    metadata(vec![item(
        "10",
        json!({"streamType":3,"codec":"srt","languageCode":"eng","selected":1,
            "id":81,"key":"/library/streams/81"}),
    )])
}

#[tokio::test]
#[ignore = "requires REELIGN_BIN pointing at a Linux desktop build plus FFmpeg"]
async fn library_retries_only_failed_lookups_across_worker_restarts() -> Test {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fixture(root).await?;
    let server = Server::serve(|_| vec![
        selected(), selected(), response("200 OK", SRT), response("503 Offline", ""),
        selected(), selected(), response("200 OK", SRT), ok(json!({"MediaContainer":{"size":1,"Stream":[{"streamType":3,"key":"temporary-offer"}]}})),
        selected(), selected(), response("410 Gone",""), ok(json!({"MediaContainer":{"size":0}})),
        selected(), selected(), response("200 OK", SRT),
    ]).await?;
    let app = boot(root.join("reelign"))
        .await
        .map_err(crate::Error::from)?;
    app.scope(async || {
        let catalog = execute(Command::Add(vec![root.join("TV"), root.join("Films")])).await?;
        assert_eq!(catalog.items.len(), 2);
        let film = catalog.items[0].editions[0].id;
        let tv = catalog.items[1].editions[0].id;
        let queue = |recheck| Command::Check {
            editions: vec![tv, film],
            recheck,
        };
        let again = || Command::Check {
            editions: vec![tv],
            recheck: true,
        };
        let failed = |edition: &crate::Edition| {
            let english = edition.outcome(Target::English);
            english.is_some_and(|r| matches!(r.gaps[..], [Gap::Search(_)]))
        };
        configure(root, &server.url, false)?;
        execute(queue(false)).await?;
        assert!(worker(root)?.status().await?.success());
        assert!(server.requests().is_empty());
        let local = inspect(film).await?.files;
        assert_eq!(local.len(), 1);
        assert_eq!(local[0].cues[0].text, r"{\i1}Local");
        assert!(
            execute(Command::List).await?.items[1].editions[0].results[0].verdict
                == Verdict::Missing
        );

        configure(root, &server.url, true)?;
        execute(queue(true)).await?;
        assert!(worker(root)?.status().await?.success());
        let catalog = execute(Command::List).await?;
        let edition = &catalog.items[1].editions[0];
        assert_eq!(edition.state, EditionState::Checked, "{edition:?}");
        assert!(matches!(edition.results[0].verdict, Verdict::Review(_)));
        assert!(failed(edition));
        assert!(
            edition
                .source_summary
                .as_ref()
                .is_some_and(|s| s.contains("Service unavailable") && s.contains("part 31"))
        );
        let preview = inspect(tv).await?.files;
        assert_eq!(preview[0].source, "Plex selection · eng #81");
        assert_eq!(preview[0].cues[0].original, 100..1200);
        assert_eq!(preview[0].cues[0].text, "<i>Here</i>");
        assert_eq!(inspect(film).await?.files, local);
        let retry =
            laravel::db::query!("SELECT source_retry FROM evidence WHERE edition_id = {tv}")
                .scalar::<Vec<u8>>()
                .await
                .map_err(crate::Error::from)?
                .ok_or("retry missing")?;
        assert!(!String::from_utf8(retry)?.contains("private-test-token"));
        execute(again()).await?;
        assert!(worker(root)?.status().await?.success());
        let catalog = execute(Command::List).await?;
        assert!(!failed(&catalog.items[1].editions[0]));
        assert!(matches!(
            catalog.items[1].editions[0].problems().next(),
            Some(Problem::Result(_, Verdict::Review(_)))
        ));
        let summary = catalog.items[1].editions[0]
            .source_summary
            .as_deref()
            .ok_or("no summary")?;
        assert!(summary.contains("1 listed") && !summary.contains("temporary-offer"));
        assert_eq!(inspect(tv).await?.files, preview);
        let requests = server.requests();
        // A retry reads the selection again, since it can change in Plex.
        assert_eq!(requests.len(), 8);
        assert!(
            [&requests[3], &requests[7]]
                .iter()
                .all(|s| s.starts_with("GET /library/metadata/10/subtitles?language=en&"))
        );

        execute(queue(true)).await?;
        assert!(worker(root)?.status().await?.success());
        let catalog = execute(Command::List).await?;
        let edition = &catalog.items[1].editions[0];
        assert!(failed(edition));
        assert!(
            edition
                .source_summary
                .as_ref()
                .is_some_and(|s| s.contains("expired"))
        );
        // Text from the last check outlives a source that stopped working.
        assert_eq!(inspect(tv).await?.files, preview);
        execute(again()).await?;
        assert!(worker(root)?.status().await?.success());
        assert!(matches!(
            execute(Command::List).await?.items[1].editions[0]
                .problems()
                .next(),
            Some(Problem::Result(_, Verdict::Review(_)))
        ));
        assert_eq!(inspect(tv).await?.files, preview);
        assert_eq!(server.requests().len(), 15);
        assert!(server.requests().iter().all(|s| s.starts_with("GET ")));
        Ok::<_, Box<dyn Error>>(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires REELIGN_BIN pointing at a Linux desktop build plus FFmpeg"]
async fn delayed_discovery_cannot_finish_a_canceled_or_changed_edition() -> Test {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fixture(root).await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
    let app = boot(root.join("reelign"))
        .await
        .map_err(crate::Error::from)?;
    configure(root, &url, true)?;
    app.scope(async || {
        let catalog = execute(Command::Add(vec![root.join("TV")])).await?;
        let id = catalog.items[0].editions[0].id;
        for cancel in [true, false] {
            execute(Command::Check {
                editions: vec![id],
                recheck: true,
            })
            .await?;
            let mut child = worker(root)?.spawn()?;
            let (mut socket, _) =
                tokio::time::timeout(std::time::Duration::from_secs(8), listener.accept())
                    .await??;
            if cancel {
                execute(Command::Targets(vec![Target::French])).await?;
            } else {
                fs::write(root.join("TV/Show.S02E04.fr.ass"), "changed")?;
            }
            let _ = socket.write_all(&metadata(vec![])).await;
            drop(socket);
            assert!(child.wait().await?.success());
            let check = execute(Command::List).await?;
            let result = &check.items[0].editions[0];
            assert!(
                !result.has_preview && result.source_summary.is_none() && result.results.is_empty()
            );
            if cancel {
                assert_eq!(result.state, EditionState::Idle);
            } else {
                assert_eq!(result.state, EditionState::Blocked);
                assert!(
                    result
                        .error
                        .as_ref()
                        .is_some_and(|e| e.contains("changed during"))
                );
            }
        }
        Ok::<_, Box<dyn Error>>(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires REELIGN_BIN pointing at a Linux desktop build plus FFmpeg"]
async fn a_partial_search_keeps_distinct_languages_even_for_identical_text() -> Test {
    for duplicate in [false, true] {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fixture(root).await?;
        let french = if duplicate {
            SRT.into()
        } else {
            SRT.replace("Here", "Ici")
        };
        fs::write(root.join("TV/Show.S02E04.fr.srt"), french)?;
        let server = Server::serve(|_| {
            vec![
                selected(),
                selected(),
                response("200 OK", SRT),
                response("503 Offline", ""),
                selected(),
                selected(),
                response("200 OK", SRT),
                ok(json!({"MediaContainer":{"size":0}})),
            ]
        })
        .await?;
        let app = boot(root.join("reelign"))
            .await
            .map_err(crate::Error::from)?;
        app.scope(async || {
            let catalog = execute(Command::Add(vec![root.join("TV")])).await?;
            let id = catalog.items[0].editions[0].id;
            let queue = || Command::Check {
                editions: vec![id],
                recheck: true,
            };
            execute(queue()).await?;
            assert!(worker(root)?.status().await?.success());
            assert!(
                execute(Command::List).await?.items[0].editions[0].results[0].verdict
                    == Verdict::Missing
            );
            configure(root, &server.url, true)?;
            execute(queue()).await?;
            assert!(worker(root)?.status().await?.success());
            let catalog = execute(Command::List).await?;
            let edition = &catalog.items[0].editions[0];
            assert_eq!(edition.state, EditionState::Checked);
            assert!(matches!(edition.results[0].verdict, Verdict::Review(_)));
            assert!(!edition.results[0].gaps.is_empty());
            assert!(
                edition.results[0]
                    .detail
                    .contains("Plex selection · eng #81")
            );
            let preview = inspect(id).await?.files;
            assert_eq!(preview.len(), 2);
            assert!(preview.iter().any(|p| p.source.contains(".fr.srt")));
            assert!(
                preview
                    .iter()
                    .any(|p| p.source.contains("Plex selection · eng #81"))
            );
            execute(queue()).await?;
            assert!(worker(root)?.status().await?.success());
            assert!(matches!(
                execute(Command::List).await?.items[0].editions[0]
                    .problems()
                    .next(),
                Some(Problem::Result(_, Verdict::Review(_)))
            ));
            assert_eq!(inspect(id).await?.files, preview);
            assert_eq!(server.requests().len(), 8);
            Ok::<_, Box<dyn Error>>(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires REELIGN_BIN pointing at a Linux desktop build plus FFmpeg"]
async fn a_failed_decode_keeps_finished_searches_for_the_retry() -> Test {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fixture(root).await?;
    let server = Server::serve(|_| {
        vec![
            selected(),
            selected(),
            response("200 OK", SRT),
            ok(json!({"MediaContainer":{"size":0}})),
            // A retry reads the selection again. The finished listing search stands.
            selected(),
            selected(),
            response("200 OK", SRT),
            selected(),
            selected(),
            response("200 OK", SRT),
            ok(json!({"MediaContainer":{"size":0}})),
            selected(),
            selected(),
            response("200 OK", SRT),
        ]
    })
    .await?;
    let app = boot(root.join("reelign"))
        .await
        .map_err(crate::Error::from)?;
    configure(root, &server.url, true)?;
    let shim = root.join("ffmpeg");
    fs::write(&shim, "#!/bin/sh\nexit 1\n")?;
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
    let mut paths = vec![root.to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").ok_or("missing PATH")?,
    ));
    let path = std::env::join_paths(paths)?;
    app.scope(async || {
        let catalog = execute(Command::Add(vec![root.join("TV")])).await?;
        let id = catalog.items[0].editions[0].id;
        let queue = |recheck| Command::Check {
            editions: vec![id],
            recheck,
        };
        execute(queue(false)).await?;
        assert!(worker(root)?.env("PATH", &path).status().await?.success());
        let blocked = execute(Command::List).await?;
        assert_eq!(blocked.items[0].editions[0].state, EditionState::Blocked);
        assert_eq!(server.requests().len(), 4);
        let unchecked = laravel::db::query!(
            "SELECT 1 FROM editions WHERE id = {id}
            AND results IS NULL AND audio IS NULL AND NOT has_preview AND has_source_retry"
        )
        .scalar::<i64>()
        .await
        .map_err(crate::Error::from)?;
        assert_eq!(unchecked, Some(1));
        execute(queue(false)).await?;
        assert!(worker(root)?.status().await?.success());
        assert!(matches!(
            execute(Command::List).await?.items[0].editions[0]
                .problems()
                .next(),
            Some(Problem::Result(_, Verdict::Review(_)))
        ));
        assert_eq!(inspect(id).await?.files[0].cues[0].text, "<i>Here</i>");
        assert_eq!(server.requests().len(), 7);
        let previous = inspect(id).await?.files;
        fs::write(
            root.join("TV/Show.S02E04.fr.srt"),
            SRT.replace("Here", "Ici"),
        )?;
        execute(queue(true)).await?;
        assert!(worker(root)?.env("PATH", &path).status().await?.success());
        let retry = execute(Command::List).await?;
        assert_eq!(retry.items[0].editions[0].state, EditionState::Blocked);
        assert_eq!(inspect(id).await?.files, previous);
        assert_eq!(server.requests().len(), 11);
        execute(queue(false)).await?;
        assert!(worker(root)?.status().await?.success());
        assert_eq!(inspect(id).await?.files.len(), 2);
        assert_eq!(server.requests().len(), 14);
        Ok::<_, Box<dyn Error>>(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires REELIGN_BIN pointing at a Linux desktop build plus FFmpeg"]
async fn a_check_that_lost_its_claim_leaves_the_stored_texts() -> Test {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fixture(root).await?;
    let search = || {
        let nothing = ok(json!({"MediaContainer":{"size":0}}));
        [selected(), selected(), response("200 OK", SRT), nothing]
    };
    let server = Server::serve(|_| [search(), search(), search()].concat()).await?;
    let app = boot(root.join("reelign"))
        .await
        .map_err(crate::Error::from)?;
    configure(root, &server.url, true)?;
    let shim = root.join("ffmpeg");
    fs::write(&shim, "#!/bin/sh\nexit 1\n")?;
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
    let path = std::env::var_os("PATH").ok_or("missing PATH")?;
    let broken = std::iter::once(root.to_path_buf()).chain(std::env::split_paths(&path));
    let broken = std::env::join_paths(broken)?;
    app.scope(async || {
        let catalog = execute(Command::Add(vec![root.join("TV")])).await?;
        let check = || Command::Check {
            editions: vec![catalog.items[0].editions[0].id],
            recheck: true,
        };
        let stored = async || {
            laravel::db::query!("SELECT hex(previews) || hex(source_retry) FROM evidence")
                .scalar::<String>()
                .await
                .map_err(crate::Error::from)
        };
        execute(check()).await?;
        assert!(worker(root)?.status().await?.success());
        let before = stored().await?;
        assert!(before.is_some());
        // Nothing a check reports counts any more, as if another request had come first.
        laravel::db::query!(
            "CREATE TRIGGER outdated BEFORE UPDATE OF state ON editions
            WHEN NEW.state IN ('done', 'blocked') BEGIN SELECT RAISE(IGNORE); END"
        )
        .statement()
        .await
        .map_err(crate::Error::from)?;
        let more = SRT.replace("Here", "Ici");
        fs::write(root.join("TV/Show.S02E04.fr.srt"), more)?;
        execute(check()).await?;
        // The second one also fails to decode the video.
        for (path, requests) in [(path, 8), (broken, 12)] {
            assert!(worker(root)?.env("PATH", path).status().await?.success());
            assert_eq!(server.requests().len(), requests);
            assert_eq!(stored().await?, before);
        }
        Ok::<_, Box<dyn Error>>(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires REELIGN_BIN, FFmpeg, Python 3 and espeak-ng"]
async fn retained_cues_never_authorize_publication_after_decode_and_lookup_failures() -> Test {
    use crate::{Proposal, Save, SaveState};
    use laravel::db;
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    spoken::copy_into(root)?;
    let media = root.join("TV");
    fs::create_dir_all(media.join("Subs"))?;
    let video = media.join("Show.S02E04.mkv");
    fs::copy(root.join("Show.S01E02.mp4"), &video)?;
    let source = media.join("Subs/Show.S02E04.en.srt");
    fs::copy(root.join("late.srt"), &source)?;
    let output = video.with_extension("en.srt");
    let server = Server::serve(|_| {
        vec![
            selected(),
            selected(),
            response("200 OK", SRT),
            response("503 Offline", ""),
            selected(),
            selected(),
            response("200 OK", SRT),
            response("503 Offline", ""),
            selected(),
            selected(),
            response("200 OK", SRT),
            ok(json!({"MediaContainer":{"size":0}})),
        ]
    })
    .await?;
    let dir = root.join("reelign");
    let app = boot(dir.clone()).await.map_err(crate::Error::from)?;
    let export = |approval| {
        Command::Publish(vec![crate::Fix {
            approval,
            target: Target::English,
            save: Save::Export,
            shift_ms: 0,
        }])
    };
    let (id, old) = app
        .scope(async || {
            let added = execute(Command::Add(vec![media.clone()])).await?;
            let id = added.items[0].editions[0].id;
            let queue = || Command::Check {
                editions: vec![id],
                recheck: true,
            };
            execute(queue()).await?;
            assert!(worker(root)?.status().await?.success());
            let before = inspect(id).await?.files.remove(0);
            assert_eq!(before.proposal, Proposal::Offset);
            let old = before.approval.ok_or("expected a reviewed offset")?;
            fs::copy(root.join("cut.srt"), &source)?;
            configure(root, &server.url, true)?;
            let shim = root.join("ffmpeg");
            fs::write(&shim, "#!/bin/sh\nexit 1\n")?;
            fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
            let path = std::env::join_paths(std::iter::once(root.to_owned()).chain(
                std::env::split_paths(&std::env::var_os("PATH").ok_or("missing PATH")?),
            ))?;
            let mut stamp = None;
            for decode in [false, true] {
                execute(queue()).await?;
                let mut process = worker(root)?;
                if !decode {
                    process.env("PATH", &path);
                }
                assert!(process.status().await?.success());
                let current = execute(Command::List).await?;
                let entry = &current.items[0].editions[0];
                assert_eq!(entry.current, decode);
                let row = db::query!("SELECT fingerprint FROM editions WHERE id={id}")
                    .select_one()
                    .await
                    .map_err(crate::Error::from)?
                    .ok_or("missing edition")?;
                let now = row
                    .try_get::<Vec<u8>>("fingerprint")
                    .map_err(crate::Error::from)?;
                if let Some(previous) = stamp {
                    assert_eq!(previous, now);
                }
                stamp = Some(now);
                let held = inspect(id).await?.files;
                if decode {
                    assert!(held.iter().all(|file| file.cues != before.cues));
                } else {
                    assert_eq!(entry.state, EditionState::Blocked);
                    assert_eq!(held[0].cues, before.cues);
                    assert!(held.iter().all(|file| file.approval.is_none()));
                }
                assert!(execute(export(old)).await.is_err());
                assert!(!output.exists());
            }
            execute(queue()).await?;
            assert!(worker(root)?.status().await?.success());
            assert!(matches!(
                execute(Command::List).await?.items[0].editions[0]
                    .problems()
                    .next(),
                Some(Problem::Result(_, Verdict::Fix(_)))
            ));
            assert!(execute(export(old)).await.is_err());
            Ok::<_, Box<dyn Error>>((id, old))
        })
        .await?;
    drop(app);
    let reboot = boot(dir).await.map_err(crate::Error::from)?;
    reboot
        .scope(async || {
            let current = execute(Command::List).await?;
            assert!(current.items[0].editions[0].publications.is_empty());
            assert!(!output.exists());
            assert!(execute(export(old)).await.is_err());
            let files = inspect(id).await?.files;
            let cut = files
                .iter()
                .find(|p| p.proposal == Proposal::Matched)
                .ok_or("missing fix")?;
            assert!(files.iter().any(|p| p.source.contains("Plex selection")
                && p.approval.is_none()
                && p.origin.path().is_none()));
            let reviewed = cut.approval.ok_or("missing explicit review action")?;
            let saved = execute(export(reviewed)).await?;
            let publication = &saved.items[0].editions[0].publications[0];
            assert_eq!(publication.state, SaveState::Exported);
            let parsed = reelign_core::parse_srt(&fs::read_to_string(&publication.path)?)?;
            let truth: Vec<(u32, u32)> =
                serde_json::from_slice(&fs::read(root.join("times.json"))?)?;
            assert_eq!(parsed.len(), truth.len());
            for ((actual, expected), (start, end)) in parsed.iter().zip(&cut.cues).zip(truth) {
                assert!(close(&actual.timing, start, end), "{actual:?}");
                assert_eq!(actual.text, expected.text);
            }
            assert_eq!(execute(export(reviewed)).await?, saved);
            execute(Command::Undo(vec![publication.id])).await?;
            assert!(!output.exists() && !publication.path.exists());
            assert_eq!(fs::read(&source)?, fs::read(root.join("cut.srt"))?);
            assert_eq!(server.requests().len(), 12);
            Ok::<_, Box<dyn Error>>(())
        })
        .await
}

/// Speech tells the time to about a twentieth of a second.
pub(super) fn about(verdict: Verdict) -> Verdict {
    match verdict {
        Verdict::Fix(crate::Change::Shift(ms)) => {
            Verdict::Fix(crate::Change::Shift((ms - 50) / 100 * 100))
        }
        other => other,
    }
}

pub(super) fn close(time: &std::ops::Range<u32>, start: u32, end: u32) -> bool {
    time.start.abs_diff(start) <= 100 && time.end.abs_diff(end) <= 100
}

pub(super) fn spoken_episode(root: &Path) -> Result<(PathBuf, PathBuf), Box<dyn Error>> {
    spoken::copy_into(root)?;
    let media = root.join("TV");
    fs::create_dir(&media)?;
    let video = media.join("Show.S02E04.mp4");
    fs::copy(root.join("Show.S01E02.mp4"), &video)?;
    Ok((media, video))
}

#[tokio::test]
#[ignore = "requires FFmpeg, Python 3 and eSpeak NG"]
async fn a_download_can_be_saved_from_the_current_check_even_if_another_source_failed() -> Test {
    use crate::{Proposal, Save, catalog::run_pending};
    let data = tempfile::tempdir()?;
    let root = data.path();
    let (media, video) = spoken_episode(root)?;
    let late = fs::read(root.join("late.srt"))?;
    let mixed = video.with_extension("ru.en.srt");
    fs::write(&mixed, &late)?;
    let truth: Vec<(u32, u32)> = serde_json::from_slice(&fs::read(root.join("times.json"))?)?;
    let server = Server::serve(|url| {
        vec![
            open_hit(),
            ok(json!({"link":format!("{url}ticket"), "file_name":"Show.S02E04.en.srt"})),
            response("200 OK", &late),
            response("503 Offline", ""),
            ok(json!({"status":true, "results":[], "subtitles":[]})),
        ]
    })
    .await?;
    let sources = Arc::new(LibrarySources {
        automatic: true,
        sources: Ok(Some(
            server.sources(json!({"opensubtitles":true,"subdl":true}))?,
        )),
        revision: Default::default(),
        discovery: Default::default(),
    });
    let output = video.with_extension("en.srt");
    let app = boot(root.join("reelign"))
        .await
        .map_err(crate::Error::from)?;
    app.scope(async || {
        let list = execute(Command::Add(vec![media])).await?;
        let id = list.items[0].editions[0].id;
        let queue = || Command::Check {
            editions: vec![id],
            recheck: true,
        };
        let save = |approval| {
            Command::Publish(vec![crate::Fix {
                approval,
                target: Target::English,
                save: Save::BesideVideo,
                shift_ms: 0,
            }])
        };
        execute(queue()).await?;
        run_pending(sources.clone()).await?;
        let partial = inspect(id).await?.files;
        let found = partial.iter().find(|file| file.downloaded());
        let early = found.and_then(|f| f.approval).ok_or("missing download")?;
        let list = execute(save(early)).await?;
        let edition = &list.items[0].editions[0];
        let result = edition.outcome(Target::English).ok_or("missing result")?;
        assert!(matches!(result.gaps[..], [Gap::Search(_)]));
        assert_eq!(edition.publications[0].path, output);
        execute(Command::Undo(vec![edition.publications[0].id])).await?;
        assert!(!output.exists());
        assert_eq!(result.taken, [false; 2]);
        // Something else has the usual name by the time of the next check.
        std::os::unix::fs::symlink("elsewhere", &output)?;
        execute(queue()).await?;
        assert!(execute(save(early)).await.is_err());
        run_pending(sources).await?;
        assert!(execute(save(early)).await.is_err());
        assert_eq!(server.requests().len(), 5);
        let list = execute(Command::List).await?;
        let result = list.items[0].editions[0]
            .outcome(Target::English)
            .ok_or("missing English result")?;
        assert!(result.downloaded && result.gaps.is_empty());
        assert_eq!(result.taken, [true, false]);
        let files = inspect(id).await?.files;
        assert_eq!(files.len(), 2);
        let local = files
            .iter()
            .find(|f| f.origin.path() == Some(mixed.as_path()))
            .ok_or("missing mixed-language file")?;
        assert!(local.approval.is_none());
        let file = &files[result.files[0]];
        assert!(file.downloaded());
        assert_eq!(file.proposal, Proposal::Offset);
        let approval = file.approval.ok_or("missing checked file")?;
        assert!(!output.exists());
        execute(save(approval)).await?;
        let second = video.with_extension("reelign.en.srt");
        let actual = reelign_core::parse_srt(&fs::read_to_string(second)?)?;
        assert_eq!(fs::read(&mixed)?, late);
        assert_eq!(actual.len(), truth.len());
        for (index, (cue, (a, b))) in actual.iter().zip(truth).enumerate() {
            assert!(close(&cue.timing, a, b), "{cue:?}");
            assert_eq!(cue.text, format!("Line {}\n对白", index + 1));
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires the Linux desktop worker, FFmpeg, Python 3 and eSpeak NG"]
async fn one_line_out_of_step_does_not_keep_a_file_from_its_fix() -> Test {
    use crate::{Change, Doubt, export::time};
    use laravel::db;

    let area = tempfile::tempdir()?;
    let root = area.path();
    let (media, video) = spoken_episode(root)?;
    let truth: Vec<[u32; 2]> = serde_json::from_slice(&fs::read(root.join("times.json"))?)?;
    let source = video.with_extension("en.srt");
    let app = boot(root.join("reelign"))
        .await
        .map_err(crate::Error::from)?;
    app.scope(async || {
        let catalog = execute(Command::Add(vec![media])).await?;
        let id = catalog.items[0].editions[0].id;
        for (delay, edit) in [(0, 0), (0, 120), (1500, 0), (1500, 120)] {
            let mut text = String::new();
            for (i, [start, end]) in truth.iter().enumerate() {
                let shift = delay + if i == 27 { edit } else { 0 };
                text.push_str(&format!(
                    "{}\n{} --> {}\nLine {}\n\n",
                    i + 1,
                    time(start + shift),
                    time(end + shift),
                    i + 1
                ));
            }
            fs::write(&source, &text)?;
            for ambiguous in [false, true] {
                db::query!("UPDATE editions SET ambiguous={ambiguous} WHERE id={id}")
                    .update()
                    .await
                    .map_err(crate::Error::from)?;
                execute(Command::Check {
                    editions: vec![id],
                    recheck: true,
                })
                .await?;
                assert!(worker(root)?.status().await?.success());
                let catalog = execute(Command::List).await?;
                let edition = &catalog.items[0].editions[0];
                let preview = inspect(id).await?.files.remove(0);
                let verdict = edition
                    .outcome(Target::English)
                    .ok_or("missing verdict")?
                    .verdict;
                if delay == 0 {
                    assert_eq!(verdict, Verdict::InSync);
                } else if ambiguous {
                    assert_eq!(verdict, Verdict::Review(Doubt::Identity));
                } else {
                    let Verdict::Fix(Change::Shift(ms)) = verdict else {
                        return Err(format!("{verdict:?}").into());
                    };
                    assert!(ms.abs_diff(-1500) <= 100, "{ms}");
                }
                assert_eq!(
                    edition.problems().count(),
                    usize::from(verdict != Verdict::InSync)
                );
                assert_eq!(preview.approval.is_some(), !ambiguous && delay != 0);
                assert!(edition.publications.is_empty());
                assert_eq!(fs::read_to_string(&source)?, text);
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires FFmpeg, Python 3 and eSpeak NG"]
async fn a_new_language_keeps_the_fix_that_was_found_when_no_downloads_are_left() -> Test {
    use crate::catalog::run_pending;
    let data = tempfile::tempdir()?;
    let root = data.path();
    let (media, _) = spoken_episode(root)?;
    let late = fs::read(root.join("late.srt"))?;
    let server = Server::serve(|url| {
        vec![
            open_hit(),
            ok(json!({"link":format!("{url}ticket"), "file_name":"Show.S02E04.en.srt"})),
            response("200 OK", &late),
            open_hit(),
            open_file("fr", 43),
            response("406 Not Acceptable", ""),
        ]
    })
    .await?;
    let sources = Arc::new(LibrarySources {
        automatic: true,
        sources: Ok(Some(server.sources(json!({"opensubtitles":true}))?)),
        revision: Default::default(),
        discovery: Default::default(),
    });
    let app = boot(root.join("reelign"))
        .await
        .map_err(crate::Error::from)?;
    app.scope(async || {
        let list = execute(Command::Add(vec![media])).await?;
        let id = list.items[0].editions[0].id;
        for targets in [vec![Target::English], vec![Target::English, Target::French]] {
            execute(Command::Targets(targets)).await?;
            execute(Command::Check {
                editions: vec![id],
                recheck: false,
            })
            .await?;
            run_pending(sources.clone()).await?;
            let list = execute(Command::List).await?;
            let english = &list.items[0].editions[0].results[0];
            assert_eq!(
                about(english.verdict),
                Verdict::Fix(crate::Change::Shift(-2700))
            );
            assert!(english.downloaded && english.gaps.is_empty());
        }
        let list = execute(Command::List).await?;
        let french = &list.items[0].editions[0].results[1];
        assert!(matches!(french.gaps[..], [Gap::Search(_)]));
        assert_eq!(server.requests().len(), 6);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires FFmpeg, Python 3 and eSpeak NG"]
async fn a_stored_download_is_used_again_until_an_update_changes_the_checks() -> Test {
    use crate::catalog::{refresh_version, run_pending};
    let data = tempfile::tempdir()?;
    let root = data.path();
    let (media, _) = spoken_episode(root)?;
    let late = fs::read(root.join("late.srt"))?;
    let server = Server::serve(|url| {
        let file = || {
            let ticket = json!({"link":format!("{url}ticket"), "file_name":"Show.S02E04.en.srt"});
            [ok(ticket), response("200 OK", &late)]
        };
        let [first, again] = [file(), file()];
        let mut replies = vec![open_hit()];
        replies.extend(first);
        replies.extend([open_hit(), open_hit()]);
        replies.extend(again);
        replies
    })
    .await?;
    let sources = Arc::new(LibrarySources {
        automatic: true,
        sources: Ok(Some(server.sources(json!({"opensubtitles":true}))?)),
        revision: Default::default(),
        discovery: Default::default(),
    });
    let app = boot(root.join("reelign"))
        .await
        .map_err(crate::Error::from)?;
    app.scope(async || {
        let list = execute(Command::Add(vec![media])).await?;
        let id = list.items[0].editions[0].id;
        let check = || Command::Check {
            editions: vec![id],
            recheck: true,
        };
        for (update, requests) in [(false, 3), (false, 4), (true, 7)] {
            if update {
                laravel::db::query!("UPDATE preferences SET check_version = 1000")
                    .update()
                    .await
                    .map_err(crate::Error::from)?;
                refresh_version().await.map_err(crate::Error::from)?;
            }
            execute(check()).await?;
            run_pending(sources.clone()).await?;
            let list = execute(Command::List).await?;
            assert!(list.items[0].editions[0].results[0].downloaded);
            assert_eq!(server.requests().len(), requests);
            assert!(!inspect(id).await?.speech.is_empty());
        }
        // A check that finds nothing leaves nothing to open or to use again.
        execute(check()).await?;
        run_pending(Arc::new(LibrarySources {
            automatic: false,
            sources: Ok(None),
            revision: Default::default(),
            discovery: Default::default(),
        }))
        .await?;
        assert!(inspect(id).await.is_err());
        let kept =
            laravel::db::query!("SELECT 1 FROM editions WHERE has_preview OR has_source_retry");
        let kept = kept.scalar::<i64>().await.map_err(crate::Error::from)?;
        assert!(kept.is_none());
        Ok(())
    })
    .await
}

#[test]
fn downloads_in_older_encodings_keep_their_characters() -> Test {
    let line = "你說什麼？我們還沒準備好，他們都在外面等你。";
    let text = format!("1\n00:00:01,000 --> 00:00:02,000\n{line}\n");
    for encoding in [encoding_rs::GBK, encoding_rs::BIG5] {
        let bytes = encoding.encode(&text).0.into_owned();
        let Outcome::Track(track) = Track::read("Film.srt", "42".into(), "zh-cn", bytes)? else {
            panic!("missing track")
        };
        assert_eq!(track.text, text);
        // The provider said Simplified.
        assert_eq!(track.reading().rank(Target::Traditional), Some(0));
        assert_eq!(track.reading().rank(Target::Simplified), None);
        // So did the file name, and the text settles it.
        let bytes = encoding.encode(&text).0.into_owned();
        let Outcome::Track(track) = Track::read("Film.cht.srt", "42".into(), "zh-cn", bytes)?
        else {
            panic!("missing track")
        };
        assert!(!track.language_conflict);
    }
    let french = encoding_rs::WINDOWS_1252.encode("1\n00:00:01,000 --> 00:00:02,000\nOù ?\n");
    let read = Track::read("Film.srt", "42".into(), "fr", french.0.into_owned());
    assert!(matches!(read, Err(Failure::UnknownEncoding)));
    Ok(())
}

#[test]
fn a_region_or_role_does_not_hide_a_conflicting_provider_language() -> Test {
    for (tag, language, target) in [
        ("pt.BR", "pt", Target::Portuguese),
        ("fr.CA", "fr", Target::French),
        ("pt.BR.dub", "pt", Target::Portuguese),
        ("fr.CA.foreign.SDH", "fr", Target::French),
    ] {
        let name = format!("Show.S02E04.{tag}.srt");
        for declared in ["en", language] {
            let Outcome::Track(track) =
                Track::read(&name, "42".into(), declared, SRT.as_bytes().to_vec())?
            else {
                panic!("missing track")
            };
            assert_eq!(track.language_conflict, declared != language);
            let hint = if declared == language {
                Hint::Tagged(target)
            } else {
                Hint::Other
            };
            assert_eq!(track.hint(), hint, "{name}");
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a Linux worker, FFmpeg, Python 3 and eSpeak NG"]
async fn equivalent_and_conflicting_provider_languages_preserve_the_local_fix() -> Test {
    use crate::{Proposal, catalog::run_pending};
    let data = tempfile::tempdir()?;
    let root = data.path();
    let (media, video) = spoken_episode(root)?;
    let local = video.with_extension("srt");
    let english = fs::read_to_string(root.join("late.srt"))?.replace("\n对白", "");
    fs::write(&local, &english)?;
    let foreign = english.replace("Line", "Ligne");
    let suffixes = ["en", "pt.BR.dub", "fr.CA.foreign.HI"];
    let server = Server::serve(|url| {
        let mut responses = vec![];
        for (id, suffix) in (42..).zip(suffixes) {
            responses.push(open_file("en", id));
            responses.push(ok(json!({
                "link": format!("{url}ticket"),
                "file_name": format!("Show.S02E04.{suffix}.srt"),
            })));
            let text = if suffix == "en" { &english } else { &foreign };
            responses.push(response("200 OK", text.as_bytes()));
        }
        responses
    })
    .await?;
    let sources = Arc::new(LibrarySources {
        automatic: true,
        sources: Ok(Some(server.sources(json!({"opensubtitles":true}))?)),
        revision: Default::default(),
        discovery: Default::default(),
    });
    let app = boot(root.join("reelign"))
        .await
        .map_err(crate::Error::from)?;
    app.scope(async || {
        let list = execute(Command::Add(vec![media])).await?;
        let id = list.items[0].editions[0].id;
        for suffix in suffixes {
            execute(Command::Check {
                editions: vec![id],
                recheck: true,
            })
            .await?;
            run_pending(sources.clone()).await?;
            let list = execute(Command::List).await?;
            let outcome = list.items[0].editions[0]
                .outcome(Target::English)
                .ok_or("missing result")?;
            assert_eq!(
                about(outcome.verdict),
                Verdict::Fix(crate::Change::Shift(-2700)),
                "{suffix}"
            );
            assert!(!outcome.downloaded);
            let files = inspect(id).await?.files;
            let selected = &files[outcome.files[0]];
            assert_eq!(selected.origin.path(), Some(local.as_path()));
            assert!(selected.approval.is_some());
            if suffix == "en" {
                assert_eq!(files.len(), 1);
                assert!(selected.source.contains("OpenSubtitles"));
                continue;
            }
            assert_eq!(files.len(), 2);
            let conflict = files
                .iter()
                .find(|f| f.source.contains("Language tags disagree"))
                .ok_or("missing conflict")?;
            assert_eq!(conflict.proposal, Proposal::Inspect);
            assert!(conflict.approval.is_none());
            assert!(conflict.cues[0].text.starts_with("Ligne"));
        }
        assert_eq!(server.requests().len(), suffixes.len() * 3);
        let files = inspect(id).await?.files;
        let approval = files
            .iter()
            .find_map(|f| f.approval)
            .ok_or("missing local fix")?;
        execute(Command::Publish(vec![crate::Fix {
            approval,
            target: Target::English,
            save: crate::Save::BesideVideo,
            shift_ms: 0,
        }]))
        .await?;
        let saved = fs::read_to_string(video.with_extension("en.srt"))?;
        assert!(saved.contains("Line 1\n") && !saved.contains("Ligne"));
        assert_eq!(fs::read_to_string(local)?, english);
        Ok(())
    })
    .await
}
