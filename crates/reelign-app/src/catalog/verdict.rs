//! Turn stored candidates into one answer per target.

use std::path::Path;

use super::{
    model::{Doubt, Line, Preview, Verdict},
    publication::{Proposal, Provenance},
    targets::{Hint, Reading, Target},
};
use crate::text::Script;

/// Choose among the closest language matches, falling back to read-only sources. A second
/// choice counts if it already plays, or if the first is not usable. `readings` describes
/// each preview in order.
pub(super) fn judge(
    video: &Path,
    target: Target,
    targets: &[Target],
    previews: &[Preview],
    readings: &[Reading],
    identified: bool,
) -> (Verdict, Vec<usize>) {
    let rank = |i: usize| {
        let closeness = readings[i].rank(target)?;
        Some(((inspection_fallback(&previews[i]), closeness), i))
    };
    let mut ranked: Vec<_> = (0..previews.len()).filter_map(rank).collect();
    ranked.sort_unstable();
    let answers = ranked.chunk_by(|a, b| a.0 == b.0).map(|equal| {
        let files = equal.iter().map(|&(_, i)| i).collect();
        let (verdict, files) = weigh(video, target, previews, readings, files, identified);
        let unclear = |&i: &usize| readings[i].hint(target) == Hint::Chinese;
        if verdict == Verdict::InSync && files.iter().any(unclear) {
            return (Verdict::Review(Doubt::Script), files);
        }
        (verdict, files)
    });
    // Of equal answers, the first choice wins.
    let effort = |(verdict, _): &(Verdict, _)| match verdict {
        Verdict::InSync => 0,
        Verdict::Fix(_) | Verdict::Review(Doubt::Choice) => 1,
        _ => 2,
    };
    answers
        .min_by_key(effort)
        .unwrap_or_else(|| other_form(target, targets, previews, readings))
}

/// Nothing fits, but the title may have Chinese subtitles that no request covers.
pub(super) fn other_form(
    target: Target,
    targets: &[Target],
    previews: &[Preview],
    readings: &[Reading],
) -> (Verdict, Vec<usize>) {
    let asked = |i: usize| targets.iter().any(|&t| readings[i].rank(t).is_some());
    let unasked = |i: usize| match readings[i].text {
        Hint::Tagged(form) if target.chinese() && form.chinese() && !asked(i) => {
            Some((previews[i].proposal != Proposal::InSync, form, i))
        }
        _ => None,
    };
    let mut files: Vec<_> = (0..previews.len()).filter_map(unasked).collect();
    files.sort_unstable();
    let Some(&(unready, found, _)) = files.first() else {
        return (Verdict::Missing, vec![]);
    };
    let ready = !unready;
    let files = files.iter().filter(|f| f.1 == found).map(|f| f.2);
    (
        Verdict::Review(Doubt::Only { found, ready }),
        files.collect(),
    )
}

fn weigh(
    video: &Path,
    target: Target,
    previews: &[Preview],
    readings: &[Reading],
    files: Vec<usize>,
    identified: bool,
) -> (Verdict, Vec<usize>) {
    let with = |proposal| {
        let found = files.iter().copied();
        found
            .filter(|&i| previews[i].proposal == proposal)
            .collect::<Vec<_>>()
    };
    let playable = with(Proposal::InSync);
    if !playable.is_empty() {
        return (Verdict::InSync, playable);
    }
    let mut fixable = files.clone();
    fixable
        .retain(|&i| previews[i].change().is_some() && previews[i].supports_target(video, target));
    // Among files with the right text, a name that says the same settles which one is meant.
    let named = |i: &usize| {
        matches!(readings[*i].name, Hint::Tagged(_))
            && readings[*i].name == readings[*i].hint(target)
    };
    if fixable.iter().any(named) {
        fixable.retain(named);
    }
    let mut fixes: Vec<usize> = vec![];
    for i in fixable {
        let parts = |file: usize| previews[file].proposal == Proposal::Matched;
        let same = |file: &&mut usize| same_result(&previews[**file], &previews[i]);
        match fixes.iter_mut().find(same) {
            // The simpler change is the safer one.
            Some(file) if parts(*file) && !parts(i) => *file = i,
            Some(_) => {}
            None => fixes.push(i),
        }
    }
    let sections = with(Proposal::Sections);
    if !identified && !(fixes.is_empty() && sections.is_empty()) {
        return (Verdict::Review(Doubt::Identity), files);
    }
    if fixes.len() > 1 {
        return (Verdict::Review(Doubt::Choice), fixes);
    }
    if let Some(change) = fixes.first().and_then(|&i| previews[i].change()) {
        return (Verdict::Fix(change), fixes);
    }
    if !sections.is_empty() {
        return (Verdict::Review(Doubt::Cut), sections);
    }
    let timed = |i: &&usize| {
        let cues = &previews[**i].cues;
        !cues.is_empty() && cues.iter().all(|line| line.proposed.is_some())
    };
    let readable: Vec<usize> = files.iter().filter(timed).copied().collect();
    if !readable.is_empty() {
        return (Verdict::Review(Doubt::ReadOnly), readable);
    }
    (Verdict::Review(Doubt::Timing), files)
}

