use super::*;
use crate::{
    Command, EditionState, Target, Verdict, boot,
    catalog::{execute, inspect},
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
        ok(json!({"MediaContainer":{"size":1,"Stream":[{"streamType":3,"key":"temporary-offer"}]}})),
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
        configure(root, &server.url, false)?;
        execute(queue(false)).await?;
        assert!(worker(root)?.status().await?.success());
        assert!(server.requests().is_empty());
        let local = inspect(film).await?;
        assert_eq!(local.len(), 1);
        assert_eq!(local[0].cues[0].text, r"{\i1}Local");
        assert!(execute(Command::List).await?.items[1].missing());

        configure(root, &server.url, true)?;
        execute(queue(true)).await?;
        assert!(worker(root)?.status().await?.success());
        let catalog = execute(Command::List).await?;
        let edition = &catalog.items[1].editions[0];
        assert_eq!(edition.state, EditionState::Blocked, "{edition:?}");
        assert_eq!(edition.results[0].verdict, Verdict::Review);
        assert!(
            edition
                .source_summary
                .as_ref()
                .is_some_and(|s| s.contains("Service unavailable") && s.contains("part 31"))
        );
        let preview = inspect(tv).await?;
        assert_eq!(preview[0].source, "Plex selection · eng #81");
        assert_eq!(preview[0].cues[0].original, 100..1200);
        assert_eq!(preview[0].cues[0].text, "<i>Here</i>");
        assert_eq!(inspect(film).await?, local);
        let retry = laravel::db::query!("SELECT source_retry FROM editions WHERE id = {tv}")
            .scalar::<Vec<u8>>()
            .await
            .map_err(crate::Error::from)?
            .ok_or("retry missing")?;
        assert!(!String::from_utf8(retry)?.contains("private-test-token"));
        execute(queue(false)).await?;
        assert!(worker(root)?.status().await?.success());
        let catalog = execute(Command::List).await?;
        assert!(catalog.items[1].review());
        let summary = catalog.items[1].editions[0]
            .source_summary
            .as_deref()
            .ok_or("no summary")?;
        assert!(summary.contains("1 listed") && !summary.contains("temporary-offer"));
        assert_eq!(inspect(tv).await?, preview);
        let requests = server.requests();
        assert_eq!(requests.len(), 5);
        assert!(
            requests[3..]
                .iter()
                .all(|s| s.starts_with("GET /library/metadata/10/subtitles?language=en&"))
        );

        execute(queue(true)).await?;
        assert!(worker(root)?.status().await?.success());
        let catalog = execute(Command::List).await?;
        let edition = &catalog.items[1].editions[0];
        assert_eq!(edition.state, EditionState::Blocked);
        assert!(
            edition
                .source_summary
                .as_ref()
                .is_some_and(|s| s.contains("expired"))
        );
        assert_eq!(inspect(tv).await?, preview);
        execute(queue(false)).await?;
        assert!(worker(root)?.status().await?.success());
        assert!(execute(Command::List).await?.items[1].review());
        assert_eq!(inspect(tv).await?, preview);
        assert_eq!(server.requests().len(), 12);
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
async fn a_partial_search_keeps_new_cues_and_all_tags_for_duplicate_text() -> Test {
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
            assert!(execute(Command::List).await?.items[0].missing());
            configure(root, &server.url, true)?;
            execute(queue()).await?;
            assert!(worker(root)?.status().await?.success());
            let catalog = execute(Command::List).await?;
            let edition = &catalog.items[0].editions[0];
            assert_eq!(edition.state, EditionState::Blocked);
            assert_eq!(edition.results[0].verdict, Verdict::Review);
            assert!(
                edition.results[0]
                    .detail
                    .contains("Plex selection · eng #81")
            );
            let preview = inspect(id).await?;
            assert_eq!(preview.len(), if duplicate { 1 } else { 2 });
            assert!(preview.iter().any(|p| p.source.contains(".fr.srt")));
            assert!(
                preview
                    .iter()
                    .any(|p| p.source.contains("Plex selection · eng #81"))
            );
            execute(queue()).await?;
            assert!(worker(root)?.status().await?.success());
            assert!(execute(Command::List).await?.items[0].review());
            assert_eq!(inspect(id).await?, preview);
            assert_eq!(server.requests().len(), 5);
            Ok::<_, Box<dyn Error>>(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires REELIGN_BIN pointing at a Linux desktop build plus FFmpeg"]
async fn a_failed_decode_can_reuse_downloaded_text_on_retry() -> Test {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fixture(root).await?;
    let server = Server::serve(|_| {
        vec![
            selected(),
            selected(),
            response("200 OK", SRT),
            ok(json!({"MediaContainer":{"size":0}})),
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
            AND results IS NULL AND audio IS NULL AND previews IS NULL AND source_retry IS NOT NULL"
        )
        .scalar::<i64>()
        .await
        .map_err(crate::Error::from)?;
        assert_eq!(unchecked, Some(1));
        execute(queue(false)).await?;
        assert!(worker(root)?.status().await?.success());
        assert!(execute(Command::List).await?.items[0].review());
        assert_eq!(inspect(id).await?[0].cues[0].text, "<i>Here</i>");
        assert_eq!(server.requests().len(), 4);
        let previous = inspect(id).await?;
        fs::write(
            root.join("TV/Show.S02E04.fr.srt"),
            SRT.replace("Here", "Ici"),
        )?;
        execute(queue(true)).await?;
        assert!(worker(root)?.env("PATH", &path).status().await?.success());
        let retry = execute(Command::List).await?;
        assert_eq!(retry.items[0].editions[0].state, EditionState::Blocked);
        assert_eq!(inspect(id).await?, previous);
        assert_eq!(server.requests().len(), 8);
        execute(queue(false)).await?;
        assert!(worker(root)?.status().await?.success());
        assert_eq!(inspect(id).await?.len(), 2);
        assert_eq!(server.requests().len(), 8);
        Ok::<_, Box<dyn Error>>(())
    })
    .await
}
