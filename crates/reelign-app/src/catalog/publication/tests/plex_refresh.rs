use super::*;
use crate::Catalog;
use crate::services::{Report, Sources};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    os::unix::fs::MetadataExt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{Notify, mpsc},
    time::timeout,
};

const SECTION: &str = "GET /library/sections/7/all?type=1 HTTP/1.1";
const ITEM: &str = "GET /library/metadata/741 HTTP/1.1";
const PUT: &str = "PUT /library/metadata/741/refresh HTTP/1.1";
const REMOTE: &str = "/mapped/Film (2025).mkv";

fn movie() -> Value {
    let mut body = movie_without_section();
    body["MediaContainer"]["Metadata"][0]["librarySectionID"] = json!(7);
    body
}

fn movie_without_section() -> Value {
    json!({"MediaContainer":{"size":1,"Metadata":[{
        "ratingKey":"741", "type":"movie", "title":"Film",
        "year":2025, "editionTitle":"Original",
        "Media":[{"id":52, "Part":[{"id":95,"file":REMOTE,"Stream":[
            {"streamType":3,"selected":true,"codec":"srt","id":80,"key":"never-download"}
        ]}]}]
    }]}})
}

fn private(path: &Path, value: &str) -> io::Result<()> {
    fs::write(path, value)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

struct Server {
    listener: TcpListener,
    sources: Value,
    dir: PathBuf,
    output: PathBuf,
}

impl Server {
    async fn new(dir: &Path, f: &Fixture) -> Result<Self, Error> {
        Self::discover(dir, f, SECTION, movie()).await
    }

    async fn discover(
        dir: &Path,
        f: &Fixture,
        section: &str,
        mut original: Value,
    ) -> Result<Self, Error> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let kind = &original["MediaContainer"]["Metadata"][0]["type"];
        let sources = json!({"plex":{"url":url,"search":true,"mappings":[{
            "local":f.root.path(), "server":"/mapped", "section":7, "kind":kind
        }]}});
        private(&dir.join("sources.json"), &sources.to_string())?;
        private(&dir.join("plex.token"), "fixture-token")?;
        let server = Self {
            listener,
            sources,
            dir: dir.to_owned(),
            output: f.output.clone(),
        };
        let client = Sources::load(dir)
            .map_err(|_| Error::Invalid("Invalid fixture"))?
            .ok_or(Error::Invalid("Missing Plex configuration"))?;
        original["MediaContainer"]["Metadata"][0]["Media"][0]["Part"][0]["Stream"] = json!([]);
        let report = server
            .script(
                client.discover(&f.video, None, &BTreeSet::new(), Report::default(), &[]),
                &[
                    (section, "200 OK", original.clone()),
                    (ITEM, "200 OK", original),
                ],
                |_| Ok(()),
            )
            .await?;
        let edition = f.edition;
        let checked = serde_json::to_string(
            &report
                .edition
                .ok_or(Error::Invalid("Missing Plex edition"))?,
        )?;
        db::query!("UPDATE editions SET plex_edition={checked} WHERE id={edition}")
            .update()
            .await?;
        Ok(server)
    }

    fn enable(&self, enabled: bool) -> io::Result<()> {
        private(
            &self.dir.join("workflow.json"),
            &json!({"refresh":enabled}).to_string(),
        )
    }

    /// Execute a command, with the refresh that follows a save.
    async fn run(&self, command: Command, replies: &[(&str, &str, Value)]) -> crate::Snapshot {
        let action = async {
            let saves = matches!(command, Command::Publish(_));
            let catalog = execute(command).await?;
            if !saves {
                return Ok(catalog);
            }
            refresh::round(&self.dir, &mut (0, 0), &mpsc::unbounded_channel().0).await?;
            execute(Command::List).await
        };
        self.script(action, replies, |_| {
            assert!(self.output.is_file());
            Ok(())
        })
        .await?
    }

    // Poll both sides together so any extra request fails this test.
    async fn script<T>(
        &self,
        action: impl Future<Output = T>,
        replies: &[(&str, &str, Value)],
        before_reply: impl Fn(&str) -> io::Result<()>,
    ) -> io::Result<T> {
        let mut remaining = replies.iter();
        let serve = async {
            loop {
                let (mut socket, _) = self.listener.accept().await?;
                let mut headers = BufReader::new(&mut socket).lines();
                let line = headers.next_line().await?;
                let Some((expected, status, body)) = remaining.next() else {
                    panic!("Unexpected Plex request {line:?}");
                };
                assert_eq!(line.as_deref(), Some(*expected));
                let mut authorized = false;
                while let Some(header) = headers.next_line().await? {
                    if header.is_empty() {
                        break;
                    }
                    authorized |= header.eq_ignore_ascii_case("x-plex-token: fixture-token");
                }
                assert!(authorized);
                before_reply(expected)?;
                let data = body.to_string();
                let response = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{data}",
                    data.len()
                );
                socket.write_all(response.as_bytes()).await?;
            }
        };
        let result = tokio::select! {
            outcome = action => Ok(outcome),
            error = serve => error,
        };
        assert!(remaining.next().is_none(), "Missing Plex request");
        result
    }
}

