use super::*;
use serde_json::json;
use std::{
    error::Error,
    fs,
    io::{Cursor, Write},
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

type Test = Result<(), Box<dyn Error>>;
const SRT: &str = "1\n00:00:00,100 --> 00:00:01,200\n<i>Here</i>\n";
const FILE: &str = "/mount/Show.S02E04.mkv";

struct Server {
    url: Url,
    requests: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn serve(replies: impl FnOnce(&Url) -> Vec<Vec<u8>>) -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
        let replies = replies(&url);
        let requests = Arc::new(Mutex::new(vec![]));
        let log = requests.clone();
        let task = tokio::spawn(async move {
            for reply in replies {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut data = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    data.extend_from_slice(&buf[..n]);
                    let request = String::from_utf8_lossy(&data);
                    if let Some((headers, body)) = request.split_once("\r\n\r\n") {
                        let size = headers
                            .lines()
                            .find_map(|s| {
                                s.to_lowercase()
                                    .strip_prefix("content-length: ")?
                                    .parse::<usize>()
                                    .ok()
                            })
                            .unwrap_or(0);
                        if body.len() == size {
                            break;
                        }
                    }
                }
                if let Ok(mut requests) = log.lock() {
                    requests.push(String::from_utf8_lossy(&data).into_owned());
                }
                let _ = socket.write_all(&reply).await;
            }
        });
        Ok(Self {
            url,
            requests,
            task,
        })
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().map(|r| r.clone()).unwrap_or_default()
    }

    fn sources(&self, config: serde_json::Value) -> Result<Sources, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        private(dir.path(), "sources.json", &config.to_string())?;
        for name in ["plex.token", "opensubtitles.key", "subdl.key"] {
            private(dir.path(), name, &format!("private-{name}"))?;
        }
        let mut sources = Sources::load(dir.path())?.ok_or("no services")?;
        sources.providers.open_api = self.url.join("api/v1/")?;
        sources.providers.subdl_api = self.url.join("subdl")?;
        sources.providers.subdl_download = self.url.clone();
        Ok(sources)
    }
}

fn private(dir: &Path, name: &str, data: &str) -> std::io::Result<()> {
    let path = dir.join(name);
    fs::write(&path, data)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

fn response(status: &str, data: impl AsRef<[u8]>) -> Vec<u8> {
    let bytes = data.as_ref();
    let mut result = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    )
    .into_bytes();
    result.extend(bytes);
    result
}

fn ok(json: serde_json::Value) -> Vec<u8> {
    response("200 OK", json.to_string())
}

fn lookup() -> Lookup {
    Lookup {
        title: "Show".into(),
        year: None,
        episode: Some((2, 4)),
    }
}

async fn discover(sources: &Sources, report: Report) -> Report {
    sources
        .discover(
            Path::new(FILE),
            Some(&lookup()),
            &BTreeSet::from(["en".into()]),
            report,
        )
        .await
}

fn open_hit() -> Vec<u8> {
    ok(json!({"data":[{"attributes":{
        "language":"en", "feature_details":{"feature_type":"Episode","parent_title":"Show","feature_id":42,"parent_feature_id":4,"season_number":2,"episode_number":4},
        "files":[{"file_id":41,"file_name":"Show.S02E05"},{"file_id":42,"file_name":"Show.S02E04"}]
    }}]}))
}

