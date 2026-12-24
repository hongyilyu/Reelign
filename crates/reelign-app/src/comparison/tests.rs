use std::{
    error::Error,
    ffi::OsStr,
    fs,
    os::unix::{ffi::OsStrExt, fs::symlink, net::UnixListener},
    path::Path,
    time::UNIX_EPOCH,
};

use crate::{Alignment, Backend, Comparison};

fn compare(reference: &Path, paths: &[&Path]) -> Result<Comparison, Box<dyn Error>> {
    let data = tempfile::tempdir()?;
    let backend = Backend::start_in(data.path().into())?;
    let candidates = paths.iter().map(|path| path.to_path_buf()).collect();
    let response = backend.compare(reference.into(), candidates);
    Ok(backend.runtime.block_on(response)?)
}

fn subtitles(ms_per_second: u32, delay: u32, text: &str) -> String {
    let timestamp = |second: u32| {
        let ms = second * ms_per_second + delay;
        format!(
            "00:{:02}:{:02},{:03}",
            ms / 60_000,
            ms / 1000 % 60,
            ms % 1000
        )
    };
    [12, 21, 52, 78, 119, 133, 185, 221, 307, 353, 421, 519]
        .into_iter()
        .enumerate()
        .map(|(i, start)| {
            let end = timestamp(start + 2);
            let start = timestamp(start);
            format!("{}\n{start} --> {end}\n{text}\nLine {i}\n\n", i + 1)
        })
        .collect()
}

#[test]
fn orders_evidence_stably_and_preserves_original_cues_and_files() -> Result<(), Box<dyn Error>> {
    let media = tempfile::tempdir()?;
    let files = [
        ("reference", subtitles(1000, 0, "Reference")),
        ("sparse", "1\n00:00:01,000 --> 00:00:02,000\nOne\n".into()),
        ("drift", subtitles(960, 0, "Drift")),
        ("z", subtitles(1000, 2500, "你好")),
        ("a", subtitles(1000, 750, "Later")),
        ("same", subtitles(1000, 0, "Aligned")),
    ];
    let paths = files
        .each_ref()
        .map(|(name, _)| media.path().join(format!("{name}.srt")));
    for (path, (_, text)) in paths.iter().zip(&files) {
        fs::write(path, text)?;
        fs::File::open(path)?.set_modified(UNIX_EPOCH)?;
    }
    let [reference, sparse, drift, z, a, same] = &paths;
    let comparison = compare(reference, &[sparse, drift, z, a, same])?;
    assert_eq!(comparison.reference, *reference);
    let candidates = comparison.candidates;
    assert_eq!(
        candidates.iter().map(|c| &c.path).collect::<Vec<_>>(),
        [same, z, a, drift, sparse]
    );
    let assessments = candidates
        .iter()
        .map(|candidate| candidate.result.as_ref().map_err(String::as_str))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(assessments[0].alignment(), Alignment::Unchanged);
    assert_eq!(assessments[1].alignment(), Alignment::Offset(-2500));
    assert_eq!(assessments[2].alignment(), Alignment::Offset(-750));
    assert!(matches!(
        assessments[3].alignment(),
        Alignment::Drift { .. }
    ));
    assert!(matches!(assessments[4].alignment(), Alignment::Review(_)));
    assert_eq!(assessments[4].cues[0].text, "One");
    assert_eq!(assessments[4].cues[0].timing, 1000..2000);
    let cues = &assessments[1].cues;
    assert_eq!(cues.len(), 12);
    assert_eq!(cues[0].timing, 14_500..16_500);
    assert_eq!(cues[0].text, "你好\nLine 0");
    assert_eq!(cues[11].timing, 521_500..523_500);
    assert_eq!(cues[11].text, "你好\nLine 11");

    assert_eq!(fs::read_dir(media.path())?.count(), paths.len());
    for (path, (_, text)) in paths.iter().zip(&files) {
        assert_eq!(&fs::read_to_string(path)?, text);
        assert_eq!(path.metadata()?.modified()?, UNIX_EPOCH);
    }
    Ok(())
}

