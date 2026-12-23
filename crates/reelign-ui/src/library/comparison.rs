mod review;
mod setup;
use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, Context, Div, FocusHandle, FontWeight, KeyDownEvent, ListAlignment, ListOffset,
    ListState, PathPromptOptions, Stateful, Task, Window, div, list, prelude::*, px, rgb,
};
use reelign_app::{Alignment, Candidate, Comparison, CopyKind, Cue, Evidence, Video};

use super::{ACCENT, LINE, Library, MUTED, button, secondary_button};

const WARNING: u32 = 0xffae94;

pub(super) enum Screen {
    Library,
    Setup {
        video: Option<Video>,
        error: Option<String>,
    },
    Picking {
        _task: Task<()>,
    },
    Waiting {
        video: Option<Video>,
        _task: Task<()>,
    },
    Results {
        video: Video,
        comparison: Comparison,
        candidates: ListState,
        buttons: Vec<Option<FocusHandle>>,
        inspection: Option<Inspection>,
        picker_error: Option<String>,
    },
}

#[derive(Clone, Copy)]
enum FileRole {
    Video,
    Candidates,
}

pub(super) struct Inspection {
    candidate: usize,
    section: usize,
    cues: ListState,
    save: Save,
}

enum Save {
    Ready,
    Pending { _task: Task<()> },
    Done(PathBuf),
    Error(String),
}

impl Screen {
    pub(super) fn title(&self) -> &'static str {
        match self {
            Self::Library => "Library",
            Self::Results {
                comparison,
                inspection: Some(current),
                ..
            } => {
                if comparison.candidates[current.candidate]
                    .result
                    .as_ref()
                    .is_ok_and(|a| a.review.is_some())
                {
                    "Review timing"
                } else {
                    "Subtitle preview"
                }
            }
            Self::Results { .. } => "Timing results",
            _ => "Sync subtitles",
        }
    }

    pub(super) fn setup(video: Option<Video>) -> Self {
        Self::Setup { video, error: None }
    }

    fn results(
        video: Video,
        comparison: Comparison,
        mut button: impl FnMut() -> FocusHandle,
    ) -> Self {
        if comparison.candidates.is_empty() {
            return Self::Setup {
                video: Some(video),
                error: Some("Choose at least one SRT subtitle file.".into()),
            };
        }
        let buttons: Vec<_> = comparison
            .candidates
            .iter()
            .map(|file| file.result.is_ok().then(&mut button))
            .collect();
        let candidates = rows(0);
        candidates.splice_focusable(0..0, buttons.iter().cloned());
        Self::Results {
            video,
            buttons,
            candidates,
            comparison,
            inspection: None,
            picker_error: None,
        }
    }

    fn back(&mut self) {
        match self {
            Self::Results { inspection, .. } if inspection.is_some() => *inspection = None,
            Self::Picking { .. } => {}
            Self::Waiting { video, .. } => *self = Self::setup(video.take()),
            Self::Results { video, .. } => *self = Self::setup(Some(video.clone())),
            _ => *self = Self::Library,
        }
    }
}

fn rows(count: usize) -> ListState {
    ListState::new(count, ListAlignment::Top, px(600.))
}

impl Library {
    pub(super) fn navigation(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = match &self.screen {
            Screen::Library => "Sync subtitles",
            Screen::Picking { .. } => return div().id("picking"),
            Screen::Waiting { .. } => "Cancel",
            Screen::Results {
                inspection: Some(_),
                ..
            } => "Back to results",
            Screen::Results { .. } => "Back to video",
            _ => "Library",
        };
        let action = if matches!(self.screen, Screen::Library) {
            button("navigation", label)
        } else {
            secondary_button("navigation", label)
        };
        action
            .cursor_pointer()
            .on_click(cx.listener(|view, _, window, cx| {
                if matches!(view.screen, Screen::Library) {
                    window.focus(&view.focus, cx);
                    view.screen = Screen::setup(None);
                    cx.notify();
                } else {
                    view.go_back(window, cx);
                }
            }))
    }

    fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            &self.screen,
            Screen::Results {
                inspection: Some(Inspection {
                    save: Save::Pending { .. },
                    ..
                }),
                ..
            }
        ) {
            return;
        }
        if let Screen::Results {
            inspection: Some(current),
            buttons,
            candidates,
            ..
        } = &self.screen
            && let Some(handle) = &buttons[current.candidate]
        {
            candidates.scroll_to_reveal_item(current.candidate);
            window.focus(handle, cx);
        } else {
            window.focus(&self.focus, cx);
        }
        self.screen.back();
        cx.notify();
    }

    fn pick(&mut self, role: FileRole, cx: &mut Context<Self>) {
        let previous = std::mem::replace(&mut self.screen, Screen::Library);
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: matches!(role, FileRole::Candidates),
            prompt: Some(match role {
                FileRole::Video => "Choose video".into(),
                FileRole::Candidates => "Sync subtitles".into(),
            }),
        });
        self.screen = Screen::Picking {
            _task: cx.spawn(async move |this, cx| {
                let selection = selection.await;
                let _ = this.update(cx, |view, cx| {
                    let error = match selection {
                        Ok(Ok(Some(mut paths))) if !paths.is_empty() => {
                            match role {
                                FileRole::Video => view.read_video(paths.remove(0), cx),
                                FileRole::Candidates => {
                                    let video = match previous {
                                        Screen::Setup {
                                            video: Some(video), ..
                                        } => video,
                                        Screen::Results {
                                            video, comparison, ..
                                        } => {
                                            paths.extend(
                                                comparison
                                                    .candidates
                                                    .into_iter()
                                                    .filter(|c| !c.embedded)
                                                    .map(|c| c.path),
                                            );
                                            video
                                        }
                                        other => {
                                            view.screen = other;
                                            return;
                                        }
                                    };
                                    paths.extend_from_slice(video.nearby());
                                    view.compare_files(video, paths, cx);
                                }
                            }
                            cx.notify();
                            return;
                        }
                        Ok(Ok(Some(_))) => Some("Choose files on a local or mounted drive.".into()),
                        Ok(Ok(None)) => None,
                        Ok(Err(error)) => Some(error.to_string()),
                        Err(_) => Some("The file picker closed unexpectedly.".into()),
                    };
                    view.screen = previous;
                    match &mut view.screen {
                        Screen::Setup { error: slot, .. }
                        | Screen::Results {
                            picker_error: slot, ..
                        } => *slot = error,
                        _ => {}
                    }
                    cx.notify();
                });
            }),
        };
        cx.notify();
    }

    pub(super) fn read_video(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let response = self.backend.open_video(path);
        self.screen = Screen::Waiting {
            video: None,
            _task: cx.spawn(async move |this, cx| {
                let result = response.await;
                let _ = this.update(cx, |view, cx| {
                    view.screen = match result {
                        Ok(video) if video.found_count() > 0 && !video.multiple_tracks() => {
                            let paths = video.nearby().to_vec();
                            view.compare_files(video, paths, cx);
                            return;
                        }
                        Ok(video) => Screen::setup(Some(video)),
                        Err(error) => Screen::Setup {
                            video: None,
                            error: Some(error),
                        },
                    };
                    cx.notify();
                });
            }),
        };
    }

    fn compare_files(&mut self, video: Video, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let response = self.backend.sync_video(video.clone(), paths);
        self.screen = Screen::Waiting {
            video: Some(video.clone()),
            _task: cx.spawn(async move |this, cx| {
                let result = response.await;
                let _ = this.update(cx, |view, cx| {
                    view.screen = match result {
                        Ok(comparison) => {
                            Screen::results(video, comparison, || cx.focus_handle().tab_stop(true))
                        }
                        Err(error) => Screen::Setup {
                            video: Some(video),
                            error: Some(error),
                        },
                    };
                    cx.notify();
                });
            }),
        };
        cx.notify();
    }

    fn save_copy(&mut self, cx: &mut Context<Self>) {
        let Screen::Results {
            comparison,
            inspection: Some(current),
            ..
        } = &mut self.screen
        else {
            return;
        };
        if matches!(current.save, Save::Pending { .. }) {
            return;
        }
        let path = &comparison.candidates[current.candidate].path;
        let Some(folder) = path.parent() else { return };
        let reviewed = comparison.candidates[current.candidate]
            .result
            .as_ref()
            .is_ok_and(|a| a.review.is_some());
        let (suffix, kind) = if reviewed {
            ("reviewed", CopyKind::Reviewed)
        } else {
            ("synced", CopyKind::Synced)
        };
        let name = format!(
            "{}.{suffix}.srt",
            path.file_stem().unwrap_or_default().to_string_lossy()
        );
        let dialog = cx.prompt_for_new_path(folder, Some(&name));
        current.save = Save::Pending {
            _task: cx.spawn(async move |this, cx| {
                let status = match dialog.await {
                    Ok(Ok(Some(path))) => {
                        let Ok(Some(write)) = this.update(cx, |view, _| {
                            let Screen::Results {
                                comparison,
                                inspection: Some(current),
                                ..
                            } = &view.screen
                            else {
                                return None;
                            };
                            let assessment = comparison.candidates[current.candidate]
                                .result
                                .as_ref()
                                .ok()?;
                            Some(view.backend.save_copy(assessment, path, kind))
                        }) else {
                            return;
                        };
                        match write.await {
                            Ok(path) => Save::Done(path),
                            Err(error) => Save::Error(error),
                        }
                    }
                    Ok(Ok(None)) => Save::Ready,
                    Ok(Err(e)) => Save::Error(e.to_string()),
                    Err(_) => Save::Error("The save dialog closed unexpectedly.".into()),
                };
                let _ = this.update(cx, |view, cx| {
                    if let Screen::Results {
                        inspection: Some(current),
                        ..
                    } = &mut view.screen
                    {
                        current.save = status;
                        cx.notify();
                    }
                });
            }),
        };
        cx.notify();
    }

    pub(super) fn comparison_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            return self.go_back(window, cx);
        } else if let Screen::Results {
            candidates,
            inspection,
            ..
        } = &self.screen
        {
            let list = inspection.as_ref().map_or(candidates, |i| &i.cues);
            let page = (list.viewport_bounds().size.height - px(32.)).clamp(px(40.), px(560.));
            match key {
                "up" => list.scroll_by(-px(40.)),
                "down" => list.scroll_by(px(40.)),
                "pageup" => list.scroll_by(-page),
                "pagedown" => list.scroll_by(page),
                "home" => list.scroll_to(ListOffset::default()),
                "end" => list.scroll_to_end(),
                _ => return,
            }
            if inspection.is_none() {
                window.focus(&self.focus, cx);
            }
        } else {
            return;
        }
        cx.notify();
    }

    pub(super) fn comparison(&self, compact: bool, cx: &mut Context<Self>) -> Div {
        let body = div().flex_1().min_h_0().flex().flex_col();
        match &self.screen {
            Screen::Library => body,
            Screen::Picking { .. } => body
                .justify_center()
                .items_center()
                .child("Waiting for file selection…"),
            Screen::Waiting { video, .. } => body
                .justify_center()
                .items_center()
                .child(super::waveform())
                .child(div().mt_4().text_lg().child(if video.is_some() {
                    "Matching subtitles to speech…"
                } else {
                    "Looking for subtitles and audio tracks…"
                }))
                .when(video.is_some(), |el| {
                    el.child(
                        div()
                            .mt_2()
                            .text_color(rgb(MUTED))
                            .child("Long videos take more time. You can cancel at any point."),
                    )
                }),
            Screen::Setup { video, error } => {
                setup::render(body, video.as_ref(), error.as_deref(), compact, cx)
            }
            Screen::Results {
                comparison,
                candidates,
                inspection,
                picker_error,
                ..
            } => {
                let header = file_header("Video", &comparison.reference);
                let (header, rows, hint) = if let Some(inspection) = inspection {
                    let candidate = &comparison.candidates[inspection.candidate];
                    let (header, hint) = self.inspection_header(candidate, inspection, compact, cx);
                    (
                        header,
                        list(
                            inspection.cues.clone(),
                            cx.processor(|view, index, _, _| view.subtitle_row(index)),
                        ),
                        hint,
                    )
                } else {
                    let header = header
                        .child(
                            secondary_button("add-srt", "Add SRTs")
                                .cursor_pointer()
                                .on_click(cx.listener(|view, _, window, cx| {
                                    window.focus(&view.focus, cx);
                                    view.pick(FileRole::Candidates, cx);
                                })),
                        )
                        .child(
                            button("new-comparison", "New video")
                                .cursor_pointer()
                                .on_click(cx.listener(|view, _, window, cx| {
                                    window.focus(&view.focus, cx);
                                    view.screen = Screen::setup(None);
                                    cx.notify();
                                })),
                        );
                    let count = comparison.candidates.len();
                    let noun = if count == 1 {
                        "candidate"
                    } else {
                        "candidates"
                    };
                    (
                        header,
                        list(
                            candidates.clone(),
                            cx.processor(|view, index, _, cx| view.candidate_row(index, cx)),
                        ),
                        picker_error.clone().unwrap_or_else(|| format!(
                            "{count} {noun} · Open a result to check timing and save a separate copy."
                        )),
                    )
                };
                body.child(panel(header))
                    .child(rows.flex_1().min_h_0().w_full())
                    .child(footer(hint))
            }
        }
    }

    fn subtitle_row(&self, index: usize) -> AnyElement {
        let Screen::Results {
            comparison,
            inspection: Some(inspection),
            ..
        } = &self.screen
        else {
            return div().into_any_element();
        };
        let Ok(assessment) = &comparison.candidates[inspection.candidate].result else {
            return div().into_any_element();
        };
        let cue = &assessment.cues[index];
        let proposed = if let Some(review) = &assessment.review {
            Some(
                review
                    .preview(&assessment.cues, index)
                    .map_or_else(|| "Outside the video".into(), |t| interval(t.start, t.end)),
            )
        } else {
            mapped(cue, assessment.alignment())
        };
        result_row()
            .child(cue_row(index, cue, proposed))
            .into_any_element()
    }

    fn candidate_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Screen::Results {
            comparison,
            buttons,
            ..
        } = &self.screen
        else {
            return div().into_any_element();
        };
        let candidate = &comparison.candidates[index];
        let name = file_name(&candidate.path);
        let action = if let Ok(a) = &candidate.result
            && let Some(r) = &a.review
        {
            if r.source.is_some() {
                "Review timing"
            } else {
                "Adjust timing"
            }
        } else {
            "Inspect"
        };
        result_row()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(name.clone()))
                    .when(candidate.embedded, |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child("Embedded subtitle"),
                        )
                    })
                    .child(summary(candidate))
                    .when_some(
                        candidate.result.as_ref().ok().and_then(|a| a.timing.ok()),
                        |el, fit| {
                            let detail = match fit {
                                Evidence::Speech(s) => {
                                    format!("{} sections checked against speech", s.sections)
                                }
                                Evidence::Subtitles(s) => {
                                    format!("{} matched intervals", s.intervals)
                                }
                            };
                            el.child(div().text_xs().text_color(rgb(MUTED)).child(detail))
                        },
                    ),
            )
            .when_some(
                buttons[index].as_ref().zip(candidate.result.as_ref().ok()),
                |el, (handle, assessment)| {
                    let count = assessment.cues.len();
                    el.child(
                        secondary_button(("inspect", index), action)
                            .track_focus(handle)
                            .on_action(cx.listener(move |view, _: &crate::Tab, window, cx| {
                                view.focus_inspect(index + 1, window, cx);
                            }))
                            .when(index > 0, |button| {
                                button.on_action(cx.listener(
                                    move |view, _: &crate::BackTab, window, cx| {
                                        view.focus_inspect(index - 1, window, cx);
                                    },
                                ))
                            })
                            .aria_label(format!("{action} · {name}"))
                            .cursor_pointer()
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if let Screen::Results { inspection, .. } = &mut view.screen {
                                    *inspection = Some(Inspection {
                                        candidate: index,
                                        section: 0,
                                        cues: rows(count),
                                        save: Save::Ready,
                                    });
                                    window.focus(&view.focus, cx);
                                    cx.notify();
                                }
                            })),
                    )
                },
            )
            .into_any_element()
    }

    // File errors sort last, so all Inspect buttons are consecutive.
    fn focus_inspect(&self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Screen::Results {
            buttons,
            candidates,
            ..
        } = &self.screen
            && let Some(Some(handle)) = buttons.get(index)
        {
            candidates.scroll_to_reveal_item(index);
            window.focus(handle, cx);
            cx.notify();
        } else {
            cx.propagate();
        }
    }
}