fn inspection_fallback(file: &Preview) -> bool {
    file.proposal == Proposal::Inspect && matches!(file.origin, Provenance::Unknown)
}

fn embedded_playback(file: &Preview) -> bool {
    file.proposal == Proposal::InSync && matches!(file.origin, Provenance::Unknown)
}

/// An exact download can identify a playable or writable local track whose
/// name alone leaves the language or script uncertain. Keep the local path.
pub(super) fn merge_local_copies(
    video: &Path,
    previews: &mut Vec<Preview>,
    readings: &mut Vec<Reading>,
) {
    for i in (0..previews.len()).rev() {
        let download = &previews[i];
        if !download.downloaded() || download.proposal == Proposal::Inspect {
            continue;
        }
        let language = match (readings[i].text, readings[i].name) {
            (Hint::Tagged(form), name) if name.chinese() => form,
            (Hint::Other, Hint::Tagged(language)) if !language.chinese() => language,
            _ => continue,
        };
        // The stable comparison sort keeps local files ahead of equally timed downloads.
        let Some(j) = (0..i).find(|&j| {
            let local = &previews[j];
            matches!(readings[j].name, Hint::Unknown | Hint::Chinese)
                && local.proposal != Proposal::Inspect
                && local.cues == download.cues
                && (local.supports_target(video, language) || embedded_playback(local))
                && (language.chinese() || local.script() == expected(language))
        }) else {
            continue;
        };
        let source = previews.remove(i).source;
        previews[j].source.push_str(" · ");
        previews[j].source.push_str(&source);
        readings[j] = readings.remove(i);
    }
}

/// If neither its name nor its text shows the language, a file stands for one language: the
/// first requested one that no other file shows and that its writing allows. A language with an
/// unreadable file of its own comes last. One that already plays needs nothing, so it only makes
/// way for a name, or for a clear text if its own is clearly in another language. Returns the
/// files that fit several languages.
pub(super) fn assign_languages(
    readings: &mut [Reading],
    previews: &[Preview],
    targets: &[Target],
    unreadable: &[Hint],
) -> Vec<usize> {
    let labeled = |target: Target, tag: &Hint| *tag == Hint::Tagged(target);
    let useful = readings.iter().zip(previews);
    let useful = useful.filter(|(_, file)| !inspection_fallback(file));
    let useful = useful.map(|(reading, _)| *reading).collect::<Vec<_>>();
    let named = |target| useful.iter().any(|r| labeled(target, &r.name));
    let written = |target| (useful.iter()).any(|r| labeled(target, &r.hint(target)));
    let mut open: Vec<Target> = targets.iter().copied().filter(|&t| !named(t)).collect();
    open.sort_by_key(|&target| unreadable.iter().any(|tag| labeled(target, tag)));
    let mut guesses = vec![];
    for (i, (reading, file)) in readings.iter_mut().zip(previews).enumerate() {
        if reading.name != Hint::Unknown {
            continue;
        }
        let plays = file.proposal == Proposal::InSync;
        let clear = !reading.text.chinese() && reading.text != Hint::Unknown;
        if clear && !plays {
            continue;
        }
        let script = file.script();
        let asked = clear && targets.iter().any(|&t| labeled(t, &reading.text));
        let fits = |&&target: &&Target| {
            !target.chinese()
                && match asked {
                    true => labeled(target, &reading.text),
                    false => expected(target) == script,
                }
        };
        if targets.iter().filter(fits).count() > 1 {
            guesses.push(i);
        }
        let stays = plays && (asked || !clear);
        reading.name = (open.iter())
            .filter(|&&target| stays || !written(target))
            .find(fits)
            .map_or(Hint::Other, |&t| Hint::Tagged(t));
    }
    guesses
}

/// The writing to expect from a language other than Chinese. `Other` covers the Latin alphabet.
fn expected(target: Target) -> Script {
    match target {
        Target::Japanese => Script::Kana,
        Target::Korean => Script::Hangul,
        _ => Script::Other,
    }
}

