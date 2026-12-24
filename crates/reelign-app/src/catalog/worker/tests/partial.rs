//! A file or source that fails can only affect the languages it could have supplied.

use std::{collections::BTreeMap, ops::Range, path::Path};

use super::super::Checked;
use super::*;
use crate::{
    Alignment, Assessment, Candidate, Change, Comparison, Evidence, Gap, Origin, Proposal,
    ReviewReason, Untimed,
    services::{Failure, Lookup, Outcome as Found, Report, Source},
};
use Verdict::{Blocked, InSync, Missing};
use reelign_core::{STEP_MS, SpeechFit, SpeechTrack};

pub(super) const VIDEO: &str = "/films/Film (2025).mkv";
pub(super) const FITS: Alignment = Alignment::Unchanged;
pub(super) const LATE: Alignment = Alignment::Offset(-1000);
pub(super) const FIX: Verdict = Verdict::Fix(Change::Shift(-1000));
const LOOK: Verdict = Verdict::Review(Doubt::ReadOnly);

pub(super) fn file(suffix: &str, result: Result<Assessment, String>) -> Candidate {
    Candidate {
        path: Path::new(VIDEO).with_extension(suffix),
        origin: Origin::File,
        sources: vec![],
        result,
    }
}

pub(super) fn unreadable(suffix: &str) -> Candidate {
    file(suffix, Err("Expected a UTF-8 subtitle".into()))
}

pub(super) fn assessment(alignment: Alignment, text: &str) -> Assessment {
    let time = |ms| alignment.map_ms(ms).unwrap_or(ms + 250);
    Assessment {
        timing: Ok(Evidence::Speech(SpeechFit {
            alignment,
            times: [(2_000, 3_000)]
                .map(|(start, end)| time(start)..time(end))
                .to_vec(),
        })),
        cues: vec![reelign_core::Cue {
            timing: 2_000..3_000,
            text: text.into(),
        }],
        script: None,
        needs_utf8: false,
        review: None,
    }
}

fn timed(suffix: &str, alignment: Alignment) -> Candidate {
    file(
        suffix,
        Ok(assessment(alignment, "把门关上，我们明天再说吧。")),
    )
}

pub(super) fn script(alignment: Alignment) -> Assessment {
    Assessment {
        script: Some("[Events]".into()),
        ..assessment(
            alignment,
            r"{\fad(80,80)\fnNoto Sans}把门关上，我们明天再说吧。\N",
        )
    }
}

fn styled(suffix: &str, alignment: Alignment) -> Candidate {
    file(suffix, Ok(script(alignment)))
}

pub(super) fn check(
    files: Vec<Candidate>,
    targets: &[Target],
    report: Report,
) -> Result<Checked, String> {
    keeping(files, targets, report, &BTreeMap::new())
}

/// `kept` holds what earlier searches left open for languages this check does not search for.
fn keeping(
    files: Vec<Candidate>,
    targets: &[Target],
    report: Report,
    kept: &BTreeMap<Target, Vec<Gap>>,
) -> Result<Checked, String> {
    summary(files, targets, report, kept)?.evidence
}

pub(super) fn summary(
    files: Vec<Candidate>,
    targets: &[Target],
    report: Report,
    kept: &BTreeMap<Target, Vec<Gap>>,
) -> Result<super::super::Report, String> {
    let mut batch = Comparison::empty(VIDEO.into());
    batch.candidates = files;
    batch.report = report;
    let lookup = Lookup::from_title("Film (2025)", None);
    let audio = "audio".into();
    summarize(batch, audio, targets, vec![], lookup.as_ref(), kept)
}

pub(super) fn failed(searches: &[(Source, &str)]) -> Report {
    let mut report = Report::default();
    for &(source, language) in searches {
        report.record(source, language, Err(Failure::Unavailable));
    }
    report
}

fn search_gap(source: &str) -> Vec<Gap> {
    vec![Gap::Search(format!(
        "The online search is incomplete. {source}: Service unavailable."
    ))]
}

pub(super) fn verdicts(checked: &Checked) -> Vec<Verdict> {
    checked.results.iter().map(|r| r.verdict).collect()
}

