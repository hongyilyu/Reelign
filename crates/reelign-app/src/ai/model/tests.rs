use super::*;
use crate::ai::stand_in::{Service, reply};

type Test = Result<(), Box<dyn std::error::Error>>;

const MODEL: &[u8] = b"a speech model, only shorter";

fn source(service: &Service) -> Source {
    let digest = Sha256::digest(MODEL);
    Source {
        url: service.url.to_string(),
        name: "model.bin",
        size: MODEL.len() as u64,
        sha256: digest.iter().map(|b| format!("{b:02x}")).collect(),
    }
}

/// Serves the rest of the file from where the request says.
fn resumable(head: &str) -> Vec<u8> {
    let from = head
        .lines()
        .find_map(|line| line.strip_prefix("range: bytes=")?.strip_suffix('-'))
        .and_then(|from| from.parse().ok());
    match from {
        Some(from) => reply("206 Partial Content", &MODEL[from..]),
        None => reply("200 OK", MODEL),
    }
}

#[tokio::test]
async fn an_interrupted_download_continues_and_appears_only_when_complete() -> Test {
    let dir = tempfile::tempdir()?;
    let folder = dir.path().join("models");
    let service = Service::start(|head, _| resumable(head)).await?;
    let model = [source(&service)];
    std::fs::create_dir(&folder)?;
    std::fs::write(folder.join("model.bin.part"), &MODEL[..10])?;
    assert!(!installed(&folder, &model));
    install(&folder, &model).await?;
    assert!(installed(&folder, &model));
    assert_eq!(std::fs::read(folder.join("model.bin"))?, MODEL);
    assert!(!folder.join("model.bin.part").exists());
    assert!(service.requests()[0].0.contains("range: bytes=10-"));
    // Nothing is left to do, so nothing is asked for.
    install(&folder, &model).await?;
    assert_eq!(service.requests().len(), 1);
    Ok(())
}

#[tokio::test]
async fn starts_over_if_the_server_cannot_continue_or_the_start_is_damaged() -> Test {
    let dir = tempfile::tempdir()?;
    let whole = Service::start(|_, _| reply("200 OK", MODEL)).await?;
    std::fs::write(dir.path().join("model.bin.part"), &MODEL[..10])?;
    install(dir.path(), &[source(&whole)]).await?;
    assert_eq!(std::fs::read(dir.path().join("model.bin"))?, MODEL);

    let dir = tempfile::tempdir()?;
    let service = Service::start(|head, _| resumable(head)).await?;
    std::fs::write(dir.path().join("model.bin.part"), b"something else")?;
    install_with(dir.path(), &[source(&service)], Duration::ZERO).await?;
    assert_eq!(std::fs::read(dir.path().join("model.bin"))?, MODEL);
    assert_eq!(service.requests().len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_wrong_file_is_never_installed() -> Test {
    let dir = tempfile::tempdir()?;
    let other = vec![b'x'; MODEL.len()];
    let service = Service::start(move |_, _| reply("200 OK", &other)).await?;
    let model = [source(&service)];
    let result = install_with(dir.path(), &model, Duration::ZERO).await;
    assert_eq!(result, Err(Outage::Model));
    assert!(!installed(dir.path(), &model));
    assert_eq!(std::fs::read_dir(dir.path())?.count(), 0);
    let missing = Service::start(|_, _| reply("404 Not Found", "")).await?;
    let result = install_with(dir.path(), &[source(&missing)], Duration::ZERO).await;
    assert_eq!(result, Err(Outage::Model));
    assert!(!dir.path().join("model.bin").exists());
    Ok(())
}
