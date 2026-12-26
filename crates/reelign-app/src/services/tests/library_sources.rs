use super::*;

#[test]
#[ignore = "requires ffmpeg and ffprobe"]
fn manual_search_uses_the_requested_languages_and_retries_only_failures() -> Test {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("Show.S02E04.mkv");
    assert!(
        std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=s=16x16:r=1:d=1"
            ])
            .args([
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=8000:cl=mono:d=1",
                "-c:v",
                "mpeg4",
                "-c:a",
                "pcm_s16le"
            ])
            .arg(&path)
            .status()?
            .success()
    );
    let backend = crate::Backend::start_in(dir.path().join("catalog"))?;
    let rt = &backend.runtime;
    let server = rt.block_on(Server::serve(|_| {
        let empty = ok(json!({"data":[]}));
        let mut replies = vec![empty.clone(); 4];
        replies.extend([response("503 Offline", ""), empty]);
        replies
    }))?;
    backend
        .video_sources
        .inject(server.sources(json!({"opensubtitles":true}))?);
    let video = rt.block_on(backend.open_video(path))?;
    assert!(server.requests().is_empty());
    let search = |targets: &[Target], previous, expected: &[&str]| {
        let start = server.requests().len();
        let result = rt.block_on(backend.search_sources(video.clone(), previous, targets))?;
        let requests = server.requests();
        let sent = &requests[start..];
        assert_eq!(sent.len(), expected.len());
        for (request, language) in sent.iter().zip(expected) {
            assert!(request.contains(&format!("&languages={language}&")));
        }
        Ok::<_, String>(result)
    };
    search(&[], None, &["en"])?;
    let defaults = &[Target::French, Target::Spanish];
    search(defaults, None, &["es", "fr"])?;
    backend
        .video_sources
        .inject(server.sources(json!({"opensubtitles":true, "languages":["it"]}))?);
    search(defaults, None, &["it"])?;
    let first = search(defaults, None, &["it"])?;
    assert!(first.retryable());
    if let Ok(Some(sources)) = backend.video_sources.current().1.as_ref() {
        silence::pause(&sources.providers.cooldowns[0], Instant::now());
    }
    let retry = search(defaults, Some(Arc::new(first)), &["it"])?;
    assert!(!retry.retryable());
    Ok(())
}

#[tokio::test]
async fn simultaneous_library_searches_honor_the_first_rate_limit() -> Test {
    let server = Server::serve(|_| {
        vec![
            response("429 Slow down\r\nRetry-After: 60", ""),
            ok(json!({"data":[]})),
        ]
    })
    .await?;
    let library = LibrarySources {
        automatic: true,
        sources: Ok(Some(server.sources(json!({"opensubtitles":true}))?)),
        revision: Default::default(),
        discovery: Default::default(),
    };
    let languages = BTreeSet::from(["en".into()]);
    let query = lookup();
    let search = || async {
        library
            .admit(Path::new(FILE), Some(&query), None)
            .await
            .run(&languages, [0; 32], None)
            .await
    };
    let (first, second) = tokio::join!(search(), search());
    for report in [first, second] {
        assert!(matches!(
            report.attempts[0].result,
            Err(Failure::Throttled(_))
        ));
    }
    assert_eq!(server.requests().len(), 1);
    Ok(())
}

#[tokio::test]
async fn library_cache_observes_cooldowns_targets_and_settings_revisions() -> Test {
    let server = Server::serve(|_| {
        vec![
            response("429 Slow down\r\nRetry-After: 60", ""),
            ok(json!({"status":true,"results":[],"subtitles":[]})),
            ok(json!({"data":[]})),
            ok(json!({"status":true,"results":[],"subtitles":[]})),
        ]
    })
    .await?;
    let library = |version| -> Result<LibrarySources, Box<dyn Error>> {
        let sources = server.sources(json!({"opensubtitles":true,"subdl":true}))?;
        Ok(LibrarySources {
            automatic: true,
            sources: Ok(Some(sources)),
            revision: [Some((1, version, 0)); 4],
            discovery: Default::default(),
        })
    };
    let languages = BTreeSet::from(["fr".into()]);
    let first = library(1)?
        .admit(Path::new(FILE), Some(&lookup()), None)
        .await
        .run(&languages, [0; 32], None)
        .await;
    let saved = serde_json::to_vec(&first)?;
    for version in [1, 2] {
        let report = library(version)?
            .admit(Path::new(FILE), Some(&lookup()), None)
            .await
            .run(&languages, [0; 32], Some(&saved))
            .await;
        assert_eq!(report.attempts.len(), 2);
        assert_eq!(report.attempts[0].result.is_err(), version == 1);
        assert_eq!(server.requests().len(), (version * 2) as usize);
    }
    assert!(
        server
            .requests()
            .iter()
            .all(|r| r.to_lowercase().contains("languages=fr"))
    );
    Ok(())
}

