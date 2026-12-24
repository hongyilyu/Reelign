//! Turn stored candidates into one answer per target.

use std::path::Path;

use super::{
    model::{Doubt, Preview, Verdict},
    publication::{Proposal, Provenance},
    targets::{Hint, Target},
};

/// Choose among the closest language matches, falling back to read-only sources.
/// `tags` describes each preview in order.
pub(super) fn judge(
    video: &Path,
    target: Target,
    previews: &[Preview],
    tags: &[Hint],
    identified: bool,
) -> (Verdict, Vec<usize>) {
    let rank = |i: usize| {
        Some((
            inspection_fallback(&previews[i]),
            target.rank(tags.get(i)?)?,
        ))
    };
    let Some(best) = (0..previews.len()).filter_map(rank).min() else {
        return (Verdict::Missing, vec![]);
    };
    let files: Vec<usize> = (0..previews.len())
        .filter(|&i| rank(i) == Some(best))
        .collect();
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
    let mut fixes: Vec<usize> = vec![];
    for &i in &files {
        if previews[i].change().is_some()
            && previews[i].supports_target(video, target)
            && !fixes
                .iter()
                .any(|&f| same_result(&previews[f], &previews[i]))
        {
            fixes.push(i);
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
    let mut conflicts: Vec<_> = files
        .iter()
        .copied()
        .filter(|&i| matches!(previews[i].proposal, Proposal::Conflict(_)))
        .collect();
    if !conflicts.is_empty() {
        conflicts.sort_by_key(|&i| !previews[i].supports_target(video, target));
        return (Verdict::Review(Doubt::Timing), conflicts);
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
pub(super) fn merge_local_copies(video: &Path, previews: &mut Vec<Preview>, tags: &mut Vec<Hint>) {
    for i in (0..previews.len()).rev() {
        let Hint::Tagged(language) = tags[i] else {
            continue;
        };
        let download = &previews[i];
        if !download.downloaded() || download.proposal == Proposal::Inspect {
            continue;
        }
        // The stable comparison sort keeps local files ahead of equally timed downloads.
        let Some(j) = (0..i).find(|&j| {
            let local = &previews[j];
            matches!(tags[j], Hint::Unknown | Hint::Chinese)
                && local.proposal != Proposal::Inspect
                && local.cues == download.cues
                && (local.supports_target(video, language) || embedded_playback(local))
                && Script::of(local) == Script::expected(language)
        }) else {
            continue;
        };
        let source = previews.remove(i).source;
        previews[j].source.push_str(" · ");
        previews[j].source.push_str(&source);
        tags[j] = tags.remove(i);
    }
}

/// A file without a clear label stands for one language: the first requested one
/// that no labeled file covers and that its writing allows. A language with an
/// unreadable file of its own comes last. Returns the files that could be in it too.
pub(super) fn assign_languages(
    tags: &mut [Hint],
    previews: &[Preview],
    targets: &[Target],
    unreadable: &[Hint],
) -> Vec<usize> {
    let labeled = |target: Target, tag: &Hint| matches!(target.rank(tag), Some(0 | 1));
    let covered = |target: Target| {
        tags.iter()
            .zip(previews)
            .any(|(tag, file)| labeled(target, tag) && !inspection_fallback(file))
    };
    let mut open: Vec<Target> = targets.iter().copied().filter(|&t| !covered(t)).collect();
    let unread = |target: Target| unreadable.iter().any(|tag| labeled(target, tag));
    open.sort_by_key(|&target| unread(target));
    let mut guesses = vec![];
    for (i, (tag, file)) in tags.iter_mut().zip(previews).enumerate() {
        if matches!(tag, Hint::Unknown | Hint::Chinese) {
            let written = Script::of(file);
            let fits = |t: &&Target| t.rank(tag).is_some() && Script::expected(**t) == written;
            let both = Hint::Tagged(Target::Bilingual);
            let fitting: Vec<_> = open.iter().filter(fits).collect();
            if fitting.len() > 1 && fitting.last().is_some_and(|&&target| unread(target)) {
                guesses.push(i);
            }
            *tag = match fitting.first() {
                Some(target) => Hint::Tagged(target.preferred()),
                None if written == Script::HanAndLatin
                    && open.iter().any(|t| t.rank(&both).is_some()) =>
                {
                    both
                }
                None => Hint::Other,
            };
        }
    }
    guesses
}

/// What the characters alone say about a language.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
    Han,
    /// Chinese with a translation on the same or the next line.
    HanAndLatin,
    Kana,
    Hangul,
    Other,
}

impl Script {
    fn expected(target: Target) -> Self {
        match target {
            Target::Simplified | Target::Traditional | Target::PreferSimplified => Self::Han,
            Target::Bilingual => Self::HanAndLatin,
            Target::Japanese => Self::Kana,
            Target::Korean => Self::Hangul,
            _ => Self::Other,
        }
    }

    fn of(file: &Preview) -> Self {
        // Braces hold overrides and comments in a script, but text in an SRT. The name
        // of an embedded script has the extension too.
        let mut names = file.source.split(" · ");
        let script = names.any(|name| crate::discovery::styled(name.as_ref()));
        let dialogue = file.cues.iter().flat_map(|line| {
            let mut hidden = false;
            line.text.chars().filter(move |&c| {
                hidden = script && (c == '{' || hidden && c != '}');
                !hidden
            })
        });
        let (mut han, mut kana, mut hangul, mut other) = (0, 0, 0, 0);
        for c in dialogue {
            match c {
                '\u{3040}'..='\u{30ff}' => kana += 1,
                '\u{3400}'..='\u{9fff}' => han += 1,
                '\u{ac00}'..='\u{d7af}' => hangul += 1,
                c if c.is_alphabetic() => other += 1,
                _ => {}
            }
        }
        // Names and signs in a second script are common. A tenth of the text is not.
        let total = han + kana + hangul + other;
        let much = |n: i32| n * 10 > total;
        match () {
            () if much(hangul) => Self::Hangul,
            () if much(kana) => Self::Kana,
            () if much(han) && other > han => Self::HanAndLatin,
            () if much(han) => Self::Han,
            () => Self::Other,
        }
    }
}

fn same_result(a: &Preview, b: &Preview) -> bool {
    a.cues.len() == b.cues.len()
        && a.cues
            .iter()
            .zip(&b.cues)
            .all(|(a, b)| a.proposed == b.proposed && a.text == b.text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, Line};

    fn file(name: &str, proposal: Proposal, shift: i64) -> (Hint, Preview) {
        let video = Path::new("/tv/Harbor.S02E01.mkv");
        let path = Path::new("/tv").join(name);
        let line = |start: u32| Line {
            original: start..start + 900,
            proposed: Some(
                (i64::from(start) + shift) as u32..(i64::from(start) + shift) as u32 + 900,
            ),
            text: "Line".into(),
        };
        let preview = Preview {
            source: name.into(),
            detail: String::new(),
            proposal,
            origin: path.clone().into(),
            approval: None,
            cues: vec![line(5_000), line(9_000)],
        };
        (super::super::targets::hint(video, &path), preview)
    }

    fn decide(files: Vec<(Hint, Preview)>, identified: bool) -> (Verdict, Vec<usize>) {
        let (mut tags, previews): (Vec<_>, Vec<_>) = files.into_iter().unzip();
        let video = Path::new("/tv/Harbor.S02E01.mkv");
        assign_languages(&mut tags, &previews, &[Target::English], &[]);
        judge(video, Target::English, &previews, &tags, identified)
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
        english.1.cues[0].proposed = None;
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
    }

    #[test]
    fn an_unlabeled_file_stands_for_one_language() {
        let assigned = |text: &str, targets: &[Target]| {
            let (tag, mut preview) = file("Harbor.S02E01.srt", Proposal::InSync, 0);
            preview.cues[0].text = text.into();
            preview.cues[1].text = text.into();
            let mut tags = [tag];
            assign_languages(&mut tags, &[preview], targets, &[]);
            tags[0]
        };
        let both = [Target::Simplified, Target::English, Target::French];
        assert_eq!(
            assigned("Close the door.", &both),
            Hint::Tagged(Target::English)
        );
        assert_eq!(
            assigned("把门关上。", &both),
            Hint::Tagged(Target::Simplified)
        );
        assert_eq!(assigned("把门关上。", &[Target::English]), Hint::Other);
        assert_eq!(assigned("문을 닫아.", &both), Hint::Other);
        let bilingual = [Target::Bilingual];
        assert_eq!(assigned("把门关上。", &bilingual), Hint::Other);
        assert_eq!(
            assigned("把门关上。\nClose the door.", &bilingual),
            Hint::Tagged(Target::Bilingual)
        );
        // "Simplified or bilingual" takes it as second best.
        assert_eq!(
            assigned("把门关上。\nClose the door.", &[Target::PreferSimplified]),
            Hint::Tagged(Target::Bilingual)
        );
    }
}
