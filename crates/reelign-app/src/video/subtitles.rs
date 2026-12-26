//! Optional embedded evidence. A broken stream cannot block local files.

use super::{Stream, Video, media_command};
use crate::{
    comparison::{COMPARISON_LIMIT, FILE_LIMIT},
    review::Guide,
};
use std::{collections::HashMap, path::PathBuf, process::Stdio};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

type Extracted = (u32, PathBuf, Result<Vec<u8>, String>);

#[derive(Clone, Default)]
pub(crate) struct Embedded {
    pub files: Vec<Extracted>,
    pub guides: Vec<Guide>,
}

impl Embedded {
    /// The text tracks that were read to the end, by their number in the film.
    pub fn complete(&self) -> impl Iterator<Item = (u32, &[u8])> {
        let files = self.files.iter();
        files.filter_map(|(track, _, text)| Some((*track, text.as_deref().ok()?)))
    }
}

impl Stream {
    pub(super) fn text_track(&self) -> bool {
        matches!(
            self.codec_name.as_deref(),
            Some("subrip" | "mov_text" | "webvtt" | "ass" | "ssa")
        )
    }
}

pub(super) fn milliseconds(seconds: &str) -> Option<i64> {
    let n = seconds.parse::<f64>().ok()? * 1000.;
    (n.is_finite() && n.abs() <= u32::MAX as f64).then(|| n.round() as i64)
}

/// Read the subtitles inside a video, except for the texts that are `known`. A text that failed is
/// tried again.
pub(super) async fn read(video: &Video, known: &[Extracted]) -> Embedded {
    let mut extra = Embedded::default();
    if video.subtitles.is_empty() {
        return extra;
    }
    let path = tokio::fs::canonicalize(&video.path).await;
    let mut budget = COMPARISON_LIMIT;
    for stream in video.subtitles.iter().filter(|s| s.text_track()) {
        let lang = stream.tags.language().unwrap_or("und");
        // Transcoding loses literal SubRip dialogue and script styles.
        let (codec, format) = match stream.codec_name.as_deref() {
            Some("ass" | "ssa") => ("copy", "ass"),
            Some("subrip") => ("copy", "srt"),
            _ => ("srt", "srt"),
        };
        let name = video
            .path
            .with_extension(format!("{lang}.track-{}.{format}", stream.index));
        let path = match &path {
            Ok(path) => path,
            Err(err) => {
                extra.files.push((stream.index, name, Err(err.to_string())));
                continue;
            }
        };
        let mut cmd = media_command("ffmpeg");
        cmd.args(["-nostdin", "-xerror", "-i"])
            .arg(path)
            .arg("-map")
            .arg(format!("0:{}", stream.index))
            .args(["-c:s", codec, "-f", format, "pipe:1"]);
        let limit = FILE_LIMIT.min(budget);
        let before = known.iter().find(|file| file.0 == stream.index);
        let result = match before.map(|file| &file.2) {
            Some(Ok(text)) if text.len() as u64 <= limit => Ok(text.clone()),
            _ => bounded(cmd, limit).await,
        };
        if let Ok(data) = &result {
            budget -= data.len() as u64;
        }
        extra.files.push((stream.index, name, result));
    }
    // PGS stores pictures, but their presentation timestamps can provide a
    // second timing signal. Never extract images or claim they contain text.
    // Read them every time. FFprobe skips what it cannot read and still reports
    // success, so nobody knows whether some are missing.
    if let Ok(path) = path
        && video
            .subtitles
            .iter()
            .any(|s| s.codec_name.as_deref() == Some("hdmv_pgs_subtitle"))
    {
        let mut cmd = media_command("ffprobe");
        cmd.arg("-select_streams")
            .arg("s")
            .args([
                "-show_packets",
                "-show_entries",
                "packet=stream_index,pts_time,size",
                "-of",
                "csv=p=0",
                "-i",
            ])
            .arg(path);
        if let Ok(data) = bounded(cmd, FILE_LIMIT).await
            && let Ok(csv) = str::from_utf8(&data)
        {
            extra.guides = pgs_guides(csv, &video.subtitles, video.start_ms);
        }
    }
    extra
}

