//! Everything known about a title's files, for the cases a single decision can't settle.

use gpui::{
    Context, Div, FontWeight, ListAlignment, ListState, Role, Window, div, prelude::*, px, rgb,
};
use reelign_app::{AiTiming, Command, Edition, EditionState, Problem, Publication, SaveState};

use super::{
    Library,
    inspector::Inspector,
    panel::alert,
    shelf::{brief, item_name, label, progress},
};
use crate::theme::{INK, LINE, SOFT, TODO, quiet, secondary};

/// Pages stack in this order. Each returns to the one before it.
pub(super) enum Page {
    Overview,
    /// Files of the title that owns this edition.
    Details(i64),
    Inspect {
        edition: i64,
        rows: ListState,
        inspector: Inspector,
    },
}

impl Library {
    pub(super) fn open_details(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.page = Page::Details(id);
        cx.notify();
    }

    pub(super) fn open_inspector(
        &mut self,
        edition: i64,
        inspector: Inspector,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        self.page = Page::Inspect {
            edition,
            rows: ListState::new(0, ListAlignment::Top, px(400.)),
            inspector,
        };
        cx.notify();
    }

    pub(super) fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = match self.page {
            Page::Inspect { edition, .. } => Page::Details(edition),
            _ => Page::Overview,
        };
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn title_bar(&self, title: String, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .ml(px(-11.))
            .child(
                quiet("back", "Back")
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _, window, cx| view.back(window, cx))),
            )
            .child(
                div()
                    .id("page-title")
                    .role(Role::Heading)
                    .aria_level(1)
                    .aria_label(title.clone())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_ellipsis_middle()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
    }

    pub(super) fn details(&self, cx: &Context<Self>) -> Div {
        let body = div().flex().flex_col().flex_1().min_h_0();
        let body = match &self.page {
            Page::Overview => body,
            Page::Inspect {
                edition,
                rows,
                inspector,
            } => self.inspect_content(*edition, rows, inspector, cx),
            Page::Details(id) => {
                let item = self.shelf.find(*id).map(|(item, _)| item);
                let title = item.map_or_else(|| "No longer in the library".into(), item_name);
                let editions = item.map_or(&[][..], |item| &item.editions);
                body.child(panel().child(self.title_bar(title, cx)).when(
                    item.is_some_and(|item| item.ambiguous),
                    |el| {
                        el.child("The file name is ambiguous. Check that this is the right title.")
                    },
                ))
                .child(
                    div()
                        .id("files")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(
                            editions
                                .iter()
                                .enumerate()
                                .map(|(index, edition)| self.edition_row(index, edition, cx)),
                        ),
                )
            }
        };
        body.children(
            self.error
                .as_ref()
                .map(|error| div().flex_shrink_0().px_8().py_3().child(alert(error))),
        )
    }

    fn edition_row(&self, index: usize, edition: &Edition, cx: &Context<Self>) -> Div {
        let (state, color) = if edition.unavailable {
            (
                "Not found. Reconnect the drive, then look for new videos in Settings",
                SOFT,
            )
        } else {
            match edition.state {
                EditionState::Idle => ("Not checked yet", SOFT),
                EditionState::Queued => ("Waiting", SOFT),
                EditionState::Paused => ("Paused", SOFT),
                EditionState::Checking => ("Checking", INK),
                EditionState::Blocked => ("Couldn’t be checked", TODO),
                EditionState::Checked => match edition.ai {
                    Some(AiTiming::Running) => ("Timing with AI", INK),
                    Some(AiTiming::Waiting) => ("Waiting for AI timing", SOFT),
                    Some(AiTiming::Away) => ("Waiting for its video", SOFT),
                    Some(AiTiming::Paused) => ("Paused", SOFT),
                    None => ("Checked", SOFT),
                },
            }
        };
        let id = edition.id;
        let path = edition.path.clone();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let mut actions = div()
            .flex()
            .gap_2()
            .items_center()
            .child(div().text_color(rgb(color)).flex_1().min_w_0().child(state))
            .when(!edition.unavailable, |el| {
                el.child(
                    secondary(("open-video", index), "Open video")
                        .aria_label(format!("Open {name} to adjust it yourself"))
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            window.focus(&view.focus, cx);
                            view.read_video(path.clone(), cx);
                            cx.notify();
                        })),
                )
            });
        if edition.has_preview {
            actions = actions.child(
                secondary(("preview", index), "See every line")
                    .cursor_pointer()
                    .aria_label(format!("See every line for {name}"))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.inspect_candidate(id, name.clone(), 0, window, cx);
                    })),
            );
        }
        row()
            .flex()
            .flex_col()
            .gap_1()
            .child(path_title(edition.path.display().to_string()))
            .child(actions)
            .when(
                edition.state != EditionState::Checked
                    && (edition.has_preview || !edition.results.is_empty()),
                |el| el.child(note("These results are from an earlier check.")),
            )
            .when_some(edition.audio.as_ref(), |el, audio| {
                el.child(note(audio.clone()))
            })
            .when_some(edition.source_summary.as_ref(), |el, summary| {
                el.child(note(summary.clone()))
            })
            .when_some(edition.error.as_ref(), |el, error| el.child(error.clone()))
            .children(
                edition
                    .publications
                    .iter()
                    .filter(|p| p.state != SaveState::Undone)
                    .map(|p| self.publication_row(p, cx)),
            )
            .children(edition.results.iter().map(|result| {
                let ai = (edition.ai).filter(|_| edition.untimed().any(|t| t == result.target));
                let state = match ai {
                    Some(ai) => progress(ai).into(),
                    None => brief(Problem::Result(result.target, result.verdict), result.ai),
                };
                div()
                    .mt_1()
                    .child(format!("{}: {state}", label(result)))
                    .children(result.gaps.iter().map(|gap| note(gap.reason().to_owned())))
                    .child(note(result.detail.clone()))
            }))
    }

    pub(super) fn publication_row(&self, publication: &Publication, cx: &Context<Self>) -> Div {
        let id = publication.id;
        let state = publication.state;
        let refresh = self.workflow().map(|workflow| workflow.refresh);
        let status = match state {
            SaveState::Saved => "Saved in the library",
            SaveState::Unverified => {
                "The saved copy could not be verified. Check the file and its backup"
            }
            SaveState::Exported => "Saved in Reelign’s exports folder",
            SaveState::Blocked => "Not saved",
            SaveState::Interrupted => "Saving was interrupted",
            SaveState::Undone => "Undone",
        };
        let mut line = div().flex().items_center().gap_2().child(
            div()
                .flex_1()
                .min_w_0()
                .child(note(format!("{}: {status}", publication.target.label())))
                .child(path_title(publication.path.display().to_string()))
                .when(publication.has_backup, |el| {
                    el.child(note("Undo restores the previous copy."))
                })
                .when(publication.refreshed, |el| {
                    el.child(note("Plex refresh requested."))
                })
                .when(publication.needs_refresh && refresh == Some(false), |el| {
                    el.child(note("Enable refresh in Settings to retry."))
                })
                .when_some(publication.detail.as_ref(), |el, detail| {
                    el.child(note(detail.clone()))
                }),
        );
        // This button can go away at any time. Nothing may take its place under the pointer.
        if publication.needs_refresh && refresh == Some(true) {
            line = line.child(self.folder_action(
                secondary(("retry-refresh", id as usize), "Retry Plex refresh").aria_label(
                    format!(
                        "Retry Plex refresh without saving {} again",
                        publication.path.display()
                    ),
                ),
                cx,
                move |view, window, cx| {
                    window.focus(&view.focus, cx);
                    view.send(Command::RetryRefresh(id), cx);
                },
            ));
        }
        if matches!(
            state,
            SaveState::Interrupted | SaveState::Saved | SaveState::Unverified | SaveState::Exported
        ) {
            let interrupted = state == SaveState::Interrupted;
            let action = if interrupted { "Check" } else { "Undo" };
            line = line.child(self.folder_action(
                secondary(("publication", id as usize), action).aria_label(format!(
                    "{action} {} · {}",
                    publication.target.label(),
                    publication.path.display()
                )),
                cx,
                move |view, window, cx| {
                    window.focus(&view.focus, cx);
                    view.send(
                        if interrupted {
                            Command::Recover(id)
                        } else {
                            Command::Undo(vec![id])
                        },
                        cx,
                    )
                },
            ));
        }
        line
    }
}

pub(super) fn panel() -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .px_8()
        .py_2()
        .flex_shrink_0()
        .border_b_1()
        .border_color(rgb(LINE))
}

pub(super) fn row() -> Div {
    div()
        .w_full()
        .px_8()
        .py_3()
        .border_b_1()
        .border_color(rgb(LINE))
}

pub(super) fn note(text: impl IntoElement) -> Div {
    div().text_sm().text_color(rgb(SOFT)).child(text)
}

pub(super) fn path_title(path: String) -> Div {
    div()
        .truncate()
        .text_ellipsis_middle()
        .font_weight(FontWeight::SEMIBOLD)
        .child(path)
}
