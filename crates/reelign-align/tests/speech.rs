use reelign_align::{Alignment, SpeechTrack};
use std::ops::Range;

fn dialogue() -> Vec<Range<u32>> {
    (0..48)
        .map(|i| {
            let start = 5000 + 3800 * i + (313 * i * i + 371 * i) % 1800;
            start..start + 850 + (i * 419) % 1400
        })
        .collect()
}

fn speech(lines: &[Range<u32>]) -> SpeechTrack {
    let mut frames = vec![false; 19500];
    for line in lines {
        frames[line.start as usize / 10..line.end as usize / 10].fill(true);
    }
    SpeechTrack::new(&frames)
}

fn retime(lines: &[Range<u32>], f: impl Fn(u32) -> u32) -> Vec<Range<u32>> {
    lines
        .iter()
        .map(|line| f(line.start)..f(line.end))
        .collect()
}

#[test]
fn recovers_timing_from_speech_without_paired_boundaries() {
    let lines = dialogue();
    let mut spoken = lines.clone();
    spoken.remove(13);
    spoken[27].start += 260;
    let audio = speech(&spoken);
    assert_eq!(
        audio.assess(&lines).map(|f| f.alignment),
        Ok(Alignment::Unchanged)
    );
    for (n, d, delay) in [
        (1, 1, 3300),
        (1, 1, -1450),
        (25, 24, -920),
        (24, 25, 960),
        (101, 100, 500),
    ] {
        let candidate = retime(&lines, |t| ((t * n + d / 2) / d).strict_add_signed(delay));
        let fit = audio
            .assess(&candidate)
            .unwrap_or_else(|r| panic!("{n}/{d} {delay}: {r:?}"));
        for (a, b) in lines.iter().zip(candidate) {
            for (target, source) in [(a.start, b.start), (a.end, b.end)] {
                assert!(
                    fit.alignment
                        .map_ms(source)
                        .is_some_and(|t| t.abs_diff(target) <= 60),
                    "{n}/{d} {delay}: {fit:?} {target}"
                );
            }
        }
    }
}

#[test]
fn rejects_edits_sparse_repeated_silent_and_wrong_audio() {
    let lines = dialogue();
    let audio = speech(&lines);
    for candidate in [
        retime(&lines, |ms| ms + if ms > 90000 { 2300 } else { 0 }),
        retime(&lines, |ms| {
            ms + if (58000..120000).contains(&ms) {
                1600
            } else {
                0
            }
        }),
        retime(&lines, |ms| ms * 119 / 100),
        (0..44).map(|i| 1000 + i * 4200..2400 + i * 4200).collect(),
        lines[..4].to_vec(),
    ] {
        assert!(audio.assess(&candidate).is_err());
    }
    let mut wrong = lines.clone();
    for (i, t) in wrong.iter_mut().enumerate() {
        let start = t.start - 1500 + (i as u32 * 1219) % 3000;
        *t = start..start + 750 + (i as u32 * 113) % 1900;
    }
    assert!(audio.assess(&wrong).is_err());
    for value in [false, true] {
        assert!(
            SpeechTrack::new(&vec![value; 19500])
                .assess(&lines)
                .is_err()
        );
    }
}

#[test]
fn refuses_two_equally_good_positions_in_the_same_video() {
    let lines = dialogue()[..18].to_vec();
    let mut both = lines.clone();
    both.extend(retime(&lines, |t| t + 90_000));
    let audio = speech(&both);
    for ppm in [1_000_000, 1_002_500, 998_000, 1_022_600] {
        let candidate = retime(&lines, |t| {
            ((u64::from(t) * ppm + 500_000) / 1_000_000) as u32 + 45_000
        });
        assert_eq!(
            audio.assess(&candidate),
            Err(reelign_align::ReviewReason::AmbiguousSpeech),
            "rate {ppm}"
        );
    }
}