#[test]
fn isolates_file_errors_and_skips_aliases_and_duplicate_paths() -> Result<(), Box<dyn Error>> {
    let media = tempfile::tempdir()?;
    let folder = media.path();
    let reference = folder.join("reference.srt");
    let alias = folder.join("alias.srt");
    let valid = folder.join("valid.srt");
    let link = folder.join(OsStr::from_bytes(b"link-\xff.srt"));
    let missing = folder.join("missing.srt");
    let malformed = folder.join("malformed.srt");
    let invalid = folder.join("invalid.srt");
    let socket = folder.join("socket.srt");
    fs::write(&reference, subtitles(1000, 0, "Reference"))?;
    fs::hard_link(&reference, &alias)?;
    fs::copy(&reference, &valid)?;
    symlink(&valid, &link)?;
    fs::write(&malformed, "no cue here")?;
    fs::write(&invalid, [0xff])?;
    let _socket = UnixListener::bind(&socket)?;

    let candidates = compare(
        &reference,
        &[
            &missing, &reference, &alias, &malformed, &invalid, folder, &socket, &link, &valid,
            &link,
        ],
    )?
    .candidates;
    assert_eq!(
        candidates
            .iter()
            .map(|c| c.path.as_path())
            .collect::<Vec<_>>(),
        [
            link.as_path(),
            &missing,
            &malformed,
            &invalid,
            folder,
            &socket
        ]
    );
    assert!(candidates[0].result.is_ok());
    assert!(
        candidates[1..]
            .iter()
            .all(|c| c.result.as_ref().is_err_and(|err| !err.is_empty()))
    );
    assert!(
        candidates[3]
            .result
            .as_ref()
            .is_err_and(|err| err.contains("UTF-8"))
    );
    assert!(
        candidates[4..]
            .iter()
            .all(|c| c.result.as_ref().is_err_and(|err| err.contains("regular")))
    );
    Ok(())
}

#[test]
fn reference_errors_identify_the_input() -> Result<(), Box<dyn Error>> {
    let media = tempfile::tempdir()?;
    let missing = media.path().join("missing.srt");
    let invalid = media.path().join("invalid.srt");
    fs::write(&invalid, "malformed")?;
    for reference in [media.path(), &missing, &invalid] {
        let Err(err) = compare(reference, &[]) else {
            panic!("accepted an invalid reference")
        };
        let message = err.to_string();
        assert!(message.contains("reference"));
        assert!(message.contains(&reference.display().to_string()));
    }
    Ok(())
}

#[test]
fn size_limits_leave_room_for_smaller_candidates() -> Result<(), Box<dyn Error>> {
    let media = tempfile::tempdir()?;
    let reference = media.path().join("reference.srt");
    let small = media.path().join("small.srt");
    let large = media.path().join("large.srt");
    fs::write(&reference, subtitles(1000, 0, "Reference"))?;
    fs::copy(&reference, &small)?;
    let mut text = "1\n00:00:01,000 --> 00:00:02,000\n".to_owned();
    text.push_str(&"x".repeat(super::FILE_LIMIT as usize - text.len()));
    fs::write(&large, format!("{text}你"))?;
    let full = [1, 2, 3, 4].map(|n| media.path().join(format!("{n}.srt")));
    for path in &full {
        fs::write(path, &text)?;
    }
    let candidates = compare(
        &reference,
        &[&large, &full[0], &full[1], &full[2], &full[3], &small],
    )?
    .candidates;
    assert_eq!(candidates.len(), 6);
    assert_eq!(candidates[0].path, small);
    assert!(candidates[..4].iter().all(|c| c.result.is_ok()));
    assert_eq!(candidates[4].path, large);
    assert!(
        candidates[4]
            .result
            .as_ref()
            .is_err_and(|err| err.contains("file limit"))
    );
    assert_eq!(candidates[5].path, full[3]);
    assert!(
        candidates[5]
            .result
            .as_ref()
            .is_err_and(|err| err.contains("comparison limit"))
    );
    Ok(())
}

