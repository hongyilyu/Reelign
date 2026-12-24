use reelign_align::{Alignment, ReviewReason, STEP_MS, SpeechFit, SpeechTrack};
use std::ops::Range;

/// Lines of varying length, a few seconds apart.
fn dialogue(count: u32) -> Vec<Range<u32>> {
    scene(count, 8_000, 3_850, &mut random(53438128))
}

fn random(mut state: u64) -> impl FnMut(u32) -> u32 {
    move |max| {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((state >> 32) as u32) % max
    }
}

fn scene(count: u32, from: u32, pause: u32, mut next: impl FnMut(u32) -> u32) -> Vec<Range<u32>> {
    let mut end = from;
    (0..count)
        .map(|_| {
            let start = end + 200 + next(pause);
            end = start + 720 + next(2_070);
            start..end
        })
        .collect()
}

/// Lines usually come up about a quarter of a second before the voice.
fn speech(lines: &[Range<u32>], length_ms: u32) -> SpeechTrack {
    let mut spoken = vec![false; length_ms as usize];
    for line in lines {
        spoken[line.start as usize + 250..line.end as usize].fill(true);
    }
    let share = |step: &[bool]| step.iter().filter(|&&ms| ms).count() as f32 / STEP_MS as f32;
    SpeechTrack::new(spoken.chunks(STEP_MS as usize).map(share).collect())
}

fn retime(lines: &[Range<u32>], map: impl Fn(u32) -> u32) -> Vec<Range<u32>> {
    let map = |line: &Range<u32>| map(line.start)..map(line.end);
    lines.iter().map(map).collect()
}

/// Lines further than `limit` from where they are spoken.
fn wrong(fit: &SpeechFit, lines: &[Range<u32>], limit: u32) -> usize {
    assert_eq!(fit.times.len(), lines.len());
    let far = |(a, b): &(&Range<u32>, &Range<u32>)| {
        a.start.abs_diff(b.start) > limit || a.end.abs_diff(b.end) > limit
    };
    fit.times.iter().zip(lines).filter(far).count()
}

#[test]
fn finds_a_delay_and_the_common_playback_speeds() -> Result<(), ReviewReason> {
    let lines = dialogue(400);
    let mut spoken = lines.clone();
    // Some lines are never spoken, and some start late.
    spoken.retain(|line| line.start % 9 != 0);
    spoken[27].start += 260;
    let audio = speech(&spoken, 2_000_000);
    for (faster, slower, delay) in [
        (1, 1, 3_300),
        (1, 1, -1_450),
        (25, 24, -920),
        (24, 25, 960),
        (1_001, 1_000, 5_000),
        (25_000, 23_976, 61_000),
    ] {
        let time = |ms: u32| {
            let ms = (u64::from(ms) * faster + slower / 2) / slower;
            (ms as u32).strict_add_signed(delay)
        };
        let fit = audio.assess(&retime(&lines, time))?;
        assert_eq!(wrong(&fit, &lines, 60), 0, "{faster}/{slower} {delay}");
        match fit.alignment {
            Alignment::Offset(ms) => {
                assert_eq!(faster, 1);
                assert!(ms.abs_diff(-i64::from(delay)) <= 32, "{ms}");
            }
            Alignment::Drift { scale_ppm, .. } => {
                let speed = (slower * 1_000_000 / faster) as u32;
                assert!(scale_ppm.abs_diff(speed) <= 1);
            }
            other => panic!("{faster}/{slower} {delay}: {other:?}"),
        }
    }
    Ok(())
}

#[test]
fn a_file_that_fits_keeps_its_exact_times() -> Result<(), ReviewReason> {
    let lines = dialogue(400);
    let audio = speech(&lines, 2_000_000);
    for delay in [0, 300, 600] {
        let shown = retime(&lines, |ms| ms + delay);
        let fit = audio.assess(&shown)?;
        assert_eq!(fit.alignment, Alignment::Unchanged);
        assert_eq!(fit.times, shown);
    }
    let fit = audio.assess(&retime(&lines, |ms| ms + 900))?;
    assert!(matches!(fit.alignment, Alignment::Offset(_)));
    let later = |first: u32, rest: u32| {
        let mut later = retime(&lines, |ms| ms + first);
        later[240..].clone_from_slice(&retime(&lines[240..], |ms| ms + rest));
        audio.assess(&later)
    };
    // Most lines fit, but the rest are too late.
    let fit = later(600, 1_250)?;
    assert_eq!(fit.alignment, Alignment::Parts);
    assert_eq!(wrong(&fit, &lines, 100), 0);
    // Small differences don't need a shift of their own.
    assert!(matches!(
        later(2_000, 2_350)?.alignment,
        Alignment::Offset(_)
    ));
    Ok(())
}

