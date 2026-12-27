//! Local, bounded media decoding. Only the speech decisions survive a batch.

use std::{
    collections::BTreeSet,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread::{self, ScopedJoinHandle},
    time::Duration,
};

use reelign_core::SpeechTrack;
use serde::Deserialize;
use tokio::{
    io::AsyncReadExt,
    process::{ChildStdout, Command},
    runtime::Handle,
    task::spawn_blocking,
    time::timeout,
};
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};
use whisper_rs::WhisperVadContext;

use crate::{
    Backend, Comparison, Target, comparison, discovery,
    voice::{self, RATE},
};
pub(super) mod subtitles;

/// A local video and the audio stream to use as its timing source.
#[derive(Clone, Debug)]
pub struct Video {
    path: PathBuf,
    tracks: Vec<Stream>,
    selected: usize,
    nearby: Vec<PathBuf>,
    subtitles: Vec<Stream>,
    start_ms: i64,
    pub(super) duration_ms: Option<u32>,
}

impl Video {
    /// File selected by the user.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Matching text subtitles beside the video and in its subtitle folders.
    pub fn nearby(&self) -> &[PathBuf] {
        &self.nearby
    }

    /// Total local and readable embedded subtitle candidates.
    pub fn found_count(&self) -> usize {
        self.nearby.len() + self.subtitles.iter().filter(|s| s.text_track()).count()
    }

    /// Audio track number, language and title, when present in the container.
    pub fn audio_label(&self) -> String {
        let stream = &self.tracks[self.selected];
        let mut label = format!("Audio {} of {}", self.selected + 1, self.tracks.len());
        for part in [stream.tags.language(), stream.tags.title.as_deref()]
            .into_iter()
            .flatten()
        {
            if !part.is_empty() && part != "und" {
                label.push_str(" · ");
                label.push_str(part);
            }
        }
        label
    }

    /// Container index of the selected audio stream.
    pub(crate) fn stream(&self) -> u32 {
        self.tracks[self.selected].index
    }

    /// Whether the user can switch between different streams.
    pub fn multiple_tracks(&self) -> bool {
        self.tracks.len() > 1
    }

    /// Move to the next audio stream in container order.
    pub fn next_track(&mut self) {
        self.selected = (self.selected + 1) % self.tracks.len();
    }
}

#[derive(Deserialize)]
struct Probe {
    streams: Vec<Stream>,
    #[serde(default)]
    format: Format,
}

#[derive(Default, Deserialize)]
struct Format {
    format_name: Option<String>,
    duration: Option<String>,
    start_time: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct Stream {
    index: u32,
    codec_type: String,
    codec_name: Option<String>,
    #[serde(default)]
    tags: Tags,
    #[serde(default)]
    disposition: Disposition,
}

#[derive(Default, Clone, Debug, Deserialize)]
struct Tags {
    language: Option<String>,
    title: Option<String>,
}

impl Tags {
    fn language(&self) -> Option<&str> {
        self.language.as_deref().filter(|code| {
            !code.is_empty()
                && *code != "und"
                && code.len() <= 12
                && code.chars().all(|c| c.is_ascii_alphanumeric())
        })
    }
}

#[derive(Default, Clone, Debug, Deserialize)]
#[serde(default)]
struct Disposition {
    default: u8,
    attached_pic: u8,
    forced: u8,
}

impl Backend {
    /// Read container metadata without decoding the movie.
    pub fn open_video(&self, path: PathBuf) -> impl Future<Output = Result<Video, String>> + use<> {
        self.background(async move {
            // Keep the selected name and directory for symlinks and relative arguments.
            let path = std::path::absolute(path).map_err(|e| e.to_string())?;
            let lookup = path.clone();
            let candidates = spawn_blocking(move || discovery::nearby(&lookup))
                .await
                .map_err(|e| e.to_string())?;
            probe(path, candidates).await
        })
    }

    /// Detect speech once on the chosen stream and compare all selected text subtitles to it.
    /// Dropping the future stops the decoder. No media or subtitle is modified.
    pub fn sync_video(
        &self,
        video: Video,
        paths: Vec<PathBuf>,
    ) -> impl Future<Output = Result<Comparison, String>> + use<> {
        self.background(analyze(video, paths))
    }

