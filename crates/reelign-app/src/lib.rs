//! Desktop backend. GPUI sends typed commands and never holds a database connection.

#![deny(missing_docs)]

mod ai;
mod catalog;
mod comparison;
mod discovery;
mod review;
mod services;
mod text;
pub use reelign_core::Section;
pub use review::Review;
mod export;
pub use export::CopyKind;
mod video;
mod voice;

use std::{
    fs::File, io, num::NonZeroU16, os::unix::fs::DirBuilderExt, path::PathBuf, process::ExitCode,
    sync::Arc,
};

use laravel::{
    Application,
    config::{Env, database::ConnectionConfig},
    db,
};
use tokio::{
    runtime::{Builder, Runtime},
    sync::{Mutex, Notify, mpsc, oneshot},
};

pub use catalog::{
    AiTiming, Approval, Catalog, Change, Command, Doubt, Edition, Episode, Fix, Gap, Inspection,
    Item, Line, Needs, Outcome, Place, Preview, Problem, Proposal, Publication, Question, Save,
    SaveState, Series, Shared, Target, Untimed, Verdict,
};
pub use comparison::{Assessment, Candidate, Comparison, Evidence, Origin};
pub use reelign_core::{
    Alignment, Cue, EditionState, Fit, LibraryRoot, ReviewReason, without_tags,
};
pub use services::{
    PAUSE_BEFORE_CHANGING_SOURCES, ProviderKey, ProviderKeys, SavePreference, SettingsSnapshot,
    SourceChoices, WorkflowSettings,
};
pub use video::Video;

db::migrations!(fn migrations = "database/migrations");

/// Parse a positive whole number in the format accepted by Laravel's queue:work.
pub fn parse_check_limit(value: &str) -> Result<NonZeroU16, Error> {
    let value = value.trim();
    if !value.bytes().all(|b| b.is_ascii_digit()) || value.trim_start_matches('0').is_empty() {
        return Err(Error::Invalid("Enter a positive whole number."));
    }
    value.parse().map_err(|_| {
        Error::Invalid("Laravel’s queue cannot accept more than 65,535 simultaneous checks.")
    })
}

/// Parse how many films AI timing may work on at once.
pub fn parse_film_limit(value: &str) -> Result<NonZeroU16, Error> {
    const MOST: u16 = 16;
    (value.trim().parse().ok())
        .filter(|films: &NonZeroU16| films.get() <= MOST)
        .ok_or(Error::Invalid("Enter a whole number from 1 to 16."))
}

/// Failures delivered to the desktop without discarding the last good snapshot.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Configuration, boot or migration failed.
    #[error("Could not start Reelign: {0}")]
    Startup(String),
    /// A requested directory could not be opened.
    #[error("{}", file_problem(.0))]
    Folder(#[from] io::Error),
    /// One or more selected folders could not be scanned.
    #[error("{0}")]
    Scan(String),
    /// Some operations in a batch failed. The others took effect.
    #[error("{failed} of {total} failed. {first}")]
    Partial {
        /// Operations that failed.
        failed: usize,
        /// Operations requested together.
        total: usize,
        /// First failure, in request order.
        first: Box<Error>,
    },
    /// A database operation failed.
    #[error("Catalog operation failed: {0}")]
    Catalog(laravel::Error),
    /// User action cannot be applied to the current catalog.
    #[error("{0}")]
    Invalid(&'static str),
    /// Stored evidence could not be encoded or read.
    #[error("Cannot read or store library evidence: {0}")]
    Evidence(#[from] serde_json::Error),
    /// The command channel closed before a reply arrived.
    #[error("The background service stopped")]
    Disconnected,
}

/// Checks of our own already say what is wrong. The system's errors need to be told apart.
fn file_problem(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(_) => format!("Cannot access folder: {error}"),
        None => error.to_string(),
    }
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

fn create_data_dir(dir: &std::path::Path) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

enum Mode {
    Desktop,
    Worker { expected_count: Option<NonZeroU16> },
}

fn application(dir: PathBuf, mode: Mode) -> laravel::Result<Application> {
    create_data_dir(&dir)?;
    let library = matches!(mode, Mode::Worker { .. }).then(|| services::LibrarySources::load(&dir));
    Application::configure()
        .with_services(move |app| {
            if let Some(library) = library {
                app.instance(library);
            }
        })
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
            config.queue.add_connection(
                "database",
                laravel::config::queue::DatabaseQueue::new().queue("media"),
            );
        })
        .with_migrations(migrations())
        .booted(move |_| async move {
            db::migrate().await?;
            catalog::refresh_version().await?;
            if let Mode::Worker { expected_count } = mode {
                catalog::prepare_worker(expected_count).await?;
            }
            Ok::<(), laravel::Error>(())
        })
        .try_create()
        .map_err(Into::into)
}

