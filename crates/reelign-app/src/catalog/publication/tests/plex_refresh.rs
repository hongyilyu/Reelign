use super::*;
use crate::services::{Report, Sources};
use serde_json::{Value, json};
use std::{collections::BTreeSet, os::unix::fs::MetadataExt};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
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

    async fn run(&self, command: Command, replies: &[(&str, &str, Value)]) -> crate::Snapshot {
        self.script(execute(command), replies, |_| {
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
        assert!(server.run(retry(), &[]).await.is_err());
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