#[tokio::test]
async fn direct_providers_retry_only_the_failed_search_without_leaking_keys() -> Test {
    let server = Server::serve(|url| {
        vec![
            open_hit(),
            ok(json!({"link":format!("{url}ticket"),"file_name":"Show.en.srt"})),
            response("200 OK", SRT),
            response("503 Unavailable", "error private-subdl.key"),
            ok(json!({"status":true,"results":[],"subtitles":[]})),
        ]
    })
    .await?;
    let sources = server.sources(json!({"opensubtitles":true, "subdl":true}))?;
    let report = discover(&sources, Report::default()).await;
    assert!(matches!(
        report.attempts[1].result,
        Err(Failure::Unavailable)
    ));
    let stored = serde_json::to_string(&report)?;
    assert!(!stored.contains("private-") && !stored.contains("ticket"));
    let report = discover(&sources, serde_json::from_str(&stored)?).await;
    assert!(
        matches!(&report.attempts[0].result,Ok(Outcome::Track(t)) if t.id=="42" && t.text==SRT)
    );
    assert!(matches!(report.attempts[1].result, Ok(Outcome::Empty)));
    let r = server.requests();
    assert_eq!(r.len(), 5);
    assert!(r[0].starts_with("GET /api/v1/subtitles?episode_number=4&languages=en&query=show&season_number=2&type=episode "));
    assert!(r[0].contains("api-key: private-opensubtitles.key"));
    assert!(r[1].starts_with("POST /api/v1/download ") && r[1].ends_with(r#"{"file_id":42}"#));
    assert!(r[2].starts_with("GET /ticket ") && !r[2].contains("private-"));
    assert!(r[3].contains("api_key=private-subdl.key") && r[3].contains("languages=EN"));
    assert!(r[4].starts_with("GET /subdl?"));
    assert!(r.iter().all(|request| !request.contains("mount")
        && !request.contains(".mkv")
        && !request.contains("plex.token")));
    Ok(())
}

#[tokio::test]
async fn subdl_reads_one_matching_episode_from_memory() -> Test {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for name in ["../other.srt", "Show.S02E05.srt", "Show.S02E04.en.srt"] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())?;
        zip.write_all(if name.contains("E04") {
            SRT.as_bytes()
        } else {
            b"reject"
        })?;
    }
    let data = zip.finish()?.into_inner();
    let server = Server::serve(|_| vec![
        ok(json!({"status":true,"results":[{"type":"tv","name":"Show"}],"subtitles":[{"url":"/subtitle/43-50.zip","season":2,"episode":4,"language":"EN"}]})),
        response("200 OK", data),
    ]).await?;
    let report = discover(&server.sources(json!({"subdl":true}))?, Report::default()).await;
    assert!(
        matches!(&report.attempts[0].result, Ok(Outcome::Track(track)) if track.text == SRT && track.id == "43-50")
    );
    assert!(!server.requests()[1].contains("private-"));
    Ok(())
}

#[tokio::test]
async fn throttle_and_denied_redirect_never_become_empty_searches() -> Test {
    let server = Server::serve(|url| {
        vec![
            response(
                "429 Slow down\r\nRetry-After: 120",
                "private-opensubtitles.key",
            ),
            response(&format!("302 Found\r\nLocation: {url}exfiltrate"), ""),
            response("403 Denied", ""),
        ]
    })
    .await?;
    let sources = server.sources(json!({"opensubtitles":true, "subdl":true}))?;
    let report = discover(&sources, Report::default()).await;
    assert!(matches!(
        report.attempts[0].result,
        Err(Failure::Throttled(_))
    ));
    assert!(matches!(
        report.attempts[1].result,
        Err(Failure::Unavailable)
    ));
    let report = discover(&sources, report).await;
    assert!(matches!(report.attempts[1].result, Err(Failure::Access)));
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[2].starts_with("GET /subdl?"));
    Ok(())
}