#[tokio::test]
async fn retry_rechecks_the_original_mapping_and_part_without_rewriting() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let server = Server::new(data.path(), &f).await?;
        server.enable(true)?;
        let approval = f.approve(Proposal::Offset).await?;
        let metadata = (ITEM, "200 OK", movie());
        let catalog = server
            .run(
                save(approval),
                &[
                    metadata.clone(),
                    (PUT, "503 Unavailable", json!("private error fixture-token")),
                ],
            )
            .await?;
        let saved = &catalog.items[0].editions[0].publications[0];
        assert_eq!(saved.state, SaveState::Saved);
        assert!(saved.needs_refresh && !saved.refreshed);
        assert_eq!(
            saved.detail.as_deref(),
            Some("Plex did not confirm the refresh request.")
        );
        let before = f.output.metadata()?;
        let retry = || Command::RetryRefresh(saved.id);
        server.enable(false)?;
        assert!(server.run(retry(), &[]).await.is_err());
        server.enable(true)?;
        let sources = data.path().join("sources.json");
        let other = TcpListener::bind("127.0.0.1:0").await?;
        let mut moved = server.sources.clone();
        moved["plex"]["url"] = json!(format!("http://{}", other.local_addr()?));
        private(&sources, &moved.to_string())?;
        tokio::select! {
            result = server.run(retry(), &[]) => assert!(result.is_err()),
            _ = other.accept() => panic!("Contacted an unrelated server"),
        }
        for change in 0..5 {
            let mut changed = server.sources.clone();
            let mapping = &mut changed["plex"]["mappings"][0];
            match change {
                0 => mapping["server"] = json!("/other"),
                1 => mapping["section"] = json!(8),
                2 => mapping["local"] = json!(f.root.path().join("elsewhere")),
                3 => mapping["kind"] = json!("episode"),
                _ => changed["plex"]["mappings"] = json!([mapping, mapping]),
            }
            private(&sources, &changed.to_string())?;
            assert!(server.run(retry(), &[]).await.is_err());
        }
        private(&sources, &server.sources.to_string())?;
        for change in 0..11 {
            let mut changed = movie();
            let row = &mut changed["MediaContainer"]["Metadata"][0];
            match change {
                0 => row["Media"][0]["Part"][0]["id"] = json!(96),
                1 => row["Media"][0]["id"] = json!(53),
                2 => row["Media"][0]["Part"][0]["file"] = json!("/mapped/Other.mkv"),
                3 => row["editionTitle"] = json!("Extended"),
                4 => row["year"] = json!(2024),
                5 => row["librarySectionID"] = json!(8),
                6 => row["ratingKey"] = json!("742"),
                7 => row["title"] = json!("Other"),
                8 => row["type"] = json!("episode"),
                9 => changed["MediaContainer"]["librarySectionID"] = json!(8),
                _ => {
                    let duplicate = json!({"id":95, "file":"/mapped/Other.mkv"});
                    let parts = &mut row["Media"][0]["Part"];
                    *parts = json!([parts[0], duplicate]);
                }
            }
            assert!(
                server
                    .run(retry(), &[(ITEM, "200 OK", changed)])
                    .await
                    .is_err()
            );
        }
        let redirect = (
            PUT,
            "307 Temporary Redirect\r\nLocation: /should-never-follow",
            Value::Null,
        );
        let failed = server.run(retry(), &[metadata, redirect]).await?;
        assert!(failed.items[0].editions[0].publications[0].needs_refresh);
        let mut container = movie_without_section();
        container["MediaContainer"]["librarySectionID"] = json!(7);
        let success = server
            .run(
                retry(),
                &[(ITEM, "200 OK", container), (PUT, "200 OK", Value::Null)],
            )
            .await?;
        let refreshed = &success.items[0].editions[0].publications[0];
        assert!(refreshed.refreshed && !refreshed.needs_refresh);
        assert!(refreshed.detail.is_none());
        assert_eq!(server.run(retry(), &[]).await?, success);
        let after = f.output.metadata()?;
        assert_eq!(
            (before.ino(), before.modified()?),
            (after.ino(), after.modified()?)
        );
        assert_eq!(fs::read_to_string(&f.output)?, RETIMED);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn only_missing_section_ids_require_a_matching_section_listing() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let server = Server::new(data.path(), &f).await?;
        server.enable(true)?;
        let approval = f.approve(Proposal::Offset).await?;
        let metadata = (ITEM, "200 OK", movie_without_section());
        let mut moved = movie();
        moved["MediaContainer"]["Metadata"][0]["ratingKey"] = json!("742");
        let catalog = server
            .run(
                save(approval),
                &[metadata.clone(), (SECTION, "200 OK", moved.clone())],
            )
            .await?;
        let saved = &catalog.items[0].editions[0].publications[0];
        assert!(saved.needs_refresh);
        let retry = || Command::RetryRefresh(saved.id);
        let mut other_section = movie();
        other_section["MediaContainer"]["librarySectionID"] = json!(8);
        let mut ambiguous = movie();
        let list = &mut ambiguous["MediaContainer"];
        list["size"] = json!(2);
        list["Metadata"] = json!([list["Metadata"][0], moved["MediaContainer"]["Metadata"][0]]);
        for wrong in [other_section, ambiguous] {
            assert!(
                server
                    .run(retry(), &[metadata.clone(), (SECTION, "200 OK", wrong)])
                    .await
                    .is_err()
            );
        }
        let success = server
            .run(
                retry(),
                &[
                    metadata,
                    (SECTION, "200 OK", movie_without_section()),
                    (PUT, "200 OK", Value::Null),
                ],
            )
            .await?;
        assert!(success.items[0].editions[0].publications[0].refreshed);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn episode_refresh_requires_the_checked_show_season_and_episode() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let mut episode = movie();
        let row = &mut episode["MediaContainer"]["Metadata"][0];
        row["type"] = json!("episode");
        row["grandparentTitle"] = json!("Show");
        row["grandparentRatingKey"] = json!("17");
        row["parentIndex"] = json!(2);
        row["index"] = json!(4);
        let server = Server::discover(
            data.path(),
            &f,
            "GET /library/sections/7/all?type=4 HTTP/1.1",
            episode.clone(),
        )
        .await?;
        server.enable(true)?;
        let approval = f.approve(Proposal::Offset).await?;
        let catalog = server
            .run(save(approval), &[(ITEM, "503 Offline", Value::Null)])
            .await?;
        let saved = &catalog.items[0].editions[0].publications[0];
        let retry = || Command::RetryRefresh(saved.id);
        for (field, value) in [
            ("grandparentTitle", json!("Other")),
            ("grandparentRatingKey", json!("18")),
            ("parentIndex", json!(3)),
            ("index", json!(5)),
        ] {
            let mut changed = episode.clone();
            changed["MediaContainer"]["Metadata"][0][field] = value;
            assert!(
                server
                    .run(retry(), &[(ITEM, "200 OK", changed)])
                    .await
                    .is_err()
            );
        }
        let success = server
            .run(
                retry(),
                &[(ITEM, "200 OK", episode), (PUT, "200 OK", Value::Null)],
            )
            .await?;
        assert!(success.items[0].editions[0].publications[0].refreshed);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn insecure_token_and_changed_video_block_requests() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let server = Server::new(data.path(), &f).await?;
        server.enable(true)?;
        let token = data.path().join("plex.token");
        fs::set_permissions(&token, fs::Permissions::from_mode(0o644))?;
        let approval = f.approve(Proposal::Offset).await?;
        let catalog = server.run(save(approval), &[]).await?;
        let saved = &catalog.items[0].editions[0].publications[0];
        assert_eq!(saved.state, SaveState::Saved);
        assert!(saved.needs_refresh);
        private(&token, "fixture-token")?;
        fs::write(&f.video, "different video")?;
        assert!(
            server
                .run(Command::RetryRefresh(saved.id), &[])
                .await
                .is_err()
        );
        assert_eq!(fs::read_to_string(&f.output)?, RETIMED);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refresh_is_opt_in_and_requires_a_verified_library_copy() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let server = Server::new(data.path(), &f).await?;
        let approval = f.approve(Proposal::Offset).await?;
        let catalog = server.run(save(approval), &[]).await?;
        let saved = &catalog.items[0].editions[0].publications[0];
        assert!(!saved.needs_refresh && !saved.refreshed);
        execute(Command::Undo(vec![saved.id])).await?;
        server.enable(true)?;
        let approval = f.approve(Proposal::Offset).await?;
        let export = Command::Publish(vec![crate::Fix {
            approval,
            target: Target::English,
            save: Save::Export,
            shift_ms: 0,
        }]);
        let catalog = server.run(export, &[]).await?;
        let local = &catalog.items[0].editions[0].publications[0];
        assert_eq!(local.state, SaveState::Exported);
        assert!(!local.needs_refresh && !local.refreshed);
        assert!(
            server
                .run(Command::RetryRefresh(local.id), &[])
                .await
                .is_err()
        );
        let catalog = server
            .run(save(approval), &[(ITEM, "503 Offline", Value::Null)])
            .await?;
        let saved = &catalog.items[0].editions[0].publications[0];
        assert_eq!(saved.state, SaveState::Saved);
        assert!(saved.needs_refresh);
        // Switched off, the copy goes on waiting.
        server.enable(false)?;
        let (mut turn, told) = ((0, 0), mpsc::unbounded_channel().0);
        let round = refresh::round(data.path(), &mut turn, &told);
        assert_eq!(server.script(round, &[], |_| Ok(())).await??, Some(0));
        server.enable(true)?;
        let retry = || Command::RetryRefresh(saved.id);
        let replies = [(ITEM, "200 OK", movie())];
        let revoked = server
            .script(execute(retry()), &replies, |_| server.enable(false))
            .await??;
        assert!(revoked.items[0].editions[0].publications[0].needs_refresh);
        server.enable(true)?;
        let sources = data.path().join("sources.json");
        let reconfigured = server
            .script(execute(retry()), &replies, |_| private(&sources, "{}"))
            .await??;
        assert!(reconfigured.items[0].editions[0].publications[0].needs_refresh);
        private(&sources, &server.sources.to_string())?;
        let changed = server
            .script(execute(retry()), &replies, |_| {
                fs::write(&f.output, "changed")
            })
            .await?;
        assert!(changed.is_err());
        assert!(
            server
                .run(Command::RetryRefresh(saved.id), &[])
                .await
                .is_err()
        );
        Ok(())
    })
    .await
}