/// Copies of one text with different delays end up a few milliseconds apart, and further next to
/// a cut. Then either one will do.
fn same_result(a: &Preview, b: &Preview) -> bool {
    let near = |(a, b): &(&Line, &Line)| match (&a.proposed, &b.proposed) {
        (Some(a), Some(b)) => a.start.abs_diff(b.start).max(a.end.abs_diff(b.end)) <= 700,
        _ => false,
    };
    let lines = || a.cues.iter().zip(&b.cues);
    a.cues.len() == b.cues.len()
        && lines().all(|(a, b)| a.text == b.text)
        && lines().filter(near).count() * 10 >= a.cues.len() * 9
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Change;

    const VIDEO: &str = "/tv/Harbor.S02E01.mkv";

    fn file(name: &str, proposal: Proposal, shift: i64) -> Preview {
        let path = Path::new("/tv").join(name);
        let line = |start: u32| Line {
            original: start..start + 900,
            proposed: Some(
                (i64::from(start) + shift) as u32..(i64::from(start) + shift) as u32 + 900,
            ),
            text: "Line".into(),
        };
        Preview {
            online: false,
            source: name.into(),
            detail: String::new(),
            proposal,
            origin: path.clone().into(),
            approval: None,
            cues: vec![line(5_000), line(9_000)],
        }
    }

    fn decide(previews: Vec<Preview>, identified: bool) -> (Verdict, Vec<usize>) {
        let video = Path::new(VIDEO);
        let mut readings: Vec<_> = previews.iter().map(|file| file.reading(video)).collect();
        let targets = [Target::English];
        assign_languages(&mut readings, &previews, &targets, &[]);
        judge(
            video, targets[0], &targets, &previews, &readings, identified,
        )
    }

    #[test]
    fn one_file_that_fits_after_a_shift_is_a_fix() {
        let late = || vec![file("Harbor.S02E01.srt", Proposal::Offset, -2_400)];
        let fix = Verdict::Fix(Change::Shift(-2_400));
        assert_eq!(decide(late(), true), (fix, vec![0]));
        assert_eq!(
            decide(late(), false),
            (Verdict::Review(Doubt::Identity), vec![0])
        );
    }

    #[test]
    fn a_labeled_file_decides_without_unlabeled_ones() {
        let labeled = file("Harbor.S02E01.en.srt", Proposal::InSync, 0);
        let other = file("Harbor.S02E01.srt", Proposal::Offset, -2_400);
        assert_eq!(
            decide(vec![other, labeled], true),
            (Verdict::InSync, vec![1])
        );
        let labeled = file("Harbor.S02E01.en.srt", Proposal::Inspect, 0);
        let other = file("Harbor.S02E01.srt", Proposal::InSync, 0);
        assert_eq!(
            decide(vec![other, labeled], true),
            (Verdict::Review(Doubt::ReadOnly), vec![1])
        );
    }

    #[test]
    fn a_file_in_another_language_never_stands_in() {
        let french = file("Harbor.S02E01.fr.srt", Proposal::InSync, 0);
        let mut english = file("Harbor.S02E01.en.srt", Proposal::Inspect, 0);
        english.cues[0].proposed = None;
        assert_eq!(
            decide(vec![french, english], true),
            (Verdict::Review(Doubt::Timing), vec![1])
        );
    }

    #[test]
    fn only_files_with_different_results_need_a_choice() {
        let first = || file("Harbor.S02E01.en.srt", Proposal::Offset, -2_400);
        let copy = file("Subs/Harbor.S02E01.en.srt", Proposal::Offset, -2_400);
        assert_eq!(
            decide(vec![first(), copy], true),
            (Verdict::Fix(Change::Shift(-2_400)), vec![0])
        );
        let other = file("Subs/Harbor.S02E01.en.srt", Proposal::Offset, -900);
        assert_eq!(
            decide(vec![first(), other], true),
            (Verdict::Review(Doubt::Choice), vec![0, 1])
        );
        // One shift for the whole file is safer than many.
        let parts = file("Subs/Harbor.S02E01.en.srt", Proposal::Matched, -2_400);
        assert_eq!(
            decide(vec![parts, first()], true),
            (Verdict::Fix(Change::Shift(-2_400)), vec![1])
        );
        // Or they come up together, but stay on screen for longer.
        let mut longer = first();
        for line in &mut longer.cues {
            line.proposed = line.proposed.clone().map(|t| t.start..t.end + 5_000);
        }
        assert_eq!(
            decide(vec![longer, first()], true),
            (Verdict::Review(Doubt::Choice), vec![0, 1])
        );
    }

    #[test]
    fn one_result_may_differ_in_a_tenth_of_the_lines() {
        let mut file = file("Harbor.S02E01.en.srt", Proposal::Matched, 0);
        file.cues = vec![file.cues[0].clone(); 10];
        let moved = |count: usize, ms: u32| {
            let mut other = file.clone();
            for line in &mut other.cues[..count] {
                line.proposed = line.proposed.clone().map(|t| t.start + ms..t.end + ms);
            }
            same_result(&file, &other)
        };
        assert!(moved(10, 700) && !moved(10, 701));
        assert!(moved(1, 5_000) && !moved(2, 5_000));
    }

    #[test]
    fn an_unlabeled_file_stands_for_one_language() {
        let assigned = |text: &str, targets: &[Target]| {
            let mut preview = file("Harbor.S02E01.srt", Proposal::InSync, 0);
            preview.cues[0].text = text.into();
            preview.cues[1].text = text.into();
            let mut readings = [preview.reading(Path::new(VIDEO))];
            assign_languages(&mut readings, &[preview], targets, &[]);
            readings[0].name
        };
        let several = [Target::Simplified, Target::Japanese, Target::French];
        assert_eq!(
            assigned("Ferme la porte.", &several),
            Hint::Tagged(Target::French)
        );
        assert_eq!(
            assigned("東京都知事選挙に立候補する。", &several),
            Hint::Tagged(Target::Japanese)
        );
        for text in ["把门关上，我们明天再说吧。", "문을 닫아."] {
            assert_eq!(assigned(text, &several), Hint::Other);
        }
    }
}