fn result_row() -> Div {
    div()
        .w_full()
        .px_6()
        .py_3()
        .border_b_1()
        .border_color(rgb(LINE))
}

fn panel(content: Div) -> Div {
    div()
        .px_6()
        .py_3()
        .flex_shrink_0()
        .border_b_1()
        .border_color(rgb(LINE))
        .child(content)
}

fn footer(hint: impl IntoElement) -> Div {
    div()
        .px_6()
        .py_2()
        .flex_shrink_0()
        .border_t_1()
        .border_color(rgb(LINE))
        .text_xs()
        .text_color(rgb(MUTED))
        .child(hint)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn file_header(label: &'static str, path: &Path) -> Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(div().text_color(rgb(MUTED)).child(label))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(file_name(path)),
        )
}

fn summary(candidate: &Candidate) -> Div {
    let (label, color) = match &candidate.result {
        Ok(assessment) if assessment.review.is_some() => (review::explanation(assessment), WARNING),
        Ok(assessment) => {
            let color = if matches!(assessment.alignment(), Alignment::Review(_)) {
                WARNING
            } else {
                ACCENT
            };
            (proposal(assessment.alignment()), color)
        }
        Err(error) => (format!("File error · {error}"), WARNING),
    };
    div().text_color(rgb(color)).child(label)
}

