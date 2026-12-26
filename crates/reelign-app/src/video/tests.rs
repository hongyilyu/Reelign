mod styled;

use super::{FILMS, detect, listen, listeners, read_samples};
use crate::{
    Alignment, Backend, ReviewReason,
    voice::{self, RATE},
};
use std::{
    fs,
    io::{self, Read},
    process::Command,
    sync::atomic::Ordering::Relaxed,
    thread,
    time::Duration,
};

#[test]
fn silence_never_supplies_timing() -> Result<(), String> {
    let track = detect(&vec![0; 2 * 16_000 * 70][..])?;
    let lines: Vec<_> = (0..20)
        .map(|i| i * 3000..i * 3000 + 1000 + i * 30)
        .collect();
    assert_eq!(track.assess(&lines), Err(ReviewReason::WeakSpeech));
    // One value for every 32 ms, also from one minute to the next.
    assert_eq!(track.levels().len(), 700);
    assert_eq!(
        detect(&[][..])?.assess(&lines),
        Err(ReviewReason::WeakSpeech)
    );
    Ok(())
}

#[test]
fn minutes_heard_at_once_have_the_values_of_one_after_the_other() -> Result<(), String> {
    // A tone that rises from minute to minute. The last one ends early.
    let sound: Vec<_> = (0..260 * RATE)
        .flat_map(|i| {
            let pitch = 100 * (1 + i / RATE / 60);
            let angle = (i * pitch % RATE) as f32 / RATE as f32 * std::f32::consts::TAU;
            ((angle.sin() * 9_000.) as i16).to_le_bytes()
        })
        .collect();
    let mut detector = voice::detector()?;
    let mut minutes = vec![];
    for mut minute in sound.chunks(2 * 60 * RATE) {
        let minute = read_samples(&mut minute, 60 * RATE)?;
        detector.detect_speech(&minute).map_err(|e| e.to_string())?;
        minutes.push(detector.probabilities().to_vec());
    }
    // First only this film, then as many others as there are cores.
    let cores = thread::available_parallelism().map_or(1, usize::from);
    for (others, at_once) in [(0, listeners(cores, 1)), (cores, 1)] {
        FILMS.fetch_add(others, Relaxed);
        let (heard, threads) = count_threads(|| listen(&sound[..]))?;
        FILMS.fetch_sub(others, Relaxed);
        assert_eq!(heard?, minutes.concat());
        if cfg!(target_os = "linux") {
            // One more thread reads, and the detectors start none of their own.
            assert_eq!(threads, 1 + at_once);
        }
    }
    // Otherwise a wrong order would go unnoticed.
    minutes.dedup();
    assert_eq!(minutes.len(), 5);
    Ok(())
}

/// The result of the work, and how many threads did it at once. On Linux they all have the name of
/// the first one.
fn count_threads<T: Send>(work: impl FnOnce() -> T + Send) -> Result<(T, usize), String> {
    thread::scope(|scope| {
        let work = thread::Builder::new()
            .name("counted".into())
            .spawn_scoped(scope, work)
            .map_err(|e| e.to_string())?;
        let mut counts = vec![];
        while !work.is_finished() {
            let threads = fs::read_dir("/proc/self/task").into_iter().flatten();
            let names = threads.flat_map(|t| fs::read_to_string(t.ok()?.path().join("comm")).ok());
            counts.push(names.filter(|name| name == "counted\n").count());
            thread::sleep(Duration::from_millis(1));
        }
        counts.sort_unstable();
        // Not the highest, because a thread that has ended is still listed for a moment.
        let count = counts[counts.len() * 9 / 10];
        Ok((work.join().map_err(|_| "The work failed.")?, count))
    })
}

#[test]
fn films_checked_together_share_the_processor() -> Result<(), String> {
    let of_each = |films| [1, 2, 4, 8].map(|cores| listeners(cores, films));
    assert_eq!(of_each(1), [1, 2, 3, 3]);
    assert_eq!(of_each(2), [1, 1, 2, 3]);
    assert_eq!(of_each(4), [1, 1, 1, 2]);

    struct Film;
    impl Read for Film {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            assert!(FILMS.load(Relaxed) > 0);
            Err(io::ErrorKind::InvalidData.into())
        }
    }
    // Films that end early no longer count either. Other tests may listen to a few meanwhile.
    for _ in 0..1_000 {
        assert!(detect(Film).is_err());
    }
    assert!(FILMS.load(Relaxed) < 1_000);
    Ok(())
}