#[test]
fn an_unreadable_file_only_blocks_languages_it_could_have_supplied() -> Result<(), String> {
    use Target::*;
    let both: &[Target] = &[English, Simplified];
    for (broken, targets, expected) in [
        ("en.srt", both, Blocked),
        ("en.sdh.ass", both, Blocked),
        // Nothing says which language it holds, but Chinese is settled.
        ("srt", both, Blocked),
        ("fr.srt", both, Missing),
        ("en.forced.srt", both, Missing),
        ("zh.srt", both, Missing),
        ("chs.sdh.srt", both, Missing),
        ("zh.srt", &[Traditional, Simplified], Blocked),
        ("zh.en.srt", &[Bilingual, Simplified], Blocked),
    ] {
        let files = vec![unreadable(broken), timed("chs.srt", FITS)];
        let checked = check(files, targets, Report::default())?;
        assert_eq!(verdicts(&checked), [expected, InSync], "{broken}");
        let reason = format!("Cannot check Film (2025).{broken} (Expected a UTF-8 subtitle).");
        let gap = (expected == Blocked).then_some(Gap::File(reason));
        assert!(checked.results[0].gaps.iter().eq(&gap));
        assert!(checked.results[1].gaps.is_empty(), "{broken}");
    }
    let checked = check(vec![unreadable("srt")], both, Report::default())?;
    assert_eq!(verdicts(&checked), [Blocked, Blocked]);
    Ok(())
}

#[test]
fn an_unlabeled_file_is_a_guess_if_it_fits_several_languages() -> Result<(), String> {
    let latin = [Target::English, Target::Spanish];
    let unlabeled = || file("srt", Ok(assessment(LATE, "Cierra la puerta.")));
    // A language with an unreadable file of its own comes last.
    for (files, targets, expected, guess) in [
        (vec![unlabeled()], &latin[..], [FIX, Missing], [true, false]),
        (
            vec![unlabeled(), unreadable("en.srt")],
            &latin[..],
            [Blocked, FIX],
            [false, true],
        ),
        (
            vec![unlabeled(), timed("en.srt", FITS)],
            &latin[..],
            [InSync, FIX],
            [false, true],
        ),
        (
            vec![unlabeled()],
            &[Target::English, Target::Simplified],
            [FIX, Missing],
            [false, false],
        ),
    ] {
        let checked = check(files, targets, Report::default())?;
        assert_eq!(verdicts(&checked), expected);
        let guesses = checked.results.iter().map(|r| r.guess);
        assert!(guesses.eq(guess), "{expected:?}");
    }
    Ok(())
}

#[test]
fn an_unreadable_file_stays_visible_until_its_language_is_settled() -> Result<(), String> {
    let embedded = |alignment| Candidate {
        origin: Origin::Embedded(2),
        ..timed("en.track-2.srt", alignment)
    };
    let mut elsewhere = timed("en.srt", LATE);
    elsewhere.path = Path::new("/films/Subs/Film (2025).en.srt").into();
    for (other, verdict, visible) in [
        (embedded(FITS), InSync, false),
        (embedded(LATE), LOOK, true),
        (elsewhere, FIX, false),
    ] {
        let files = vec![unreadable("en.srt"), other];
        let checked = check(files, &[Target::English], Report::default())?;
        let result = &checked.results[0];
        assert_eq!((result.verdict, &result.files[..]), (verdict, &[1][..]));
        assert_eq!(!result.gaps.is_empty(), visible);
    }
    Ok(())
}

#[test]
fn a_failed_search_leaves_found_languages_alone_and_stays_visible() -> Result<(), String> {
    let targets = [Target::English, Target::Simplified, Target::French];
    let open = search_gap("OpenSubtitles");
    let plex = search_gap("Plex selection");
    for (report, english, gaps) in [
        (failed(&[]), Missing, [vec![], vec![], vec![]]),
        (
            failed(&[(Source::OpenSubtitles, "en")]),
            Blocked,
            [open.clone(), vec![], vec![]],
        ),
        (
            failed(&[
                (Source::OpenSubtitles, "zh-cn"),
                (Source::OpenSubtitles, "fr"),
            ]),
            Missing,
            [vec![], open.clone(), open.clone()],
        ),
        // Plex lists Chinese without a script.
        (
            failed(&[(Source::PlexSearch, "zh")]),
            Missing,
            [vec![], search_gap("Plex on-demand"), vec![]],
        ),
        // The selected track could be in any language.
        (
            failed(&[(Source::PlexSelected, "")]),
            Blocked,
            [plex.clone(), plex.clone(), plex],
        ),
    ] {
        let files = vec![timed("chs.srt", FITS), timed("fr.srt", LATE)];
        let checked = check(files, &targets, report)?;
        assert_eq!(verdicts(&checked), [english, InSync, FIX]);
        let actual = checked.results.into_iter().map(|r| r.gaps);
        assert!(actual.eq(gaps));
    }
    Ok(())
}