/// The next request and what it asks for.
async fn heard(listener: &TcpListener) -> io::Result<(TcpStream, String)> {
    let (mut socket, _) = timeout(Duration::from_secs(20), listener.accept()).await??;
    let mut lines = BufReader::new(&mut socket).lines();
    let first = lines.next_line().await?.unwrap_or_default();
    while lines
        .next_line()
        .await?
        .is_some_and(|line| !line.is_empty())
    {}
    Ok((socket, first))
}

async fn answer(mut socket: TcpStream, status: &str, body: &str) -> io::Result<()> {
    let length = body.len();
    let head = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {length}");
    socket
        .write_all(format!("{head}\r\n\r\n{body}").as_bytes())
        .await
}

#[test]
fn a_save_never_waits_for_plex_and_its_refresh_survives_a_restart() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let runtime = tokio::runtime::Runtime::new()?;
    let (f, server, saves) = runtime.block_on(async {
        let app = boot(data.path().into()).await?;
        app.scope(async || {
            let f = Fixture::new().await?;
            let server = Server::new(data.path(), &f).await?;
            server.enable(true)?;
            let outdated = f.approve(Proposal::Offset).await?;
            let approval = f.approve(Proposal::Offset).await?;
            Ok::<_, Error>((f, server, vec![reviewed(outdated), reviewed(approval)]))
        })
        .await
    })?;
    let start = || crate::Backend::start_in(data.path().into());
    let run = |backend: &crate::Backend, command| runtime.block_on(backend.execute(command));
    let copy = |catalog: Catalog| catalog.items[0].editions[0].publications[0].clone();

    let backend = start()?;
    // Plex hears about what was saved, also if the rest failed.
    let partly = run(&backend, Command::Publish(saves));
    assert!(matches!(partly, Err(Error::Partial { failed: 1, .. })));
    let saved = copy(run(&backend, Command::List)?);
    assert!(saved.state == SaveState::Saved && saved.needs_refresh);
    let (silent, asked) = runtime.block_on(heard(&server.listener))?;
    assert_eq!(asked, ITEM);
    // Plex has not answered yet. Work on the folders goes on.
    assert!(copy(run(&backend, Command::Rescan(f.folder))?).needs_refresh);
    // It was done during a round, so the next one starts without a pause.
    let ended = Instant::now();
    drop(silent);
    let (silent, asked) = runtime.block_on(heard(&server.listener))?;
    assert_eq!(asked, ITEM);
    assert!(ended.elapsed() < refresh::PAUSES[0]);
    drop(backend);
    drop(silent);

    let backend = start()?;
    let told = runtime.block_on(async {
        for (expected, body) in [(ITEM, movie().to_string()), (PUT, String::new())] {
            let (socket, asked) = heard(&server.listener).await?;
            assert_eq!(asked, expected);
            answer(socket, "200 OK", &body).await?;
        }
        let told = timeout(Duration::from_secs(20), backend.refreshed()).await?;
        Ok::<_, io::Error>(told)
    })?;
    let refreshed = copy(run(&backend, Command::List)?);
    assert_eq!(told, Some(refreshed.id));
    assert!(refreshed.refreshed && !refreshed.needs_refresh);
    Ok(())
}

