use reelign_core::{Alignment, Cue, Section, review_sections};
use std::ops::Range;

const GUIDE_TOLERANCE_MS: u32 = 300;

pub(super) struct Guide {
    pub label: String,
    pub starts: Vec<u32>,
    pub ends: Option<Vec<u32>>,
}

struct Estimate {
    sections: Vec<Section>,
    scale_ppm: Option<u32>,
}

impl Guide {
    fn estimate(&self, lines: &[Range<u32>]) -> Option<Estimate> {
        // A rate estimate needs every start and end, including the clear
        // packets of an image track. Incomplete guides can only suggest shifts.
        if let Some(ends) = &self.ends
            && lines.len() == self.starts.len()
        {
            let reference: Vec<_> = self.starts.iter().zip(ends).map(|(&a, &b)| a..b).collect();
            if let Ok(fit) = reelign_core::assess(&reference, lines)
                && fit.intervals == lines.len()
                && let Alignment::Drift {
                    scale_ppm,
                    offset_ms,
                } = fit.alignment
                && offset_ms.abs() <= 120_000
            {
                return Some(Estimate {
                    sections: vec![Section {
                        first: 0,
                        shift_ms: offset_ms as i32,
                    }],
                    scale_ppm: Some(scale_ppm),
                });
            }
        }
        let sections = review_sections(lines, &self.starts);
        (!sections.is_empty()).then_some(Estimate {
            sections,
            scale_ppm: None,
        })
    }
}

fn agreed_estimate(lines: &[Range<u32>], guides: &[Guide]) -> Option<(String, Estimate)> {
    let mut estimates = guides.iter().filter_map(|guide| {
        guide
            .estimate(lines)
            .map(|estimate| (&guide.label, estimate))
    });
    let (label, best) = estimates.next()?;
    let mut low = best.sections.clone();
    let mut high = best.sections.clone();
    for (_, other) in estimates {
        if best.scale_ppm != other.scale_ppm || best.sections.len() != other.sections.len() {
            return None;
        }
        for ((min, max), s) in low.iter_mut().zip(&mut high).zip(other.sections) {
            // Translations can merge a line at the edit. Compare the full
            // spread so that a middle estimate cannot mask conflicting guides.
            min.first = min.first.min(s.first);
            max.first = max.first.max(s.first);
            min.shift_ms = min.shift_ms.min(s.shift_ms);
            max.shift_ms = max.shift_ms.max(s.shift_ms);
            if max.first - min.first > 1 || min.shift_ms.abs_diff(max.shift_ms) > GUIDE_TOLERANCE_MS
            {
                return None;
            }
        }
    }
    Some((label.clone(), best))
}

/// An editable preview of section shifts on the playback timeline.
#[derive(Debug, Clone)]
pub struct Review {
    sections: Vec<Section>,
    original: Vec<Section>,
    scale_ppm: Option<u32>,
    /// Source of the timing estimate, if the match was sufficiently distinct.
    pub source: Option<String>,
    duration: Option<u32>,
}

impl Review {
    /// Keep the global estimate, but let the user nudge the disputed line alone.
    pub(super) fn disputed(
        alignment: Alignment,
        line: usize,
        count: usize,
        duration: Option<u32>,
    ) -> Option<Self> {
        let (offset, scale_ppm) = match alignment {
            Alignment::Unchanged => (0, None),
            Alignment::Offset(ms) => (ms, None),
            Alignment::Drift {
                scale_ppm,
                offset_ms,
            } => (offset_ms, Some(scale_ppm)),
            Alignment::Review(_) => return None,
        };
        let shift_ms = i32::try_from(offset).ok()?;
        let mut sections = vec![Section { first: 0, shift_ms }];
        if line > 1 {
            sections.push(Section {
                first: line - 1,
                shift_ms,
            });
        }
        if line < count {
            sections.push(Section {
                first: line,
                shift_ms,
            });
        }
        Some(Self {
            original: sections.clone(),
            sections,
            source: Some("Detected speech".into()),
            scale_ppm,
            duration,
        })
    }

