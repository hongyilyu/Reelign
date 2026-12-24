//! The speech model is fetched once from a fixed revision. A file only gets its
//! final name after its contents match the published checksum.

use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use reqwest::{Client, StatusCode, header, redirect};
use sha2::{Digest, Sha256};
use tokio::{
    fs::{self, File, OpenOptions},
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
};

use super::Outage;

/// Bytes of the model on this computer while a download runs, otherwise zero.
static RECEIVED: AtomicU64 = AtomicU64::new(0);
const ATTEMPTS: u8 = 3;

pub(crate) struct Source {
    pub url: String,
    pub name: &'static str,
    pub size: u64,
    /// Lowercase hexadecimal.
    pub sha256: String,
}

/// Recognizes the words.
pub(crate) const WORDS: &str = "ggml-large-v3-turbo-q5_0.bin";
/// Finds where anyone speaks at all.
pub(crate) const VOICE: &str = "ggml-silero-v6.2.0.bin";

pub(crate) fn sources() -> Vec<Source> {
    vec![
        Source {
            url: "https://huggingface.co/ggml-org/whisper-vad/resolve/9ffd54a1e1ee413ddf265af9913beaf518d1639b/ggml-silero-v6.2.0.bin".into(),
            name: VOICE,
            size: 885_098,
            sha256: "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987".into(),
        },
        Source {
            url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-large-v3-turbo-q5_0.bin".into(),
            name: WORDS,
            size: 574_041_195,
            sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2".into(),
        },
    ]
}

pub(crate) fn folder(data: &Path) -> PathBuf {
    data.join("models")
}

/// Received and total bytes. Nothing counts as received before a download starts.
pub(crate) fn progress(sources: &[Source]) -> (u64, u64) {
    let total = sources.iter().map(|source| source.size).sum();
    (RECEIVED.load(Ordering::Relaxed), total)
}

/// A complete file is only ever installed after it was verified.
pub(crate) fn installed(folder: &Path, sources: &[Source]) -> bool {
    sources.iter().all(|source| {
        std::fs::metadata(folder.join(source.name))
            .is_ok_and(|file| file.is_file() && file.len() == source.size)
    })
}

pub(crate) async fn install(folder: &Path, sources: &[Source]) -> Result<(), Outage> {
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            RECEIVED.store(0, Ordering::Relaxed);
        }
    }
    let _done = Done;
    let mut before = 0;
    for source in sources {
        if !installed(folder, std::slice::from_ref(source)) {
            let mut attempt = 1;
            while let Err(error) = source.fetch(folder, before).await {
                eprintln!("Cannot download the speech model: {error}");
                if attempt == ATTEMPTS {
                    return Err(Outage::Model);
                }
                attempt += 1;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
        before += source.size;
    }
    Ok(())
}

impl Source {
    /// Continue an interrupted download, or start over if the server cannot.
    async fn fetch(&self, folder: &Path, before: u64) -> io::Result<()> {
        fs::create_dir_all(folder).await?;
        let partial = folder.join(format!("{}.part", self.name));
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&partial)
            .await?;
        let mut hash = Sha256::new();
        let mut received = read_back(&mut file, &mut hash).await?;
        if received != self.size {
            let client = Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .read_timeout(Duration::from_secs(60))
                .https_only(self.url.starts_with("https:"))
                .redirect(redirect::Policy::limited(5))
                .user_agent(concat!("Reelign v", env!("CARGO_PKG_VERSION")))
                .build()
                .map_err(unnamed)?;
            let range = format!("bytes={received}-");
            let request = client.get(&self.url).header(header::RANGE, range);
            let mut response = request.send().await.map_err(unnamed)?;
            if response.status() != StatusCode::PARTIAL_CONTENT {
                if response.status() != StatusCode::OK {
                    if response.status() == StatusCode::RANGE_NOT_SATISFIABLE {
                        file.set_len(0).await?;
                    }
                    return Err(io::Error::other(response.status().to_string()));
                }
                file.set_len(0).await?;
                file.rewind().await?;
                (hash, received) = (Sha256::new(), 0);
            }
            while let Some(chunk) = response.chunk().await.map_err(unnamed)? {
                file.write_all(&chunk).await?;
                hash.update(&chunk);
                received += chunk.len() as u64;
                RECEIVED.store(before + received, Ordering::Relaxed);
                if received > self.size {
                    break;
                }
            }
            file.sync_all().await?;
        }
        let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if received < self.size {
            return Err(io::Error::other("The connection closed early."));
        }
        if received != self.size || digest != self.sha256 {
            fs::remove_file(&partial).await?;
            return Err(io::Error::other("The file does not match its checksum."));
        }
        fs::rename(&partial, folder.join(self.name)).await?;
        File::open(folder).await?.sync_all().await
    }
}

async fn read_back(file: &mut File, hash: &mut Sha256) -> io::Result<u64> {
    let mut buffer = vec![0; 1 << 20];
    let mut length = 0;
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            return Ok(length);
        }
        hash.update(&buffer[..read]);
        length += read as u64;
    }
}

/// A redirected address can carry a signature.
fn unnamed(error: reqwest::Error) -> io::Error {
    io::Error::other(error.without_url())
}

#[cfg(test)]
mod tests;
