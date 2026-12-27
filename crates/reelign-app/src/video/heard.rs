//! What a film tells only if it is read from start to end. The last film stays in memory.

use std::{fs::Metadata, os::unix::fs::MetadataExt, path::PathBuf, sync::Arc};

use reelign_core::SpeechTrack;
use tokio::sync::Mutex;

use super::{
    Stream, Video, decode,
    subtitles::{self, Embedded},
};

/// Where someone speaks in a film, and the subtitles inside it.
#[derive(Clone)]
pub(crate) struct Heard {
    pub voice: Arc<SpeechTrack>,
    pub embedded: Embedded,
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
}

/// The film that was heard last, so that one more subtitle does not mean listening again.
#[derive(Clone, Default)]
pub(crate) struct LastHeard(Arc<Mutex<Option<(Film, Heard)>>>);

impl LastHeard {
    /// Listen to the film and read its subtitles. A known voice and known texts are not read again.
    pub(super) async fn hear(&self, video: &Video, file: &Metadata) -> Result<Heard, String> {
        // `file` was looked at before the film is read. If the film changes on the way, it is
        // another film next time.
        let film = Film::of(video, file);
        let mut last = self.0.lock().await;
        let known = last.as_ref().filter(|(heard, _)| *heard == film);
        let mut heard = match known {
            Some((_, heard)) => heard.clone(),
            None => Heard {
                voice: Arc::new(decode(video).await?),
                embedded: Embedded::default(),
            },
        };
        heard.embedded = subtitles::read(video, &heard.embedded.files).await;
        *last = Some((film, heard.clone()));
        Ok(heard)
    }
}

#[cfg(test)]
mod tests;