fn proposal(alignment: Alignment) -> String {
    match alignment {
        Alignment::Unchanged => "Unchanged".into(),
        Alignment::Offset(ms) => format!("Shift by {ms:+} ms"),
        Alignment::Drift {
            scale_ppm,
            offset_ms,
        } => format!(
            "Drift · ×{:.6} then {offset_ms:+} ms",
            f64::from(scale_ppm) / 1_000_000.
        ),
        Alignment::Review(reason) => format!("Review · {reason}"),
    }
}

pub(super) fn cue_row(index: usize, cue: &Cue, proposed: Option<String>) -> Div {
    let original = interval(cue.timing.start, cue.timing.end);
    let line = |label: &'static str, time: String, color| {
        div()
            .flex()
            .child(div().w_24().text_color(rgb(MUTED)).child(label))
            .child(div().text_color(rgb(color)).child(time))
    };
    div()
        .flex()
        .gap_2()
        .child(
            div()
                .w_12()
                .text_color(rgb(MUTED))
                .text_xs()
                .child(format!("#{}", index + 1)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(line("Original", original, 0xf0f3ed))
                .when_some(proposed, |el, times| {
                    el.child(line("Proposed", times, ACCENT))
                })
                .child(div().mt_1().child(cue.text.clone())),
        )
}