#[test]
fn a_disabled_library_does_not_depend_on_single_video_settings() -> Test {
    let dir = tempfile::tempdir()?;
    for library in [false, true] {
        let settings = json!({"library":library, "plex":{"typo":"bad"}});
        private(dir.path(), "sources.json", &settings.to_string())?;
        assert!(Sources::load(dir.path()).is_err());
        let sources = LibrarySources::load(dir.path());
        assert_eq!(sources.automatic, library);
    }
    Ok(())
}

#[tokio::test]
async fn library_rechecks_a_listing_without_repeating_completed_provider_searches() -> Test {
    let selected = || metadata(vec![item("10", json!({"streamType":1}))]);
    let server = Server::serve(|_| {
        vec![
            selected(),
            selected(),
            ok(json!({"MediaContainer":{"size":1,"Stream":[{"streamType":3}]}})),
            ok(json!({"data":[]})),
            selected(),
            ok(json!({"MediaContainer":{"size":0}})),
        ]
    })
    .await?;
    let mut config = plex_config(&server.url, true);
    config["opensubtitles"] = true.into();
    let library = LibrarySources {
        automatic: true,
        sources: Ok(Some(server.sources(config)?)),
        revision: Default::default(),
        discovery: Default::default(),
    };
    let langs = BTreeSet::from(["en".into()]);
    let mut first = library
        .admit(Path::new(FILE), Some(&lookup()), None)
        .await
        .run(&langs, [0; 32], None)
        .await;
    assert!(first.summary().contains("1 listed"));
    first.forget_answers();
    let saved = serde_json::to_vec(&first)?;
    let next = library
        .admit(Path::new(FILE), Some(&lookup()), None)
        .await
        .run(&langs, [0; 32], Some(&saved))
        .await;
    assert!(
        next.attempts
            .iter()
            .all(|a| matches!(a.result, Ok(Outcome::Empty)))
    );
    assert_eq!(server.requests().len(), 6);
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|r| r.starts_with("GET /api/v1/subtitles"))
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn retry_discards_results_when_checked_inputs_change() -> Test {
    let server =
        Server::serve(|_| vec![ok(json!({"data":[]})), response("503 Unavailable", "")]).await?;
    let library = LibrarySources {
        automatic: true,
        sources: Ok(Some(server.sources(json!({"opensubtitles":true}))?)),
        revision: Default::default(),
        discovery: Default::default(),
    };
    let query = lookup();
    let langs = BTreeSet::from(["en".into()]);
    let first = library
        .admit(Path::new(FILE), Some(&query), None)
        .await
        .run(&langs, [1; 32], None)
        .await;
    let saved = serde_json::to_vec(&first)?;
    let second = library
        .admit(Path::new(FILE), Some(&query), None)
        .await
        .run(&langs, [2; 32], Some(&saved))
        .await;
    assert_eq!(server.requests().len(), 2);
    assert!(second.attempts[0].result.is_err());
    Ok(())
}

#[tokio::test]
async fn a_file_that_the_search_names_again_is_not_downloaded_again() -> Test {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        "Show.S02E04.en.srt",
        zip::write::SimpleFileOptions::default(),
    )?;
    zip.write_all(SRT.as_bytes())?;
    let zip = zip.finish()?.into_inner();
    let archive = || {
        ok(
            json!({"status":true,"results":[{"type":"tv","name":"Show"}],
            "subtitles":[{"url":"/subtitle/43-50.zip","season":2,"episode":4,"language":"EN"}]}),
        )
    };
    let server = Server::serve(|url| {
        vec![
            open_hit(),
            ok(json!({"link":format!("{url}ticket"),"file_name":"Show.en.srt"})),
            response("200 OK", SRT),
            archive(),
            response("200 OK", zip),
            open_hit(),
            archive(),
            open_hit(),
            archive(),
            ok(json!({"data":[]})),
            ok(json!({"status":true,"results":[],"subtitles":[]})),
        ]
    })
    .await?;
    let library = LibrarySources {
        automatic: true,
        sources: Ok(Some(
            server.sources(json!({"opensubtitles":true,"subdl":true}))?,
        )),
        revision: Default::default(),
        discovery: Default::default(),
    };
    let query = lookup();
    let langs = BTreeSet::from(["en".into()]);
    let mut saved = None;
    // The same inputs again, then changed ones. The last search names no file.
    for (inputs, requests, texts) in [(1, 5, 2), (1, 7, 2), (2, 9, 2), (3, 11, 0)] {
        let search = library.admit(Path::new(FILE), Some(&query), None).await;
        let mut report = search.run(&langs, [inputs; 32], saved.as_deref()).await;
        assert_eq!(server.requests().len(), requests);
        assert_eq!(report.attempts.len(), 2);
        report.carry_tracks(|_| true);
        assert_eq!(report.attempts.len(), texts);
        saved = Some(serde_json::to_vec(&report)?);
        // No downloads are left today. Stored text needs none.
        if let Ok(Some(sources)) = &library.sources {
            sources
                .providers
                .open_quota
                .store(u64::MAX, std::sync::atomic::Ordering::Relaxed);
        }
    }
    Ok(())
}

