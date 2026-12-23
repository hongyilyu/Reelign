use gpui::{Context, Div, ListState, Role, Task, Window, div, list, prelude::*};
use reelign_app::{Approval, Command, Cue, Edition, Fix, Preview, Proposal, Save, Target};

use super::{
    Library,
    comparison::{cue_row, interval},
    details::{Page, note, panel, path_title, row},
};
use crate::theme::{primary, secondary};

pub(super) enum Inspector {
    Loading {
        _task: Task<()>,
    },
    Message(String),
    Ready {
        name: String,
        files: Vec<Preview>,
        current: usize,
        target: Option<Target>,
        confirm: Option<Save>,
    },
}

impl Library {
    pub(super) fn inspect_edition(
        &mut self,
        id: i64,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let response = self.backend.inspect(id);
        let task = cx.spawn(async move |this, cx| {
            let result = response.await;
            let _ = this.update(cx, |view, cx| {
                let Page::Inspect {
                    rows, inspector, ..
                } = &mut view.page
                else {
                    return;
                };
                *inspector = match result.map(|inspection| inspection.files) {
                    Ok(files) => {
                        rows.reset(files[0].cues.len() + 1);
                        Inspector::Ready {
                            name,
                            files,
                            current: 0,
                            target: None,
                            confirm: None,
                        }
                    }
                    Err(error) => Inspector::Message(error.to_string()),
                };
                cx.notify();
            });
        });
        self.open_inspector(id, Inspector::Loading { _task: task }, window, cx);
    }

