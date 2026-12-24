//! A file or source that fails can only affect the languages it could have supplied.

use std::path::Path;

use super::super::Checked;
use super::*;
use crate::{
    Alignment, Assessment, Candidate, Change, Comparison, Evidence, Gap, Origin, Proposal,
    ReviewReason,
    comparison::OneTime,
    services::{Failure, Lookup, Outcome as Found, Report, Source},
};
use Verdict::{Blocked, InSync, Missing};
use reelign_core::SpeechFit;

const VIDEO: &str = "/films/Film (2025).mkv";
const FITS: Alignment = Alignment::Unchanged;
const LATE: Alignment = Alignment::Offset(-1000);
const FIX: Verdict = Verdict::Fix(Change::Shift(-1000));
const LOOK: Verdict = Verdict::Review(Doubt::ReadOnly);

fn file(suffix: &str, result: Result<Assessment, String>) -> Candidate {
    Candidate {
        path: Path::new(VIDEO).with_extension(suffix),
        origin: Origin::File,
        sources: vec![],
        result,
    }
}

fn unreadable(suffix: &str) -> Candidate {
    file(suffix, Err("Expected a UTF-8 subtitle".into()))
}

fn assessment(alignment: Alignment, text: &str) -> Assessment {
    Assessment {
        timing: Ok(Evidence::Speech(SpeechFit {
            alignment,
            sections: 5,
            max_lag_ms: 0,
            worst_boundary: None,
            unmatched: None,
        })),
        cues: vec![reelign_core::Cue {
            timing: 2_000..3_000,
            text: text.into(),
        }],
        script: None,
        review: None,
    }
}

fn timed(suffix: &str, alignment: Alignment) -> Candidate {
    file(suffix, Ok(assessment(alignment, "把门关上。")))
}

fn script(alignment: Alignment) -> Assessment {
    Assessment {
        script: Some("[Events]".into()),
        ..assessment(alignment, r"{\fad(80,80)\fnNoto Sans}把门关上。\N")
    }
}

fn styled(suffix: &str, alignment: Alignment) -> Candidate {
    file(suffix, Ok(script(alignment)))
}

fn check(files: Vec<Candidate>, targets: &[Target], report: Report) -> Result<Checked, String> {
    let mut batch = Comparison::empty(VIDEO.into());
    batch.candidates = files;
    batch.report = report;
    results(batch, targets)
}

fn results(batch: Comparison, targets: &[Target]) -> Result<Checked, String> {
    let lookup = Lookup::from_title("Film (2025)", None);
    summarize(batch, "audio".into(), targets, vec![], lookup.as_ref())?.evidence
}

fn failed(searches: &[(Source, &str)]) -> Report {
    let mut report = Report::default();
    for &(source, language) in searches {
        report.record(source, language, Err(Failure::Unavailable));
    }
    report
}

fn search_gap(source: &str) -> Option<Gap> {
    Some(Gap::Search(format!(
        "The online search is incomplete. {source}: Service unavailable."
    )))
}

fn verdicts(checked: &Checked) -> Vec<Verdict> {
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
        assert_eq!(checked.results[0].gap, gap);
        assert_eq!(checked.results[1].gap, None, "{broken}");
    }
    let checked = check(vec![unreadable("srt")], both, Report::default())?;
    assert_eq!(verdicts(&checked), [Blocked, Blocked]);
    Ok(())
}

#[test]
fn an_unlabeled_file_prefers_a_language_without_an_unreadable_file() -> Result<(), String> {
    let good = || file("srt", Ok(assessment(FITS, "Cierra la puerta.")));
    for (targets, expected) in [
        (
            &[Target::English, Target::Spanish][..],
            &[Blocked, InSync][..],
        ),
        (&[Target::English], &[InSync]),
    ] {
        let files = vec![unreadable("en.srt"), good()];
        assert_eq!(
            verdicts(&check(files, targets, Report::default())?),
            expected
        );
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
        assert_eq!(matches!(result.gap, Some(Gap::File(_))), visible);
        // A fixed copy cannot take the name of the unreadable file.
        assert!(result.name_taken);
    }
    Ok(())
}