#[test]
fn settings_are_opt_in_and_refuse_readable_or_linked_secrets() -> Test {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    assert!(Sources::load(root)?.is_none());
    private(root, "sources.json", r#"{"opensubtitles":true}"#)?;
    private(root, "opensubtitles.key", "demo")?;
    let key = root.join("opensubtitles.key");
    fs::set_permissions(&key, fs::Permissions::from_mode(0o644))?;
    assert!(matches!(
        secret(root, "opensubtitles.key"),
        Err(Failure::Configuration)
    ));
    std::os::unix::fs::symlink(root.join("sources.json"), root.join("plex.token"))?;
    assert!(matches!(
        secret(root, "plex.token"),
        Err(Failure::Configuration)
    ));
    for url in [
        "http://server/",
        "https://account:token@server/",
        "https://server/?token=x",
    ] {
        assert!(!http::origin(&Url::parse(url)?));
    }
    Ok(())
}

fn plex_config(url: &Url, search: bool) -> serde_json::Value {
    json!({"plex":{"url":url.as_str(), "search":search, "mappings":[
        {"section":7, "kind":"episode","local":"/mount","server":"/media/TV"}
    ]}})
}

fn item(key: &str, stream: serde_json::Value) -> serde_json::Value {
    json!({"ratingKey":key,"grandparentRatingKey":"9","grandparentTitle":"Show","parentIndex":2,"index":4,
        "type":"episode","title":"Title","Media":[
        {"id":1,"Part":[{"id":30,"file":"/media/TV/Other.mkv","Stream":[{"streamType":3,"selected":true,"id":404}]}]},
        {"id":2,"Part":[{"id":31,"file":"/media/TV/Show.S02E04.mkv","Stream":[stream]}]}]})
}

fn metadata(items: Vec<serde_json::Value>) -> Vec<u8> {
    ok(json!({"MediaContainer":{"size":items.len(),"Metadata":items}}))
}

#[tokio::test]
async fn plex_verifies_the_part_lists_offers_and_retries_an_expired_selection() -> Test {
    let selected = |id| {
        item(
            "10",
            json!({"streamType":3,"codec":"srt","languageCode":"eng","selected":1,
        "id":id,"key":format!("/library/streams/{id}")}),
        )
    };
    let server = Server::serve(|_| vec![
        metadata(vec![selected(81)]),
        metadata(vec![selected(81)]),
        response("404 Missing", ""),
        ok(json!({"MediaContainer":{"size":1,"Stream":[{"id":999,"key":"/library/streams/999","streamType":3,"codec":"srt","score":"2301"}]}})),
        metadata(vec![selected(82)]),
        response("200 OK", SRT),
    ]).await?;
    let sources = server.sources(plex_config(&server.url, true))?;
    let report = discover(&sources, Report::default()).await;
    let edition = report.edition.as_ref().ok_or("missing Plex identity")?;
    assert_eq!(
        edition.id,
        plex::PartId {
            rating_key: 10,
            media: 2,
            part: 31
        }
    );
    assert_eq!(edition.lookup, lookup());
    assert_eq!(edition.series_key, Some(9));
    assert!(matches!(report.attempts[0].result, Err(Failure::Expired)));
    assert!(matches!(
        report.attempts[1].result,
        Ok(Outcome::Listings(1))
    ));
    let state = serde_json::to_string(&report)?;
    assert!(!state.contains("999") && !state.contains("private-"));
    let report = discover(&sources, serde_json::from_str(&state)?).await;
    assert!(
        matches!(&report.attempts[1].result, Ok(Outcome::Track(t)) if t.text == SRT && t.id == "82" && t.language == "eng")
    );
    let requests = server.requests();
    assert!(requests.iter().all(|r| r.starts_with("GET ")
        && r.contains("x-plex-token: private-plex.token")
        && !r.contains("url=")));
    let paths: Vec<_> = requests
        .iter()
        .filter_map(|r| r.split_whitespace().nth(1))
        .collect();
    assert_eq!(
        paths,
        [
            "/library/sections/7/all?type=4",
            "/library/metadata/10",
            "/library/streams/81.srt?autoAdjustSubtitle=0",
            "/library/metadata/10/subtitles?language=en&forced=0&hearingImpaired=0",
            "/library/metadata/10",
            "/library/streams/82.srt?autoAdjustSubtitle=0"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn plex_does_not_guess_a_part_or_follow_a_partial_prefix() -> Test {
    let server = Server::serve(|_| {
        vec![
            metadata(vec![
                item("10", json!({"streamType":1})),
                item("20", json!({"streamType":1})),
            ]),
            metadata(vec![item("10", json!({"streamType":1}))]),
            metadata(vec![item("10", json!({"streamType":1}))]),
        ]
    })
    .await?;
    let sources = server.sources(plex_config(&server.url, false))?;
    let other = sources
        .discover(
            Path::new("/mount2/Show.S02E04.mkv"),
            None,
            &BTreeSet::new(),
            Report::default(),
        )
        .await;
    assert!(matches!(
        other.attempts[0].result,
        Err(Failure::OutsideMapping)
    ));
    let report = discover(&sources, Report::default()).await;
    assert!(matches!(
        report.attempts[0].result,
        Err(Failure::PlexConflict)
    ));
    assert!(report.edition.is_none());
    assert_eq!(server.requests().len(), 1);
    let mut batch = crate::Comparison::empty(FILE.into());
    batch.attach(report);
    assert!(batch.retryable());
    let fixed = discover(&sources, batch.report).await;
    assert!(matches!(fixed.attempts[0].result, Ok(Outcome::Empty)));
    assert_eq!(server.requests().len(), 3);
    Ok(())
}

#[tokio::test]
async fn unavailable_plex_does_not_block_another_provider() -> Test {
    let server =
        Server::serve(|_| vec![response("503 Unavailable", ""), ok(json!({"data":[]}))]).await?;
    let mut config = plex_config(&server.url, false);
    config["opensubtitles"] = true.into();
    let sources = server.sources(config)?;
    let report = discover(&sources, Report::default()).await;
    assert!(matches!(
        report.attempts[0].result,
        Err(Failure::Unavailable)
    ));
    assert!(matches!(report.attempts[1].result, Ok(Outcome::Empty)));
    assert!(!server.requests()[1].contains("plex.token"));
    Ok(())
}

#[tokio::test]
async fn retry_refreshes_a_missing_part_and_finds_an_embedded_selection() -> Test {
    let movie = json!({"ratingKey":"55","title":"Film","year":2021,"type":"movie",
        "editionTitle":"Extended","Media":[{"id":9,"Part":[{"id":18,"file":"/nas/Film.mkv",
        "Stream":[{"streamType":3,"codec":"mov_text","index":2,"selected":true}]}]}]});
    let server = Server::serve(|_| {
        vec![
            metadata(vec![]),
            metadata(vec![movie.clone()]),
            metadata(vec![movie]),
        ]
    })
    .await?;
    let sources = server.sources(json!({"plex":{"url":server.url.as_str(), "mappings":[
        {"section":8,"kind":"movie","local":"/mounted","server":"/nas"}
    ]}}))?;
    let search = |report| {
        sources.discover(
            Path::new("/mounted/Film.mkv"),
            None,
            &sources.languages,
            report,
        )
    };
    let report = search(Report::default()).await;
    assert!(matches!(report.attempts[0].result, Err(Failure::Unmapped)));
    let report = search(report).await;
    assert!(matches!(
        report.attempts[0].result,
        Ok(Outcome::Embedded(2))
    ));
    let edition = report.edition.ok_or("missing edition")?;
    assert_eq!(edition.edition_title.as_deref(), Some("Extended"));
    assert_eq!(edition.lookup.year, Some(2021));
    assert_eq!(server.requests().len(), 3);
    Ok(())
}

#[tokio::test]
async fn provider_cooldown_applies_to_other_videos_but_not_other_providers() -> Test {
    let server = Server::serve(|_| {
        vec![
            response("429 Too many requests\r\nRetry-After: 43", ""),
            ok(json!({"status":true,"results":[],"subtitles":[]})),
            ok(json!({"status":true,"results":[],"subtitles":[]})),
        ]
    })
    .await?;
    let sources = server.sources(json!({"opensubtitles":true,"subdl":true}))?;
    let _ = discover(&sources, Report::default()).await;
    let report = sources
        .discover(
            Path::new("Other.mkv"),
            Some(&Lookup {
                title: "Other".into(),
                year: None,
                episode: None,
            }),
            &BTreeSet::from(["en".into()]),
            Report::default(),
        )
        .await;
    assert!(matches!(
        report.attempts[0].result,
        Err(Failure::Throttled(_))
    ));
    assert!(matches!(report.attempts[1].result, Ok(Outcome::Empty)));
    assert_eq!(server.requests().len(), 3);
    Ok(())
}

#[test]
#[ignore = "requires ffmpeg and ffprobe"]
fn comparison_keeps_sources_on_retry_and_when_adding_files() -> Test {
    use crate::{Backend, Origin};
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let local = root.join("Show.S02E04.en.srt");
    let path = root.join("Show.S02E04.mkv");
    fs::write(&local, SRT)?;
    let embedded = root.join("embedded.srt");
    fs::write(&embedded, SRT.replace("Here", "Embedded"))?;
    assert!(
        std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=s=16x16:r=1:d=2"
            ])
            .args(["-f", "lavfi", "-i", "anullsrc=r=8000:cl=mono:d=2", "-i"])
            .arg(&embedded)
            .args([
                "-map",
                "0",
                "-map",
                "1",
                "-map",
                "2",
                "-c:v",
                "mpeg4",
                "-c:a",
                "pcm_s16le",
                "-c:s",
                "copy"
            ])
            .arg(&path)
            .status()?
            .success()
    );
    let mut backend = Backend::start_in(root.join("catalog"))?;
    assert!(!backend.has_sources());
    let rt = &backend.runtime;
    let selected = || {
        metadata(vec![item(
            "10",
            json!({"streamType":3,"selected":true,"index":2,"codec":"srt"}),
        )])
    };
    let server = rt.block_on(Server::serve(|url| {
        vec![
            selected(),
            selected(),
            open_hit(),
            ok(json!({"link":format!("{url}ticket"), "file_name":"Show.S02E04.en.srt"})),
            response("200 OK", SRT),
            response("503 Offline", ""),
            ok(json!({"status":true,"results":[],"subtitles":[]})),
        ]
    }))?;
    let mut config = plex_config(&server.url, false);
    config["plex"]["mappings"][0]["local"] = json!(root);
    config["opensubtitles"] = true.into();
    config["subdl"] = true.into();
    config["languages"] = json!(["en"]);
    backend.sources = Arc::new(Ok(Some(server.sources(config)?)));
    let video = rt.block_on(backend.open_video(path.clone()))?;
    let batch = Arc::new(rt.block_on(backend.sync_video(video.clone(), video.nearby().to_vec()))?);
    assert!(server.requests().is_empty());
    assert_eq!(batch.candidates.len(), 2);
    let first = Arc::new(rt.block_on(backend.search_sources(video.clone(), Some(batch.clone())))?);
    assert!(first.retryable() && first.source_summary().contains("Service unavailable"));
    assert_eq!(first.candidates.len(), 2);
    assert!(batch.candidates.iter().all(|c| c.sources.is_empty()));
    let check_origins = |b: &crate::Comparison| {
        assert!(
            b.candidates
                .iter()
                .any(|c| c.origin == Origin::File && c.sources == ["OpenSubtitles · en #42"])
        );
        assert!(
            b.candidates
                .iter()
                .any(|c| c.origin == Origin::Embedded(2) && c.sources == ["Plex selection"])
        );
    };
    check_origins(&first);
    let offline = root.join("offline.mkv");
    fs::rename(&path, &offline)?;
    let next = Arc::new(rt.block_on(backend.search_sources(video.clone(), Some(first)))?);
    fs::rename(&offline, &path)?;
    assert!(!next.retryable() && next.source_summary().contains("SubDL en · no match"));
    check_origins(&next);
    let more = root.join("extra.srt");
    fs::write(&more, SRT.replace("Here", "Additional"))?;
    let added = rt.block_on(backend.add_subtitles(video, vec![more], next.clone()))?;
    assert_eq!(added.candidates.len(), 3);
    assert_eq!(added.source_summary(), next.source_summary());
    check_origins(&added);
    assert_eq!(server.requests().len(), 7);
    assert_eq!(fs::read_to_string(&local)?, SRT);
    Ok(())
}

#[tokio::test]
async fn listing_throttle_stops_other_languages_and_preserves_the_selection() -> Test {
    let selected = || {
        metadata(vec![item(
            "10",
            json!({"streamType":3,"codec":"srt","selected":1,"index":2}),
        )])
    };
    let server = Server::serve(|_| {
        vec![
            selected(),
            selected(),
            response("429 Throttled\r\nRetry-After: 60", ""),
        ]
    })
    .await?;
    let sources = server.sources(plex_config(&server.url, true))?;
    let langs = BTreeSet::from(["zh-cn".to_string(), "zh-tw".to_string(), "en".to_string()]);
    let report = sources
        .discover(Path::new(FILE), None, &langs, Report::default())
        .await;
    assert_eq!(report.attempts.len(), 3);
    assert!(matches!(
        report.attempts[0].result,
        Ok(Outcome::Embedded(2))
    ));
    assert!(
        report
            .attempts
            .iter()
            .skip(1)
            .all(|a| matches!(a.result, Err(Failure::Throttled(_))))
    );
    assert_eq!(server.requests().len(), 3);
    Ok(())
}

#[tokio::test]
async fn refuses_wrong_download_hosts_expired_tickets_and_invalid_text() -> Test {
    let server = Server::serve(|url| {
        vec![
            open_hit(),
            ok(json!({"link":"https://opensubtitles.com.invalid/token","file_name":"Show.en.srt"})),
            open_hit(),
            response("410 Gone", ""),
            open_hit(),
            ok(json!({"link":format!("{url}ticket"),"file_name":"Show.en.ass"})),
            response("200 OK", "not a script"),
        ]
    })
    .await?;
    let sources = server.sources(json!({"opensubtitles":true}))?;
    let mut report = Report::default();
    for reason in [
        Failure::InvalidResponse,
        Failure::Expired,
        Failure::InvalidResponse,
    ] {
        report = discover(&sources, report).await;
        assert!(matches!(report.attempts[0].result,Err(err) if err==reason));
    }
    assert_eq!(server.requests().len(), 7);
    Ok(())
}

#[test]
#[ignore = "requires ffmpeg and ffprobe"]
fn online_text_can_be_the_only_candidate() -> Test {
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
                "color=s=16x16:r=1:d=2"
            ])
            .args([
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=8000:cl=mono:d=2",
                "-c:v",
                "mpeg4",
                "-c:a",
                "pcm_s16le"
            ])
            .arg(&path)
            .status()?
            .success()
    );
    let mut backend = crate::Backend::start_in(dir.path().join("catalog"))?;
    let rt = &backend.runtime;
    let script =
        "[Events]\nFormat: Start,End,Text\nDialogue: 0:00:00.12,0:00:01.04,{\\i1}Hello, world!";
    let server = rt.block_on(Server::serve(|url| {
        vec![
            open_hit(),
            ok(json!({"link":format!("{url}download"), "file_name":"Show.S02E04.en.ass"})),
            response("200 OK", script),
        ]
    }))?;
    backend.sources = Arc::new(Ok(Some(
        server.sources(json!({"opensubtitles":true,"languages":["en"]}))?,
    )));
    let video = rt.block_on(backend.open_video(path.clone()))?;
    assert_eq!(video.found_count(), 0);
    let batch = rt.block_on(backend.search_sources(video.clone(), None))?;
    let [candidate] = batch.candidates.as_slice() else {
        panic!("expected one retrieved track")
    };
    assert_eq!(candidate.origin, crate::Origin::Download);
    assert_eq!(candidate.sources, ["OpenSubtitles · en #42"]);
    assert!(!candidate.path.exists());
    let assessment = candidate.result.as_ref().map_err(String::as_str)?;
    assert_eq!(assessment.script.as_deref(), Some(script));
    assert_eq!(assessment.cues[0].timing, 120..1040);
    assert_eq!(assessment.cues[0].text, r"{\i1}Hello, world!");
    assert!(assessment.review.is_none());

    let server = rt.block_on(Server::serve(|url| {
        vec![
            response("503 Unavailable", ""),
            response("503 Unavailable", ""),
            open_hit(),
            ok(json!({"link":format!("{url}ticket"), "file_name":"Show.S02E04.en.srt"})),
            response("200 OK", SRT),
            response("503 Unavailable", ""),
            response("503 Unavailable", ""),
            ok(json!({"status":true,"results":[],"subtitles":[]})),
        ]
    }))?;
    backend.sources = Arc::new(Ok(Some(server.sources(json!({
        "opensubtitles":true,"subdl":true,"languages":["en"]}))?)));
    let offline = dir.path().join("offline.mkv");
    fs::rename(&path, &offline)?;
    let no_text = rt.block_on(backend.search_sources(video.clone(), None))?;
    assert!(no_text.candidates.is_empty() && no_text.retryable());
    let failed = rt.block_on(backend.search_sources(video.clone(), Some(Arc::new(no_text))))?;
    assert!(failed.retryable() && failed.analysis_error.is_some());
    assert!(
        failed
            .source_summary()
            .contains("OpenSubtitles en · en #42")
    );
    fs::rename(&offline, &path)?;
    let mut first = rt.block_on(backend.search_sources(video.clone(), Some(Arc::new(failed))))?;
    assert!(first.analysis_error.is_none());
    assert!(first.retryable());
    first.candidates[0]
        .result
        .as_mut()
        .map_err(|e| e.clone())?
        .review
        .as_mut()
        .ok_or("missing review")?
        .adjust(0, 50);
    let retried = rt.block_on(backend.search_sources(video, Some(Arc::new(first))))?;
    let review = retried.candidates[0]
        .result
        .as_ref()
        .map_err(String::as_str)?
        .review
        .as_ref()
        .ok_or("missing review after retry")?;
    assert_eq!(review.sections()[0].shift_ms, 50);
    assert_eq!(server.requests().len(), 8);
    Ok(())
}