#[test]
fn a_drive_that_stops_answering_is_not_asked_again() {
    struct Drive {
        sound: io::Take<io::Repeat>,
        timeouts: usize,
    }
    impl Read for Drive {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.sound.read(buf)? {
                0 => {
                    self.timeouts += 1;
                    Err(io::ErrorKind::TimedOut.into())
                }
                n => Ok(n),
            }
        }
    }
    let mut drive = Drive {
        sound: io::repeat(0).take(5 * 60 * RATE as u64),
        timeouts: 0,
    };
    let heard = listen(&mut drive);
    assert_eq!(
        heard,
        Err("Cannot read decoded audio (timed out)".to_owned())
    );
    assert_eq!(drive.timeouts, 1);
}

#[test]
#[ignore = "requires Python 3, espeak-ng, ffmpeg and ffprobe"]
fn generated_dialogue() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    crate::tests::spoken::copy_into(root)?;
    let backend = Backend::start_in(root.join("catalog"))?;
    let rt = &backend.runtime;
    let open = |name: &str| rt.block_on(backend.open_video(root.join(name)));
    assert!(open("silent.mp4").is_err());
    let video = open("Show.S01E02.mp4")?;
    let link = root.join("Other.mkv");
    std::os::unix::fs::symlink(video.path(), &link)?;
    fs::copy(root.join("late.srt"), root.join("Other.en.srt"))?;
    assert_eq!(open("Other.mkv")?.nearby(), [root.join("Other.en.srt")]);
    let times: Vec<[u32; 2]> = serde_json::from_slice(&fs::read(root.join("times.json"))?)?;
    let files = ["early", "late", "fast", "slow", "cut", "Show.S01E03", "bad"];
    let paths = files.map(|name| root.join(format!("{name}.srt")));
    let batch = rt.block_on(backend.sync_video(video, paths.to_vec()))?;
    assert_eq!(batch.candidates.len(), files.len());
    for file in &batch.candidates {
        let name = file
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("invalid filename")?;
        if name == "bad" {
            assert!(file.result.is_err());
            continue;
        }
        let assessment = file.result.as_ref().map_err(|e| e.to_owned())?;
        let map = assessment.alignment();
        match name {
            "Show.S01E03" => assert_eq!(map, Alignment::Review(ReviewReason::EpisodeMismatch)),
            _ => {
                let original = fs::read(&file.path)?;
                let output = rt.block_on(backend.save_copy(
                    assessment,
                    root.join(format!("{name}.synced.srt")),
                    crate::CopyKind::Synced,
                ))?;
                let exported = reelign_core::parse_srt(&fs::read_to_string(output)?)?;
                assert_eq!(exported.len(), times.len());
                let mut errors = Vec::new();
                for ((source, saved), &[a, b]) in assessment.cues.iter().zip(&exported).zip(&times)
                {
                    assert_eq!(source.text, saved.text);
                    errors.extend([saved.timing.start.abs_diff(a), saved.timing.end.abs_diff(b)]);
                }
                errors.sort_unstable();
                let n = errors.len();
                eprintln!(
                    "{name} {map:?}: median {} ms, p95 {} ms, max {} ms",
                    errors[n / 2],
                    errors[(95 * n).div_ceil(100) - 1],
                    errors[n - 1]
                );
                assert!(errors[n - 1] <= 100);
                assert_eq!(map == Alignment::Parts, name == "cut");
                assert_eq!(original, fs::read(&file.path)?);
            }
        }
    }
    check_embedded(&backend, open("embedded.mkv")?)?;
    let mixed = rt.block_on(backend.sync_video(open("mixed.mkv")?, vec![root.join("edit.srt")]))?;
    assert_eq!(mixed.candidates.len(), 4);
    let invalid = &mixed.candidates[3];
    assert!(
        matches!(invalid.origin, crate::Origin::Embedded(_))
            && invalid.result.as_ref().is_err_and(|e| e.contains("UTF-8"))
    );
    // Each track is compared with the speech on its own.
    for (i, file) in mixed.candidates[1..3].iter().enumerate() {
        assert_eq!(matches!(file.origin, crate::Origin::Embedded(_)), i == 1);
        let a = file.result.as_ref().map_err(String::as_str)?;
        assert_eq!(a.alignment(), Alignment::Parts);
        assert!(a.review.is_none());
        assert_eq!(a.cues.len(), times.len());
        for (index, &[start, end]) in times.iter().enumerate() {
            let time = a.proposed(index).ok_or("no time")?;
            assert!(time.start.abs_diff(start) <= 100 && time.end.abs_diff(end) <= 100);
        }
    }
    let mut dual = open("dual.mkv")?;
    assert!(dual.multiple_tracks());
    let late = vec![root.join("late.srt")];
    let silent = rt.block_on(backend.sync_video(dual.clone(), late.clone()))?;
    assert!(
        matches!(&silent.candidates[0].result, Ok(a) if a.timing == Err(ReviewReason::WeakSpeech))
    );
    dual.next_track();
    assert!(dual.audio_label().contains("Dialogue"));
    let delayed = rt.block_on(backend.sync_video(dual, late))?;
    let a = delayed.candidates[0]
        .result
        .as_ref()
        .map_err(|e| e.to_owned())?;
    // Subtitles are 2700 ms late and the dialogue stream starts 750 ms into the video.
    assert!(matches!(a.alignment(), Alignment::Offset(ms) if ms.abs_diff(-1950) <= 100));
    Ok(())
}