    /// Compare additional local files without repeating network searches.
    pub fn add_subtitles(
        &self,
        video: Video,
        mut paths: Vec<PathBuf>,
        previous: Arc<Comparison>,
    ) -> impl Future<Output = Result<Comparison, String>> + use<> {
        paths.extend(
            previous
                .candidates
                .iter()
                .filter(|c| c.origin == crate::Origin::File)
                .map(|c| c.path.clone()),
        );
        paths.extend_from_slice(video.nearby());
        let local = self.sync_video(video, paths);
        self.background(async move {
            let mut batch = local.await?;
            if batch.reference != previous.reference {
                return Err("Choose the original video to add subtitles.".into());
            }
            spawn_blocking(move || {
                batch.attach(previous.report.clone());
                batch
            })
            .await
            .map_err(|e| e.to_string())
        })
    }

    /// Show the optional search action only after the user supplies source settings.
    pub fn has_sources(&self) -> bool {
        self.video_sources.enabled()
    }

    /// Run an explicit search or retry for an open video, retaining existing evidence.
    pub fn search_sources(
        &self,
        video: Video,
        previous: Option<Arc<Comparison>>,
        defaults: &[Target],
    ) -> impl Future<Output = Result<Comparison, String>> + use<> {
        let video_sources = self.video_sources.clone();
        let defaults = if defaults.is_empty() {
            &[Target::English]
        } else {
            defaults
        };
        let defaults: BTreeSet<_> = defaults
            .iter()
            .flat_map(|t| t.languages())
            .map(|s| s.to_string())
            .collect();
        self.background(async move {
            let mut batch = match previous {
                Some(batch) if batch.reference == video.path => {
                    spawn_blocking(move || Arc::unwrap_or_clone(batch))
                        .await
                        .map_err(|e| e.to_string())?
                }
                Some(_) => return Err("Choose the original video to retry.".into()),
                None => Comparison::empty(video.path.clone()),
            };
            let (revision, sources) = video_sources.current();
            let mut report = std::mem::take(&mut batch.report);
            if report.revision != revision {
                report = Default::default();
                report.revision = revision;
            }
            match sources.as_ref() {
                Ok(Some(sources)) => {
                    let lookup = discovery::Name::parse(&video.path).lookup();
                    let languages = if sources.languages.is_empty() {
                        &defaults
                    } else {
                        &sources.languages
                    };
                    report = sources
                        .discover(&video.path, lookup.as_ref(), languages, report, &[])
                        .await;
                }
                Err(err) => report.record(crate::services::Source::Settings, "", Err(*err)),
                Ok(None) => {}
            }
            if batch.candidates.is_empty() {
                match analyze_if_needed(video, &report).await {
                    Ok(analyzed) => batch = analyzed,
                    Err(error) => {
                        batch.analysis_error = Some(error);
                        batch.report = report;
                        return Ok(batch);
                    }
                }
            }
            spawn_blocking(move || {
                batch.attach(report);
                batch
            })
            .await
            .map_err(|e| e.to_string())
        })
    }

    fn background<T: Send + 'static, F: Future<Output = Result<T, String>> + Send + 'static>(
        &self,
        job: F,
    ) -> impl Future<Output = Result<T, String>> + use<T, F> {
        let handle = AbortOnDropHandle::new(self.runtime.spawn(job));
        async move {
            handle
                .await
                .map_err(|e| format!("Media analysis stopped ({e})"))?
        }
    }
}

pub(crate) async fn analyze_if_needed(
    video: Video,
    search: &crate::services::Report,
) -> Result<Comparison, String> {
    if video.found_count() == 0 && !search.downloaded() {
        return Ok(Comparison::empty(video.path));
    }
    let paths = video.nearby().to_vec();
    analyze(video, paths).await
}

async fn analyze(video: Video, paths: Vec<PathBuf>) -> Result<Comparison, String> {
    let metadata = tokio::fs::metadata(&video.path)
        .await
        .map_err(|err| err.to_string())?;
    if !metadata.is_file() {
        return Err("Choose a local video file.".into());
    }
    let id = (metadata.dev(), metadata.ino());
    let track = decode(&video).await?;
    let extra = subtitles::read(&video).await;
    // Blocking tasks cannot be aborted once started. Stop between files.
    let stop = CancellationToken::new();
    let _guard = stop.clone().drop_guard();
    spawn_blocking(move || comparison::from_speech(video, id, paths, track, extra, stop))
        .await
        .map_err(|e| format!("Comparison stopped ({e})"))
}

// Only allow local media containers, never playlists or network protocols.
fn media_command(tool: &str) -> Command {
    let mut cmd = Command::new(tool);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            "matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,avi,mpeg,mpegts,asf,flv,ogg",
        ]);
    cmd
}