#[test]
fn checks_nonstandard_drift_and_a_late_cut_on_a_long_track() {
    let mut frames = vec![false; 400_000];
    let mut lines = Vec::new();
    let mut t = 8000;
    let mut state = 53438128u64;
    let mut next = |max: u32| {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((state >> 32) as u32) % max
    };
    for _ in 0..850 {
        let end = t + 720 + next(2070);
        lines.push(t..end);
        frames[t as usize / 10..end as usize / 10].fill(true);
        t = end + 200 + next(3850);
    }
    let audio = SpeechTrack::new(&frames);
    let altered = retime(&lines, |t| t * 1023 / 1000 + 2940);
    let fit = audio.assess(&altered).unwrap_or_else(|r| panic!("{r:?}"));
    for (source, target) in altered.iter().zip(&lines) {
        assert!(
            fit.alignment
                .map_ms(source.start)
                .is_some_and(|t| t.abs_diff(target.start) <= 100),
            "{fit:?}"
        );
    }
    for (range, extra) in [
        (805..850, 2410),
        (0..8, 2410),
        (615..629, 2410),
        (847..850, 2500),
        (848..850, 2500),
        (838..850, 15000),
    ] {
        let mut edited = lines.clone();
        for line in &mut edited[range.clone()] {
            *line = line.start + extra..line.end + extra;
        }
        assert!(audio.assess(&edited).is_err(), "accepted {range:?}");
    }
}

#[test]
fn refuses_sparse_speech_and_a_small_midpoint_cut() {
    let lines = dialogue();
    let lines = &lines[..36];
    let sparse: Vec<_> = [1, 2, 5, 10, 12, 17, 20, 22, 29, 31, 32]
        .map(|i| lines[i].clone())
        .into();
    assert!(speech(&sparse).assess(lines).is_err());
    let audio = speech(lines);
    let cut = retime(lines, |t| {
        t + 1500 + if t >= lines[18].start { 500 } else { 0 }
    });
    assert!(audio.assess(&cut).is_err());
}

#[test]
fn checks_dialogue_starts_inside_a_run_of_tightly_spaced_lines() {
    let lines = dialogue();
    let audio = speech(&lines);
    let mut tight = retime(&lines, |t| t + 1500);
    for i in 43..47 {
        tight[i].end = tight[i + 1].start - 50;
    }
    assert_eq!(
        audio.assess(&tight).map(|fit| fit.alignment),
        Ok(Alignment::Offset(-1500))
    );
    for line in &mut tight[43..] {
        *line = line.start + 2500..line.end + 2500;
    }
    assert!(audio.assess(&tight).is_err());
}

#[test]
fn tolerates_individual_caption_jitter_without_accepting_a_scene_shift() {
    let lines = dialogue();
    let audio = speech(&lines);
    let mut timed = lines.clone();
    for (i, line) in timed.iter_mut().enumerate() {
        let offset = 2700 + ((i as u32 * 127 + 53 * i as u32 * i as u32) % 501) - 250;
        *line = line.start + offset..line.end + offset;
    }
    let fit = audio
        .assess(&timed)
        .unwrap_or_else(|reason| panic!("{reason}"));
    assert!(
        fit.alignment
            .map_ms(102700)
            .is_some_and(|t| t.abs_diff(100000) < 160)
    );
    for line in &mut timed[24..] {
        *line = line.start + 1500..line.end + 1500;
    }
    assert!(audio.assess(&timed).is_err());
}