    pub(super) fn new(cues: &[Cue], guides: &[Guide], duration: Option<u32>) -> Self {
        let intervals: Vec<_> = cues.iter().map(|c| c.timing.clone()).collect();
        let (source, sections, scale_ppm) = match agreed_estimate(&intervals, guides) {
            Some((label, estimate)) => (Some(label), estimate.sections, estimate.scale_ppm),
            None => (
                None,
                vec![Section {
                    first: 0,
                    shift_ms: 0,
                }],
                None,
            ),
        };
        Self {
            original: sections.clone(),
            sections,
            source,
            scale_ppm,
            duration,
        }
    }

    pub(super) fn speech(
        cues: &[Cue],
        track: &reelign_core::SpeechTrack,
        duration: Option<u32>,
    ) -> Option<Self> {
        let intervals: Vec<_> = cues.iter().map(|c| c.timing.clone()).collect();
        let sections = track.review_sections(&intervals);
        if sections.is_empty() {
            return None;
        }
        let review = Self {
            original: sections.clone(),
            sections,
            source: Some("Detected speech".into()),
            scale_ppm: None,
            duration,
        };
        (!review.trims_end(cues) && review.validate(cues).is_ok()).then_some(review)
    }

    /// Proposed playback-time multiplier in parts per million, before any shift.
    pub fn scale_ppm(&self) -> Option<u32> {
        self.scale_ppm
    }

    fn timing(&self, section: usize) -> Alignment {
        let offset_ms = i64::from(self.sections[section].shift_ms);
        match self.scale_ppm {
            Some(scale_ppm) => Alignment::Drift {
                scale_ppm,
                offset_ms,
            },
            None => Alignment::Offset(offset_ms),
        }
    }

    /// Ordered sections covering all original lines.
    pub fn sections(&self) -> &[Section] {
        &self.sections
    }

    /// Section to adjust for a zero-based cue index.
    pub fn section_for_cue(&self, index: usize) -> usize {
        self.sections.partition_point(|s| s.first <= index) - 1
    }

    /// Whether any section differs from its initial estimate.
    pub fn edited(&self) -> bool {
        self.sections != self.original
    }

    /// Nudge only the chosen section. Invalid previews cannot be saved.
    pub fn adjust(&mut self, index: usize, delta_ms: i32) {
        if let Some(section) = self.sections.get_mut(index) {
            section.shift_ms = section
                .shift_ms
                .saturating_add(delta_ms)
                .clamp(-120_000, 120_000);
        }
    }

    /// Restore this section's initial estimate, or zero for a manual adjustment.
    pub fn reset(&mut self, index: usize) {
        if let Some(section) = self.sections.get_mut(index) {
            *section = self.original[index];
        }
    }

    /// Whether the last line's end will be limited to the video runtime.
    pub fn trims_end(&self, cues: &[Cue]) -> bool {
        let Some(last) = cues.last() else {
            return false;
        };
        self.duration.is_some_and(|end| {
            self.timing(self.sections.len() - 1)
                .map_ms(last.timing.end)
                .is_some_and(|t| t > end)
        })
    }

    /// Mapped time shown in the inspector and used verbatim for export.
    pub fn preview(&self, cues: &[Cue], index: usize) -> Option<Range<u32>> {
        let line = &cues.get(index)?.timing;
        let map = self.timing(self.section_for_cue(index));
        let start = map.map_ms(line.start)?;
        let mut end = map.map_ms(line.end)?;
        if let Some(stop) = self.duration
            && end > stop
        {
            if index + 1 != cues.len() {
                return None;
            }
            end = stop;
        }
        (start < end).then_some(start..end)
    }