#[test]
fn follows_cuts_to_the_line() -> Result<(), ReviewReason> {
    let lines = dialogue(850);
    let audio = speech(&lines, 3_600_000);
    for cuts in [
        vec![(425, 2_300)],
        vec![(200, -1_600), (500, 0)],
        vec![(60, 45_000), (300, 190_000), (700, 184_000)],
        vec![(20, 3_000), (830, 6_000)],
    ] {
        let mut edited = lines.clone();
        for (first, delay) in cuts.iter().copied() {
            for i in first..lines.len() {
                let time = |ms: u32| ms.strict_add_signed(delay);
                edited[i] = time(lines[i].start)..time(lines[i].end);
            }
        }
        // Lines from a scene that this film lacks have no place of their own.
        edited.sort_by_key(|line| line.start);
        let fit = audio.assess(&edited)?;
        assert_eq!(fit.alignment, Alignment::Parts);
        assert_eq!(fit.alignment.map_ms(100_000), None);
        assert!(wrong(&fit, &lines, 700) <= 1, "{cuts:?}");
    }
    Ok(())
}

#[test]
fn lines_of_a_scene_that_the_film_lacks_give_way() -> Result<(), ReviewReason> {
    let lines = dialogue(600);
    let audio = speech(&lines, 2_600_000);
    for (extra, at) in [(10, 150), (60, 150), (60, 450)] {
        let mut missing = scene(extra, lines[at - 1].end, 3_850, random(17));
        // They stay on screen for a while, so they overlap.
        missing.iter_mut().for_each(|line| line.end += 4_000);
        let longer = missing[missing.len() - 1].end - lines[at - 1].end;
        let mut shown = lines[..at].to_vec();
        shown.extend(missing);
        shown.extend(retime(&lines[at..], |ms| ms + longer));
        let mut fit = audio.assess(&shown)?;
        assert_eq!(fit.alignment, Alignment::Parts);
        assert!(fit.times.is_sorted_by_key(|line| line.start));
        let missing: Vec<_> = fit.times.drain(at..at + extra as usize).collect();
        assert!(wrong(&fit, &lines, 700) <= 1, "{extra} {at}");
        let late = missing.iter().filter(|line| line.end > lines[at].end);
        assert!(late.count() <= 1, "{extra} {at}");
    }
    Ok(())
}

#[test]
fn a_song_that_nobody_speaks_stays_with_the_lines_around_it() -> Result<(), ReviewReason> {
    let lines = dialogue(600);
    for song in [0..30, 300..330, 570..600] {
        let mut spoken = lines.clone();
        spoken.drain(song);
        let audio = speech(&spoken, 2_600_000);
        assert_eq!(audio.assess(&lines)?.alignment, Alignment::Unchanged);
        let fit = audio.assess(&retime(&lines, |ms| ms + 3_000))?;
        assert!(matches!(fit.alignment, Alignment::Offset(_)));
        assert_eq!(wrong(&fit, &lines, 60), 0);
    }
    Ok(())
}

#[test]
fn a_hidden_cut_at_an_end_is_never_accepted() {
    let lines = dialogue(400);
    // The last minutes are too loud to hear anyone.
    for quiet in [350, 340] {
        let audio = speech(&lines[..quiet], 2_000_000);
        assert_eq!(audio.assess(&lines), Err(ReviewReason::SpeechMismatch));
        let audio = speech(&lines[400 - quiet..], 2_000_000);
        assert_eq!(audio.assess(&lines), Err(ReviewReason::SpeechMismatch));
    }
    // In between, the lines on both sides vouch for a short stretch, but not for a long one.
    let without = |range: Range<usize>| {
        let mut spoken = lines.clone();
        spoken.drain(range);
        speech(&spoken, 2_000_000).assess(&lines)
    };
    assert!(without(170..220).is_ok());
    assert_eq!(without(150..250), Err(ReviewReason::SpeechMismatch));
}

#[test]
fn every_part_has_to_show_enough_and_a_cut_has_its_price() {
    let lines = dialogue(400);
    // Of the last tenth, only some lines can be heard.
    let last = |heard: usize, cut: u32| {
        let mut spoken = lines[..360].to_vec();
        spoken.extend((0..heard).map(|i| lines[360 + i * 40 / heard].clone()));
        let mut shown = lines.clone();
        shown[360..].clone_from_slice(&retime(&lines[360..], |ms| ms + cut));
        speech(&spoken, 2_000_000).assess(&shown)
    };
    assert_eq!(last(11, 0), Err(ReviewReason::SpeechMismatch));
    assert!(last(12, 0).is_ok());
    assert_eq!(last(12, 3_000), Err(ReviewReason::SpeechMismatch));
    assert!(last(18, 3_000).is_ok());
}