async fn boot(dir: PathBuf) -> laravel::Result<Application> {
    let app = application(dir, Mode::Desktop)?;
    app.boot().await?;
    Ok(app)
}

fn try_lock(file: File) -> io::Result<Option<File>> {
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(err)) => Err(err),
    }
}

fn worker_file(path: &std::path::Path) -> io::Result<File> {
    File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
}

// Take this before worker.lock. A desktop holds it across its worker's
// lifetime and crash recovery. A manual launch has no supervisor to do so.
fn try_launch_guard(worker_lock: &std::path::Path) -> io::Result<Option<File>> {
    try_lock(worker_file(&worker_lock.with_file_name("launch.lock"))?)
}

/// Run Laravel for `queue:work` or the speech model for AI timing. All other launches continue to GPUI.
pub fn worker_mode() -> Result<Option<ExitCode>, Error> {
    match std::env::args_os().nth(1) {
        Some(mode) if mode == "queue:work" => {}
        Some(mode) if mode == ai::speech::COMMAND => {
            return ai::speech::run(std::env::args_os().skip(2)).map(Some);
        }
        _ => return Ok(None),
    }
    let dir = data_dir()?;
    create_data_dir(&dir)?;
    let worker_lock = dir.join("worker.lock");
    let expected_count =
        catalog::managed_worker_count().map_err(|err| Error::Startup(err.to_string()))?;
    let _manual_guard = if expected_count.is_none() {
        let Some(guard) = try_launch_guard(&worker_lock)
            .map_err(|err| Error::Startup(format!("Cannot access launch lock: {err}")))?
        else {
            return Ok(Some(ExitCode::from(75)));
        };
        Some(guard)
    } else {
        None
    };
    // Even a managed child can briefly outlive its desktop.
    let Some(_lock) = worker_file(&worker_lock)
        .and_then(try_lock)
        .map_err(|err| Error::Startup(format!("Cannot access worker lock: {err}")))?
    else {
        return Ok(Some(ExitCode::from(75)));
    };
    let app = application(dir, Mode::Worker { expected_count })
        .map_err(|err| Error::Startup(err.to_string()))?;
    Ok(Some(app.run()))
}

type Snapshot = Result<Catalog, Error>;

enum Request {
    Execute(Command, oneshot::Sender<Snapshot>),
    Inspect(i64, oneshot::Sender<Result<Inspection, Error>>),
    CheckLimit(oneshot::Sender<Result<i64, Error>>),
    SetCheckLimit(NonZeroU16, oneshot::Sender<Result<(), Error>>),
}

impl Request {
    fn fail(self, error: Error) {
        match self {
            Self::Execute(_, reply) => {
                let _ = reply.send(Err(error));
            }
            Self::Inspect(_, reply) => {
                let _ = reply.send(Err(error));
            }
            Self::CheckLimit(reply) => {
                let _ = reply.send(Err(error));
            }
            Self::SetCheckLimit(_, reply) => {
                let _ = reply.send(Err(error));
            }
        }
    }
}

fn respond(reply: oneshot::Sender<Snapshot>, result: Snapshot, wake: &Notify) {
    if result.as_ref().is_ok_and(|catalog| catalog.checking) {
        wake.notify_one();
    }
    let _ = reply.send(result);
}

// No film starts while checks run. Anything else a refresh would tell AI timing
// can wait for its own look every 5 seconds.
fn wakes_ai(refresh: bool, result: &Snapshot) -> bool {
    !(refresh && result.as_ref().is_ok_and(|catalog| catalog.checking))
}

// Serialize folder changes across processes without holding a database
// transaction during directory traversal.
async fn update_folders(lock: Arc<Mutex<PathBuf>>, command: Command) -> Snapshot {
    let path = lock.lock().await;
    let guard = try_lock(File::create(&*path)?)?.ok_or(Error::Invalid(
        "Another window is updating folders. Try again when it finishes.",
    ))?;
    let result = catalog::execute(command).await;
    // A concurrently spawned decoder can inherit the descriptor until exec.
    let _ = guard.unlock();
    result
}