    /// Check every proposed time, including the transition between sections.
    /// New overlaps block export. If a shift separates overlapping lines,
    /// return the first affected line number for the user to review.
    pub fn validate(&self, cues: &[Cue]) -> Result<Option<usize>, String> {
        if self.scale_ppm.is_none()
            && self.sections.iter().all(|s| s.shift_ms == 0)
            && !self.trims_end(cues)
        {
            return Err("Choose a timing adjustment to save a copy.".into());
        }
        let mut preview = Vec::with_capacity(cues.len());
        for i in 0..cues.len() {
            let line = self.preview(cues, i).ok_or_else(|| {
                format!(
                    "Line {} falls outside the video. Adjust the shift or try another SRT.",
                    i + 1
                )
            })?;
            if preview
                .last()
                .is_some_and(|prev: &Range<u32>| prev.start > line.start)
            {
                return Err(format!(
                    "Line {} would start out of order. Adjust the shift.",
                    i + 1
                ));
            }
            preview.push(line);
        }
        // With ordered starts, the first line after each end identifies every
        // overlap, even if a long caption spans multiple shorter ones.
        let mut separated = None;
        if self.sections.len() > 1 || self.scale_ppm.is_some() {
            for (i, line) in preview.iter().enumerate() {
                let before = cues.partition_point(|c| c.timing.start < cues[i].timing.end);
                let after = preview.partition_point(|other| other.start < line.end);
                if after > before {
                    return Err(format!(
                        "Line {} would overlap line {}. Adjust the section shifts.",
                        i + 1,
                        before + 1
                    ));
                }
                if after < before {
                    separated.get_or_insert(i + 1);
                }
            }
        }
        Ok(separated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disputed_first_or_last_line_keeps_the_speed_and_only_moves_that_line()
    -> Result<(), &'static str> {
        let cues = [2000..3000, 4000..5000, 6000..7000].map(|timing| Cue {
            timing,
            text: "test".into(),
        });
        let drift = Alignment::Drift {
            scale_ppm: 960_000,
            offset_ms: -1000,
        };
        for line in [1, 3] {
            let mut review =
                Review::disputed(drift, line, cues.len(), None).ok_or("missing review")?;
            let section = review.section_for_cue(line - 1);
            review.adjust(section, 50);
            assert!(review.validate(&cues).is_ok());
            for (i, cue) in cues.iter().enumerate() {
                let delta = if i + 1 == line { 50 } else { 0 };
                let map = |ms| ms * 96 / 100 - 1000 + delta;
                assert_eq!(
                    review.preview(&cues, i),
                    Some(map(cue.timing.start)..map(cue.timing.end))
                );
            }
        }
        Ok(())
    }

    #[test]
    fn checks_manual_changes_and_shortens_only_the_last_line() {
        let lines = [1000..2000, 3000..8000].map(|timing| Cue {
            timing,
            text: "test".into(),
        });
        let mut r = Review::new(&lines, &[], Some(6000));
        r.adjust(0, 400);
        assert_eq!(r.preview(&lines, 1), Some(3400..6000));
        assert!(r.validate(&lines).is_ok() && r.trims_end(&lines));
        r.adjust(0, -1500);
        assert!(r.validate(&lines).is_err());
        r.adjust(0, 6000);
        assert!(r.validate(&lines).is_err());
        assert_eq!(lines[1].timing, 3000..8000);
    }

    #[test]
    fn blocks_new_nested_overlaps_and_flags_removed_ones() {
        let mut lines = [1000..4600, 2000..3000, 5000..6000].map(|timing| Cue {
            timing,
            text: "test".into(),
        });
        let mut review = Review::new(&lines, &[], None);
        review.sections.push(Section {
            first: 2,
            shift_ms: -1000,
        });
        assert!(review.validate(&lines).is_err());
        lines[0].timing.end = 5500;
        assert_eq!(review.validate(&lines), Ok(None));
        review.adjust(1, 2000);
        assert_eq!(review.validate(&lines), Ok(Some(1)));
    }
}

#[cfg(test)]
mod guide_tests {
    use super::*;