fn check_embedded(
    backend: &Backend,
    video: crate::Video,
) -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(video.found_count(), 1);
    assert!(video.nearby().is_empty());
    let batch = backend
        .runtime
        .block_on(backend.sync_video(video, vec![]))?;
    let [file] = batch.candidates.as_slice() else {
        panic!("expected exactly one embedded stream")
    };
    let a = file.result.as_ref().map_err(String::as_str)?;
    assert!(matches!(file.origin, crate::Origin::Embedded(_)));
    assert!(matches!(a.alignment(), Alignment::Offset(ms) if ms.abs_diff(-2700) <= 100));
    assert_eq!(a.cues[0].text, "<Whispering> Line 1\n对白");
    Ok(())
}

#[tokio::test]
async fn unavailable_video_does_not_hide_known_embedded_text()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let video = super::Video {
        path: root.path().join("disconnected.mkv"),
        tracks: vec![],
        selected: 0,
        nearby: vec![],
        subtitles: vec![serde_json::from_str(
            r#"{"index":1,"codec_type":"subtitle","codec_name":"subrip"}"#,
        )?],
        start_ms: 0,
        duration_ms: None,
    };
    let embedded = super::subtitles::read(&video).await;
    assert_eq!(embedded.files.len(), 1);
    assert!(embedded.files[0].2.is_err());
    Ok(())
}

#[test]
#[ignore = "requires ffmpeg and ffprobe"]
fn embedded_mov_text_and_webvtt_keep_milliseconds_and_line_breaks()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(
        root.join("source.srt"),
        "1\n00:00:00,250 --> 00:00:01,750\nExisting text\nLine 2\n",
    )?;
    let backend = Backend::start_in(root.join("catalog"))?;
    let rt = &backend.runtime;
    for (file, codec) in [("text.mp4", "mov_text"), ("text.mkv", "webvtt")] {
        assert!(
            Command::new("ffmpeg")
                .current_dir(root)
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=s=16x16:r=1:d=2"
                ])
                .args([
                    "-f",
                    "lavfi",
                    "-i",
                    "anullsrc=r=8000:cl=mono:d=2",
                    "-i",
                    "source.srt"
                ])
                .args([
                    // AAC would start the audio before zero in the MKV, which moves every other time.
                    "-map", "0", "-map", "1", "-map", "2", "-c:v", "mpeg4", "-c:a", "flac",
                    "-strict", "-2", "-c:s", codec, file
                ])
                .status()?
                .success()
        );
        let video = rt.block_on(backend.open_video(root.join(file)))?;
        assert_eq!(video.found_count(), 1);
        let batch = rt.block_on(backend.sync_video(video, vec![]))?;
        let [track] = batch.candidates.as_slice() else {
            panic!("expected one embedded {codec} track")
        };
        assert_eq!(track.origin, crate::Origin::Embedded(2));
        let candidate = track.result.as_ref().map_err(String::as_str)?;
        let [cue] = candidate.cues.as_slice() else {
            panic!("expected one {codec} cue")
        };
        assert_eq!(cue.timing, 250..1750);
        assert_eq!(cue.text, "Existing text\nLine 2");
        assert!(candidate.script.is_none());
    }
    Ok(())
}
