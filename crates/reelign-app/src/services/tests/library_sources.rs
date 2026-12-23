use super::*;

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
        sources: Ok(Some(server.sources(json!({"opensubtitles":true}))?)),
        revision: Default::default(),
        discovery: Default::default(),
    };
    let languages = BTreeSet::from(["en".into()]);
    let query = lookup();
    let search = || async {
        library
            .admit(Path::new(FILE), Some(&query))
            .await
            .run(&languages, None)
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
            sources: Ok(Some(sources)),
            revision: [Some((1, version, 0)); 4],
            discovery: Default::default(),
        })
    };
    let languages = BTreeSet::from(["fr".into()]);
    let first = library(1)?
        .admit(Path::new(FILE), Some(&lookup()))
        .await
        .run(&languages, None)
        .await;
    let saved = serde_json::to_vec(&first)?;
    for version in [1, 2] {
        let report = library(version)?
            .admit(Path::new(FILE), Some(&lookup()))
            .await
            .run(&languages, Some(&saved))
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
        assert_eq!(matches!(sources.sources, Ok(None)), !library);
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
        sources: Ok(Some(server.sources(config)?)),
        revision: Default::default(),
        discovery: Default::default(),
    };
    let langs = BTreeSet::from(["en".into()]);
    let mut first = library
        .admit(Path::new(FILE), Some(&lookup()))
        .await
        .run(&langs, None)
        .await;
    assert!(first.summary().contains("1 listed"));
    first.retry_listings(&BTreeSet::from(["en"]));
    let saved = serde_json::to_vec(&first)?;
    let next = library
        .admit(Path::new(FILE), Some(&lookup()))
        .await
        .run(&langs, Some(&saved))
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
