use crate::{Backend, CopyKind};
use std::{error::Error, fs, process::Command};

const ASS: &str = r"[Script Info]
ScriptType: v4.00+
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Hero,Arial,22,&H00FFBB00,&H0000FFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1,0,2,10,10,10,1
[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 2,0:00:00.37,0:00:01.23,Hero,,0,0,0,,{\i1}Wait, please!{\i0}\NLine two
";

const SSA: &str = r"[Script Info]
ScriptType: v4.00
[V4 Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, TertiaryColour, BackColour, Bold, Italic, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, AlphaLevel, Encoding
Style: Old,Courier,20,16777215,0,0,0,0,0,1,1,0,2,10,10,10,0,1
[Events]
Format: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: Marked=0,0:00:00.05,0:00:01.96,Old,,0,0,0,,{\b1}Yes, I know{\b0}\NSee?
";

#[test]
#[ignore = "requires ffmpeg and ffprobe"]
fn preserves_styles_and_isolates_broken_tracks() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let paths = ["Film.ass", "Film.en.ssa", "Film.srt"].map(|name| root.join(name));
    fs::write(&paths[0], ASS)?;
    fs::write(&paths[1], SSA)?;
    fs::write(&paths[2], "1\n00:00:00,500 --> 00:00:01,500\nPlain\n")?;
    fs::write(
        root.join("broken.ass"),
        ASS.replace("Effect, Text", "Effect, Start"),
    )?;
    assert!(
        Command::new("ffmpeg")
            .current_dir(root)
            .args(["-nostdin", "-v", "error"])
            .args(["-f", "lavfi", "-i", "color=s=16x16:r=1:d=2"])
            .args(["-f", "lavfi", "-i", "anullsrc=r=8000:cl=mono:d=2"])
            .args(["-i", "Film.ass", "-i", "broken.ass", "-i", "Film.en.ssa"])
            .args([
                "-map", "0", "-map", "1", "-map", "2", "-map", "3", "-map", "4"
            ])
            .args(["-c:v", "mpeg4", "-c:a", "pcm_s16le", "-c:s", "copy"])
            .arg("Film.mkv")
            .status()?
            .success()
    );

    let backend = Backend::start_in(root.join("catalog"))?;
    let rt = &backend.runtime;
    let video = rt.block_on(backend.open_video(root.join("Film.mkv")))?;
    assert_eq!(video.nearby(), paths);
    assert_eq!(video.found_count(), 6);
    let batch = rt.block_on(backend.sync_video(video, paths.to_vec()))?;
    let [ass, ssa, srt, embedded_ass, embedded_ssa, broken] = batch.candidates.as_slice() else {
        panic!("expected three local and three embedded tracks")
    };
    assert!(matches!(broken.origin, crate::Origin::Embedded(_)) && broken.result.is_err());
    let plain = srt.result.as_ref().map_err(String::as_str)?;
    assert!(plain.script.is_none() && plain.review.is_some());
    assert_eq!(plain.cues[0].text, "Plain");

    let copy = root.join("copy.srt");
    for (local, embedded, source, timing, text) in [
        (
            ass,
            embedded_ass,
            ASS,
            370..1230,
            r"{\i1}Wait, please!{\i0}\NLine two",
        ),
        (
            ssa,
            embedded_ssa,
            SSA,
            50..1960,
            r"{\b1}Yes, I know{\b0}\NSee?",
        ),
    ] {
        assert!(
            local.origin == crate::Origin::File
                && matches!(embedded.origin, crate::Origin::Embedded(_))
        );
        for file in [local, embedded] {
            let assessment = file.result.as_ref().map_err(String::as_str)?;
            let [cue] = assessment.cues.as_slice() else {
                panic!("expected one dialogue event in {}", file.path.display())
            };
            assert_eq!(cue.timing, timing);
            assert_eq!(cue.text, text);
            assert!(assessment.review.is_none());
            let script = assessment
                .script
                .as_deref()
                .ok_or("missing styled script")?;
            assert_eq!(script.replace("\r\n", "\n"), source);
            for kind in [CopyKind::Synced, CopyKind::Reviewed] {
                assert!(
                    rt.block_on(backend.save_copy(assessment, copy.clone(), kind))
                        .is_err_and(|message| message.contains("ASS/SSA"))
                );
                assert!(!copy.exists());
            }
        }
    }
    Ok(())
}
