use super::{
    Alignment, Candidate, CopyKind, Inspection, Library, Save, Screen, file_header, proposal, rows,
    summary,
};
use crate::theme::{INK, SOFT, primary, secondary};
use gpui::{Context, Div, FontWeight, ListOffset, ListState, div, prelude::*, px, rgb};
use reelign_app::{Assessment, Review};

pub(super) fn warning(line: usize, error: Option<u32>) -> String {
    match error {
        Some(ms) => format!(
            "Check line {line}. The initial estimate differs from detected speech by {ms} ms."
        ),
        None => format!("Check line {line}. It has no distinct speech boundaries."),
    }
}

pub(super) fn explanation(a: &Assessment) -> String {
    if let Some((line, error)) = a.disputed_boundary() {
        return format!(
            "Review · {} · {}",
            proposal(a.alignment()),
            warning(line, error)
        );
    }
    let Some(review) = &a.review else {
        return proposal(a.alignment());
    };
    if let Some(rate) = review.scale_ppm() {
        return format!(
            "Review · Check the scale ×{:.6} and shift {:+} ms before saving.",
            f64::from(rate) / 1_000_000.,
            review.sections()[0].shift_ms
        );
    }
    if review.edited() {
        return if let [section] = review.sections() {
            format!(
                "Review · Your adjustment is {:+} ms. Check it before saving.",
                section.shift_ms
            )
        } else {
            "Review · You edited the timing. Check each section before saving.".into()
        };
    }
    if let Some(source) = &review.source {
        let n = review.sections().len();
        if n == 1 {
            if review.sections()[0].shift_ms == 0 && !review.trims_end(&a.cues) {
                return format!("Review · {source} suggests no shift. Speech timing is uncertain.");
            }
            return format!(
                "Review · {source} suggests a shift of {:+} ms. Check it before saving.",
                review.sections()[0].shift_ms
            );
        }
        return format!("Review · {source} · Check the shifts for all {n} sections before saving.");
    }
    if a.alignment() == Alignment::Review(reelign_app::ReviewReason::SpeechMismatch) {
        return "Review · The section shifts are uncertain. Adjust all lines together or try another SRT.".into();
    }
    format!(
        "{} Try a manual shift or add another subtitle.",
        proposal(a.alignment())
    )
}

pub(super) fn cue_list(count: usize, disputed_line: Option<usize>) -> ListState {
    let cues = rows(count);
    if let Some(line) = disputed_line {
        cues.scroll_to(ListOffset {
            item_ix: line - 1,
            ..Default::default()
        });
    }
    cues
}

impl Inspection {
    pub(super) fn new(candidate: usize, assessment: &Assessment) -> Self {
        let line = assessment.disputed_boundary().map(|(line, _)| line);
        let section = line
            .zip(assessment.review.as_ref())
            .map_or(0, |(line, review)| review.section_for_cue(line - 1));
        Self {
            candidate,
            section,
            cues: cue_list(assessment.cues.len(), line),
            save: Save::Ready,
        }
    }
}

#[derive(Clone, Copy)]
enum Edit {
    Next,
    Nudge(i32),
    Reset,
}

impl Library {
    fn edit_timing(&mut self, edit: Edit, cx: &mut Context<Self>) {
        let Screen::Results {
            inspection: Some(current),
            comparison,
            ..
        } = &mut self.screen
        else {
            return;
        };
        if matches!(current.save, Save::Pending { .. }) {
            return;
        }
        let Ok(a) = &mut std::sync::Arc::make_mut(comparison).candidates[current.candidate].result
        else {
            return;
        };
        let Some(review) = &mut a.review else { return };
        match edit {
            Edit::Next => {
                current.section = (current.section + 1) % review.sections().len();
                current.cues.scroll_to(ListOffset {
                    item_ix: review.sections()[current.section].first,
                    ..Default::default()
                });
            }
            Edit::Nudge(ms) => review.adjust(current.section, ms),
            Edit::Reset => review.reset(current.section),
        }
        if !matches!(edit, Edit::Next) {
            current.save = Save::Ready;
        }
        cx.notify();
    }

