//! What a film tells only if it is read from start to end. The screen for one video remembers the
//! last film, the library remembers every film.

use std::{
    collections::HashMap,
    fs::{File, Metadata},
    io::{self, Cursor, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use laravel::db;
use reelign_core::{STEP_MS, SpeechTrack};
use tempfile::TempDir;
use tokio::sync::Mutex;
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

use super::{
    Stream, Video, decode, detect, read_audio,
    subtitles::{self, Track},
    unreadable,
};

/// Raise this after any change to the detector, to how FFmpeg decodes the sound or extracts the
/// subtitles, or to what is stored. The library then listens to every film again.
const VERSION: &str = "silero-6.2.0.1";

/// Leave this many bytes of the disk free. Without room for its result, a check hangs.
const SPARE: u64 = 1 << 30;

pub(super) fn need_room(folder: &Path) -> io::Result<()> {
    let disk = rustix::fs::statvfs(folder)?;
    if disk.f_bavail * disk.f_frsize < SPARE {
        return Err(io::ErrorKind::StorageFull.into());
    }
    Ok(())
}

const NO_SOUND: &str = "FFmpeg gave no sound.";

/// Wait for the first sound. By then FFmpeg has opened its files, and they need no name any more.
/// So nothing is left of them, even if somebody kills the app.
fn started(mut pcm: impl Read, files: TempDir) -> Result<impl Read, String> {
    let mut first = [0];
    let count = pcm.read(&mut first).map_err(unreadable)?;
    drop(files);
    if count == 0 {
        return Err(NO_SOUND.into());
    }
    Ok(Cursor::new(first).chain(pcm))
}

/// Where someone speaks in a film, and the subtitles inside it.
#[derive(Clone)]
pub(crate) struct Heard {
    pub voice: Arc<SpeechTrack>,
    pub tracks: Vec<Track>,
}

impl Heard {
    fn only(voice: SpeechTrack) -> Self {
        Self {
            voice: Arc::new(voice),
            tracks: vec![],
        }
    }

    /// Listen to a film. Reading it can take minutes, so FFmpeg copies the subtitles inside it to
    /// temporary files on the way.
    async fn listen(video: &Video) -> Result<(Self, HashMap<u32, File>), String> {
        if let Ok(folder) = tempfile::tempdir()
            && let Ok((outputs, files)) = subtitles::copies(video, folder.path())
        {
            let voice = read_audio(&video.path, video.stream(), outputs, |pcm| {
                detect(started(pcm, folder)?)
            });
            match voice.await {
                // FFmpeg ends at once if it may not write there or cannot copy a track.
                Err(error) if error == NO_SOUND => {}
                voice => return Ok((Self::only(voice?), files)),
            }
        }
        Ok((Self::only(decode(video).await?), HashMap::new()))
    }

    /// The tracks that were read to the end.
    fn complete(&self) -> impl Iterator<Item = (u32, &[u8])> {
        let tracks = self.tracks.iter();
        tracks.filter_map(|(track, written)| Some((*track, written.as_deref().ok()?)))
    }

    /// Whether the voice goes on to the end of the sound. A share that goes away can look like the
    /// end of the file.
    fn whole(&self, video: &Video) -> bool {
        let end = self.voice.voice().len() as i64 * i64::from(STEP_MS);
        let length = video.sound_ms().or(video.duration_ms.map(i64::from));
        length.is_none_or(|length| end + 10_000 > length)
    }

    /// The voice and every track that was read to the end. A ZIP file is smaller and notices damage.
    fn pack(&self) -> io::Result<Vec<u8>> {
        let mut zip = ZipWriter::new(Cursor::new(vec![]));
        let options = SimpleFileOptions::default();
        zip.start_file("voice", options)?;
        let voice = self.voice.voice();
        // The first bytes of all values, then the second and so on. They pack better this way.
        for byte in 0..4 {
            let bytes: Vec<_> = voice.iter().map(|v| v.to_le_bytes()[byte]).collect();
            zip.write_all(&bytes)?;
        }
        for (track, written) in self.complete() {
            zip.start_file(track.to_string(), options)?;
            zip.write_all(written)?;
        }
        Ok(zip.finish()?.into_inner())
    }

    fn unpack(zip: &[u8], tracks: &[Stream]) -> io::Result<Self> {
        let mut zip = ZipArchive::new(Cursor::new(zip))?;
        let mut read = |name: &str| {
            let mut content = vec![];
            zip.by_name(name)?.read_to_end(&mut content)?;
            io::Result::Ok(content)
        };
        let voice = read("voice")?;
        let count = voice.len() / 4;
        let value = |i| f32::from_le_bytes([0, 1, 2, 3].map(|byte| voice[byte * count + i]));
        let voice = SpeechTrack::new((0..count).map(value).collect());
        let tracks = tracks.iter().filter_map(|track| {
            let written = read(&track.index.to_string()).ok()?;
            Some((track.index, Ok(written)))
        });
        Ok(Self {
            tracks: tracks.collect(),
            voice: Arc::new(voice),
        })
    }
}

/// One version of a file, the audio stream that was heard, and the subtitles to look for. These
/// were listed when the video was opened, so they can belong to a version that was replaced.
#[derive(PartialEq)]
struct Film {
    path: PathBuf,
    stream: u32,
    id: (u64, u64),
    size: u64,
    modified: (i64, i64),
    subtitles: Vec<Stream>,
}

impl Film {
    fn of(video: &Video, file: &Metadata) -> Self {
        Self {
            path: video.path.clone(),
            stream: video.stream(),
            id: (file.dev(), file.ino()),
            size: file.len(),
            modified: (file.mtime(), file.mtime_nsec()),
            subtitles: video.subtitles.clone(),
        }
    }

    /// Its name in the library. The numbers of disk and file are left out as in every check, since
    /// they can change when a drive is connected again.
    fn key(&self) -> String {
        let file = (&self.path, self.size, self.modified);
        let tracks = (self.stream, &self.subtitles);
        format!("{VERSION} {file:?} {tracks:?}")
    }
}

/// Where to look for what was heard before.
pub(crate) enum Memory {
    /// The screen for one video.
    Last(LastHeard),
    /// An edition of the library.
    Edition(i64),
}

impl Memory {
    /// Listen to the film and read its subtitles, except for what is known already.
    pub(super) async fn hear(&self, video: &Video, file: &Metadata) -> Result<Heard, String> {
        match self {
            Self::Last(last) => last.hear(video, file).await,
            Self::Edition(id) => hear_edition(*id, video, file).await,
        }
    }
}

async fn hear_edition(id: i64, video: &Video, file: &Metadata) -> Result<Heard, String> {
    let key = Film::of(video, file).key();
    let (before, copied) = match recall(id, &key, video).await {
        Some(heard) => (heard, HashMap::new()),
        None => {
            let (heard, copied) = Heard::listen(video).await?;
            // Other subtitles can take much longer than the sound, and a check can end at any time.
            keep(id, &key, video, &heard).await;
            (heard, copied)
        }
    };
    let heard = Heard {
        tracks: subtitles::read(video, &before.tracks, copied).await,
        voice: before.voice.clone(),
    };
    if !heard.complete().eq(before.complete()) {
        keep(id, &key, video, &heard).await;
    }
    Ok(heard)
}

async fn recall(id: i64, key: &str, video: &Video) -> Option<Heard> {
    let kept = db::query!("SELECT film FROM heard WHERE edition_id = {id} AND key = {key}");
    let film = kept.scalar::<Vec<u8>>().await.ok()??;
    Heard::unpack(&film, &video.subtitles).ok()
}

/// A failure does not matter to this check. The next one only takes as long again.
async fn keep(id: i64, key: &str, video: &Video, heard: &Heard) {
    let now = tokio::fs::metadata(&video.path).await;
    // If the film changed on the way, nobody knows which version was heard.
    if !now.is_ok_and(|file| Film::of(video, &file).key() == key) || !heard.whole(video) {
        return;
    }
    let kept = async {
        need_room(&laravel::config().app.base_path)?;
        let film = heard.pack()?;
        // The title can be gone by now.
        db::query!(
            "INSERT OR REPLACE INTO heard (edition_id, key, film)
            SELECT id, {key}, {film} FROM editions WHERE id = {id}"
        )
        .insert()
        .await?;
        Ok::<_, crate::Error>(())
    };
    if let Err(error) = kept.await {
        eprintln!("Cannot keep what was heard: {error}");
    }
}

/// The film that was heard last, so that one more subtitle does not mean listening again.
#[derive(Clone, Default)]
pub(crate) struct LastHeard(Arc<Mutex<Option<(Film, Heard)>>>);

impl LastHeard {
    /// Listen to the film and read its subtitles, except for what is known already.
    pub(super) async fn hear(&self, video: &Video, file: &Metadata) -> Result<Heard, String> {
        // `file` was looked at before the film is read. If the film changes on the way, it is
        // another film next time.
        let film = Film::of(video, file);
        let mut last = self.0.lock().await;
        let known = last.as_ref().filter(|(heard, _)| *heard == film);
        let (mut heard, copied) = match known {
            Some((_, heard)) => (heard.clone(), HashMap::new()),
            None => Heard::listen(video).await?,
        };
        heard.tracks = subtitles::read(video, &heard.tracks, copied).await;
        *last = Some((film, heard.clone()));
        Ok(heard)
    }
}

#[cfg(test)]
mod tests;