#[test]
fn an_unreadable_file_does_not_hide_a_failed_search() -> Result<(), String> {
    let report = failed(&[(Source::SubDl, "en")]);
    let checked = check(vec![unreadable("en.srt")], &[Target::English], report)?;
    assert_eq!(verdicts(&checked), [Blocked]);
    let gaps = &checked.results[0].gaps;
    assert!(matches!(gaps[..], [Gap::File(_), Gap::Search(_)]));
    Ok(())
}

#[test]
fn a_check_says_nothing_about_searches_it_did_not_make() -> Result<(), String> {
    let targets = [Target::English, Target::French, Target::German];
    // This check asked for French, and Plex failed. English failed before, German did not.
    let earlier = search_gap("SubDL");
    let kept = [(Target::English, earlier.clone()), (Target::German, vec![])].into();
    let report = failed(&[(Source::PlexSelected, "")]);
    let checked = keeping(vec![], &targets, report, &kept)?;
    assert_eq!(verdicts(&checked), [Blocked, Blocked, Missing]);
    assert_eq!(checked.results[0].gaps, earlier);
    assert_eq!(checked.results[1].gaps, search_gap("Plex selection"));
    // Only a new search settles it, even if English is fine by now.
    let files = vec![timed("en.srt", FITS)];
    let checked = keeping(files, &targets[..1], Report::default(), &kept)?;
    assert_eq!(verdicts(&checked), [InSync]);
    assert_eq!(checked.results[0].gaps, earlier);
    Ok(())
}

#[test]
fn plex_offers_without_text_only_matter_while_nothing_is_found() -> Result<(), String> {
    let mut listed = Report::default();
    listed.record(Source::PlexSearch, "zh", Ok(Found::Listings(2)));
    let target = [Target::Simplified];
    let open = check(vec![], &target, listed.clone())?.results.remove(0);
    assert_eq!(open.verdict, Blocked);
    assert!(matches!(open.gaps[..], [Gap::Listing(_)]));
    // The same holds when a later check does not ask Plex again.
    let kept = [(Target::Simplified, open.gaps.clone())].into();
    let later = keeping(vec![], &target, Report::default(), &kept)?;
    assert_eq!(later.results, [open]);
    let found = || vec![timed("chs.srt", FITS)];
    for checked in [
        check(found(), &target, listed)?,
        keeping(found(), &target, Report::default(), &kept)?,
    ] {
        assert_eq!(verdicts(&checked), [InSync]);
        assert!(checked.results[0].gaps.is_empty());
    }
    Ok(())
}

#[test]
fn a_styled_script_in_sync_is_settled_and_any_other_stays_read_only() -> Result<(), String> {
    let drift = Alignment::Drift {
        scale_ppm: 1_042_000,
        offset_ms: 0,
    };
    let wrong_episode = Assessment {
        timing: Err(ReviewReason::EpisodeMismatch),
        ..script(FITS)
    };
    let embedded = Candidate {
        origin: Origin::Embedded(2),
        ..styled("chs.track-2.ass", FITS)
    };
    let elsewhere = Candidate {
        path: "/films/Subs/Film (2025).chs.ass".into(),
        ..styled("chs.ass", FITS)
    };
    for (file, verdict) in [
        (styled("chs.ass", FITS), InSync),
        (styled("chs.ssa", FITS), InSync),
        (styled("ass", FITS), InSync),
        (embedded, InSync),
        (elsewhere, LOOK),
        (styled("chs.ass", LATE), LOOK),
        (styled("chs.ass", drift), LOOK),
        (styled("chs.ass", Alignment::Parts), LOOK),
        (
            file("chs.ass", Ok(wrong_episode)),
            Verdict::Review(Doubt::Timing),
        ),
        (styled("chs.forced.ass", FITS), Missing),
    ] {
        let name = format!("{} {:?}", file.path.display(), file.result);
        let checked = check(vec![file], &[Target::Simplified], Report::default())?;
        assert_eq!(verdicts(&checked), [verdict], "{name}");
        let settled = checked.previews[0].proposal == Proposal::InSync;
        assert_eq!(settled, verdict == InSync, "{name}");
        assert!(settled || checked.previews[0].proposal == Proposal::Inspect);
        // Nothing else would explain a file that fits.
        let elsewhere = name.contains("/Subs/");
        assert_eq!(
            checked.previews[0].detail.contains("beside the video"),
            elsewhere
        );
    }
    Ok(())
}