fn mapped(cue: &Cue, alignment: Alignment) -> Option<String> {
    Some(interval(
        alignment.map_ms(cue.timing.start)?,
        alignment.map_ms(cue.timing.end)?,
    ))
}

pub(super) fn interval(start: u32, end: u32) -> String {
    let time = |ms: u32| {
        format!(
            "{:02}:{:02}:{:02}.{:03}",
            ms / 3_600_000,
            ms / 60_000 % 60,
            ms / 1000 % 60,
            ms % 1000
        )
    };
    format!("{} → {}", time(start), time(end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_labels_include_the_full_multiplier_and_signed_milliseconds() {
        assert_eq!(proposal(Alignment::Unchanged), "Unchanged");
        assert_eq!(proposal(Alignment::Offset(1200)), "Shift by +1200 ms");
        assert_eq!(proposal(Alignment::Offset(-1800)), "Shift by -1800 ms");
        let drift = Alignment::Drift {
            scale_ppm: 1_041_667,
            offset_ms: -1000,
        };
        assert_eq!(proposal(drift), "Drift · ×1.041667 then -1000 ms");
    }

    #[test]
    fn inspector_maps_both_endpoints_without_replacing_the_original() {
        let cue = Cue {
            timing: 3_599_999..3_601_250,
            text: "Two\nlines".into(),
        };
        assert_eq!(
            mapped(&cue, Alignment::Offset(1)).as_deref(),
            Some("01:00:00.000 → 01:00:01.251")
        );
        assert_eq!(
            mapped(&cue, Alignment::Unchanged).as_deref(),
            Some("00:59:59.999 → 01:00:01.250")
        );
        assert_eq!(mapped(&cue, Alignment::Offset(-3_600_000)), None);
    }

    #[test]
    fn cancel_while_probing_returns_to_video_selection() {
        let mut screen = Screen::Waiting {
            video: None,
            _task: Task::ready(()),
        };
        screen.back();
        assert!(matches!(
            &screen,
            Screen::Setup {
                video: None,
                error: None
            }
        ));
        screen.back();
        assert!(matches!(screen, Screen::Library));
    }
}
