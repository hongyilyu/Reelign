//! Turn stored candidates into one answer per target.

use std::path::Path;

use super::{
    model::{Doubt, Preview, Verdict},
    publication::Proposal,
    targets::{Hint, Target},
};

/// `tags` describes each preview in order. Files with the closest language tag decide alone.
pub(super) fn judge(
    video: &Path,
    target: Target,
    previews: &[Preview],
    tags: &[Hint],
    identified: bool,
) -> (Verdict, Vec<usize>) {
    let rank = |i: &usize| tags.get(*i).and_then(|tag| target.rank(tag));
    let best = (0..previews.len()).filter_map(|i| rank(&i)).min();
    let files: Vec<usize> = (0..previews.len())
        .filter(|i| best.is_some() && rank(i) == best)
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
    match (
        fixes.as_slice(),
        fixes.first().and_then(|&i| previews[i].change()),
    ) {
        (_, None) => {}
        ([_], Some(_)) if !identified => return (Verdict::Review(Doubt::Identity), fixes),
        ([_], Some(change)) => return (Verdict::Fix(change), fixes),
        _ => return (Verdict::Review(Doubt::Choice), fixes),
    }
    let sections = with(Proposal::Sections);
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

/// A file without a clear label stands for one language: the first requested one
/// that no labeled file covers and that its writing allows.
pub(super) fn assign_languages(tags: &mut [Hint], previews: &[Preview], targets: &[Target]) {
    let covered = |target: Target| {
        let labeled = |tag: &Hint| matches!(target.rank(tag), Some(0 | 1));
        tags.iter().any(labeled)
    };
    let open: Vec<Target> = targets.iter().copied().filter(|&t| !covered(t)).collect();
    for (tag, file) in tags.iter_mut().zip(previews) {
        if matches!(tag, Hint::Unknown | Hint::Chinese) {
            let script = asian_script(file);
            *tag = open
                .iter()
                .find(|t| t.rank(tag).is_some() && t.asian_script() == script)
                .map_or(Hint::Other, |t| Hint::Tagged(t.preferred()));
        }
    }
}

/// Chinese, Japanese and Korean text, including lines that repeat it in another language.
fn asian_script(file: &Preview) -> bool {
    let (mut asian, mut letters) = (0, 0);
    for c in file.cues.iter().flat_map(|line| line.text.chars()) {
        let wide = matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}');
        asian += usize::from(wide);
        letters += usize::from(c.is_alphabetic());
    }
    asian * 10 > letters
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
            origin: path.clone().into_os_string().into_encoded_bytes(),
            approval: None,
            cues: vec![line(5_000), line(9_000)],
        };
        (super::super::targets::hint(video, &path), preview)
    }

    fn decide(files: Vec<(Hint, Preview)>, identified: bool) -> (Verdict, Vec<usize>) {
        let (mut tags, previews): (Vec<_>, Vec<_>) = files.into_iter().unzip();
        let video = Path::new("/tv/Harbor.S02E01.mkv");
        assign_languages(&mut tags, &previews, &[Target::English]);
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
            assign_languages(&mut tags, &[preview], targets);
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
    }
}