#[test]
fn uneven_lines_do_not_mean_another_speed() -> Result<(), ReviewReason> {
    for seed in [4, 22, 31] {
        let mut next = random(seed);
        let lines = scene(120, 8_000, 3_850, &mut next);
        let mut uneven = retime(&lines, |ms| ms + 2_000);
        for line in &mut uneven {
            let late = next(500);
            *line = line.start + late..line.end + late;
        }
        uneven.sort_by_key(|line| line.start);
        let fit = speech(&lines, 700_000).assess(&uneven)?;
        assert!(matches!(fit.alignment, Alignment::Offset(_)), "{seed}");
    }
    Ok(())
}

#[test]
fn another_file_is_rejected_even_if_everyone_talks_in_the_same_scenes() {
    let film = |seed: u64| -> Vec<_> {
        let scene = |i: u32| scene(40, 10_000 + i * 300_000, 1_000, random(seed + u64::from(i)));
        (0..12).flat_map(scene).collect()
    };
    let audio = speech(&film(5), 3_700_000);
    assert!(audio.assess(&film(5)).is_ok());
    for seed in 1..10 {
        let other = audio.assess(&film(1_000 * seed));
        assert_eq!(other, Err(ReviewReason::SpeechMismatch), "{seed}");
    }
}

#[test]
fn rejects_other_dialogue_silence_and_files_without_enough_lines() {
    let lines = dialogue(400);
    let audio = speech(&lines, 2_000_000);
    let other: Vec<_> = dialogue(900).split_off(500);
    let first = other[0].start - 5_000;
    for candidate in [
        retime(&other, |ms| ms - first),
        retime(&lines, |ms| ms * 119 / 100),
        (0..400).map(|i| i * 4_200..i * 4_200 + 1_400).collect(),
    ] {
        assert_eq!(audio.assess(&candidate), Err(ReviewReason::SpeechMismatch));
    }
    assert_eq!(audio.assess(&lines[..29]), Err(ReviewReason::WeakSpeech));
    let backwards = [2_000..3_000, 1_000..1_500];
    let backwards = audio.assess(&backwards);
    assert_eq!(backwards, Err(ReviewReason::InvalidTimeline));
    for (voice, reason) in [
        (0., ReviewReason::WeakSpeech),
        (1., ReviewReason::SpeechMismatch),
    ] {
        let constant = SpeechTrack::new(vec![voice; 60_000]);
        assert_eq!(constant.assess(&lines), Err(reason));
    }
    let empty = SpeechTrack::new(vec![]);
    assert_eq!(empty.assess(&lines), Err(ReviewReason::WeakSpeech));
}

#[test]
fn dialogue_that_comes_twice_has_no_right_place() {
    let lines = dialogue(200);
    for delay in [700, 90_000] {
        let mut both = lines.clone();
        // Keep the echo from running into the next line.
        both.iter_mut().for_each(|line| line.end = line.start + 600);
        both.extend(retime(&both, |ms| ms + delay));
        let audio = speech(&both, 1_200_000);
        let shown: Vec<_> = both[..200].to_vec();
        for shift in [2_000, 45_000] {
            let candidate = retime(&shown, |ms| ms + shift);
            let found = audio.assess(&candidate);
            assert_eq!(
                found.err(),
                Some(ReviewReason::AmbiguousSpeech),
                "{delay} {shift}"
            );
        }
    }
}

#[test]
fn stray_lines_outside_the_film_stay_in_order() -> Result<(), ReviewReason> {
    let lines = dialogue(400);
    let audio = speech(&lines, 2_000_000);
    let mut shown = retime(&lines, |ms| ms + 20_000);
    // A credit before the first scene, and one long after the end.
    shown.insert(0, 200..5_000);
    shown.push(4_000_000_000..4_000_004_000);
    let fit = audio.assess(&shown)?;
    assert!(fit.times.is_sorted_by_key(|line| line.start));
    assert!(fit.times.iter().all(|line| !line.is_empty()));
    let inner = SpeechFit {
        alignment: fit.alignment,
        times: fit.times[1..401].to_vec(),
    };
    assert_eq!(wrong(&inner, &lines, 60), 0);
    Ok(())
}

#[test]
fn display_levels_cover_the_film_in_tenths_of_a_second() {
    let mut voice = vec![0.; 1_000];
    voice[500..].fill(0.8);
    let levels = SpeechTrack::new(voice).levels();
    assert_eq!(levels.len(), 320);
    assert_eq!((levels[150], levels[170]), (0, 8));
    assert!(SpeechTrack::new(vec![]).levels().is_empty());
}