pub(crate) async fn probe(path: PathBuf, nearby: Vec<PathBuf>) -> Result<Video, String> {
    if !tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_file()) {
        return Err("Choose a readable local video file.".into());
    }
    let file = tokio::fs::canonicalize(&path)
        .await
        .map_err(|err| err.to_string())?;
    let mut cmd = media_command("ffprobe");
    cmd.args([
        "-show_entries",
        "stream=index,codec_type,codec_name:stream_tags=language,title:stream_disposition=default,attached_pic,forced:format=format_name,duration,start_time",
        "-of", "json", "-i",
    ]).arg(file);
    let output = timeout(Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| "Reading the video timed out.")?
        .map_err(|e| format!("Cannot start ffprobe. Install FFmpeg and check your PATH ({e})."))?;
    if !output.status.success() {
        return Err(
            "Cannot read this video. Choose a local movie or episode such as MP4 or MKV.".into(),
        );
    }
    let Probe {
        mut streams,
        format,
    } = serde_json::from_slice(&output.stdout)
        .map_err(|_| "Could not read the video's stream information.")?;
    if !streams
        .iter()
        .any(|s| s.codec_type == "video" && s.disposition.attached_pic == 0)
    {
        return Err("Choose a movie or episode with a video track.".into());
    }
    let subtitles = streams
        .iter()
        .filter(|s| s.codec_type == "subtitle" && s.disposition.forced == 0)
        .cloned()
        .collect();
    streams.retain(|s| s.codec_type == "audio");
    if streams.is_empty() {
        return Err("This video has no audio track. Choose a video with dialogue.".into());
    }
    let selected = streams
        .iter()
        .position(|s| s.disposition.default != 0)
        .unwrap_or(0);
    let start_ms = format
        .start_time
        .and_then(|s| subtitles::milliseconds(&s))
        .unwrap_or(0);
    let duration_ms = format
        .duration
        .and_then(|s| subtitles::milliseconds(&s))
        // Matroska stores the end timestamp on the container timeline.
        .map(|end| {
            if format.format_name.as_deref() == Some("matroska,webm") {
                end - start_ms
            } else {
                end
            }
        })
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&v| v > 0);
    Ok(Video {
        nearby,
        subtitles,
        start_ms,
        duration_ms,
        path,
        tracks: streams,
        selected,
    })
}

const READ_TIMEOUT: Duration = Duration::from_secs(90);

// Speech detection runs on a blocking worker. Bound each pipe read so a stalled
// mount cannot hang analysis, without timing out a slow but active transfer.
struct AudioPipe(ChildStdout);

impl Read for AudioPipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        Handle::current().block_on(timeout(READ_TIMEOUT, self.0.read(buf)))?
    }
}

async fn decode(video: &Video) -> Result<SpeechTrack, String> {
    read_audio(&video.path, video.stream(), detect).await
}

/// One audio stream in the format the speech models expect.
pub(crate) async fn samples(path: PathBuf, stream: u32) -> Result<Vec<f32>, String> {
    read_audio(&path, stream, |mut pcm| {
        let samples = read_samples(&mut pcm, LONGEST + 1)?;
        if samples.len() > LONGEST {
            return Err(TOO_LONG.into());
        }
        Ok(samples)
    })
    .await
}

const LONGEST: usize = 12 * 3600 * RATE;
const TOO_LONG: &str = "Choose a video shorter than 12 hours.";