    pub(super) fn inspect_content(
        &self,
        id: i64,
        rows: &ListState,
        inspector: &Inspector,
        cx: &Context<Self>,
    ) -> Div {
        let body = div().flex().flex_col().flex_1().min_h_0();
        let Inspector::Ready {
            name,
            files,
            current,
            target,
            confirm,
        } = inspector
        else {
            let title = self.title_bar("Subtitle files".into(), cx);
            let message = div().px_8().py_4().child(match inspector {
                Inspector::Message(error) => error.clone(),
                _ => "Loading the lines…".into(),
            });
            return body.child(panel().child(title)).child(message);
        };
        let mut title = self.title_bar(name.clone(), cx).child(note(format!(
            "File {} of {}",
            current + 1,
            files.len()
        )));
        if files.len() > 1 {
            title = title.child(
                secondary("next-candidate", "Next file")
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _, _, cx| {
                        if let Page::Inspect {
                            rows,
                            inspector:
                                Inspector::Ready {
                                    files,
                                    current,
                                    target,
                                    confirm,
                                    ..
                                },
                            ..
                        } = &mut view.page
                        {
                            *confirm = None;
                            *target = None;
                            *current = (*current + 1) % files.len();
                            rows.reset(files[*current].cues.len() + 1);
                            cx.notify();
                        }
                    })),
            );
        }
        let file = &files[*current];
        let mut header = panel().child(title).child(path_title(file.source.clone()));
        if let Some((_, edition)) = self.shelf.find(id) {
            let selected = match self.shelf.catalog.targets.as_slice() {
                [only] if file.tagged_for(&edition.path, *only) => Some(*only),
                targets => target.filter(|target| {
                    targets.contains(target) && file.supports_target(&edition.path, *target)
                }),
            };
            if let Some(recent) = edition
                .publications
                .iter()
                .find(|p| Some(p.target) == selected)
            {
                header = header.child(self.publication_row(recent, cx));
            }
            let description = match file.proposal {
                _ if file.approval.is_none()
                    && !matches!(file.proposal, Proposal::Inspect | Proposal::InSync) =>
                {
                    "To save from here, check this file again."
                }
                Proposal::Inspect => "Open the video to work with this file.",
                Proposal::InSync => "Already in sync. No copy needed.",
                Proposal::Unchanged => "Fits as it is. Saving copies it next to the video.",
                Proposal::Sections => {
                    "Check the lines around each cut before saving these estimated shifts."
                }
                Proposal::Offset => "Saving shifts every line by the same amount.",
                Proposal::Drift => "Saving corrects the speed of every line.",
            };
            header = header.child(note(description));
            if file.approval.is_some() && selected.is_none() {
                let mut choices = div()
                    .id("target-choices")
                    .track_focus(&self.review_focus)
                    .role(Role::Group)
                    .aria_label("Choose the subtitle language")
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child("Choose the subtitle language");
                for &choice in &self.shelf.catalog.targets {
                    if !file.supports_target(&edition.path, choice) {
                        continue;
                    }
                    choices = choices.child(
                        self.action(
                            secondary(("save-target", choice as usize), choice.label())
                                .aria_label(format!("Save as {}", choice.label())),
                            cx,
                            move |view, window, cx| {
                                window.focus(&view.review_focus, cx);
                                if let Page::Inspect {
                                    inspector: Inspector::Ready { target, .. },
                                    ..
                                } = &mut view.page
                                {
                                    *target = Some(choice);
                                }
                            },
                        ),
                    );
                }
                header = header.child(choices);
            }
            if let (Some(approval), Some(target)) = (file.approval, selected) {
                header =
                    header.child(self.save_controls(file, edition, target, approval, *confirm, cx));
            }
        }
        body.child(header).child(
            list(
                rows.clone(),
                cx.processor(|view, index: usize, _, _| {
                    let Page::Inspect {
                        inspector: Inspector::Ready { files, current, .. },
                        ..
                    } = &view.page
                    else {
                        return div().into_any_element();
                    };
                    let file = &files[*current];
                    if index == 0 {
                        return row()
                            .child(file.detail.clone())
                            .child(note(format!("{} lines", file.cues.len())))
                            .into_any_element();
                    }
                    let line = &file.cues[index - 1];
                    let cue = Cue {
                        timing: line.original.clone(),
                        text: line.text.clone(),
                    };
                    let proposed = line
                        .proposed
                        .as_ref()
                        .map(|time| interval(time.start, time.end));
                    row()
                        .child(cue_row(index - 1, &cue, proposed))
                        .into_any_element()
                }),
            )
            .flex_1()
            .min_h_0()
            .w_full(),
        )
    }

    fn save_controls(
        &self,
        file: &Preview,
        edition: &Edition,
        target: Target,
        approval: Approval,
        confirm: Option<Save>,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        let mut controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(target.label());
        let group = div()
            .id("save-controls")
            .track_focus(&self.review_focus)
            .role(Role::Group);
        if let Some(save) = confirm {
            let (label, destination) = match save {
                Save::Export => ("Save the copy", "Reelign’s exports folder".to_string()),
                Save::Replace(_) => (
                    "Back up and replace",
                    target.sidecar_path(&edition.path).display().to_string(),
                ),
                Save::BesideVideo => (
                    "Save the copy",
                    target.sidecar_path(&edition.path).display().to_string(),
                ),
            };
            let publish = self.folder_action(
                primary("confirm-save", label),
                cx,
                move |view, window, cx| {
                    window.focus(&view.focus, cx);
                    if let Page::Inspect {
                        inspector: Inspector::Ready { confirm, .. },
                        ..
                    } = &mut view.page
                    {
                        *confirm = None;
                    }
                    view.send(
                        Command::Publish(vec![Fix {
                            approval,
                            target,
                            save,
                            shift_ms: 0,
                        }]),
                        cx,
                    );
                },
            );
            return group
                .aria_label(format!("Confirm {} · {destination}", target.label()))
                .child(path_title(destination))
                .child(
                    controls
                        .child(note("Check the video, language and times."))
                        .child(publish)
                        .child(self.review_button("Cancel", None, cx)),
                );
        }
        if self.shelf.catalog.targets.len() > 1 {
            controls = controls.child(self.action(
                secondary("change-target", "Change language"),
                cx,
                |view, window, cx| {
                    window.focus(&view.review_focus, cx);
                    if let Page::Inspect {
                        inspector: Inspector::Ready { target, .. },
                        ..
                    } = &mut view.page
                    {
                        *target = None;
                    }
                },
            ));
        }
        if file.proposal == Proposal::Sections {
            controls = controls.child(note("Estimated cuts can only go to the exports folder."));
        } else if file.occupies_destination(&edition.path, target) {
            controls = controls.child(note("Your own file already uses this name."));
        } else {
            let previous = edition
                .publications
                .iter()
                .find(|p| p.can_replace(&edition.path, target));
            controls = controls.child(match previous {
                Some(p) => {
                    self.review_button("Replace the saved copy", Some(Save::Replace(p.id)), cx)
                }
                None => self.review_button("Save next to the video", Some(Save::BesideVideo), cx),
            });
        }
        group
            .aria_label(format!("Review {} subtitle", target.label()))
            .child(controls.child(self.review_button("Save to exports", Some(Save::Export), cx)))
    }

    fn review_button(
        &self,
        label: &'static str,
        save: Option<Save>,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        self.action(secondary(label, label), cx, move |view, window, cx| {
            window.focus(&view.review_focus, cx);
            if let Page::Inspect {
                inspector: Inspector::Ready { confirm, .. },
                ..
            } = &mut view.page
            {
                *confirm = save;
            }
        })
    }
}