#[cfg(target_os = "linux")]
mod library;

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
    let search = || library.search(Path::new(FILE), Some(&query), &languages, None);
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
        .search(Path::new(FILE), Some(&lookup()), &languages, None)
        .await;
    let saved = serde_json::to_vec(&first)?;
    for version in [1, 2] {
        let report = library(version)?
            .search(Path::new(FILE), Some(&lookup()), &languages, Some(&saved))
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
async fn a_changed_plex_identity_invalidates_previous_provider_matches() -> Test {
    let selected = || {
        item(
            "10",
            json!({"streamType":3,"codec":"srt","selected":1,"id":81,"key":"/library/streams/81"}),
        )
    };
    let mut corrected = selected();
    corrected["grandparentTitle"] = json!("Corrected");
    let server = Server::serve(|_| {
        vec![
            metadata(vec![selected()]),
            metadata(vec![selected()]),
            response("410 Expired", ""),
            ok(json!({"data":[]})),
            metadata(vec![corrected]),
            response("200 OK", SRT),
            ok(json!({"data":[]})),
        ]
    })
    .await?;
    let mut config = plex_config(&server.url, false);
    config["opensubtitles"] = json!(true);
    let sources = server.sources(config)?;
    let first = discover(&sources, Report::default()).await;
    let next = discover(&sources, first).await;
    let requests = server.requests();
    assert_eq!(requests.len(), 7);
    assert!(requests[3].contains("query=show"));
    assert!(requests[6].contains("query=corrected"));
    assert!(next.attempts.iter().all(|attempt| attempt.result.is_ok()));
    Ok(())
}

#[tokio::test]
async fn opensubtitles_requires_one_feature_before_requesting_a_ticket() -> Test {
    let hit = |feature, parent, episode| {
        json!({"attributes":{
            "feature_details":{"feature_type":if episode {"Episode"} else {"Movie"},
                "feature_id":feature,"parent_feature_id":parent,"title":"Show","parent_title":"Show",
                "season_number":2,"episode_number":4},
            "language":"en","files":[{"file_id":12,"file_name":"Show.en.srt"}]
        }})
    };
    let mut unnamed = hit(1, 1, true);
    unnamed["attributes"]["feature_details"]["parent_title"] = serde_json::Value::Null;
    let server = Server::serve(|url| {
        vec![
            ok(json!({"data":[unnamed]})),
            ok(json!({"data":[hit(1,1,true),hit(1,2,true)]})),
            ok(json!({"data":[hit(1,1,true),hit(2,1,true)]})),
            ok(json!({"data":[hit(1,0,false),hit(2,0,false)]})),
            ok(json!({"data":[hit(1,1,true),hit(1,1,true)]})),
            ok(json!({"file_name":"Show.chs&eng.srt","link":format!("{url}ticket")})),
            response("200 OK", SRT),
        ]
    })
    .await?;
    let sources = server.sources(json!({"opensubtitles":true}))?;
    let unnamed = discover(&sources, Report::default()).await;
    assert!(matches!(
        unnamed.attempts[0].result,
        Err(Failure::Ambiguous)
    ));
    let mut movie = lookup();
    movie.episode = None;
    for query in [lookup(), lookup(), movie] {
        let result = sources
            .providers
            .opensubtitles(&sources.client, &query, "en")
            .await;
        assert!(matches!(result, Err(Failure::Ambiguous)));
    }
    assert!(server.requests().iter().all(|r| r.starts_with("GET ")));
    let report = discover(&sources, Report::default()).await;
    assert!(matches!(&report.attempts[0].result,Ok(Outcome::Track(t)) if t.bilingual));
    assert_eq!(server.requests().len(), 7);
    Ok(())
}

#[tokio::test]
async fn plex_section_and_metadata_rate_limits_cover_the_whole_batch() -> Test {
    for indexed in [false, true] {
        let server = Server::serve(|_| {
            let mut replies = vec![];
            if indexed {
                replies.push(metadata(vec![item("10", json!({"streamType":1}))]));
            }
            replies.push(response("429 Busy\r\nRetry-After: 99999999999", ""));
            replies.push(response("503 Must not reach here", ""));
            replies
        })
        .await?;
        let sources = server.sources(plex_config(&server.url, true))?;
        for _ in 0..2 {
            let report = discover(&sources, Report::default()).await;
            let Err(Failure::Throttled(until)) = report.attempts[0].result else {
                panic!("cooldown ignored")
            };
            assert!(until > http::now() && until <= http::now() + 86400);
            assert!(report.summary().contains("GMT"));
        }
        assert_eq!(server.requests().len(), if indexed { 2 } else { 1 });
    }
    Ok(())
}

#[tokio::test]
async fn a_plex_image_selection_has_no_text_and_needs_no_download() -> Test {
    let selected = || {
        metadata(vec![item(
            "10",
            json!({"streamType":3,"codec":"pgs","index":2,"selected":1}),
        )])
    };
    let server = Server::serve(|_| vec![selected(), selected()]).await?;
    let sources = server.sources(plex_config(&server.url, false))?;
    let report = discover(&sources, Report::default()).await;
    assert!(matches!(report.attempts[0].result, Ok(Outcome::ImageOnly)));
    assert!(!report.downloaded());
    assert_eq!(server.requests().len(), 2);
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
        .search(Path::new(FILE), Some(&lookup()), &langs, None)
        .await;
    assert!(first.summary().contains("1 listed"));
    first.retry_listings(&BTreeSet::from(["en"]));
    let saved = serde_json::to_vec(&first)?;
    let next = library
        .search(Path::new(FILE), Some(&lookup()), &langs, Some(&saved))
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