// Read interleaved timestamps in one bounded pass. A clear packet ends
// only its own stream, and only eligible streams can supply a guide.
fn pgs_guides(csv: &str, streams: &[Stream], start_ms: i64) -> Vec<Guide> {
    let mut packets = HashMap::<u32, Vec<&str>>::new();
    for row in csv.lines() {
        if let Some((index, packet)) = row.split_once(',')
            && let Ok(index) = index.parse()
        {
            packets.entry(index).or_default().push(packet);
        }
    }
    streams
        .iter()
        .filter(|s| s.codec_name.as_deref() == Some("hdmv_pgs_subtitle"))
        .filter_map(|stream| {
            let (starts, ends) = pgs_times(packets.remove(&stream.index)?.into_iter(), start_ms);
            let label = match stream.tags.language() {
                Some("eng") => "Embedded English subtitles".to_owned(),
                Some(code) => format!("Embedded subtitles · {code}"),
                _ => "Embedded subtitles".to_owned(),
            };
            (!starts.is_empty()).then_some(Guide {
                label,
                starts,
                ends,
            })
        })
        .collect()
}

fn pgs_times<'a>(
    rows: impl Iterator<Item = &'a str>,
    start_ms: i64,
) -> (Vec<u32>, Option<Vec<u32>>) {
    let packets = rows.filter_map(|row| {
        let mut fields = row.split(',');
        let t = milliseconds(fields.next()?)? - start_ms;
        let size = fields.next()?.parse::<u32>().ok()?;
        Some((u32::try_from(t).ok()?, size < 128))
    });
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    let mut paired = true;
    for (time, clear) in packets {
        // Small PGS packets clear the preceding bitmap. Some discs omit
        // these packets or update a bitmap before the next clear.
        if clear {
            paired &= starts.len() == ends.len() + 1;
            ends.push(time);
        } else {
            paired &= starts.len() == ends.len();
            starts.push(time);
        }
    }
    paired &= starts.is_sorted();
    starts.sort_unstable();
    starts.dedup();
    paired &= starts.len() == ends.len();
    (starts, paired.then_some(ends))
}

async fn bounded(mut cmd: Command, limit: u64) -> Result<Vec<u8>, String> {
    if limit == 0 {
        return Err("Subtitle comparison size limit reached.".into());
    }
    let mut child = cmd
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let stdout = child.stdout.take().ok_or("Cannot read embedded stream.")?;
    let mut stream = stdout.take(limit + 1);
    let mut data = Vec::new();
    // On a mounted share a full pass may take minutes. Limit stalls only.
    while timeout(super::READ_TIMEOUT, stream.read_buf(&mut data))
        .await
        .map_err(|_| "Reading embedded subtitles timed out.")?
        .map_err(|e| e.to_string())?
        > 0
    {
        if data.len() as u64 > limit {
            return Err("Embedded subtitle exceeds the size limit.".into());
        }
    }
    if !child.wait().await.map_err(|e| e.to_string())?.success() {
        return Err("Cannot decode this embedded subtitle.".into());
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::{Stream, pgs_guides, pgs_times};

    #[test]
    fn bitmap_languages_have_independent_timelines() -> serde_json::Result<()> {
        let stream_data = r#"[
            {"index":2,"codec_type":"subtitle","codec_name":"hdmv_pgs_subtitle","tags":{"language":"eng"}},
            {"index":4,"codec_type":"subtitle","codec_name":"hdmv_pgs_subtitle","tags":{"language":"fra"}}
        ]"#;
        let tracks: Vec<Stream> = serde_json::from_str(stream_data)?;
        let guides = pgs_guides("2,5,400\n4,7,400\n3,8,400\n4,9,17\n2,10,17", &tracks, 0);
        assert_eq!(guides.len(), 2);
        assert_eq!(guides[0].starts, [5000]);
        assert_eq!(guides[0].ends, Some(vec![10000]));
        assert_eq!(guides[1].starts, [7000]);
        assert_eq!(guides[1].ends, Some(vec![9000]));
        Ok(())
    }

    #[test]
    fn skips_clear_packets_and_subtracts_container_start() {
        assert_eq!(
            pgs_times(
                "2.128,1400\n3.500,30\n5.901,2400\n5.901,1800\nN/A,456".lines(),
                1000
            ),
            (vec![1128, 4901], None)
        );
        assert_eq!(
            pgs_times("2.128,1400\n3.500,30\n5.901,2400\n7.000,30".lines(), 1000),
            (vec![1128, 4901], Some(vec![2500, 6000]))
        );
    }
}