#[test]
fn distinguishes_a_cut_across_silence_from_progressive_drift() {
    let mut lines = dialogue()[..36].to_vec();
    for line in &mut lines[18..] {
        *line = line.start + 600_000..line.end + 600_000;
    }
    for middle in [false, true] {
        if middle {
            lines.insert(18, 370_000..371_500);
        }
        let mut frames = vec![false; 80_000];
        for line in &lines {
            frames[line.start as usize / 10..line.end as usize / 10].fill(true);
        }
        let audio = SpeechTrack::new(&frames);
        for extra in [500, 3000] {
            let cut = retime(&lines, |t| t + 1500 + if t >= 370_000 { extra } else { 0 });
            assert!(
                audio.assess(&cut).is_err(),
                "accepted {extra} ms edit, middle={middle}"
            );
        }
        if middle {
            // A fit on the two clusters alone misses the isolated utterance
            // between them. Jitter makes the wrong speed look plausible.
            let jittered = |extra: u32| {
                lines
                    .iter()
                    .enumerate()
                    .map(|(i, l)| {
                        let i = i as u32;
                        let shift = 1500 + ((1851 * i + 53 * i * i) % 301) - 150
                            + if i >= 18 { extra } else { 0 };
                        l.start + shift..l.end + shift
                    })
                    .collect::<Vec<_>>()
            };
            assert!(audio.assess(&jittered(0)).is_ok());
            assert!(audio.assess(&jittered(3000)).is_err());
        }
        let transfer = retime(&lines, |t| (t * 1001 + 500) / 1000 + 1500);
        let fit = audio
            .assess(&transfer)
            .unwrap_or_else(|reason| panic!("{reason}"));
        for (a, b) in lines.iter().zip(transfer) {
            assert!(
                fit.alignment
                    .map_ms(b.start)
                    .is_some_and(|t| t.abs_diff(a.start) < 60)
            );
        }
    }
}

#[test]
fn refuses_equal_short_echoes_at_the_ambiguity_threshold() {
    let lines: Vec<_> = dialogue()[..36]
        .iter()
        .enumerate()
        .map(|(i, line)| line.start..line.start + 245 + (i as u32 * 419) % 45)
        .collect();
    let shifted = retime(&lines, |t| t + 2000);
    assert!(speech(&lines).assess(&shifted).is_ok());
    for delay in [600, 610, 700] {
        let mut echoes = lines.clone();
        echoes.extend(retime(&lines, |t| t + delay));
        assert_eq!(
            speech(&echoes).assess(&shifted),
            Err(reelign_align::ReviewReason::AmbiguousSpeech)
        );
    }
}

#[test]
fn continuous_speech_supports_touching_and_overlapping_replies_but_not_a_cut() {
    for overlap in [0, 100, 300, 600] {
        let mut lines = dialogue();
        for i in 11..14 {
            let start = lines[i - 1].end - overlap;
            lines[i] = start..start + 1300;
        }
        let audio = speech(&lines);
        let mut delayed = retime(&lines, |t| t + 1500);
        assert_eq!(
            audio.assess(&delayed).map(|fit| fit.alignment),
            Ok(Alignment::Offset(-1500))
        );
        for line in &mut delayed[14..] {
            *line = line.start + 2500..line.end + 2500;
        }
        assert!(audio.assess(&delayed).is_err());
    }
}

#[test]
fn a_frame_rate_change_does_not_select_between_two_echoes() {
    let lines: Vec<_> = dialogue()[..36]
        .iter()
        .enumerate()
        .map(|(i, l)| l.start..l.start + 245 + (i as u32 * 419) % 45)
        .collect();
    let mut echo = lines.clone();
    echo.extend(retime(&lines, |t| t + 600));
    for (a, b) in [(25, 24), (24, 25)] {
        for shift in [2002, 2006, 2028] {
            let shifted = retime(&lines, |t| (t * a + b / 2) / b + shift);
            assert!(speech(&lines).assess(&shifted).is_ok());
            assert_eq!(
                speech(&echo).assess(&shifted),
                Err(reelign_align::ReviewReason::AmbiguousSpeech)
            );
        }
    }
}

