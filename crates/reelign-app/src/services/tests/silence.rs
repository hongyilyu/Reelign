use super::*;
use crate::{Command, catalog::execute};
use std::pin::pin;

/// As if the last two titles got no answer.
pub(super) fn pause(service: &Cooldown, last: Instant) {
    *service.silence() = Silence {
        before: 1,
        lost: 2,
        last: Some(last),
        skipped: 0,
    };
}

fn nothing() -> Vec<u8> {
    ok(json!({"data":[]}))
}

fn nothing_on_subdl() -> Vec<u8> {
    ok(json!({"status":true,"results":[],"subtitles":[]}))
}

fn selected() -> Vec<u8> {
    let stream = json!({"streamType":3,"codec":"srt","selected":1,"index":2});
    metadata(vec![item("10", stream)])
}

fn offers() -> Vec<u8> {
    ok(json!({"MediaContainer":{"size":1,"Stream":[{"streamType":3}]}}))
}

fn plex(sources: &Sources) -> &PlexClient {
    match &sources.plex {
        Some(Ok(plex)) => plex,
        _ => panic!("no Plex"),
    }
}

/// Which of the searches got an answer.
fn answered(report: &Report) -> Vec<bool> {
    report.attempts.iter().map(|a| a.result.is_ok()).collect()
}

#[tokio::test]
async fn a_service_that_never_answers_costs_only_a_few_titles_the_time_limit() -> Test {
    let server = Server::serve(|_| [vec![SILENCE.into(); 4], vec![nothing()]].concat()).await?;
    let sources = server.sources(json!({"opensubtitles":true}))?;
    let mut reports = vec![];
    // Two titles in vain, four that do not ask, another one in vain, eight that do not ask.
    for (titles, requests) in [(1, 1), (1, 2), (4, 2), (1, 3), (8, 3)] {
        for _ in 0..titles {
            let report = discover(&sources, Report::default()).await;
            assert_eq!(server.requests().len(), requests);
            reports.push(serde_json::to_string(&report)?);
        }
    }
    // A title that did not ask says the same as one that waited in vain.
    assert!(reports[0].contains("Unavailable") && reports.iter().all(|r| *r == reports[0]));

    // Long checks can take hours for as many titles, so a pause also ends by itself.
    let [service, _] = &sources.providers.cooldowns;
    let minute = Duration::from_secs(60);
    let past = Instant::now().checked_sub(minute).ok_or("no past")?;
    pause(service, past);
    // The first title asks in vain, so the next pause starts now and the second one does not ask.
    for _ in 0..2 {
        let report = discover(&sources, Report::default()).await;
        assert!(report.attempts[0].result.is_err());
        assert_eq!(server.requests().len(), 4);
    }
    pause(service, past);
    let report = discover(&sources, Report::default()).await;
    assert!(matches!(report.attempts[0].result, Ok(Outcome::Empty)));
    assert_eq!(server.requests().len(), 5);
    Ok(())
}

/// Two titles get all replies but the last. The third must not ask for that one.
async fn only_two_titles_ask(subdl: bool, replies: Vec<Vec<u8>>) -> Test {
    let all = replies.len() - 1;
    let server = Server::serve(|_| replies).await?;
    let config = if subdl {
        json!({"subdl":true})
    } else {
        plex_config(&server.url, false)
    };
    let sources = server.sources(config)?;
    for requests in [all - 1, all, all] {
        let report = discover(&sources, Report::default()).await;
        assert!(report.attempts[0].result.is_err());
        assert_eq!(server.requests().len(), requests);
    }
    Ok(())
}

#[tokio::test]
async fn a_silent_plex_or_subdl_costs_only_a_few_titles_the_time_limit_too() -> Test {
    let files = json!([{"url":"/subtitle/43-50.zip","season":2,"episode":4,"language":"EN"}]);
    let show = json!([{"type":"tv","name":"Show"}]);
    let found = ok(json!({"status":true,"results":show,"subtitles":files}));
    tokio::try_join!(
        // Plex is silent when asked for its videos, or for one of them.
        only_two_titles_ask(false, vec![SILENCE.into(), SILENCE.into(), selected()]),
        only_two_titles_ask(
            false,
            vec![selected(), SILENCE.into(), SILENCE.into(), selected()]
        ),
        // SubDL is silent for a download, and then for a search.
        only_two_titles_ask(
            true,
            vec![found, SILENCE.into(), SILENCE.into(), nothing_on_subdl()]
        ),
    )?;
    Ok(())
}

