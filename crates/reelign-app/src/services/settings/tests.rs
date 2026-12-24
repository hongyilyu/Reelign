use super::*;
use serde_json::json;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

type Test = Result<(), Box<dyn std::error::Error>>;

fn private_dir() -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
}

fn private(path: &Path, data: &str) -> io::Result<()> {
    fs::write(path, data)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[test]
fn private_choices_keep_existing_plex_and_language_settings() -> Test {
    let dir = private_dir()?;
    let dir = dir.path();
    let sources = json!({"languages":["fr","en"], "plex":{"url":"http://127.0.0.1:4000", "search":true,
        "mappings":[{"local":"/tv","server":"/shows","kind":"episode","section":6}]}});
    private(&dir.join(SOURCES), &sources.to_string())?;
    private(&dir.join("plex.token"), "private-plex")?;
    private(&dir.join(SUBDL), "existing")?;
    let before = read(dir)?;
    let mut draft = before;
    let choices = draft.sources.as_mut().ok_or(BAD_SOURCES)?;
    choices.library = true;
    choices.opensubtitles = true;
    draft.workflow.prepare = true;
    draft.workflow.refresh = true;
    draft.workflow.destination = SavePreference::Alternate;
    let edited = save(
        dir,
        before,
        draft,
        ProviderKeys {
            opensubtitles: Some(ProviderKey::parse("demo-key\n".into())?),
            subdl: None,
            openai: None,
        },
    )?;
    assert!(
        edited.keys.opensubtitles
            && edited.keys.subdl
            && edited.workflow.prepare
            && refresh_enabled(dir)
    );
    assert_eq!(fs::read_to_string(dir.join(OPEN))?, "demo-key");
    assert_eq!(fs::read_to_string(dir.join(SUBDL))?, "existing");
    assert_eq!(fs::read_to_string(dir.join("plex.token"))?, "private-plex");
    let edited_json: serde_json::Value = serde_json::from_slice(&fs::read(dir.join(SOURCES))?)?;
    assert_eq!(edited_json["languages"], sources["languages"]);
    assert_eq!(edited_json["plex"], sources["plex"]);
    assert_eq!(edited_json["library"], true);
    for name in [WORKFLOW, SOURCES, OPEN] {
        assert_eq!(fs::metadata(dir.join(name))?.mode() & 0o777, 0o600);
    }
    let file = fs::read_to_string(dir.join(WORKFLOW))?;
    assert!(!file.contains("key") && !file.contains("library") && !file.contains("127.0.0.1"));
    let mut local = edited;
    local.workflow.refresh = false;
    local.workflow.destination = SavePreference::Export;
    let after = save(dir, edited, local, ProviderKeys::default())?;
    assert_eq!(after, local);
    assert!(!refresh_enabled(dir));
    assert!(save(dir, edited, edited, ProviderKeys::default()).is_err());
    Ok(())
}

#[test]
fn credentials_and_damaged_private_settings_are_never_overwritten_implicitly() -> Test {
    let dir = private_dir()?;
    let dir = dir.path();
    assert_eq!(read(dir)?.workflow, WorkflowSettings::default());
    assert!(!refresh_enabled(dir));
    let original = dir.join("existing");
    private(&original, "demo")?;
    symlink(&original, dir.join(OPEN))?;
    let before = read(dir)?;
    let mut draft = before;
    draft.sources.as_mut().ok_or(BAD_SOURCES)?.library = true;
    let key = ProviderKey::parse("replacement".into())?;
    assert!(
        save(
            dir,
            before,
            draft,
            ProviderKeys {
                opensubtitles: Some(key),
                subdl: None,
                openai: None,
            }
        )
        .is_err()
    );
    assert!(!dir.join(SOURCES).exists());
    assert!(dir.join(OPEN).is_symlink());
    assert_eq!(fs::read_to_string(original)?, "demo");
    private(&dir.join(WORKFLOW), r#"{"refresh":true,"unknown":true}"#)?;
    assert!(!refresh_enabled(dir));
    assert!(read(dir).is_err());
    assert!(save(dir, before, draft, ProviderKeys::default()).is_err());
    private(&dir.join(WORKFLOW), r#"["export",true,true]"#)?;
    assert!(read(dir).is_err());
    assert!(!refresh_enabled(dir));
    private(&dir.join(WORKFLOW), r#"{"refresh":true}"#)?;
    fs::set_permissions(dir.join(WORKFLOW), fs::Permissions::from_mode(0o644))?;
    assert!(!refresh_enabled(dir));
    assert!(read(dir).is_err());
    assert!(ProviderKey::parse("bad\nkey".into()).is_err());
    Ok(())
}

#[test]
fn backend_updates_search_choices_without_restarting() -> Test {
    let dir = private_dir()?;
    let backend = Backend::start_in(dir.path().into())?;
    let runtime = &backend.runtime;
    let before = runtime.block_on(backend.workflow_settings())?;
    assert!(!backend.has_sources());
    let mut draft = before;
    draft.sources.as_mut().ok_or(BAD_SOURCES)?.subdl = true;
    let enabled = runtime.block_on(backend.set_workflow_settings(
        before,
        draft,
        ProviderKeys {
            opensubtitles: None,
            subdl: Some(ProviderKey::parse("test".into())?),
            openai: None,
        },
    ))?;
    assert!(backend.has_sources());
    assert!(!enabled.sources.ok_or(BAD_SOURCES)?.library);
    assert!(enabled.keys.subdl);
    let mut disabled = enabled;
    disabled.sources.as_mut().ok_or(BAD_SOURCES)?.subdl = false;
    let disabled = runtime.block_on(backend.set_workflow_settings(
        enabled,
        disabled,
        ProviderKeys::default(),
    ))?;
    assert!(!backend.has_sources());
    assert_eq!(runtime.block_on(backend.workflow_settings())?, disabled);
    Ok(())
}

#[tokio::test]
async fn changed_source_consent_stops_a_search_before_its_next_request() -> Test {
    use crate::services::{Failure, LibrarySources, Lookup};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        time::{Duration, timeout},
    };

    let dir = private_dir()?;
    let dir = dir.path();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let config = json!({"library":true, "plex":{
        "url":format!("http://{}", listener.local_addr()?),
        "mappings":[{"local":"/tv","server":"/shows","kind":"movie","section":1}]
    }});
    private(&dir.join(SOURCES), &config.to_string())?;
    private(&dir.join("plex.token"), "demo-token")?;
    let sources = LibrarySources::load(dir);
    let path = Path::new("/tv/Film.mkv");
    let query = Lookup::from_title("Film", None);
    let first = sources.admit(path, query.as_ref(), None).await;
    let languages = Default::default();
    let search = first.run(&languages, [0; 32], None);
    let disable = async {
        let (mut socket, _) = listener.accept().await?;
        let mut data = [0; 4096];
        assert!(socket.read(&mut data).await? > 0);
        let saved = read(dir)?;
        let mut draft = saved;
        draft.sources.as_mut().ok_or(BAD_SOURCES)?.library = false;
        save(dir, saved, draft, ProviderKeys::default())?;
        let response = r#"{"MediaContainer":{"size":1,"Metadata":[{"ratingKey":"1","Media":[{"id":2,"Part":[{"id":3,"file":"/shows/Film.mkv"}]}]}]}}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        );
        socket.write_all(reply.as_bytes()).await?;
        Ok::<_, Error>(())
    };
    let (report, result) = timeout(Duration::from_secs(3), async {
        tokio::join!(search, disable)
    })
    .await?;
    result?;
    assert!(matches!(
        report.attempts[0].result,
        Err(Failure::SettingsChanged)
    ));
    let queued = sources
        .admit(path, query.as_ref(), None)
        .await
        .run(&languages, [0; 32], None)
        .await;
    assert!(matches!(
        queued.attempts[0].result,
        Err(Failure::SettingsChanged)
    ));
    let offline = LibrarySources::load(dir)
        .admit(path, query.as_ref(), None)
        .await
        .run(&languages, [0; 32], None)
        .await;
    assert!(offline.attempts.is_empty());
    assert!(
        timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
    Ok(())
}

#[test]
fn broken_sources_leave_review_preferences_usable() -> Test {
    let dir = private_dir()?;
    let dir = dir.path();
    let sources = dir.join(SOURCES);
    private(&sources, "{")?;
    let defaults = read(dir)?;
    assert_eq!(defaults.workflow, WorkflowSettings::default());
    assert!(defaults.sources.is_none());
    for (text, mode) in [
        (r#"{"broken":1}"#, 0o600),
        ("{}", 0o644),
        ("[false,false,false,null,[]]", 0o600),
    ] {
        private(&sources, text)?;
        fs::set_permissions(&sources, fs::Permissions::from_mode(mode))?;
        private(&dir.join(WORKFLOW), r#"{"destination":"export"}"#)?;
        let before = read(dir)?;
        assert_eq!(before.workflow.destination, SavePreference::Export);
        assert!(before.sources.is_none());
        let mut invalid = before;
        invalid.sources = Some(SourceChoices::default());
        assert!(save(dir, before, invalid, ProviderKeys::default()).is_err());
        let mut draft = before;
        draft.workflow.prepare = true;
        draft.workflow.refresh = true;
        draft.workflow.destination = SavePreference::Alternate;
        save(dir, before, draft, ProviderKeys::default())?;
        assert_eq!(read(dir)?, draft);
        assert!(refresh_enabled(dir));
        assert_eq!(fs::read_to_string(&sources)?, text);
        assert_eq!(fs::metadata(&sources)?.mode() & 0o777, mode);
    }
    Ok(())
}

#[test]
fn new_data_folder_is_private_and_existing_modes_are_preserved() -> Test {
    let parent = private_dir()?;
    let dir = parent.path().join("reelign");
    for mode in [0o700, 0o775] {
        if mode == 0o775 {
            fs::set_permissions(&dir, fs::Permissions::from_mode(mode))?;
        }
        let backend = Backend::start_in(dir.clone())?;
        backend.runtime.block_on(backend.check_limit())?;
        assert_eq!(fs::metadata(&dir)?.mode() & 0o777, mode);
        let saved = read(&dir)?;
        let mut draft = saved;
        draft.workflow.prepare = !draft.workflow.prepare;
        if mode == 0o775 {
            let error = save(&dir, saved, draft, ProviderKeys::default())
                .err()
                .ok_or("Saved to a group-writable folder")?;
            let message = error.to_string();
            assert!(message.contains(&dir.display().to_string()));
            assert!(message.contains("0700"));
            assert_eq!(fs::metadata(&dir)?.mode() & 0o777, mode);
            assert_eq!(read(&dir)?, saved);
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        }
        save(&dir, saved, draft, ProviderKeys::default())?;
        assert_eq!(read(&dir)?, draft);
    }
    Ok(())
}

#[test]
fn running_worker_allows_review_preferences_only() -> Test {
    let dir = private_dir()?;
    let dir = dir.path();
    let worker = crate::worker_file(&dir.join("worker.lock"))?;
    worker.try_lock()?;
    let saved = read(dir)?;
    let mut draft = saved;
    draft.sources.as_mut().ok_or(BAD_SOURCES)?.library = true;
    assert!(matches!(
        save(dir, saved, draft, ProviderKeys::default()),
        Err(Error::Invalid(PAUSE_BEFORE_CHANGING_SOURCES))
    ));
    let key = ProviderKey::parse("fixture".into())?;
    assert!(
        save(
            dir,
            saved,
            saved,
            ProviderKeys {
                opensubtitles: Some(key),
                subdl: None,
                openai: None,
            }
        )
        .is_err()
    );
    assert!(!dir.join(OPEN).exists());
    assert!(!dir.join(SOURCES).exists());
    let mut local = saved;
    local.workflow.prepare = true;
    save(dir, saved, local, ProviderKeys::default())?;
    worker.unlock()?;
    save(dir, local, draft, ProviderKeys::default())?;
    assert!(read(dir)?.sources.ok_or(BAD_SOURCES)?.library);
    Ok(())
}

#[test]
fn the_openai_key_is_private_and_changes_during_a_check_without_repeating_searches() -> Test {
    let dir = private_dir()?;
    let dir = dir.path();
    let worker = crate::worker_file(&dir.join("worker.lock"))?;
    worker.try_lock()?;
    let saved = read(dir)?;
    assert!(!saved.workflow.ai && !saved.keys.openai);
    assert_eq!((ai_films(dir), openai_key(dir).is_none()), (None, true));
    let mut draft = saved;
    draft.workflow.ai = true;
    let keys = ProviderKeys {
        openai: Some(ProviderKey::parse("sk-private\n".into())?),
        ..ProviderKeys::default()
    };
    let searches = config::revision(dir);
    let edited = save(dir, saved, draft, keys)?;
    assert_eq!(config::revision(dir), searches);
    assert!(edited.keys.openai && edited.workflow.ai);
    assert_eq!(ai_films(dir), std::num::NonZeroU16::new(1));
    let key = dir.join(OPENAI);
    assert_eq!(fs::read_to_string(&key)?, "sk-private");
    assert_eq!(fs::metadata(&key)?.mode() & 0o777, 0o600);
    assert!(!format!("{edited:?}").contains("sk-private"));
    fs::set_permissions(&key, fs::Permissions::from_mode(0o644))?;
    assert!(openai_key(dir).is_none());
    // Settings from before AI timing leave it off.
    private(&dir.join(WORKFLOW), r#"{"prepare": true}"#)?;
    assert_eq!(ai_films(dir), None);
    Ok(())
}
