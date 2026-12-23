//! Turn stored candidates into one answer per target.

use std::path::Path;

use super::{
    model::{Doubt, Preview, Verdict},
    publication::Proposal,
    targets::{Hint, Target},
};

/// `tags` describes each preview in order. Files with the closest language tag
/// decide alone, so an unlabeled file never competes with a labeled one.
pub(super) fn judge(
    video: &Path,
    target: Target,
    previews: &[Preview],
    tags: &[Hint],
    identified: bool,
) -> Verdict {
    let rank = |i: usize| tags.get(i).and_then(|tag| target.rank(tag));
    let best = (0..previews.len()).filter_map(rank).min();
    let files: Vec<usize> = (0..previews.len())
        .filter(|&i| best.is_some() && rank(i) == best)
        .collect();
    let any = |proposal| files.iter().any(|&i| previews[i].proposal == proposal);
    if any(Proposal::InSync) {
        return Verdict::InSync;
    }
    let mut fixes = files
        .iter()
        .filter(|&&i| previews[i].supports_target(video, target))
        .filter_map(|&i| previews[i].change().map(|change| (i, change)));
    if let Some((candidate, change)) = fixes.next() {
        if fixes.any(|(i, _)| !same_result(&previews[i], &previews[candidate])) {
            return Verdict::Review(Doubt::Choice);
        }
        if !identified {
            return Verdict::Review(Doubt::Identity);
        }
        return Verdict::Fix {
            candidate,
            change,
            name_taken: previews
                .iter()
                .any(|file| file.occupies_destination(video, target)),
        };
    }
    let timed = |file: &Preview| {
        !file.cues.is_empty() && file.cues.iter().all(|line| line.proposed.is_some())
    };
    Verdict::Review(if any(Proposal::Sections) {
        Doubt::Cut
    } else if files.iter().any(|&i| timed(&previews[i])) {
        Doubt::ReadOnly
    } else {
        Doubt::Timing
    })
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

    fn decide(files: Vec<(Hint, Preview)>, identified: bool) -> Verdict {
        let (tags, previews): (Vec<_>, Vec<_>) = files.into_iter().unzip();
        let video = Path::new("/tv/Harbor.S02E01.mkv");
        judge(video, Target::English, &previews, &tags, identified)
    }

    #[test]
    fn one_file_that_fits_after_a_shift_is_a_fix() {
        use Proposal::Offset;
        let late = |name| vec![file(name, Offset, -2_400)];
        let fix = |name_taken| Verdict::Fix {
            candidate: 0,
            change: Change::Shift(-2_400),
            name_taken,
        };
        assert_eq!(decide(late("Harbor.S02E01.srt"), true), fix(false));
        assert_eq!(decide(late("Harbor.S02E01.en.srt"), true), fix(true));
        assert_eq!(
            decide(late("Harbor.S02E01.srt"), false),
            Verdict::Review(Doubt::Identity)
        );
    }

    #[test]
    fn a_labeled_file_decides_without_unlabeled_ones() {
        let labeled = file("Harbor.S02E01.en.srt", Proposal::InSync, 0);
        let other = file("Harbor.S02E01.srt", Proposal::Offset, -2_400);
        assert_eq!(decide(vec![other, labeled], true), Verdict::InSync);
        let labeled = file("Harbor.S02E01.en.srt", Proposal::Inspect, 0);
        let other = file("Harbor.S02E01.srt", Proposal::InSync, 0);
        assert_eq!(
            decide(vec![other, labeled], true),
            Verdict::Review(Doubt::ReadOnly)
        );
    }

    #[test]
    fn only_files_with_different_results_need_a_choice() {
        let first = || file("Harbor.S02E01.en.srt", Proposal::Offset, -2_400);
        let copy = file("Subs/Harbor.S02E01.en.srt", Proposal::Offset, -2_400);
        assert!(matches!(
            decide(vec![first(), copy], true),
            Verdict::Fix { candidate: 0, .. }
        ));
        let other = file("Subs/Harbor.S02E01.en.srt", Proposal::Offset, -900);
        assert_eq!(
            decide(vec![first(), other], true),
            Verdict::Review(Doubt::Choice)
        );
    }
}