#[tokio::test]
async fn a_single_lost_answer_does_not_fail_other_titles() -> Test {
    let server = Server::serve(|_| {
        vec![
            SILENCE.into(),
            nothing(),
            SILENCE.into(),
            // Even a refusal shows that the service is there.
            response("503 Busy", ""),
            nothing(),
        ]
    })
    .await?;
    let sources = server.sources(json!({"opensubtitles":true}))?;
    for (requests, found) in (1..).zip([false, true, false, false, true]) {
        let report = discover(&sources, Report::default()).await;
        assert_eq!(report.attempts[0].result.is_ok(), found);
        assert_eq!(server.requests().len(), requests);
    }
    Ok(())
}

#[tokio::test]
async fn a_service_that_fails_fast_is_asked_for_every_title() -> Test {
    let cut = b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{\"data\"";
    let server =
        Server::serve(|_| vec![response("503 Busy", ""), cut.into(), cut.into(), nothing()])
            .await?;
    let mut sources = server.sources(json!({"opensubtitles":true}))?;
    for requests in 1..=4 {
        let report = discover(&sources, Report::default()).await;
        assert_eq!(report.attempts[0].result.is_ok(), requests == 4);
        assert_eq!(server.requests().len(), requests);
    }
    // Nobody listens at this port, so the computer refuses at once.
    let port = tokio::net::TcpSocket::new_v4()?;
    port.bind("127.0.0.1:0".parse()?)?;
    sources.providers.open_api = Url::parse(&format!("http://{}/", port.local_addr()?))?;
    let report = discover(&sources, Report::default()).await;
    assert!(report.attempts[0].result.is_err());
    assert_eq!(sources.providers.cooldowns[0].silence().lost, 0);
    Ok(())
}

#[tokio::test]
async fn a_search_the_user_asks_for_ignores_the_pause() -> Test {
    let server = Server::serve(|_| {
        vec![
            selected(),
            selected(),
            offers(),
            nothing(),
            nothing_on_subdl(),
        ]
    })
    .await?;
    let mut config = plex_config(&server.url, true);
    config["opensubtitles"] = true.into();
    config["subdl"] = true.into();
    let library = LibrarySources {
        automatic: true,
        sources: Ok(Some(server.sources(config)?)),
        revision: Default::default(),
        discovery: Default::default(),
    };
    let Ok(Some(sources)) = &library.sources else {
        panic!("no sources")
    };
    let (plex, [open, subdl]) = (plex(sources), &sources.providers.cooldowns);
    let request = SearchRequest {
        target: Target::English,
        revision: Default::default(),
    };
    let query = lookup();
    let langs = BTreeSet::from(["en".into()]);
    // Without a match in Plex there are no offers to ask for.
    for (request, answers, requests) in
        [(None, vec![false; 3], 0), (Some(request), vec![true; 4], 5)]
    {
        // The pauses start while this title waits for the one before it.
        let turn = library.discovery.lock().await;
        let mut search = pin!(library.admit(Path::new(FILE), Some(&query), request));
        let waits = tokio::time::timeout(Duration::ZERO, &mut search).await;
        assert!(waits.is_err());
        for service in [&plex.cooldown, &plex.offers, open, subdl] {
            pause(service, Instant::now());
        }
        drop(turn);
        let report = search.await.run(&langs, [0; 32], None).await;
        assert_eq!(answered(&report), answers);
        assert_eq!(server.requests().len(), requests);
    }
    Ok(())
}

#[tokio::test]
async fn a_small_batch_asks_for_every_title() -> Test {
    for (titles, requests) in [(10, 2), (11, 0)] {
        let server = Server::serve(|_| vec![selected(), selected()]).await?;
        let data = tempfile::tempdir()?;
        let media = tempfile::tempdir()?;
        let mut config = plex_config(&server.url, false);
        config["library"] = true.into();
        private(data.path(), "sources.json", &config.to_string())?;
        private(data.path(), "plex.token", "private")?;
        for number in 1..=titles {
            fs::write(media.path().join(format!("Show.S02E{number:02}.mkv")), [])?;
        }
        let desktop = crate::boot(data.path().into())
            .await
            .map_err(crate::Error::from)?;
        desktop
            .scope(async || {
                let added = execute(Command::Add(vec![media.path().into()])).await?;
                let editions = added.items.iter().map(|item| item.editions[0].id).collect();
                execute(Command::Check {
                    editions,
                    recheck: false,
                })
                .await
            })
            .await?;

        let mode = crate::Mode::Worker {
            expected_count: None,
        };
        let worker = crate::application(data.path().into(), mode).map_err(crate::Error::from)?;
        let library = worker.resolve::<LibrarySources>().await;
        let Ok(Some(sources)) = &library.sources else {
            panic!("no sources")
        };
        pause(&plex(sources).cooldown, Instant::now());
        let query = lookup();
        let search = library.admit(Path::new(FILE), Some(&query), None).await;
        search.run(&Default::default(), [0; 32], None).await;
        assert_eq!(server.requests().len(), requests);
    }
    Ok(())
}

#[tokio::test]
async fn a_silent_service_does_not_hide_the_others() -> Test {
    // The last answer is for a request that must not come.
    let server = Server::serve(|_| {
        vec![
            selected(),
            selected(),
            nothing_on_subdl(),
            nothing_on_subdl(),
            nothing(),
        ]
    })
    .await?;
    let mut config = plex_config(&server.url, true);
    config["opensubtitles"] = true.into();
    config["subdl"] = true.into();
    let sources = server.sources(config)?;
    pause(&plex(&sources).offers, Instant::now());
    pause(&sources.providers.cooldowns[0], Instant::now());
    let report = discover(&sources, Report::default()).await;
    assert!(report.edition.is_some());
    assert_eq!(answered(&report), [true, false, false, true]);
    pause(&plex(&sources).cooldown, Instant::now());
    let report = discover(&sources, Report::default()).await;
    assert!(report.edition.is_none());
    assert_eq!(answered(&report), [false, false, true]);
    assert_eq!(server.requests().len(), 4);
    Ok(())
}

#[tokio::test]
async fn offers_in_several_languages_count_as_one_title() -> Test {
    let server = Server::serve(|_| {
        vec![
            selected(),
            selected(),
            offers(),
            SILENCE.into(),
            SILENCE.into(),
            // The next title still asks, and in every language.
            selected(),
            SILENCE.into(),
            SILENCE.into(),
            offers(),
        ]
    })
    .await?;
    let sources = server.sources(plex_config(&server.url, true))?;
    let langs = BTreeSet::from(["en".into(), "fr".into(), "zh-cn".into()]);
    for (offers, requests) in [([true, false, false], 5), ([false, false, true], 9)] {
        let report = sources
            .discover(Path::new(FILE), None, &langs, Report::default(), &[])
            .await;
        assert_eq!(answered(&report)[1..], offers);
        assert_eq!(server.requests().len(), requests);
    }
    Ok(())
}

#[tokio::test]
async fn a_refresh_after_saving_ignores_the_pause() -> Test {
    let server = Server::serve(|_| vec![selected(); 4]).await?;
    let config = plex_config(&server.url, false);
    let sources = server.sources(config.clone())?;
    let report = discover(&sources, Report::default()).await;
    let edition = report.edition.ok_or("no match")?;

    let dir = tempfile::tempdir()?;
    private(dir.path(), "sources.json", &config.to_string())?;
    private(dir.path(), "plex.token", "private")?;
    private(dir.path(), "workflow.json", r#"{"refresh":true}"#)?;
    let client = plex::RefreshClient::load(dir.path())?;
    pause(&client.plex.cooldown, Instant::now());
    client.verify(Path::new(FILE), &edition).await?;
    assert_eq!(server.requests().len(), 4);
    Ok(())
}