#[test]
fn parts_with_different_shifts_are_one_fix_without_ai() -> Result<(), String> {
    let text = "Close the door.";
    let parts = || assessment(Alignment::Parts, text);
    let checked = check(
        vec![file("en.srt", Ok(parts()))],
        &[Target::English],
        Report::default(),
    )?;
    let result = &checked.results[0];
    assert_eq!(result.verdict, Verdict::Fix(Change::Matched));
    assert!(!result.ai && result.untimed.is_empty());
    let preview = &checked.previews[0];
    assert_eq!(preview.proposal, Proposal::Matched);
    assert_eq!(preview.cues[0].proposed, Some(2_250..3_250));
    // An embedded track has no file to correct.
    let embedded = Candidate {
        origin: Origin::Embedded(2),
        ..file("en.track-2.srt", Ok(parts()))
    };
    let checked = check(vec![embedded], &[Target::English], Report::default())?;
    assert_eq!(verdicts(&checked), [LOOK]);
    Ok(())
}

/// The matcher works in steps, so two delays never lead to exactly the same times.
#[test]
fn copies_of_one_text_need_no_choice_whatever_their_delay() -> Result<(), String> {
    let mut random = 53438128u64;
    let mut end = 8_000;
    let mut line = |_| {
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        let start = end + 200 + (random >> 32) as u32 % 3_850;
        end = start + 720 + (random >> 48) as u32 % 2_070;
        start..end
    };
    let lines: Vec<_> = (0..400).map(&mut line).collect();
    let steps = lines[399].end / STEP_MS + 100;
    // The voice starts a quarter of a second after the line comes up.
    let voice = |step: u32| {
        let ms = step * STEP_MS;
        let next = lines.partition_point(|line| line.end <= ms);
        f32::from(u8::from(
            lines.get(next).is_some_and(|l| l.start + 250 <= ms),
        ))
    };
    let track = SpeechTrack::new((0..steps).map(voice).collect());
    let late = |name: &str, delay: u32, cut: u32, words: &str| {
        let time = |(i, line): (usize, &Range<u32>)| {
            let delay = delay + if i < 200 { 0 } else { cut };
            line.start + delay..line.end + delay
        };
        let times: Vec<_> = lines.iter().enumerate().map(time).collect();
        let timing = track.assess(&times).map(Evidence::Speech);
        let cue = |timing| reelign_core::Cue {
            timing,
            text: words.into(),
        };
        let cues = times.into_iter().map(cue).collect();
        let assessment = Assessment {
            timing,
            cues,
            ..assessment(FITS, words)
        };
        file(name, Ok(assessment))
    };
    let words = "Close the door, please.";
    for cut in [0, 4_000] {
        for (delay, other, choice) in [
            (1_600, words, false),
            (5_010, words, false),
            (5_010, "Please close the door.", true),
        ] {
            let files = vec![
                late("en.srt", 1_500, cut, words),
                late("web.en.srt", delay, cut, other),
            ];
            let checked = check(files, &[Target::English], Report::default())?;
            let verdict = &checked.results[0].verdict;
            assert_eq!(*verdict == Verdict::Review(Doubt::Choice), choice);
            assert_eq!(matches!(verdict, Verdict::Fix(_)), !choice);
        }
    }
    Ok(())
}