/// Catalog commands and a separate lane for potentially slow filesystem scans.
pub struct Backend {
    video_sources: Arc<services::VideoSources>,
    requests: mpsc::Sender<Request>,
    refreshes: Arc<Mutex<mpsc::UnboundedReceiver<i64>>>,
    runtime: Runtime,
}

impl Backend {
    /// Boot the local catalog on a background thread. The first request waits for migrations.
    pub fn start() -> io::Result<Self> {
        Self::launch(data_dir()?, Some(std::env::current_exe()?))
    }

    #[cfg(test)]
    fn start_in(dir: PathBuf) -> io::Result<Self> {
        Self::launch(dir, None)
    }

    fn launch(dir: PathBuf, executable: Option<PathBuf>) -> io::Result<Self> {
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let video_sources = Arc::new(services::VideoSources::new(dir.clone()));
        let (requests, mut inbox) = mpsc::channel::<Request>(8);
        let (told, refreshes) = mpsc::unbounded_channel();
        runtime.spawn(async move {
            let folders = Arc::new(Mutex::new(dir.join("folders.lock")));
            let worker_lock = dir.join("worker.lock");
            let data = dir.clone();
            let app = match boot(dir).await {
                Ok(app) => app,
                Err(err) => {
                    while let Some(request) = inbox.recv().await {
                        request.fail(Error::Startup(err.to_string()));
                    }
                    return;
                }
            };
            let wake = Arc::new(Notify::new());
            let ai_wake = Arc::new(Notify::new());
            let plex_wake = Arc::new(Notify::new());
            tokio::spawn(catalog::supervise_refreshes(
                app.clone(),
                data.clone(),
                catalog::REFRESH_PAUSES,
                plex_wake.clone(),
                told,
            ));
            if let Some(exe) = executable {
                let lane = catalog::Lane {
                    dir: data,
                    exe: exe.clone(),
                    openai: ai::luna::address(),
                    model: ai::model::sources(),
                };
                tokio::spawn(catalog::supervise_ai(
                    app.clone(),
                    Arc::new(lane),
                    ai_wake.clone(),
                ));
                tokio::spawn(catalog::supervise(
                    app.clone(),
                    exe,
                    worker_lock,
                    wake.clone(),
                ));
            }
            while let Some(request) = inbox.recv().await {
                match request {
                    Request::Execute(command, reply) if command.needs_folder_lock() => {
                        let (app, folders, wake) = (app.clone(), folders.clone(), wake.clone());
                        let plex_wake = plex_wake.clone();
                        tokio::spawn(async move {
                            // A stalled share must not block the runtime's single async thread.
                            let result = tokio::task::spawn_blocking(move || {
                                tokio::runtime::Handle::current().block_on(
                                    app.scope(async || update_folders(folders, command).await),
                                )
                            })
                            .await
                            .unwrap_or(Err(Error::Invalid(
                                "Background operation failed. Verify its status before retrying.",
                            )));
                            respond(reply, result, &wake);
                            // Plex may have to hear about a new copy, or a drive is back.
                            plex_wake.notify_one();
                        });
                    }
                    Request::Execute(command, reply) => {
                        let refresh = matches!(command, Command::List);
                        let result = app.scope(async || catalog::execute(command).await).await;
                        if wakes_ai(refresh, &result) {
                            ai_wake.notify_one();
                        }
                        respond(reply, result, &wake);
                    }
                    Request::Inspect(id, reply) => {
                        let result = app.scope(async || catalog::inspect(id).await).await;
                        let _ = reply.send(result);
                    }
                    Request::CheckLimit(reply) => {
                        let _ = reply.send(app.scope(async || catalog::check_limit().await).await);
                    }
                    Request::SetCheckLimit(count, reply) => {
                        let _ = reply.send(
                            app.scope(async || catalog::set_check_limit(count).await)
                                .await,
                        );
                    }
                }
            }
        });
        Ok(Self {
            requests,
            refreshes: Arc::new(Mutex::new(refreshes)),
            runtime,
            video_sources,
        })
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

    /// Return the current catalog after executing a command.
    pub fn execute(&self, command: Command) -> impl Future<Output = Snapshot> + use<> {
        self.request(move |reply| Request::Execute(command, reply))
    }

    /// The next saved copy that Plex was told about in the background.
    pub fn refreshed(&self) -> impl Future<Output = Option<i64>> + use<> {
        let refreshes = self.refreshes.clone();
        async move { refreshes.lock().await.recv().await }
    }

    /// Read at least one stored candidate without opening the media folder.
    pub fn inspect(&self, id: i64) -> impl Future<Output = Result<Inspection, Error>> + use<> {
        self.request(move |reply| Request::Inspect(id, reply))
    }

    /// Videos seen so far by the folder scan in progress.
    pub fn videos_found(&self) -> usize {
        catalog::scan::FOUND.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Received and total bytes of the speech model for AI timing, until it is complete.
    pub fn model_download(&self) -> Option<(u64, u64)> {
        let sources = ai::model::sources();
        let folder = ai::model::folder(&self.video_sources.dir);
        (!ai::model::installed(&folder, &sources)).then(|| ai::model::progress(&sources))
    }

    /// Read the saved count unchanged, even if this queue version cannot run it.
    pub fn check_limit(&self) -> impl Future<Output = Result<i64, Error>> + use<> {
        self.request(Request::CheckLimit)
    }

    /// Save a validated count for the next worker without waking the current batch.
    pub fn set_check_limit(
        &self,
        count: NonZeroU16,
    ) -> impl Future<Output = Result<(), Error>> + use<> {
        self.request(move |reply| Request::SetCheckLimit(count, reply))
    }

    fn request<T: 'static, F: FnOnce(oneshot::Sender<Result<T, Error>>) -> Request>(
        &self,
        build: F,
    ) -> impl Future<Output = Result<T, Error>> + use<T, F> {
        let requests = self.requests.clone();
        let (reply, response) = oneshot::channel();
        let request = build(reply);
        async move {
            requests
                .send(request)
                .await
                .map_err(|_| Error::Disconnected)?;
            response.await.map_err(|_| Error::Disconnected)?
        }
    }
}

#[cfg(test)]
mod tests {
    mod library;
    pub(crate) mod spoken;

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
        assert!(backend.send(Command::List)?.roots.is_empty());
        let catalog = backend.send(Command::Add(vec![path.clone()]))?;
        assert_eq!(catalog.roots.len(), 1);
        assert_eq!(catalog.roots[0].path, path);
        assert_eq!(backend.send(Command::Add(vec![path.join(".")]))?, catalog);
        drop(backend);
        media.close()?;