#[tokio::test]
async fn a_copy_undone_or_forgotten_while_plex_thinks_is_not_refreshed() -> Result<(), Error> {
    struct Slow(Mutex<Option<Command>>);
    impl Plex for Slow {
        fn verify<'a>(&'a self, _: &'a Path, _: &'a refresh::Item) -> refresh::Request<'a> {
            Box::pin(async {
                let command = self.0.lock().map_err(|_| ())?.take().ok_or(())?;
                execute(command).await.map(|_| ()).map_err(|_| ())
            })
        }
        fn refresh(&self, _: u64) -> refresh::Request<'_> {
            panic!("Refreshed a copy that is gone")
        }
    }
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        for undo in [true, false] {
            let f = Fixture::new().await?;
            let server = Server::new(data.path(), &f).await?;
            server.enable(true)?;
            let catalog = execute(save(f.approve(Proposal::Offset).await?)).await?;
            let editions = catalog.items.iter().flat_map(|item| &item.editions);
            let mut copies = editions.flat_map(|edition| &edition.publications);
            let copy = copies.find(|copy| copy.needs_refresh);
            let id = copy.ok_or(Error::Invalid("Missing copy"))?.id;
            let command = if undo {
                Command::Undo(vec![id])
            } else {
                Command::Forget(f.folder)
            };
            let slow = Slow(Mutex::new(Some(command)));
            assert!(refresh::request(id, &slow).await.is_err());
            assert_eq!(f.output.exists(), !undo);
        }
        let (mut turn, told) = ((0, 0), mpsc::unbounded_channel().0);
        let round = refresh::round(data.path(), &mut turn, &told);
        assert_eq!(round.await?, None, "No copy waits any more");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_retry_has_nothing_left_to_do_if_the_background_was_first() -> Result<(), Error> {
    struct Overtaken;
    impl Plex for Overtaken {
        fn verify<'a>(&'a self, _: &'a Path, _: &'a refresh::Item) -> refresh::Request<'a> {
            Box::pin(async {
                let told = db::query!("UPDATE publications SET refresh='sent'");
                told.update().await.map(|_| ()).map_err(|_| ())
            })
        }
        fn refresh(&self, _: u64) -> refresh::Request<'_> {
            panic!("Refreshed a copy twice")
        }
    }
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let server = Server::new(data.path(), &f).await?;
        server.enable(true)?;
        let catalog = execute(save(f.approve(Proposal::Offset).await?)).await?;
        let id = catalog.items[0].editions[0].publications[0].id;
        let retry = || crate::catalog::execute_with(Command::RetryRefresh(id), Some(&Overtaken));
        assert!(retry().await?.items[0].editions[0].publications[0].refreshed);
        // An undone copy is not one that Plex has.
        let undone = execute(Command::Undo(vec![id])).await?;
        assert!(retry().await.is_err());
        let mut noted = undone.clone();
        noted.note_refreshed(&[id].into());
        assert_eq!(noted, undone);
        Ok(())
    })
    .await
}