#[test]
fn reviews_an_explicit_episode_conflict_even_with_identical_times() -> Result<(), Box<dyn Error>> {
    let media = tempfile::tempdir()?;
    let reference = media.path().join("Show.S01E02.srt");
    let other = media.path().join("Show.s01e03.zh.srt");
    let split = media.path().join("Show.s1e2.en.srt");
    fs::write(&reference, subtitles(1000, 0, "Reference"))?;
    fs::copy(&reference, &other)?;
    let candidate = subtitles(1000, 1250, "Translated").replacen(
        "00:00:13,250 --> 00:00:15,250",
        "00:00:13,250 --> 00:00:14,000\nFirst part\n\n1\n00:00:14,050 --> 00:00:15,250",
        1,
    );
    fs::write(&split, &candidate)?;
    let results = compare(&reference, &[&other, &split])?.candidates;
    let matched = results[0].result.as_ref().map_err(String::as_str)?;
    assert_eq!(matched.cues.len(), 13);
    assert_eq!(matched.cues[0].text, "First part");
    assert_eq!(matched.alignment(), Alignment::Offset(-1250));
    assert!(matches!(
        matched.timing,
        Ok(crate::Evidence::Subtitles(crate::Fit {
            intervals: 12,
            worst_error_ms: 0,
            ..
        }))
    ));
    let mismatch = results[1].result.as_ref().map_err(String::as_str)?;
    assert_eq!(mismatch.timing, Err(crate::ReviewReason::EpisodeMismatch));
    assert_eq!(mismatch.alignment().map_ms(15_000), None);
    assert_eq!(fs::read_to_string(split)?, candidate);
    Ok(())
}

#[test]
fn all_standalone_episode_tags_count_when_both_filenames_identify_episodes()
-> Result<(), Box<dyn Error>> {
    let media = tempfile::tempdir()?;
    let reference = media.path().join("Show.S01E02.S01E03.en.srt");
    let other = media.path().join("Show.S01E02.S01E04.zh.srt");
    let single = media.path().join("Show.S01E02.srt");
    let multi = media.path().join("Show.S01E02-E03.en.srt");
    let range = media.path().join("Show.S01E02-03.en.srt");
    let different = media.path().join("Show.S01E03-04.en.srt");
    let version = media.path().join("Show.S01E03v2.en.srt");
    let chained = media.path().join("Show.S01E03E04.en.srt");
    let matching = media.path().join("Show.s1e3.s1e2.en.srt");
    let untagged = media.path().join("News2e1080p.srt");
    fs::write(&reference, subtitles(1000, 0, "Reference"))?;
    let files = [
        &other, &single, &matching, &untagged, &multi, &chained, &range, &different, &version,
    ];
    for path in files {
        fs::copy(&reference, path)?;
    }
    let candidates = compare(&reference, &files.map(|f| f.as_path()))?.candidates;
    let actual: Vec<_> = candidates
        .iter()
        .map(|c| (&c.path, c.result.as_ref().ok().map(|a| a.alignment())))
        .collect();
    let conflict = Some(Alignment::Review(crate::ReviewReason::EpisodeMismatch));
    assert_eq!(
        actual,
        [
            (&matching, Some(Alignment::Unchanged)),
            (&untagged, Some(Alignment::Unchanged)),
            (&multi, Some(Alignment::Unchanged)),
            (&range, Some(Alignment::Unchanged)),
            (&other, conflict),
            (&single, conflict),
            (&chained, conflict),
            (&different, conflict),
            (&version, conflict),
        ]
    );
    Ok(())
}

