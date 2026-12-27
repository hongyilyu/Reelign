//! Optional embedded evidence. A broken stream cannot block local files.

use super::{Stream, Video, heard::need_room, media_command};
use crate::{
    comparison::{COMPARISON_LIMIT, FILE_LIMIT},
    review::Guide,
};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs::File,
    io,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::OnceCell,
    time::timeout,
};

type Written = Result<Vec<u8>, String>;

/// The number of a track in the film, and its text or the list of its pictures.
pub(crate) type Track = (u32, Written);

/// The format that lists the time and size of every packet.
const LIST: &str = "framecrc";

impl Stream {
    /// The codec and format in which FFmpeg writes this track.
    fn output(&self) -> Option<(&'static str, &'static str)> {
        Some(match self.codec_name.as_deref()? {
            // Transcoding loses literal SubRip dialogue and script styles.
            "subrip" => ("copy", "srt"),
            "ass" | "ssa" => ("copy", "ass"),
            "mov_text" | "webvtt" => ("srt", "srt"),
            // PGS stores pictures, but their presentation timestamps can provide a
            // second timing signal. Never extract images or claim they contain text.
            "hdmv_pgs_subtitle" => ("copy", LIST),
            _ => return None,
        })
    }

    pub(super) fn text_track(&self) -> bool {
        self.output().is_some_and(|(_, format)| format != LIST)
    }

    fn arguments(&self, codec: &str, format: &str) -> [String; 8] {
        let track = format!("0:{}", self.index);
        // A packet that is earlier than the one before it would end the run. FFmpeg looks at the
        // time of decoding for that, which no subtitle needs. In a list it names the track, with
        // -3000000000 for track 3. FFmpeg would change any time on the screen that is below it.
        let decoded = if format == LIST { self.index } else { 0 };
        let times = format!("setts=pts=PTS:dts=-{decoded}e9");
        [
            "-map", &track, "-c:s", codec, "-bsf:s", &times, "-f", format,
        ]
        .map(str::to_owned)
    }
}

pub(super) fn milliseconds(seconds: &str) -> Option<i64> {
    let n = seconds.parse::<f64>().ok()? * 1000.;
    (n.is_finite() && n.abs() <= u32::MAX as f64).then(|| n.round() as i64)
}

/// Create a file for each track that FFmpeg only has to copy, and tell it to fill them. It has to
/// convert the others, and a broken line in one of them would end the run. The pictures in an M2TS
/// file are left out as well. There, FFmpeg counts from the first packet of the tracks it reads,
/// not from the start of the film.
pub(super) fn copies(
    video: &Video,
    folder: &Path,
) -> io::Result<(Vec<OsString>, HashMap<u32, File>)> {
    need_room(folder)?;
    let mut arguments = vec!["-y".into()];
    let mut files = HashMap::new();
    for stream in &video.subtitles {
        if let Some((codec @ "copy", format)) = stream.output()
            && (format != LIST || video.matroska)
        {
            let path = folder.join(stream.index.to_string());
            files.insert(stream.index, File::create_new(&path)?);
            arguments.extend(stream.arguments(codec, format).map(OsString::from));
            // FFmpeg ends a file that reaches this size and goes on with the others.
            let size = (FILE_LIMIT + 1).to_string();
            arguments.extend(["-fs".into(), size.into(), path.into()]);
        }
    }
    Ok((arguments, files))
}