#[test]
fn a_styled_script_ranks_like_any_other_file_of_its_language() -> Result<(), String> {
    for (ass, srt, expected, best) in [
        (FITS, LATE, InSync, 0),
        (LATE, FITS, InSync, 1),
        (LATE, LATE, FIX, 1),
    ] {
        let files = vec![styled("chs.ass", ass), timed("chs.srt", srt)];
        let checked = check(files, &[Target::Simplified], Report::default())?;
        assert_eq!(verdicts(&checked), [expected]);
        assert_eq!(checked.results[0].files, [best]);
    }
    // Overrides and comments say nothing about a language, whatever the file is called.
    let targets = [Target::English, Target::Simplified];
    for text in [
        r"{\fad(80,80)\fnNoto Sans}把门关上，我们明天再说吧。\N",
        "{A note for the translator}把门关上，我们明天再说吧。",
    ] {
        let files = vec![file("srt", Ok(assessment(FITS, text)))];
        let checked = check(files, &targets, Report::default())?;
        assert_eq!(verdicts(&checked), [Missing, InSync], "{text}");
    }
    Ok(())
}

#[test]
fn only_files_with_uncertain_timing_are_left_to_ai() -> Result<(), String> {
    let unclear = |reason| Assessment {
        timing: Err(reason),
        ..assessment(FITS, "Close the door.")
    };
    let lost = || unclear(ReviewReason::SpeechMismatch);
    let tries = |files: Vec<Candidate>| -> Result<Vec<Untimed>, String> {
        let checked = check(files, &[Target::English], Report::default())?;
        let result = &checked.results[0];
        assert!(!result.ai);
        Ok(result.untimed.clone())
    };
    let first = |guess| vec![Untimed { file: 0, guess }];
    for (result, expected) in [
        (lost(), first(false)),
        (unclear(ReviewReason::AmbiguousSpeech), first(false)),
        (unclear(ReviewReason::WeakSpeech), first(false)),
        // Another episode, or a styled script that cannot be saved.
        (unclear(ReviewReason::EpisodeMismatch), vec![]),
        (
            Assessment {
                script: Some("[Events]".into()),
                ..lost()
            },
            vec![],
        ),
        (assessment(FITS, "Close the door."), vec![]),
        (assessment(LATE, "Close the door."), vec![]),
        (assessment(Alignment::Parts, "Close the door."), vec![]),
    ] {
        assert_eq!(tries(vec![file("en.srt", Ok(result))])?, expected);
    }
    assert_eq!(tries(vec![file("en.forced.srt", Ok(lost()))])?, []);
    assert_eq!(tries(vec![unreadable("en.srt")])?, []);
    // One of the files settles the language.
    let fits = timed("en.sdh.srt", FITS);
    assert_eq!(tries(vec![file("en.srt", Ok(lost())), fits])?, []);

    // What a file says decides how close it is, not its name. An embedded track can still
    // turn out to be fine.
    let chinese = |text| Assessment {
        timing: Err(ReviewReason::SpeechMismatch),
        ..assessment(FITS, text)
    };
    let one = "把门关上，我们明天再说吧。";
    let two = "把门关上，我们明天再说吧。\nClose the door, we will talk tomorrow.";
    let embedded = Candidate {
        origin: Origin::Embedded(2),
        ..file("en.track-2.srt", Ok(lost()))
    };
    let files = vec![
        file("chs.srt", Ok(chinese(two))),
        embedded,
        file("chs&eng.srt", Ok(chinese(one))),
    ];
    let checked = check(files, &[Target::PreferSimplified], Report::default())?;
    let order: Vec<_> = checked.results[0].untimed.iter().map(|u| u.file).collect();
    assert_eq!(order, [2, 0], "English does not stand in for Chinese");
    let unlabeled = Candidate {
        origin: Origin::Embedded(2),
        ..file("track-2.srt", Ok(lost()))
    };
    assert_eq!(tries(vec![unlabeled])?, first(false));
    let both = [Target::English, Target::Spanish];
    let checked = check(vec![file("srt", Ok(lost()))], &both, Report::default())?;
    assert_eq!(checked.results[0].untimed, first(true));
    Ok(())
}