    pub(super) fn inspection_header(
        &self,
        candidate: &Candidate,
        current: &Inspection,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> (Div, String) {
        let mut header = file_header("Subtitle", &candidate.path).min_h(px(41.));
        let Ok(a) = &candidate.result else {
            return (header, "Cannot read this file.".into());
        };
        if a.script.is_some() {
            return (
                div()
                    .child(header)
                    .child(div().mt_2().child(summary(candidate))),
                "ASS/SSA is read-only. Check styling and timed effects in the original script."
                    .into(),
            );
        }
        let (label, valid, hint) = if let Some(review) = &a.review {
            let status = review.validate(&a.cues);
            let valid = status.is_ok();
            let mut hints = Vec::new();
            if let Some((line, ms)) = a.disputed_boundary() {
                hints.push(warning(line, ms));
            }
            match status {
                Err(error) => hints.push(error),
                Ok(separated) => {
                    if let Some(line) = separated {
                        hints.push(format!("Check the removed overlap at line {line}."));
                    }
                    if hints.is_empty() {
                        hints.push("Review the timing before saving.".into());
                    }
                    if review.trims_end(&a.cues) {
                        hints.push("The last line ends at the video boundary.".into());
                    }
                }
            }
            ("Save reviewed copy", valid, hints.join(" "))
        } else {
            let valid = a.copy_kind() == Some(CopyKind::Synced);
            let count = a.cues.len();
            let noun = if count == 1 { "entry" } else { "entries" };
            let hint = format!("{count} {noun} · Scroll with ↑ ↓ or press Esc to return.");
            ("Save synced copy", valid, hint)
        };
        if valid {
            header = header.child(
                primary("save-copy", label)
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _, _, cx| view.save_copy(cx))),
            );
        } else if a.review.is_some() {
            header = header.child(div().text_color(rgb(SOFT)).child("Save unavailable"));
        }
        let mut content = div().child(header);
        if let Some(review) = &a.review {
            content = content.child(self.adjustments(review, current, compact, cx));
        } else {
            content = content.child(div().mt_2().child(summary(candidate)));
        }
        let hint = match &current.save {
            Save::Ready => hint,
            Save::Pending { .. } => "Saving a new SRT file…".into(),
            Save::Done(path) => format!("Saved {}", path.display()),
            Save::Error(error) => error.clone(),
        };
        (content, hint)
    }

    fn adjustments(
        &self,
        review: &Review,
        current: &Inspection,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let sections = review.sections();
        let i = current.section;
        let section = sections[i];
        let last = sections
            .get(i + 1)
            .map_or(current.cues.item_count(), |s| s.first);
        let mut label = if sections.len() > 1 {
            let first = section.first + 1;
            let range = if first == last {
                format!("Line {first}")
            } else {
                format!("Lines {first}–{last}")
            };
            format!("Section {} of {} · {range}", i + 1, sections.len())
        } else {
            format!("All {last} lines")
        };
        if let Some(rate) = review.scale_ppm() {
            label.push_str(&format!(" · ×{:.6}", f64::from(rate) / 1_000_000.));
        }
        let source = if review.edited() {
            "Your adjustment"
        } else {
            review.source.as_deref().unwrap_or("Manual adjustment")
        };
        let action = |id: &'static str, text: &'static str, edit: Edit| {
            secondary(id, text)
                .px_2()
                .py_1()
                .cursor_pointer()
                .on_click(cx.listener(move |view, _, _, cx| view.edit_timing(edit, cx)))
        };
        let mut controls = div()
            .mt_2()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(label))
                    .when(!compact, |el| {
                        el.child(
                            div()
                                .text_sm()
                                .text_color(rgb(SOFT))
                                .child(source.to_owned()),
                        )
                    }),
            )
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(INK))
                    .child(format!("{:+} ms", section.shift_ms)),
            );
        if sections.len() > 1 {
            controls = controls.child(action(
                "next-section",
                if i + 1 == sections.len() {
                    "First section"
                } else {
                    "Next section"
                },
                Edit::Next,
            ));
        }
        let actions = div()
            .mt_2()
            .flex()
            .gap_2()
            .items_center()
            .child(action("earlier-second", "−1 s", Edit::Nudge(-1000)))
            .child(action("earlier", "−50 ms", Edit::Nudge(-50)))
            .child(action("later", "+50 ms", Edit::Nudge(50)))
            .child(action("later-second", "+1 s", Edit::Nudge(1000)))
            .child(action("reset", "Reset", Edit::Reset));
        div().child(controls).child(actions)
    }
}