/// Read the subtitles inside a video, except for those that are `known` or that FFmpeg has
/// `copied` already. A known track that failed is tried again.
pub(super) async fn read(
    video: &Video,
    known: &[Track],
    mut copied: HashMap<u32, File>,
) -> Vec<Track> {
    let mut tracks = vec![];
    let mut budget = COMPARISON_LIMIT;
    let pictures = OnceCell::new();
    for stream in &video.subtitles {
        let Some((codec, format)) = stream.output() else {
            continue;
        };
        let limit = match format {
            LIST => FILE_LIMIT,
            _ => FILE_LIMIT.min(budget),
        };
        let before = known.iter().find(|(track, _)| *track == stream.index);
        let before = before.and_then(|(_, written)| written.as_ref().ok());
        let written = match (before, copied.remove(&stream.index)) {
            (Some(text), _) if text.len() as u64 <= limit => Ok(text.clone()),
            _ if limit == 0 => Err("Subtitle comparison size limit reached.".into()),
            (_, Some(file)) => bounded(tokio::fs::File::from_std(file), limit).await,
            _ if format == LIST => {
                let lists = pictures.get_or_init(|| list_pictures(video)).await;
                lists.clone().map(|lists| about(&lists, stream.index))
            }
            _ => alone(video, &[], [stream.arguments(codec, format)], limit).await,
        };
        if format != LIST
            && let Ok(text) = &written
        {
            budget -= text.len() as u64;
        }
        tracks.push((stream.index, written));
    }
    tracks
}

/// The texts with a name to display, and the times of the pictures.
pub(crate) fn split(
    video: &Video,
    tracks: Vec<Track>,
) -> (Vec<(u32, PathBuf, Written)>, Vec<Guide>) {
    let mut texts = vec![];
    let mut guides = vec![];
    for (track, written) in tracks {
        let Some(stream) = video.subtitles.iter().find(|s| s.index == track) else {
            continue;
        };
        match stream.output() {
            Some((_, LIST)) => guides.extend(written.ok().and_then(|list| guide(stream, &list))),
            Some((_, format)) => {
                let lang = stream.tags.language().unwrap_or("und");
                let name = format!("{lang}.track-{track}.{format}");
                texts.push((track, video.path.with_extension(name), written));
            }
            None => {}
        }
    }
    (texts, guides)
}

fn guide(stream: &Stream, list: &[u8]) -> Option<Guide> {
    let (starts, ends) = pgs_times(str::from_utf8(list).ok()?);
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
}