#[test]
fn section_review_requires_explicit_export_and_preserves_every_line() -> Result<(), Box<dyn Error>>
{
    use crate::{Assessment, Cue, Review, ReviewReason};
    let dir = tempfile::tempdir()?;
    let backend = Backend::start_in(dir.path().to_owned())?;
    let mut starts = Vec::new();
    let mut t = 5000u32;
    let mut cues: Vec<_> = (0..144)
        .map(|i| {
            t += 1800 + (127 * i * i + 107 * i) % 4600;
            starts.push(
                t + if i < 48 {
                    1700
                } else if i < 96 {
                    2500
                } else {
                    3500
                },
            );
            Cue {
                timing: t..t + 800,
                text: format!("Line {i}\n对白"),
            }
        })
        .collect();
    let end = t + 6000;
    cues[143].timing.end = end + 30_000;
    let guide = crate::review::Guide {
        label: "Test timing".into(),
        ends: None,
        starts,
    };
    let mut r = Review::new(&cues, std::slice::from_ref(&guide), Some(end));
    let conflict = crate::review::Guide {
        label: "Other timing".into(),
        ends: None,
        starts: guide.starts.iter().map(|v| v + 2000).collect(),
    };
    let manual = Review::new(&cues, &[guide, conflict], Some(end));
    assert!(manual.source.is_none());
    assert_eq!(manual.sections()[0].shift_ms, 0);
    assert_eq!(r.sections().len(), 3);
    r.adjust(1, 50);
    assert_eq!(
        r.preview(&cues, 52).map(|p| p.start),
        Some(cues[52].timing.start + 2550)
    );
    r.reset(1);
    assert_eq!(
        r.preview(&cues, 52).map(|p| p.start),
        Some(cues[52].timing.start + 2500)
    );
    let a = Assessment {
        script: None,
        timing: Err(ReviewReason::SpeechMismatch),
        cues,
        needs_utf8: false,
        review: Some(r),
    };
    let path = dir.path().join("checked.srt");
    let rt = &backend.runtime;
    assert!(
        rt.block_on(backend.save_copy(&a, path.clone(), crate::CopyKind::Synced))
            .is_err()
    );
    assert!(!path.exists());
    rt.block_on(backend.save_copy(&a, path.clone(), crate::CopyKind::Reviewed))?;
    let saved = reelign_core::parse_srt(&fs::read_to_string(&path)?)?;
    assert_eq!(saved.len(), a.cues.len());
    for (i, (input, output)) in a.cues.iter().zip(&saved).enumerate() {
        let shift = if i < 48 {
            1700
        } else if i < 96 {
            2500
        } else {
            3500
        };
        assert_eq!(
            output.timing,
            input.timing.start + shift..(input.timing.end + shift).min(end)
        );
        assert_eq!(output.text, input.text);
    }
    assert!(
        rt.block_on(backend.save_copy(&a, path, crate::CopyKind::Reviewed))
            .is_err()
    );
    Ok(())
}

#[test]
fn only_speech_verified_text_can_guide_another_track() -> Result<(), Box<dyn Error>> {
    use crate::{Assessment, Cue, Evidence, Review, ReviewReason};
    let mut cues = Vec::new();
    let mut t = 5000;
    for i in 0..144 {
        t += 1800 + (127 * i * i + 107 * i) % 4600;
        cues.push(Cue {
            timing: t + 2700..t + 3500,
            text: format!("Line {i}"),
        });
    }
    let mut a = Assessment {
        cues,
        timing: Err(ReviewReason::SpeechMismatch),
        script: None,
        needs_utf8: false,
        review: None,
    };
    assert!(super::text_guide(&a).is_none());
    a.timing = Ok(Evidence::Speech(reelign_core::SpeechFit {
        alignment: Alignment::Offset(-2700),
        sections: 15,
        max_lag_ms: 0,
        worst_boundary: Some((1, 0)),
        unmatched: None,
    }));
    let verified = super::text_guide(&a).ok_or("missing verified timing guide")?;
    assert_eq!(verified.starts[0], a.cues[0].timing.start - 2700);
    if let Ok(Evidence::Speech(fit)) = &mut a.timing {
        fit.worst_boundary = Some((1, 101));
    }
    assert!(super::text_guide(&a).is_none());
    let mut cut = a;
    cut.timing = Err(ReviewReason::SpeechMismatch);
    for cue in &mut cut.cues[72..] {
        cue.timing = cue.timing.start + 1500..cue.timing.end + 1500;
    }
    assert!(super::text_guide(&cut).is_none());
    let draft = Review::new(&cut.cues, &[verified], None);
    let shifts: Vec<_> = draft
        .sections()
        .iter()
        .map(|s| (s.first, s.shift_ms))
        .collect();
    assert_eq!(shifts, [(0, -2700), (72, -4200)]);
    Ok(())
}

#[test]
fn styled_track_keeps_its_script_next_to_a_malformed_file() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let [reference, valid, broken] = ["ref.srt", "good.SsA", "bad.ass"].map(|s| dir.path().join(s));
    fs::write(&reference, subtitles(1000, 0, "Reference"))?;
    let script = "\u{feff}[Events]\r\nFormat: Start, End, Text\r\nDialogue: 0:00:00.02,0:00:03.00,{\\i1}A, B\r\n";
    fs::write(&valid, script)?;
    fs::write(&broken, format!("{script}Dialogue: bad"))?;
    let batch = compare(&reference, &[&broken, &valid])?;
    assert_eq!(batch.candidates.len(), 2);
    let good = batch.candidates[0]
        .result
        .as_ref()
        .map_err(String::as_str)?;
    assert_eq!(good.script.as_deref(), Some(script));
    assert_eq!(good.cues[0].timing, 20..3000);
    assert!(batch.candidates[1].result.is_err());
    Ok(())
}

