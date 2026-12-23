mod styled;

use super::detect;
use crate::{Alignment, Backend, ReviewReason};
use std::{fs, process::Command};

#[test]
fn silence_never_supplies_timing() -> Result<(), String> {
    let track = detect(&vec![0; 16_000 * 40][..])?;
    let lines: Vec<_> = (0..12)
        .map(|i| i * 3000..i * 3000 + 1000 + i * 30)
        .collect();
    assert_eq!(track.assess(&lines), Err(ReviewReason::WeakSpeech));
    assert_eq!(
        detect(&[][..])?.assess(&lines),
        Err(ReviewReason::WeakSpeech)
    );
    Ok(())
}

#[test]
#[ignore = "requires Python 3, espeak-ng, ffmpeg and ffprobe"]
fn generated_dialogue() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/dialogue.py");
    assert!(
        Command::new("python3")
            .arg(fixture)
            .current_dir(root)
            .status()?
            .success()
    );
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
    let files = [
        "early",
        "late",
        "fast",
        "slow",
        "cut",
        "Show.S01E03",
        "bad",
        "rapid",
    ];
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
            "cut" => assert!(matches!(map, Alignment::Review(_))),
            "rapid" => {
                let output = root.join("rapid.reviewed.srt");
                assert_eq!(map, Alignment::Review(ReviewReason::SpeechMismatch));
                let review = assessment.review.as_ref().ok_or("no speech preview")?;
                assert_eq!(
                    review
                        .sections()
                        .iter()
                        .map(|s| (s.first, s.shift_ms))
                        .collect::<Vec<_>>(),
                    [(0, -1500), (24, -2300), (35, -1500)]
                );
                assert!(
                    rt.block_on(backend.save_copy(
                        assessment,
                        output.clone(),
                        crate::CopyKind::Synced
                    ))
                    .is_err()
                );
                assert!(!output.exists());
                rt.block_on(backend.save_copy(
                    assessment,
                    output.clone(),
                    crate::CopyKind::Reviewed,
                ))?;
                let saved = reelign_core::parse_srt(&fs::read_to_string(output)?)?;
                assert_eq!(saved.len(), 36);
                for (i, line) in saved.iter().enumerate() {
                    let [start, mut end] = times[i];
                    if (24..34).contains(&i) {
                        end = times[i + 1][0] - 50;
                    }
                    assert_eq!(line.timing, start..end);
                    assert_eq!(
                        review.preview(&assessment.cues, i),
                        Some(line.timing.clone())
                    );
                    assert_eq!(line.text, assessment.cues[i].text);
                    assert_eq!(line.timing.len(), assessment.cues[i].timing.len());
                }
            }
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
    // The first embedded stream itself needs -2700 ms. Its mapped starts
    // guide the other two copies, without importing that delay into either.
    for (i, file) in mixed.candidates[1..3].iter().enumerate() {
        assert_eq!(matches!(file.origin, crate::Origin::Embedded(_)), i == 1);
        let a = file.result.as_ref().map_err(String::as_str)?;
        let review = a.review.as_ref().ok_or("no section review")?;
        assert_eq!(
            review.sections(),
            [
                crate::Section {
                    first: 0,
                    shift_ms: -1500
                },
                crate::Section {
                    first: times.len() / 2,
                    shift_ms: -2500
                },
            ]
        );
        assert_eq!(a.cues.len(), times.len());
        for (index, &[start, end]) in times.iter().enumerate() {
            assert_eq!(review.preview(&a.cues, index), Some(start..end));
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
                    "-map", "0", "-map", "1", "-map", "2", "-c:v", "mpeg4", "-c:a", "aac", "-c:s",
                    codec, file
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