/// The next samples, fewer than asked for only at the end.
fn read_samples(pcm: &mut impl Read, count: usize) -> Result<Vec<f32>, String> {
    let mut bytes = Vec::new();
    pcm.take(2 * count as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Cannot read decoded audio ({e})"))?;
    let samples = bytes.as_chunks::<2>().0.iter();
    Ok(samples
        .map(|&sample| f32::from(i16::from_le_bytes(sample)) / 32_768.)
        .collect())
}

async fn read_audio<T: Send + 'static>(
    path: &std::path::Path,
    stream: u32,
    consume: impl FnOnce(AudioPipe) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let path = tokio::fs::canonicalize(path)
        .await
        .map_err(|e| e.to_string())?;
    // Keep delays before the first audio packet and gaps between packets on
    // the playback timeline. Ignoring them shifts otherwise correct subtitles.
    let mut child = media_command("ffmpeg")
        .args(["-nostdin", "-xerror", "-i"])
        .arg(path)
        .arg("-map")
        .arg(format!("0:{stream}"))
        .args([
            "-vn",
            "-sn",
            "-dn",
            "-ac",
            "1",
            // Avoid a machine-sized filter pool per simultaneous mono stream.
            "-filter_threads",
            "1",
            "-af",
            &format!("aresample={RATE}:async=1:first_pts=0"),
            "-ar",
            &RATE.to_string(),
            "-f",
            "s16le",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Cannot start ffmpeg. Install FFmpeg and check your PATH ({e})."))?;
    let pcm = AudioPipe(
        child
            .stdout
            .take()
            .ok_or("Could not open the audio stream.")?,
    );
    let result = spawn_blocking(move || consume(pcm))
        .await
        .map_err(|e| format!("Speech analysis stopped ({e})"))??;
    if !child.wait().await.map_err(|e| e.to_string())?.success() {
        return Err("Could not decode the selected audio. Try another track or video.".into());
    }
    Ok(result)
}

/// Films being listened to at this moment. They share the processor.
static FILMS: AtomicUsize = AtomicUsize::new(0);

fn detect(pcm: impl Read) -> Result<SpeechTrack, String> {
    FILMS.fetch_add(1, Relaxed);
    let voice = listen(pcm);
    FILMS.fetch_sub(1, Relaxed);
    voice.map(SpeechTrack::new)
}

/// How many minutes of a film to listen to at once. With three, FFmpeg is usually the slower part.
fn listeners(cores: usize, films: usize) -> usize {
    (cores / films.max(1)).clamp(1, 3)
}

/// The values of a minute, and the detector for another one.
type Minute = Result<(Vec<f32>, WhisperVadContext), String>;

/// Listens to single minutes, so a long film needs no more memory than a short one. The detector
/// starts afresh with each minute, so several can run at once while FFmpeg decodes the next one.
fn listen(mut pcm: impl Read) -> Result<Vec<f32>, String> {
    let cores = thread::available_parallelism().map_or(1, usize::from);
    thread::scope(|scope| {
        let mut voice = Vec::new();
        let mut length = 0;
        let mut idle = Vec::new();
        let mut busy: Vec<ScopedJoinHandle<Minute>> = Vec::new();
        loop {
            // Only this thread reads, so a stalled drive times out once.
            let minute = read_samples(&mut pcm, 60 * RATE)?;
            length += minute.len();
            if length > LONGEST {
                return Err(TOO_LONG.into());
            }
            let others = if minute.is_empty() {
                0
            } else {
                listeners(cores, FILMS.load(Relaxed)) - 1
            };
            for first in busy.drain(..busy.len().saturating_sub(others)) {
                let (heard, detector) = first.join().map_err(|_| "Speech analysis stopped.")??;
                voice.extend(heard);
                idle.push(detector);
            }
            if minute.is_empty() {
                return Ok(voice);
            }
            let mut detector = idle.pop().map_or_else(voice::detector, Ok)?;
            busy.push(scope.spawn(move || {
                detector
                    .detect_speech(&minute)
                    .map_err(|e| format!("Cannot detect speech ({e})."))?;
                Ok((detector.probabilities().to_vec(), detector))
            }));
        }
    })
}

#[cfg(test)]
mod tests;