#[test]
fn bom_marked_styled_files_preserve_unicode_and_reject_broken_encodings()
-> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let [reference, ass, ssa, truncated, unpaired, srt] = [
        "ref.srt",
        "le.ass",
        "be.ssa",
        "odd.ass",
        "surrogate.ssa",
        "utf16.srt",
    ]
    .map(|s| dir.path().join(s));
    fs::write(&reference, subtitles(1000, 0, "Reference"))?;
    let script = "\u{feff}[Events]\r\nFormat: Start, End, Text\r\nDialogue: 0:00:01.23,0:00:04.56,{\\i1}夜, 🌙\\NLine 2\r\n";
    let le: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let be: Vec<u8> = script.encode_utf16().flat_map(u16::to_be_bytes).collect();
    fs::write(&ass, &le)?;
    fs::write(&ssa, &be)?;
    fs::write(&truncated, &le[..le.len() - 1])?;
    fs::write(&unpaired, [be.as_slice(), &[0xd8, 0]].concat())?;
    fs::write(
        &srt,
        "\u{feff}1\n00:00:00,000 --> 00:00:01,000\n夜\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    )?;
    let batch = compare(&reference, &[&truncated, &ass, &unpaired, &ssa, &srt])?;
    assert_eq!(batch.candidates.len(), 5);
    for file in &batch.candidates {
        if file.path == ass || file.path == ssa {
            let a = file.result.as_ref().map_err(String::as_str)?;
            assert_eq!(a.script.as_deref(), Some(script));
            assert_eq!(a.cues[0].text, r"{\i1}夜, 🌙\NLine 2");
            assert_eq!(a.cues[0].timing, 1230..4560);
            assert!(!a.needs_utf8);
        } else if file.path == srt {
            let a = file.result.as_ref().map_err(String::as_str)?;
            assert_eq!(a.cues[0].text, "夜");
            assert!(a.needs_utf8);
        } else {
            assert!(file.result.is_err());
        }
    }
    assert_eq!(fs::read(&ass)?, le);
    assert_eq!(fs::read(&ssa)?, be);
    Ok(())
}

#[test]
fn older_chinese_files_open_with_the_right_characters_and_unclear_ones_say_so()
-> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let reference = dir.path().join("ref.srt");
    fs::write(&reference, subtitles(1000, 0, "Reference"))?;
    let line = "你說什麼？我們還沒準備好，他們都在外面等你。";
    let srt = format!("1\r\n00:00:01,000 --> 00:00:02,000\r\n{line}\r\n");
    let script = format!(
        "[Events]\r\nFormat: Start, End, Text\r\nDialogue: 0:00:01.00,0:00:02.00,{line}\r\n"
    );
    for (encoding, name) in [(encoding_rs::GBK, "gbk"), (encoding_rs::BIG5, "big5")] {
        for (extension, text) in [("srt", &srt), ("ass", &script), ("ssa", &script)] {
            let path = dir.path().join(format!("{name}.{extension}"));
            let bytes = encoding.encode(text).0;
            fs::write(&path, &bytes)?;
            let batch = compare(&reference, &[&path])?;
            let file = batch.candidates[0].result.as_ref();
            let file = file.map_err(String::as_str)?;
            assert_eq!(file.cues[0].text, line);
            assert!(file.needs_utf8);
            let styled = extension != "srt";
            assert_eq!(file.script.as_ref(), styled.then_some(text));
        }
    }
    let path = dir.path().join("utf8.srt");
    fs::write(&path, &srt)?;
    let batch = compare(&reference, &[&path])?;
    let file = batch.candidates[0].result.as_ref();
    assert!(!file.map_err(String::as_str)?.needs_utf8);
    let path = dir.path().join("french.srt");
    let french = srt.replace(line, "Où étais-tu ?");
    fs::write(&path, encoding_rs::WINDOWS_1252.encode(&french).0)?;
    let batch = compare(&reference, &[&path])?;
    let error = batch.candidates[0].result.as_ref().err();
    assert!(error.is_some_and(|e| e.contains("text encoding")));
    Ok(())
}