#[test]
fn a_failed_search_leaves_found_languages_alone_and_stays_visible() -> Result<(), String> {
    let targets = [Target::English, Target::Simplified, Target::French];
    let open = search_gap("OpenSubtitles");
    let plex = search_gap("Plex selection");
    for (report, english, gaps) in [
        (failed(&[]), Missing, [None, None, None]),
        (
            failed(&[(Source::OpenSubtitles, "en")]),
            Blocked,
            [open.clone(), None, None],
        ),
        (
            failed(&[
                (Source::OpenSubtitles, "zh-cn"),
                (Source::OpenSubtitles, "fr"),
            ]),
            Missing,
            [None, open.clone(), open.clone()],
        ),
        // Plex lists Chinese without a script.
        (
            failed(&[(Source::PlexSearch, "zh")]),
            Missing,
            [None, search_gap("Plex on-demand"), None],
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
        let actual = checked.results.into_iter().map(|r| r.gap);
        assert!(actual.eq(gaps));
    }
    Ok(())
}

#[test]
fn a_one_time_search_says_nothing_about_other_languages() -> Result<(), String> {
    let targets = [Target::English, Target::French, Target::German];
    // Plex failed now. English failed before, German did not.
    let earlier = Gap::Search("An earlier search failed.".into());
    let mut batch = Comparison::empty(VIDEO.into());
    batch.report = failed(&[(Source::PlexSelected, "")]);
    batch.one_time = Some(OneTime {
        target: Target::French,
        others: vec![(Target::English, earlier.clone())],
    });
    let checked = results(batch, &targets)?;
    assert_eq!(verdicts(&checked), [Blocked, Blocked, Missing]);
    assert_eq!(checked.results[0].gap, Some(earlier));
    assert_eq!(checked.results[1].gap, search_gap("Plex selection"));
    Ok(())
}

#[test]
fn plex_offers_without_text_only_matter_while_nothing_is_found() -> Result<(), String> {
    let gap = |checked: Checked| checked.results.into_iter().next().and_then(|r| r.gap);
    let found = || vec![timed("chs.srt", FITS)];
    let listed = || {
        let mut report = Report::default();
        report.record(Source::PlexSearch, "zh", Ok(Found::Listings(2)));
        report
    };
    let target = [Target::Simplified];
    let open = gap(check(vec![], &target, listed())?);
    assert!(matches!(open, Some(Gap::Listing(_))));
    assert_eq!(gap(check(found(), &target, listed())?), None);
    // The same holds once a search for another language keeps the old answer.
    for (files, expected) in [(vec![], open.clone()), (found(), None)] {
        let mut batch = Comparison::empty(VIDEO.into());
        batch.candidates = files;
        batch.one_time = Some(OneTime {
            target: Target::French,
            others: open
                .iter()
                .map(|g| (Target::Simplified, g.clone()))
                .collect(),
        });
        assert_eq!(gap(results(batch, &target)?), expected);
    }
    Ok(())
}

#[test]
fn a_styled_script_in_sync_is_settled_and_any_other_stays_read_only() -> Result<(), String> {
    let line = |worst_boundary, unmatched| Assessment {
        timing: Ok(Evidence::Speech(SpeechFit {
            alignment: FITS,
            sections: 5,
            max_lag_ms: 0,
            worst_boundary,
            unmatched,
        })),
        ..script(FITS)
    };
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
        (file("chs.ass", Ok(line(Some((1, 101)), None))), LOOK),
        (file("chs.ass", Ok(line(None, Some(1)))), LOOK),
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
    // Letters in its style overrides say nothing about its language.
    let targets = [Target::English, Target::Simplified];
    let checked = check(vec![styled("ass", FITS)], &targets, Report::default())?;
    assert_eq!(verdicts(&checked), [Missing, InSync]);
    Ok(())
}