    fn dialogue() -> Vec<Cue> {
        (0..144)
            .map(|i| {
                let start = 5000 + 3800 * i + (313 * i * i + 371 * i) % 1800;
                Cue {
                    timing: start..start + 1400 + (i * 419) % 350,
                    text: format!("Test {i}"),
                }
            })
            .collect()
    }

    #[test]
    fn speech_sections_cannot_introduce_an_overlap_or_trim_a_line() {
        let mut lines = dialogue();
        let mut frames = vec![false; 60000];
        for (i, line) in lines.iter_mut().enumerate() {
            let t = &line.timing;
            frames[t.start as usize / 10..t.end as usize / 10].fill(true);
            let delay = if (36..46).contains(&i) { 2300 } else { 1500 };
            line.timing = t.start + delay..t.end + delay;
        }
        let track = reelign_core::SpeechTrack::new(&frames);
        assert!(Review::speech(&lines, &track, None).is_some());
        assert!(
            Review::speech(
                &lines,
                &track,
                Some(lines[lines.len() - 1].timing.end - 1501)
            )
            .is_none()
        );
        lines[35].timing.end = lines[36].timing.start - 500;
        assert!(Review::speech(&lines, &track, None).is_none());
    }

    #[test]
    fn conflicting_estimates_never_depend_on_track_order() {
        let cues = dialogue();
        for shifts in [[1200, 950, 1450], [950, 1200, 1450], [1450, 1200, 950]] {
            let guides = shifts.map(|shift| Guide {
                label: "Text".into(),
                starts: cues.iter().map(|c| c.timing.start + shift).collect(),
                ends: None,
            });
            let review = Review::new(&cues, &guides, None);
            assert!(review.source.is_none());
            assert_eq!(review.sections()[0].shift_ms, 0);
        }
    }

    #[test]
    fn a_merged_line_at_the_cut_preserves_agreeing_shifts() {
        let cues = dialogue();
        let guide = |cut| Guide {
            label: "Text".into(),
            starts: cues
                .iter()
                .enumerate()
                .map(|(i, c)| c.timing.start + if i < cut { 1000 } else { 2100 })
                .collect(),
            ends: None,
        };
        let r = Review::new(&cues, &[guide(72), guide(71)], None);
        assert_eq!(
            r.sections(),
            [
                Section {
                    first: 0,
                    shift_ms: 1000
                },
                Section {
                    first: 72,
                    shift_ms: 2100
                }
            ]
        );
        assert!(
            Review::new(&cues, &[guide(72), guide(71), guide(73)], None)
                .source
                .is_none()
        );
    }

    #[test]
    fn speed_review_requires_every_boundary_and_applies_the_nudge_after_scaling()
    -> Result<(), &'static str> {
        let cues = dialogue();
        let scale = |t: u32| (t * 25 + 12) / 24;
        let mut guide = Guide {
            label: "Disc".into(),
            starts: cues.iter().map(|c| scale(c.timing.start)).collect(),
            ends: Some(cues.iter().map(|c| scale(c.timing.end)).collect()),
        };
        let mut r = Review::new(&cues, std::slice::from_ref(&guide), None);
        assert!(r.scale_ppm().is_some());
        assert!(r.validate(&cues).is_ok());
        r.adjust(0, -50);
        for (i, c) in cues.iter().enumerate() {
            let range = r.preview(&cues, i).ok_or("invalid timing preview")?;
            assert!(range.start.abs_diff(scale(c.timing.start) - 50) <= 2);
            assert!(range.end.abs_diff(scale(c.timing.end) - 50) <= 2);
        }
        guide.ends.as_mut().ok_or("missing end times")?[72] += 500;
        assert!(
            Review::new(&cues, std::slice::from_ref(&guide), None)
                .scale_ppm()
                .is_none()
        );
        guide.ends = None;
        assert!(Review::new(&cues, &[guide], None).scale_ppm().is_none());
        Ok(())
    }
}