#[test]
fn one_disputed_line_requires_review_before_export() -> Result<(), Box<dyn Error>> {
    use super::{Analysis, Assessment, Cue, Evidence, SpeechTrack, timings};
    use crate::CopyKind;
    use std::ops::Range;

    let dir = tempfile::tempdir()?;
    let backend = Backend::start_in(dir.path().join("catalog"))?;
    let save = |a: &Assessment, name: &str, kind| {
        backend
            .runtime
            .block_on(backend.save_copy(a, dir.path().join(name), kind))
    };
    let intervals: Vec<Range<u32>> = (0..72)
        .map(|i| {
            let start = 5000 + 3800 * i + (310 * i * i + 370 * i) % 1800;
            start..start + 850 + (i * 420) % 1400
        })
        .collect();
    let mut frames = vec![false; 28500];
    for t in &intervals {
        frames[t.start as usize / 10..t.end as usize / 10].fill(true);
    }
    // A pause in a distant line does not explain the edit at line 28.
    let middle = intervals[53].start.midpoint(intervals[53].end) as usize / 10;
    frames[middle - 25..middle + 25].fill(false);
    let check = |frames: &[bool], delay: u32, edit: u32| {
        let analysis = Analysis {
            track: SpeechTrack::new(frames),
            guides: vec![],
            duration: Some(285_000),
        };
        let cues: Vec<_> = intervals
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let delay = delay + if i == 27 { edit } else { 0 };
                Cue {
                    timing: t.start + delay..t.end + delay,
                    text: format!("Line {}", i + 1),
                }
            })
            .collect();
        let mut a = Assessment {
            timing: analysis.track.assess(&timings(&cues)).map(Evidence::Speech),
            cues,
            script: None,
            needs_utf8: false,
            review: None,
        };
        analysis.prepare_review(&mut a);
        a
    };
    let clean = check(&frames, 1500, 0);
    assert_eq!(clean.alignment(), Alignment::Offset(-1500));
    assert_eq!(clean.copy_kind(), Some(CopyKind::Synced));
    save(&clean, "clean.srt", CopyKind::Synced)?;

    let mut edited = check(&frames, 1500, 120);
    assert_eq!(edited.disputed_boundary(), Some((28, Some(120))));
    assert_eq!(edited.copy_kind(), Some(CopyKind::Reviewed));
    assert!(save(&edited, "edited.srt", CopyKind::Synced).is_err());
    assert!(!dir.path().join("edited.srt").exists());
    let draft = edited
        .review
        .as_mut()
        .ok_or("missing disputed line review")?;
    draft.adjust(draft.section_for_cue(27), -100);
    let copy = save(&edited, "edited.srt", CopyKind::Reviewed)?;
    let output = reelign_core::parse_srt(&std::fs::read_to_string(copy)?)?;
    assert_eq!(output.len(), intervals.len());
    for (i, (line, t)) in output.iter().zip(&intervals).enumerate() {
        let residual = if i == 27 { 20 } else { 0 };
        assert_eq!(line.timing, t.start + residual..t.end + residual);
        assert_eq!(line.text, edited.cues[i].text);
    }
    frames[intervals[55].end as usize / 10..intervals[56].start as usize / 10].fill(true);
    let shared = check(&frames, 1500, 0);
    assert_eq!(shared.disputed_boundary(), Some((56, None)));
    assert_eq!(shared.copy_kind(), Some(CopyKind::Reviewed));
    for delay in [0, 1500] {
        let edit = check(&frames, delay, 120);
        assert_eq!(edit.disputed_boundary(), Some((28, Some(120))));
        assert_eq!(edit.copy_kind(), Some(CopyKind::Reviewed));
    }
    Ok(())
}

#[test]
fn a_script_is_timed_in_playback_order_and_kept_as_written() -> Result<(), String> {
    let script = "[Events]\nFormat: Start,End,Text\n\
                  Dialogue: 0:00:05.00,0:00:06.00,Second\n\
                  Dialogue: 0:00:01.00,0:00:02.00,First";
    let mut budget = super::FILE_LIMIT;
    let parsed = super::parse("Film.en.ass".as_ref(), script.as_bytes(), &mut budget)
        .map_err(|e| e.to_string())?;
    let lines: Vec<_> = parsed.cues.iter().map(|cue| cue.text.as_str()).collect();
    assert_eq!(lines, ["First", "Second"]);
    assert_eq!(parsed.script.as_deref(), Some(script));
    Ok(())
}
