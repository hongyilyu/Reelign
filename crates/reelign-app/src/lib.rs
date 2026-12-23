//! Desktop backend. GPUI sends typed commands and never holds a database connection.

#![deny(missing_docs)]

mod catalog;
mod comparison;
mod discovery;
mod review;
pub use reelign_core::Section;
pub use review::Review;
mod export;
pub use export::CopyKind;
mod video;

use std::{io, path::PathBuf, process::ExitCode};

use laravel::{
    Application,
    config::{Env, database::ConnectionConfig},
    db,
};
use tokio::{
    runtime::{Builder, Runtime},
    sync::{mpsc, oneshot},
};

pub use catalog::Command;
pub use comparison::{Assessment, Candidate, Comparison, Evidence};
pub use reelign_core::{Alignment, Cue, Fit, LibraryRoot, ReviewReason};
pub use video::Video;

db::migrations!(fn migrations = "database/migrations");

/// Failures delivered to the desktop without discarding the last good snapshot.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Configuration, boot or migration failed.
    #[error("Could not start Reelign: {0}")]
    Startup(String),
    /// A requested directory could not be opened.
    #[error("Cannot access folder: {0}")]
    Folder(#[from] io::Error),
    /// A database operation failed.
    #[error("Catalog operation failed: {0}")]
    Catalog(laravel::Error),
    /// The command channel closed before a reply arrived.
    #[error("The background service stopped")]
    Disconnected,
}

impl From<laravel::Error> for Error {
    fn from(error: laravel::Error) -> Self {
        Self::Catalog(error)
    }
}

fn data_dir() -> io::Result<PathBuf> {
    dirs::data_local_dir()
        .map(|dir| dir.join("reelign"))
        .ok_or_else(|| io::Error::other("no local application data directory"))
}

fn application(dir: PathBuf) -> laravel::Result<Application> {
    std::fs::create_dir_all(&dir)?;
    Application::configure()
        // A desktop launch must not pick up a web project's .env in the current directory.
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.base_path = dir;
            config.database.default = "sqlite".into();
            config.database.connections.insert(
                "sqlite".into(),
                ConnectionConfig::new(
                    "sqlite://reelign.sqlite?mode=rwc&journal_mode=wal&busy_timeout=5000",
                ),
            );
            config.queue.default = "database".into();
        })
        .with_migrations(migrations())
        .booted(|_| async { db::migrate().await.map(|_| ()) })
        .try_create()
        .map_err(Into::into)
}

async fn boot(dir: PathBuf) -> laravel::Result<Application> {
    let app = application(dir)?;
    app.boot().await?;
    Ok(app)
}

/// Run Laravel only for `queue:work`. All other launches continue to GPUI.
pub fn worker_mode() -> Result<Option<ExitCode>, Error> {
    if std::env::args_os().nth(1).as_deref() != Some("queue:work".as_ref()) {
        return Ok(None);
    }
    let app = application(data_dir()?).map_err(|err| Error::Startup(err.to_string()))?;
    Ok(Some(app.run()))
}

type Snapshot = Result<Vec<LibraryRoot>, Error>;

struct Request {
    command: Command,
    reply: oneshot::Sender<Snapshot>,
}

/// An ordered command channel and its background Tokio runtime.
pub struct Backend {
    requests: mpsc::Sender<Request>,
    runtime: Runtime,
}

impl Backend {
    /// Boot the local catalog on a background thread. The first request waits for migrations.
    pub fn start() -> io::Result<Self> {
        Self::start_in(data_dir()?)
    }

    fn start_in(dir: PathBuf) -> io::Result<Self> {
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let (requests, mut inbox) = mpsc::channel::<Request>(8);
        runtime.spawn(async move {
            let app = boot(dir).await;

            while let Some(Request { command, reply }) = inbox.recv().await {
                let result = match &app {
                    Ok(app) => app.scope(async || catalog::execute(command).await).await,
                    Err(err) => Err(Error::Startup(err.to_string())),
                };
                let _ = reply.send(result);
            }
        });
        Ok(Self { requests, runtime })
    }

    /// Compare local subtitles against a trusted reference without modifying any files.
    /// Reference failures stop the comparison. Each candidate reports its own errors.
    /// Each file may contain up to 4 MiB. Successfully parsed files, including the
    /// reference, share a 16 MiB input budget in selection order.
    pub fn compare(
        &self,
        reference: PathBuf,
        candidates: Vec<PathBuf>,
    ) -> impl Future<Output = Result<Comparison, String>> + use<> {
        let runtime = self.runtime.handle().clone();
        async move {
            runtime
                .spawn_blocking(move || comparison::compare(reference, candidates))
                .await
                .map_err(|err| format!("Subtitle comparison stopped ({err})"))?
        }
    }

    /// Return the current folder list after executing a command.
    pub fn execute(&self, command: Command) -> impl Future<Output = Snapshot> + use<> {
        let requests = self.requests.clone();
        async move {
            let (reply, response) = oneshot::channel();
            requests
                .send(Request { command, reply })
                .await
                .map_err(|_| Error::Disconnected)?;
            response.await.map_err(|_| Error::Disconnected)?
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Backend {
        fn send(&self, command: Command) -> Snapshot {
            self.runtime.block_on(self.execute(command))
        }
    }

    #[test]
    fn folders_survive_restarts_and_disconnected_mounts() -> Result<(), Error> {
        let data = tempfile::tempdir()?;
        let media = tempfile::tempdir()?;
        let path = media.path().canonicalize()?;
        let backend = Backend::start_in(data.path().into())?;
        assert!(backend.send(Command::List)?.is_empty());
        let roots = backend.send(Command::Add(path.clone()))?;
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].path, path);
        assert_eq!(backend.send(Command::Add(path.join(".")))?, roots);
        drop(backend);
        media.close()?;

        let backend = Backend::start_in(data.path().into())?;
        assert_eq!(backend.send(Command::List)?, roots);
        assert!(backend.send(Command::Forget(roots[0].id))?.is_empty());
        Ok(())
    }

    #[test]
    fn forgetting_a_folder_preserves_its_files_and_handles_non_utf8_paths() -> Result<(), Error> {
        use std::{ffi::OsString, fs, os::unix::ffi::OsStringExt};

        let data = tempfile::tempdir()?;
        let media = tempfile::tempdir()?;
        let path = media
            .path()
            .canonicalize()?
            .join(OsString::from_vec(b"TV-\xff".to_vec()));
        fs::create_dir(&path)?;
        let original = path.join("episode.srt");
        fs::write(&original, b"original")?;

        let backend = Backend::start_in(data.path().into())?;
        let roots = backend.send(Command::Add(path.clone()))?;
        assert_eq!(roots[0].path, path);
        backend.send(Command::Forget(roots[0].id))?;
        assert_eq!(fs::read(original)?, b"original");
        Ok(())
    }

    #[test]
    fn a_file_is_not_a_library_root() -> Result<(), Error> {
        let data = tempfile::tempdir()?;
        let file = tempfile::NamedTempFile::new()?;
        let backend = Backend::start_in(data.path().into())?;
        assert!(matches!(
            backend.send(Command::Add(file.path().into())),
            Err(Error::Folder(_))
        ));
        assert!(backend.send(Command::List)?.is_empty());
        Ok(())
    }
}
