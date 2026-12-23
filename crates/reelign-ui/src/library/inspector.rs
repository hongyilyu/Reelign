use gpui::{Context, Div, Role, Task, Window, div, list, prelude::*, rgb};
use reelign_app::{Approval, Command, Cue, Edition, Preview, Proposal, Save, Target};

use super::{
    Library, WARNING,
    browser::{Route, note, panel, path_title, row},
    button,
    comparison::{cue_row, interval},
    secondary_button,
};

pub(super) enum Inspector {
    Loading {
        _task: Task<()>,
    },
    Message(String),
    Ready {
        name: String,
        files: Vec<Preview>,
        current: usize,
        id: i64,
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
                let page = &mut view.browser.current;
                let Route::Inspect(state) = &mut page.route else {
                    return;
                };
                *state = match result {
                    Ok(files) => {
                        page.rows.reset(files[0].cues.len() + 1);
                        Inspector::Ready {
                            name,
                            files,
                            current: 0,
                            id,
                            target: None,
                            confirm: None,
                        }
                    }
                    Err(error) => Inspector::Message(error.to_string()),
                };
                cx.notify();
            });
        });
        self.open(
            Route::Inspect(Inspector::Loading { _task: task }),
            window,
            cx,
        );
    }

    pub(super) fn inspect_content(&self, inspector: &Inspector, cx: &Context<Self>) -> Div {
        let body = div().flex().flex_col().flex_1().min_h_0();
        let Inspector::Ready {
            name,
            files,
            current,
            id,
            target,
            confirm,
        } = inspector
        else {
            let title = self.title_bar("Subtitle candidates".into(), cx);
            let message = div().p_4();
            let message = if let Inspector::Message(error) = inspector {
                message.text_color(rgb(WARNING)).child(error.clone())
            } else {
                message.child("Loading cues…")
            };
            return body.child(panel().child(title)).child(message);
        };
        let mut title = self.title_bar(name.clone(), cx).child(note(format!(
            "Candidate {} of {}",
            current + 1,
            files.len()
        )));
        if files.len() > 1 {
            title = title.child(
                secondary_button("next-candidate", "Next candidate")
                    .py_1()
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _, _, cx| {
                        let page = &mut view.browser.current;
                        if let Route::Inspect(Inspector::Ready {
                            files,
                            current,
                            target,
                            confirm,
                            ..
                        }) = &mut page.route
                        {
                            *confirm = None;
                            *target = None;
                            *current = (*current + 1) % files.len();
                            page.rows.reset(files[*current].cues.len() + 1);
                            cx.notify();
                        }
                    })),
            );
        }
        let file = &files[*current];
        let mut header = panel().child(title).child(path_title(file.source.clone()));
        let edition = self
            .catalog
            .items
            .iter()
            .flat_map(|item| &item.editions)
            .find(|e| e.id == *id);
        if let Some(edition) = edition {
            let selected = match self.catalog.targets.as_slice() {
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
                    "Inspection only. Verify the edition and recheck all sources before saving."
                }
                Proposal::Inspect => {
                    "Inspection only. Open the video to review other timing options."
                }
                Proposal::InSync => "Already playable at the proposed times. No copy needed.",
                Proposal::Unchanged => "Copy original timing and text",
                Proposal::Sections => "Review each section before saving these estimated shifts",
                Proposal::Offset => "Save with the displayed delay",
                Proposal::Drift => "Save with the displayed speed correction",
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
                for &choice in &self.catalog.targets {
                    if !file.supports_target(&edition.path, choice) {
                        continue;
                    }
                    choices = choices.child(
                        self.action(
                            secondary_button(("save-target", choice as usize), choice.label())
                                .py_1()
                                .aria_label(format!("Save as {}", choice.label())),
                            cx,
                            move |view, window, cx| {
                                window.focus(&view.review_focus, cx);
                                if let Route::Inspect(Inspector::Ready { target, .. }) =
                                    &mut view.browser.current.route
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
                self.browser.current.rows.clone(),
                cx.processor(|view, index: usize, _, _| {
                    let Route::Inspect(Inspector::Ready { files, current, .. }) =
                        &view.browser.current.route
                    else {
                        return div().into_any_element();
                    };
                    let file = &files[*current];
                    if index == 0 {
                        return row()
                            .child(file.detail.clone())
                            .child(note(format!("{} cues", file.cues.len())))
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
                Save::Export => (
                    "Confirm local export",
                    "Reelign’s local exports folder".to_string(),
                ),
                Save::Replace(_) => (
                    "Back up and replace",
                    target.sidecar_path(&edition.path).display().to_string(),
                ),
                Save::BesideVideo => (
                    "Save reviewed copy",
                    target.sidecar_path(&edition.path).display().to_string(),
                ),
            };
            let publish = self.folder_action(
                button("confirm-save", label).py_1(),
                cx,
                move |view, window, cx| {
                    window.focus(&view.focus, cx);
                    if let Route::Inspect(Inspector::Ready { confirm, .. }) =
                        &mut view.browser.current.route
                    {
                        *confirm = None;
                    }
                    view.send(
                        Command::Publish {
                            approval,
                            target,
                            save,
                        },
                        cx,
                    );
                },
            );
            return group
                .aria_label(format!("Confirm {} · {destination}", target.label()))
                .child(path_title(destination))
                .child(
                    controls
                        .child(note("Confirm edition, language and cue times"))
                        .child(publish)
                        .child(self.review_button("Cancel", None, cx)),
                );
        }
        if self.catalog.targets.len() > 1 {
            controls = controls.child(self.action(
                secondary_button("change-target", "Change target").py_1(),
                cx,
                |view, window, cx| {
                    window.focus(&view.review_focus, cx);
                    if let Route::Inspect(Inspector::Ready { target, .. }) =
                        &mut view.browser.current.route
                    {
                        *target = None;
                    }
                },
            ));
        }
        if file.proposal == Proposal::Sections {
            controls = controls.child(note("Section estimates can only be exported locally."));
        } else if file.occupies_destination(&edition.path, target) {
            controls = controls.child(note("The original already uses this name."));
        } else {
            let previous = edition
                .publications
                .iter()
                .find(|p| p.can_replace(&edition.path, target));
            controls = controls.child(match previous {
                Some(p) => self.review_button("Review replacement", Some(Save::Replace(p.id)), cx),
                None => self.review_button("Review save", Some(Save::BesideVideo), cx),
            });
        }
        group
            .aria_label(format!("Review {} subtitle", target.label()))
            .child(controls.child(self.review_button("Export locally", Some(Save::Export), cx)))
    }

    fn review_button(
        &self,
        label: &'static str,
        save: Option<Save>,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        self.action(
            secondary_button(label, label).py_1(),
            cx,
            move |view, window, cx| {
                window.focus(&view.review_focus, cx);
                if let Route::Inspect(Inspector::Ready { confirm, .. }) =
                    &mut view.browser.current.route
                {
                    *confirm = save;
                }
            },
        )
    }
}