/// Reads lines such as `0, -3000000000, 2128, 0, 1400, 0x5a34c7a5`. The third number is the time on
/// the screen and the fifth the size. A line above them, `#tb 0: 1/1000`, tells the unit of the
/// times.
fn pgs_times(list: &str) -> (Vec<u32>, Option<Vec<u32>>) {
    let mut unit = f64::NAN;
    let packets = list.lines().filter_map(|row| {
        if let Some((part, seconds)) = row.strip_prefix("#tb 0: ").and_then(|s| s.split_once('/')) {
            unit = 1000. * part.parse::<f64>().ok()? / seconds.parse::<f64>().ok()?;
            return None;
        }
        let mut fields = row.split(',').map(str::trim).skip(2);
        let time = (fields.next()?.parse::<f64>().ok()? * unit).round();
        let size = fields.nth(1)?.parse::<u32>().ok()?;
        let playback = 0. ..=f64::from(u32::MAX);
        playback
            .contains(&time)
            .then_some((time as u32, size < 128))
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

/// List the pictures of all tracks with one run that counts from the start of the film. Each track
/// is an output of its own. In a common one, FFmpeg can keep all pictures in memory until the end.
/// It writes every line at once, so the lines of different tracks do not mix.
async fn list_pictures(video: &Video) -> Written {
    let start = format!("{}ms", -video.start_ms);
    let outputs = video.subtitles.iter().filter_map(|stream| {
        let (codec, format) = stream.output()?;
        (format == LIST).then(|| stream.arguments(codec, format))
    });
    let input = ["-copyts", "-itsoffset", &start];
    alone(video, &input, outputs, COMPARISON_LIMIT).await
}

/// The part of the lists that is about one track. The second number in a line names it.
fn about(lists: &[u8], track: u32) -> Vec<u8> {
    let lists = String::from_utf8_lossy(lists);
    let lines = lists.split_inclusive('\n').filter(|line| {
        let name = line.split(',').nth(1).and_then(|n| n.trim().parse().ok());
        line.starts_with('#') || name == Some(i64::from(track) * -1_000_000_000)
    });
    lines.collect::<String>().into()
}

/// Read tracks with a run of their own. `input` are options for the film.
async fn alone(
    video: &Video,
    input: &[&str],
    outputs: impl IntoIterator<Item = [String; 8]>,
    limit: u64,
) -> Written {
    let path = tokio::fs::canonicalize(&video.path)
        .await
        .map_err(|e| e.to_string())?;
    let mut command = media_command("ffmpeg");
    command.args(["-nostdin", "-xerror"]).args(input);
    command.arg("-i").arg(path).stdout(Stdio::piped());
    for output in outputs {
        command.args(output).arg("pipe:1");
    }
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let stdout = child.stdout.take().ok_or("Cannot read embedded stream.")?;
    let data = bounded(stdout, limit).await?;
    if !child.wait().await.map_err(|e| e.to_string())?.success() {
        return Err("Cannot decode this embedded subtitle.".into());
    }
    Ok(data)
}

async fn bounded(written: impl AsyncRead + Unpin, limit: u64) -> Written {
    let mut stream = written.take(limit + 1);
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
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::{Stream, about, copies, pgs_times, read, split};
    use crate::{
        comparison::{COMPARISON_LIMIT, FILE_LIMIT},
        video::Video,
    };
    use std::{collections::HashMap, error::Error, fs::File, io::Write};

    #[test]
    fn picture_languages_have_independent_timelines() -> Result<(), Box<dyn Error>> {
        let video = video(&["hdmv_pgs_subtitle", "subrip", "hdmv_pgs_subtitle"])?;
        let list = |start, end| {
            format!("#tb 0: 1/1\n0, 0, {start}, 0, 400, 0x1\n0, 0, {end}, 0, 17, 0x2").into_bytes()
        };
        let tracks = vec![
            (0, Ok(list(5, 10))),
            (1, Ok(list(1, 2))),
            (2, Ok(list(7, 9))),
        ];
        let (texts, guides) = split(&video, tracks);
        assert_eq!(video.found_count(), 1);
        assert_eq!(guides.len(), 2);
        assert_eq!(guides[0].label, "Embedded English subtitles");
        assert_eq!(guides[0].starts, [5000]);
        assert_eq!(guides[0].ends, Some(vec![10000]));
        assert_eq!(guides[1].label, "Embedded subtitles · fra");
        assert_eq!(guides[1].starts, [7000]);
        assert_eq!(guides[1].ends, Some(vec![9000]));
        // Pictures are no text to compare.
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].1.to_str(), Some("Film.und.track-1.srt"));
        let failed = Err("The share went away.".to_owned());
        assert!(
            split(&video, vec![(0, failed), (2, Ok(vec![]))])
                .1
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn picture_times_skip_clear_packets() {
        // Many Blu-ray files count in steps of 1/90000 s. The fourth line has no time.
        let packets = "#software: Lavf60.16.100
#tb 0: 1/90000
#media_type 0: subtitle
0,          0,     191590,        0,     1400, 0x49b2ca41
0,          0,     315000,        0,       30, 0x04720ed6, S=1, Matroska BlockAdditional, 8, 0x1
0,          0, -9223372036854775808,        0,      456, 0xbd40c8c9
0,          0,       -900,        0,     1400, 0xbd40c8c9
0,          0,     531090,        0,     2400, 0xbd40c8c9
";
        assert_eq!(
            pgs_times(&format!(
                "{packets}0,          0,     531090,        0,     1800, 0xe7fa0ee7"
            )),
            (vec![2129, 5901], None)
        );
        assert_eq!(
            pgs_times(&format!(
                "{packets}0,          0,     630000,        0,       30, 0xe7fa0ee7"
            )),
            (vec![2129, 5901], Some(vec![3500, 7000]))
        );
    }

    #[test]
    fn a_line_in_a_list_names_its_track() {
        let lists = "#tb 0: 1/1000
0, -2000000000,       1000,        0,     1400, 0x49b2ca41
0, -12000000000,       2000,        0,     1400, 0x04720ed6
0, -2000000000,       3000,        0,       30, 0xbd40c8c9
";
        let times = |track| pgs_times(&String::from_utf8_lossy(&about(lists.as_bytes(), track)));
        assert_eq!(times(2), (vec![1000], Some(vec![3000])));
        assert_eq!(times(12), (vec![2000], None));
        assert_eq!(times(1), (vec![], Some(vec![])));
    }

    fn video(codecs: &[&str]) -> serde_json::Result<Video> {
        let languages = ["eng", "und", "fra"].iter().cycle();
        let tracks = codecs.iter().zip(languages).enumerate();
        let tracks = tracks.map(|(index, (codec, language))| {
            serde_json::from_value::<Stream>(serde_json::json!({
                "index": index, "codec_type": "subtitle", "codec_name": codec,
                "tags": { "language": language },
            }))
        });
        Ok(Video {
            path: "Film.mkv".into(),
            tracks: vec![],
            selected: 0,
            nearby: vec![],
            subtitles: tracks.collect::<Result<_, _>>()?,
            matroska: true,
            start_ms: 0,
            duration_ms: None,
        })
    }

    #[test]
    fn a_track_that_can_break_on_a_line_gets_a_run_of_its_own() -> Result<(), Box<dyn Error>> {
        let codecs = [
            "subrip",
            "mov_text",
            "ass",
            "webvtt",
            "hdmv_pgs_subtitle",
            "dvd_subtitle",
            "ssa",
        ];
        let mut video = video(&codecs)?;
        for (matroska, expected) in [(true, vec![0, 2, 4, 6]), (false, vec![0, 2, 6])] {
            video.matroska = matroska;
            let folder = tempfile::tempdir()?;
            let (arguments, files) = copies(&video, folder.path())?;
            let mut tracks: Vec<_> = files.into_keys().collect();
            tracks.sort_unstable();
            assert_eq!(tracks, expected);
            for index in tracks {
                let path = folder.path().join(index.to_string());
                assert!(path.exists() && arguments.contains(&path.into()));
            }
            // A file of just the limit is whole.
            assert!(arguments.contains(&(FILE_LIMIT + 1).to_string().into()));
        }

        // This one has no room left.
        #[cfg(target_os = "linux")]
        {
            let full = copies(&video, "/proc".as_ref());
            assert!(full.is_err_and(|error| error.kind() == std::io::ErrorKind::StorageFull));
        }
        Ok(())
    }

    #[tokio::test]
    async fn copied_tracks_keep_the_limits() -> Result<(), Box<dyn Error>> {
        // Nobody can read this video, so everything comes from the files.
        let mut codecs = vec!["subrip"; 8];
        codecs.push("hdmv_pgs_subtitle");
        let video = video(&codecs)?;
        let file = |size: u64| {
            let mut file = tempfile::NamedTempFile::new()?;
            file.write_all(&vec![b' '; size as usize])?;
            File::open(file.path())
        };
        let sizes = [
            10,
            FILE_LIMIT + 1,
            FILE_LIMIT,
            FILE_LIMIT,
            FILE_LIMIT,
            FILE_LIMIT,
            COMPARISON_LIMIT - 3 * FILE_LIMIT - 5,
            10,
            FILE_LIMIT,
        ];
        let mut copied = HashMap::new();
        for (index, size) in (0..).zip(sizes) {
            copied.insert(index, file(size)?);
        }
        let known = [(0, Ok(b"known".to_vec())), (1, Err("before".to_owned()))];
        let tracks = read(&video, &known, copied).await;
        let read: Vec<_> = tracks
            .iter()
            .map(|(_, written)| written.as_ref().map(Vec::len).map_err(String::as_str))
            .collect();
        let large = Err("Embedded subtitle exceeds the size limit.");
        let full = Ok(FILE_LIMIT as usize);
        let rest = Ok(FILE_LIMIT as usize - 5);
        let none = Err("Subtitle comparison size limit reached.");
        // The pictures are no text and do not count.
        assert_eq!(
            read,
            [Ok(5), large, full, full, full, large, rest, none, full]
        );
        Ok(())
    }
}