/// Films with the Plex keys 1, 2 and so on. Each has a saved copy that Plex has to hear about.
async fn waiting(data: &Path, plex: &TcpListener, count: u64) -> Result<Vec<Fixture>, Error> {
    let url = format!("http://{}", plex.local_addr()?);
    let (mut films, mut mappings) = (vec![], vec![]);
    for key in 1..=count {
        let f = Fixture::new().await?;
        let folder = format!("/mapped/{key}");
        let item = json!({
            "server":url, "section":7, "remote":format!("{folder}/Film (2025).mkv"),
            "id":{"rating_key":key, "media":52, "part":95}, "edition_title":"Original",
            "lookup":{"title":"Film", "year":2025}
        });
        let (id, item) = (f.edition, item.to_string());
        db::query!("UPDATE editions SET plex_edition={item} WHERE id={id}")
            .update()
            .await?;
        mappings.push(json!({
            "local":f.root.path(), "server":folder, "section":7, "kind":"movie"
        }));
        films.push(f);
    }
    let sources = json!({"plex":{"url":url, "mappings":mappings}});
    private(&data.join("sources.json"), &sources.to_string())?;
    private(&data.join("plex.token"), "fixture-token")?;
    private(&data.join("workflow.json"), r#"{"refresh":true}"#)?;
    for f in &films {
        execute(save(f.approve(Proposal::Offset).await?)).await?;
    }
    Ok(films)
}

/// The next request in short, as "GET 1".
async fn heard_short(plex: &TcpListener) -> io::Result<(TcpStream, String)> {
    let (socket, asked) = heard(plex).await?;
    let mut words = asked.split(['/', ' ']);
    let (verb, key) = (words.next(), words.nth(3));
    let short = [verb, key].map(Option::unwrap_or_default).join(" ");
    Ok((socket, short))
}

/// Answer the next request. Plex refuses those in `refused`.
async fn serve(plex: &TcpListener, refused: &[&str]) -> io::Result<String> {
    let (socket, asked) = heard_short(plex).await?;
    let key = &asked[4..];
    if refused.contains(&asked.as_str()) {
        answer(socket, "404 Not Found", "").await?;
    } else {
        let mut film = movie();
        let row = &mut film["MediaContainer"]["Metadata"][0];
        row["ratingKey"] = json!(key);
        row["Media"][0]["Part"][0]["file"] = json!(format!("/mapped/{key}/Film (2025).mkv"));
        answer(socket, "200 OK", &film.to_string()).await?;
    }
    Ok(asked)
}

#[tokio::test]
async fn a_silent_plex_is_asked_again_and_one_copy_never_holds_up_the_others() -> Result<(), Error>
{
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let _films = waiting(data.path(), &listener, 3).await?;
        let mut shown = execute(Command::List).await?;
        let (told, mut news) = mpsc::unbounded_channel();
        let plex = async {
            let mut all = vec![];
            for _ in 0..2 {
                let (silent, asked) = heard_short(&listener).await?;
                tokio::time::sleep(refresh::SILENCE + Duration::from_millis(100)).await;
                drop(silent);
                // The others are not asked for now either.
                let early = timeout(Duration::from_millis(100), listener.accept()).await;
                assert!(early.is_err());
                all.push(asked);
            }
            for _ in 0..5 {
                all.push(serve(&listener, &["GET 2"]).await?);
            }
            for expected in [Some(3), Some(1)] {
                let told = timeout(Duration::from_secs(20), news.recv()).await?;
                assert_eq!(told, expected);
            }
            Ok::<_, io::Error>(all)
        };
        let pauses = [Duration::from_millis(300)];
        let lane = refresh::supervise(
            app.clone(),
            data.path().into(),
            &pauses,
            Arc::default(),
            told,
        );
        let all = tokio::select! {
            () = lane => panic!("The supervisor ended"),
            result = plex => result?,
        };
        let then = ["GET 3", "PUT 3", "GET 1", "PUT 1", "GET 2"];
        assert_eq!(all, [&["GET 1", "GET 2"], &then[..]].concat());
        let waiting = db::query!("SELECT id FROM publications WHERE refresh != 'sent'");
        assert_eq!(waiting.scalar::<i64>().await?, Some(2));
        // The window has to look as if it had read the library again.
        shown.note_refreshed(&[1, 3].into());
        assert_eq!(shown, execute(Command::List).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn pauses_grow_until_plex_takes_a_copy_or_the_user_does_something() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let _films = waiting(data.path(), &listener, 2).await?;
        let wake = Arc::new(Notify::new());
        let (told, mut news) = mpsc::unbounded_channel();
        let round = async |refused: &[&str], expected: &[&str]| {
            for expected in expected {
                assert_eq!(serve(&listener, refused).await?, *expected);
            }
            Ok::<_, io::Error>(())
        };
        let plex = async {
            let none = ["GET 1", "GET 2"];
            round(&none, &none).await?;
            round(&none, &none).await?;
            // The second pause is an hour long.
            let early = timeout(Duration::from_secs(1), listener.accept()).await;
            assert!(early.is_err());
            // A save ends it, and the next pause is short again.
            wake.notify_one();
            let one = ["GET 1", "PUT 1", "GET 2"];
            round(&["PUT 1", "GET 2"], &one).await?;
            // Plex refused that refresh, so nobody hears about it and it is asked again.
            assert!(news.try_recv().is_err());
            round(&["GET 2"], &one).await?;
            assert_eq!(news.try_recv(), Ok(1));
            // The pause after a success is short too.
            round(&["GET 2"], &["GET 2"]).await
        };
        let pauses = [Duration::from_millis(20), Duration::from_hours(1)];
        let lane = refresh::supervise(app.clone(), data.path().into(), &pauses, wake.clone(), told);
        tokio::select! {
            () = lane => panic!("The supervisor ended"),
            result = plex => Ok(result?),
        }
    })
    .await
}