        let backend = Backend::start_in(data.path().into())?;
        assert_eq!(backend.send(Command::List)?, catalog);
        assert!(
            backend
                .send(Command::Forget(catalog.roots[0].id))?
                .roots
                .is_empty()
        );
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
        let catalog = backend.send(Command::Add(vec![path.clone()]))?;
        assert_eq!(catalog.roots[0].path, path);
        backend.send(Command::Forget(catalog.roots[0].id))?;
        assert_eq!(fs::read(original)?, b"original");
        Ok(())
    }

    #[test]
    fn a_refresh_leaves_ai_timing_alone_only_while_checks_run() {
        let wakes = |refresh, checking| {
            let catalog = Catalog {
                checking,
                ..Catalog::default()
            };
            wakes_ai(refresh, &Ok(catalog))
        };
        assert!(!wakes(true, true));
        assert!(wakes(true, false));
        // Turning AI timing on.
        assert!(wakes(false, true));
    }

    #[test]
    fn a_film_limit_is_a_small_whole_number() {
        for (text, films) in [
            ("1", Some(1)),
            (" 16 ", Some(16)),
            ("0", None),
            ("17", None),
        ] {
            let parsed = parse_film_limit(text).ok().map(NonZeroU16::get);
            assert_eq!(parsed, films, "{text}");
        }
        assert!(parse_film_limit("").is_err() && parse_film_limit("1.5").is_err());
    }

    #[test]
    fn a_file_is_not_a_library_root() -> Result<(), Error> {
        let data = tempfile::tempdir()?;
        let file = tempfile::NamedTempFile::new()?;
        let backend = Backend::start_in(data.path().into())?;
        assert!(matches!(
            backend.send(Command::Add(vec![file.path().into()])),
            Err(Error::Scan(_))
        ));
        assert!(backend.send(Command::List)?.roots.is_empty());
        Ok(())
    }
}