#[test]
fn a_retry_repeats_failures_and_asks_again_where_nothing_was_found() -> Test {
    let mut report = Report::default();
    let failed = || Err(Failure::Unavailable);
    let selected = Track::read("Show.S02E04.en.srt", "81".into(), "en", SRT.into())?;
    // The match in Plex can change, so its text stays until it is read again.
    report.record(Source::PlexSelected, "", Ok(selected));
    report.record(Source::OpenSubtitles, "en", failed());
    report.record(Source::SubDl, "en", Ok(Outcome::Empty));
    report.record(Source::SubDl, "fr", Ok(Outcome::Empty));
    // Plex lists Chinese without a script.
    report.record(Source::PlexSearch, "zh", Ok(Outcome::Empty));
    report.record(Source::SubDl, "zh-cn", failed());
    report.forget_answers();
    report.resume_library();
    let kept = report.attempts.iter().map(|a| (a.source, &*a.language));
    assert!(kept.eq([
        (Source::PlexSelected, ""),
        (Source::OpenSubtitles, "en"),
        (Source::SubDl, "en"),
        (Source::PlexSearch, "zh"),
        (Source::SubDl, "zh-cn"),
    ]));
    assert!(!report.reusable(Source::PlexSelected, ""));
    assert!(report.reusable(Source::SubDl, "en"));
    Ok(())
}

#[tokio::test]
async fn earlier_text_stands_in_for_a_failed_source_but_not_for_a_new_answer() -> Test {
    let selected = || {
        metadata(vec![item(
            "10",
            json!({"streamType":3,"codec":"srt","languageCode":"eng","selected":1,
                "id":81,"key":"/library/streams/81"}),
        )])
    };
    let server = Server::serve(|_| {
        vec![
            selected(),
            selected(),
            response("200 OK", SRT),
            response("503 Offline", ""),
            metadata(vec![item("10", json!({"streamType":1}))]),
        ]
    })
    .await?;
    let library = LibrarySources {
        automatic: true,
        sources: Ok(Some(server.sources(plex_config(&server.url, false))?)),
        revision: Default::default(),
        discovery: Default::default(),
    };
    let langs = BTreeSet::from(["en".into()]);
    let query = lookup();
    let request = SearchRequest {
        target: Target::English,
        revision: Default::default(),
    };
    let mut saved = None;
    let mut found = vec![];
    for request in [None, None, Some(request)] {
        let search = library.admit(Path::new(FILE), Some(&query), request).await;
        let mut report = search.run(&langs, [0; 32], saved.as_deref()).await;
        found.push((report.downloaded(), report.gap(Target::English).is_some()));
        report.carry_tracks(|_| true);
        saved = Some(serde_json::to_vec(&report)?);
    }
    assert_eq!(found, [(true, false), (true, true), (false, false)]);
    assert_eq!(server.requests().len(), 5);
    Ok(())
}

#[tokio::test]
async fn text_for_a_match_that_plex_no_longer_knows_is_dropped() -> Test {
    let stream = json!({"streamType":3,"codec":"srt","languageCode":"eng","selected":1,
        "id":81,"key":"/library/streams/81"});
    let server = Server::serve(|_| {
        vec![
            metadata(vec![item("10", stream.clone())]),
            metadata(vec![item("10", stream)]),
            response("200 OK", SRT),
            metadata(vec![]),
        ]
    })
    .await?;
    let query = lookup();
    let langs = BTreeSet::from(["en".into()]);
    let mut saved = None;
    let mut found = vec![];
    for _ in 0..2 {
        // Each worker reads the section again.
        let library = LibrarySources {
            automatic: true,
            sources: Ok(Some(server.sources(plex_config(&server.url, false))?)),
            revision: Default::default(),
            discovery: Default::default(),
        };
        let search = library.admit(Path::new(FILE), Some(&query), None).await;
        let report = search.run(&langs, [0; 32], saved.as_deref()).await;
        found.push((report.downloaded(), report.edition.is_some()));
        saved = Some(serde_json::to_vec(&report)?);
    }
    assert_eq!(found, [(true, true), (false, false)]);
    Ok(())
}

#[tokio::test]
async fn a_request_outside_the_plex_folders_says_so() -> Test {
    let server = Server::serve(|_| vec![]).await?;
    let library = LibrarySources {
        automatic: false,
        sources: Ok(Some(server.sources(plex_config(&server.url, false))?)),
        revision: Default::default(),
        discovery: Default::default(),
    };
    let request = SearchRequest {
        target: Target::English,
        revision: Default::default(),
    };
    let video = Path::new("/elsewhere/Show.S02E04.mkv");
    assert!(library.covers(Path::new(FILE)) && !library.covers(video));
    let query = lookup();
    let search = library.admit(video, Some(&query), Some(request)).await;
    let report = search.run(&BTreeSet::new(), [0; 32], None).await;
    assert_eq!(
        report.attempts[0].result.as_ref().err(),
        Some(&Failure::OutsideMapping)
    );
    Ok(())
}