#[tokio::test]
async fn only_one_window_asks_plex_at_a_time() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let server = Server::new(data.path(), &f).await?;
        server.enable(true)?;
        execute(save(f.approve(Proposal::Offset).await?)).await?;
        let other = fs::File::create(data.path().join("refresh.lock"))?;
        other.lock()?;
        let (mut turn, told) = ((0, 0), mpsc::unbounded_channel().0);
        let round = refresh::round(data.path(), &mut turn, &told);
        assert_eq!(server.script(round, &[], |_| Ok(())).await??, Some(0));
        other.unlock()?;
        let replies = [(ITEM, "200 OK", movie()), (PUT, "200 OK", Value::Null)];
        let round = refresh::round(data.path(), &mut turn, &told);
        let sent = server.script(round, &replies, |_| {
            assert!(other.try_lock().is_err());
            Ok(())
        });
        assert_eq!(sent.await??, Some(1));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_new_save_ends_a_round_and_comes_first_in_the_next() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let _films = waiting(data.path(), &listener, 4).await?;
        let new = db::query!("UPDATE publications SET refresh=NULL WHERE id > 2");
        new.update().await?;
        let (mut turn, told) = ((0, 0), mpsc::unbounded_channel().0);
        let plex = async {
            let (socket, asked) = heard_short(&listener).await?;
            let new = db::query!("UPDATE publications SET refresh='pending' WHERE id > 2");
            new.update().await?;
            answer(socket, "404 Not Found", "").await?;
            Ok::<_, Error>(asked)
        };
        let round = refresh::round(data.path(), &mut turn, &told);
        let (sent, asked) = tokio::join!(round, plex);
        assert_eq!((sent?, asked?.as_str()), (Some(0), "GET 1"));
        let plex = async {
            // A slow answer is not a silence, also not for the copies after it.
            tokio::time::sleep(refresh::SILENCE + Duration::from_millis(100)).await;
            let mut films = String::new();
            for _ in 0..7 {
                films += &serve(&listener, &["GET 2"]).await?[4..];
            }
            Ok::<_, io::Error>(films)
        };
        let round = refresh::round(data.path(), &mut turn, &told);
        let (sent, films) = tokio::join!(round, plex);
        assert_eq!((sent?, films?.as_str()), (Some(3), "3344211"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_round_that_fails_is_not_the_last() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let _films = waiting(data.path(), &listener, 1).await?;
        let lock = data.path().join("refresh.lock");
        fs::create_dir(&lock)?;
        let plex = async {
            let early = timeout(Duration::from_millis(300), listener.accept()).await;
            assert!(early.is_err(), "Asked without the lock");
            fs::remove_dir(&lock)?;
            serve(&listener, &[]).await
        };
        let pauses = [Duration::from_millis(20)];
        let lane = refresh::supervise(
            app.clone(),
            data.path().into(),
            &pauses,
            Arc::default(),
            mpsc::unbounded_channel().0,
        );
        tokio::select! {
            () = lane => panic!("The supervisor ended"),
            asked = plex => assert_eq!(asked?, "GET 1"),
        }
        Ok(())
    })
    .await
}