#[test]
fn speech_review_tracks_one_sustained_change_and_the_return() {
    use reelign_align::Section;

    let lines = &dialogue()[..36];
    let audio = speech(lines);
    let delayed = retime(lines, |t| t + 1500);
    assert!(audio.review_sections(&delayed).is_empty());
    for (first, last, lag) in [(24, 35, 2300), (6, 15, 600), (8, 20, 2750)] {
        let mut edited = delayed.clone();
        for i in first..last {
            let end = if i + 1 < last {
                lines[i + 1].start - 50
            } else {
                lines[i].end
            };
            edited[i] = lines[i].start + lag..end + lag;
        }
        assert!(audio.assess(&edited).is_err());
        assert_eq!(
            audio.review_sections(&edited),
            [
                Section {
                    first: 0,
                    shift_ms: -1500
                },
                Section {
                    first,
                    shift_ms: -(lag as i32)
                },
                Section {
                    first: last,
                    shift_ms: -1500
                },
            ]
        );
        edited[first].start += 350;
        assert!(audio.review_sections(&edited).is_empty());
    }
}

#[test]
fn speech_review_requires_distinct_held_out_matches_and_a_clear_boundary() {
    let lines = dialogue();
    let mut delayed = retime(&lines, |t| t + 1500);
    let audio = speech(&lines);
    for i in 10..13 {
        delayed[i] = lines[i].start + 2300..lines[i].end + 2300;
    }
    assert!(audio.review_sections(&delayed).is_empty());
    let duplicates: Vec<_> = delayed
        .iter()
        .flat_map(|line| [line.clone(), line.clone()])
        .collect();
    assert!(audio.review_sections(&duplicates).is_empty());
    for i in 13..20 {
        delayed[i] = lines[i].start + 2300..lines[i].end + 2300;
    }
    let mut conflicting = lines.clone();
    conflicting[10].end = lines[10].start + 350;
    conflicting.push(lines[10].start + 800..lines[10].start + 1150);
    assert!(speech(&conflicting).review_sections(&delayed).is_empty());
    delayed[15].start += 500;
    assert!(audio.review_sections(&delayed).is_empty());
}

#[test]
fn local_boundaries_survive_a_distant_pause_or_continuous_speech()
-> Result<(), reelign_align::ReviewReason> {
    let mut lines = dialogue();
    for line in &mut lines {
        line.start -= line.start % 10;
        line.end -= line.end % 10;
    }
    let mut split = lines.clone();
    let middle = split[34].start.midpoint(split[34].end);
    let tail = middle + 250..split[34].end;
    split[34].end = middle - 250;
    split.insert(35, tail);
    let mut continuous = lines.clone();
    continuous[34].end = continuous[35].end;
    continuous.remove(35);
    for (regions, merged) in [(&lines, false), (&split, false), (&continuous, true)] {
        let track = speech(regions);
        let clean = track.assess(&lines)?;
        assert_eq!(clean.unmatched, merged.then_some(35));
        assert_eq!(clean.worst_boundary, Some((1, 0)));
        for i in [0, 27, lines.len() - 1] {
            for delay in [0, 1500] {
                let mut edited = retime(&lines, |ms| ms + delay);
                edited[i].start += 120;
                edited[i].end += 120;
                let fit = track.assess(&edited)?;
                assert_eq!(fit.worst_boundary, Some((i + 1, 120)));
                assert_eq!(fit.unmatched, clean.unmatched);
            }
        }
    }
    Ok(())
}

#[test]
fn one_silent_cue_or_lingering_caption_still_needs_review()
-> Result<(), reelign_align::ReviewReason> {
    let mut lines = dialogue();
    for line in &mut lines {
        line.start -= line.start % 10;
        line.end -= line.end % 10;
    }
    let mut unvoiced = lines.clone();
    unvoiced.remove(27);
    let mut lingering = lines.clone();
    lingering[27].end += 500;
    for delay in [0, 1500] {
        let silent = speech(&unvoiced).assess(&retime(&lines, |ms| ms + delay))?;
        assert_eq!(silent.unmatched, Some(28));
        let late_end = speech(&lines).assess(&retime(&lingering, |ms| ms + delay))?;
        assert_eq!(late_end.worst_boundary, Some((28, 500)));
    }
    Ok(())
}
