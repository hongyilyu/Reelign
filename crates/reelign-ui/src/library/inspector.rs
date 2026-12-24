use std::path::Path;

use gpui::{Context, Div, ListState, Role, Task, Window, div, list, prelude::*};
use reelign_app::{
    Approval, Command, Cue, Edition, Fix, Inspection, Place, Preview, Proposal, Save,
    SavePreference, Target, WorkflowSettings,
};

use super::{
    Library,
    comparison::{cue_row, highlight_dispute, interval},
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
        inspection: Inspection,
        current: usize,
        target: Option<Target>,
        confirm: Option<Save>,
    },
}

struct Selection<'a> {
    file: &'a Preview,
    target: Target,
    approval: Approval,
}

fn show_lines(rows: &ListState, file: &Preview) {
    rows.reset(file.cues.len() + 1);
    if let Some(line) = file.disputed_line() {
        rows.scroll_to(gpui::ListOffset {
            item_ix: line,
            ..Default::default()
        });
    }
}

/// The ways to save a file. `alternate` is the path of a copy beside it.
fn options(
    proposal: Proposal,
    alternate: &Path,
    edition: &Edition,
    target: Target,
    preferred: SavePreference,
) -> Vec<(&'static str, Save)> {
    let prior = |path: &Path| {
        let mut copies = edition.publications.iter();
        copies.find(|p| p.replaces(path, target)).map(|p| p.id)
    };
    let second = target.alternate_path(&edition.path);
    let place = edition.place(target);
    let beside = prior(&target.sidecar_path(&edition.path)).or_else(|| prior(&second));
    let mut actions = choices(
        proposal,
        beside.is_none() && place == Place::Exports,
        beside,
        prior(alternate),
        preferred,
    );
    // Beside the video, an alternate has the second name too. Offer each path once, and only
    // if it is free.
    actions.dedup_by_key(|(_, action)| *action);
    let gone = edition.outcome(target).is_none_or(|result| result.taken[1]);
    let hidden = match place {
        _ if alternate != second => None,
        Place::Second(_) if beside.is_some() => None,
        Place::Second(_) if preferred == SavePreference::Alternate => Some(Save::BesideVideo),
        Place::Usual(_) if !gone => None,
        _ => Some(Save::Alternate),
    };
    actions.retain(|(_, action)| Some(*action) != hidden);
    actions
}

fn choices(
    proposal: Proposal,
    occupied: bool,
    primary: Option<i64>,
    alternate: Option<i64>,
    preferred: SavePreference,
) -> Vec<(&'static str, Save)> {
    if matches!(proposal, Proposal::Conflict(_)) {
        return vec![("Review local export", Save::Export)];
    }
    let mut actions = vec![];
    if proposal != Proposal::Sections {
        if !occupied {
            actions.push(match primary {
                Some(id) => ("Replace the saved copy", Save::Replace(id)),
                None => ("Save next to the video", Save::BesideVideo),
            });
        }
        actions.push(match alternate {
            Some(id) => ("Review alternate replacement", Save::Replace(id)),
            None => ("Keep an alternate", Save::Alternate),
        });
    }
    actions.push(("Save to exports", Save::Export));
    actions.sort_by_key(|(_, action)| !preferred_action(preferred, *action));
    actions
}

fn preferred_action(preferred: SavePreference, action: Save) -> bool {
    matches!(
        (preferred, action),
        (SavePreference::BesideVideo, Save::BesideVideo)
            | (SavePreference::Alternate, Save::Alternate)
            | (SavePreference::Export, Save::Export)
            | (SavePreference::Replace, Save::Replace(_))
    )
}

fn prepared(preferred: SavePreference, actions: &[(&str, Save)]) -> Option<Save> {
    let action = actions.first()?.1;
    (preferred_action(preferred, action) && !matches!(action, Save::Replace(_))).then_some(action)
}

impl Library {
    fn prepared_save(&self, files: &[Preview], id: i64) -> Option<Save> {
        let [file] = files else { return None };
        let [target] = self.shelf.catalog.targets.as_slice() else {
            return None;
        };
        let workflow = self.workflow()?;
        if !workflow.prepare
            || !matches!(
                file.proposal,
                Proposal::Unchanged | Proposal::Encoded | Proposal::Offset | Proposal::Drift
            )
        {
            return None;
        }
        file.approval?;
        let (_, edition) = self.shelf.find(id)?;
        // Another file could turn up once the failed part of the check works.
        if !edition.outcome(*target)?.gaps.is_empty() {
            return None;
        }
        if file.languages(&edition.path, &[*target]) != [(*target, true)] {
            return None;
        }
        let preferred = workflow.destination;
        let alternate = file.alternate_path(&edition.path, *target);
        let actions = options(file.proposal, &alternate, edition, *target, preferred);
        prepared(preferred, &actions)
    }

    pub(super) fn inspect_candidate(
        &mut self,
        id: i64,
        name: String,
        current: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let response = self.backend.inspect(id);
        let task = cx.spawn(async move |this, cx| {
            let result = response.await;
            let _ = this.update(cx, |view, cx| {
                let prepared = result
                    .as_ref()
                    .ok()
                    .and_then(|inspection| view.prepared_save(&inspection.files, id));
                let Page::Inspect {
                    rows, inspector, ..
                } = &mut view.page
                else {
                    return;
                };
                *inspector = match result {
                    Ok(inspection) => {
                        let current = current.min(inspection.files.len() - 1);
                        show_lines(rows, &inspection.files[current]);
                        Inspector::Ready {
                            name,
                            inspection,
                            current,
                            target: None,
                            confirm: prepared,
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
            inspection,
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
        let files = &inspection.files;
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
                                    inspection,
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
                            *current = (*current + 1) % inspection.files.len();
                            show_lines(rows, &inspection.files[*current]);
                            cx.notify();
                        }
                    })),
            );
        }
        let file = &files[*current];
        let approval = file.approval.or_else(|| inspection.timing_review(*current));
        let mut header = panel().child(title).child(path_title(file.source.clone()));
        if let Some((_, edition)) = self.shelf.find(id) {
            let targets = &self.shelf.catalog.targets;
            let languages = file.languages(&edition.path, targets);
            let selected = match languages.as_slice() {
                [(only, true)] if targets.len() == 1 => Some(*only),
                _ => target.filter(|target| languages.iter().any(|(t, _)| t == target)),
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
                    && !matches!(
                        file.proposal,
                        Proposal::Inspect | Proposal::InSync | Proposal::Conflict(_)
                    ) =>
                {
                    "To save from here, check this file again."
                }
                Proposal::Conflict(_) if approval.is_some() => {
                    "Check the highlighted line against the video. The proposed times may still be wrong."
                }
                Proposal::Conflict(_) => {
                    "This timing needs review. Recheck the edition and source before exporting."
                }
                Proposal::Inspect => "Open the video to work with this file.",
                Proposal::InSync => "Available for playback. Check the timing before watching.",
                Proposal::Unchanged if file.downloaded() => {
                    "This download needs a file for playback. Copy its text and timing unchanged."
                }
                Proposal::Unchanged => {
                    "Players may not find this subtitle. Copy its text and timing unchanged."
                }
                Proposal::Encoded => {
                    "Some players can’t read the text format of this file. Save a copy that they can read. The words and timing stay the same."
                }
                Proposal::Sections => {
                    "Check the lines around each cut before saving these estimated shifts."
                }
                Proposal::Offset => "Saving shifts every line by the same amount.",
                Proposal::Drift => "Saving corrects the speed of every line.",
                Proposal::Matched => "Saving moves the lines to match the speech.",
            };
            header = header.child(note(description));
            if approval.is_some() && selected.is_none() && languages.is_empty() {
                header = header.child(note(
                    "No compatible target. Check the language and recheck the edition.",
                ));
            } else if approval.is_some() && selected.is_none() {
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
                for (choice, _) in languages {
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
            if let (Some(workflow), Some(approval), Some(target)) =
                (self.workflow(), approval, selected)
            {
                header = header.child(self.save_controls(
                    edition,
                    Selection {
                        file,
                        target,
                        approval,
                    },
                    workflow,
                    *confirm,
                    cx,
                ));
            }
        }
        body.child(header).child(
            list(
                rows.clone(),
                cx.processor(|view, index: usize, _, _| {
                    let Page::Inspect {
                        inspector:
                            Inspector::Ready {
                                inspection,
                                current,
                                ..
                            },
                        ..
                    } = &view.page
                    else {
                        return div().into_any_element();
                    };
                    let file = &inspection.files[*current];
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
                        .when(file.disputed_line() == Some(index), highlight_dispute)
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
        edition: &Edition,
        Selection {
            file,
            target,
            approval,
        }: Selection<'_>,
        workflow: WorkflowSettings,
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
                Save::Export => {
                    let label = if file.disputed_line().is_some() {
                        "Export reviewed timing"
                    } else {
                        "Save the copy"
                    };
                    (label, "Reelign’s exports folder".to_string())
                }
                Save::Replace(id) => {
                    let Some(prior) = edition.publications.iter().find(|p| p.id == id) else {
                        return group
                            .child(note("The saved version changed."))
                            .child(self.review_button("Cancel", None, cx));
                    };
                    ("Back up and replace", prior.path.display().to_string())
                }
                Save::Alternate => (
                    "Save alternate",
                    file.alternate_path(&edition.path, target)
                        .display()
                        .to_string(),
                ),
                Save::BesideVideo => (
                    "Save the copy",
                    match edition.place(target) {
                        Place::Usual(path) | Place::Second(path) => path.display().to_string(),
                        Place::Exports => "Reelign’s exports folder".to_string(),
                    },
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
                .when(workflow.refresh && save != Save::Export, |header| {
                    header.child(note(
                        "Reelign will request a refresh if this check matched a Plex item.",
                    ))
                })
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
        if let Some(line) = file.disputed_line() {
            controls = controls.child(note(format!(
                "Line {line} needs review. Local export only."
            )));
        } else if file.proposal == Proposal::Sections {
            controls = controls.child(note("Estimated cuts can only go to the exports folder."));
        }
        let alternate = file.alternate_path(&edition.path, target);
        let actions = options(
            file.proposal,
            &alternate,
            edition,
            target,
            workflow.destination,
        );
        if workflow.destination == SavePreference::Replace
            && !matches!(file.proposal, Proposal::Sections | Proposal::Conflict(_))
            && !actions
                .iter()
                .any(|(_, save)| matches!(save, Save::Replace(_)))
        {
            controls = controls.child(note(
                "Only a copy saved by Reelign can be replaced. Choose a new destination.",
            ));
        }
        for (label, action) in actions {
            controls = controls.child(self.review_button(label, Some(action), cx));
        }
        group
            .aria_label(format!("Review {} subtitle", target.label()))
            .child(controls)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_requires_review_and_estimates_can_only_be_exported() {
        let preference = SavePreference::Replace;
        for (primary, alternate, id) in [(Some(5), None, 5), (None, Some(6), 6)] {
            let actions = choices(Proposal::Offset, false, primary, alternate, preference);
            assert_eq!(actions[0].1, Save::Replace(id));
            assert_eq!(prepared(preference, &actions), None);
        }
        let sections = choices(Proposal::Sections, false, Some(5), Some(6), preference);
        assert_eq!(sections, vec![("Save to exports", Save::Export)]);
        let occupied = choices(
            Proposal::Unchanged,
            true,
            None,
            None,
            SavePreference::BesideVideo,
        );
        assert_eq!(prepared(SavePreference::BesideVideo, &occupied), None);
        assert_eq!(
            prepared(SavePreference::Alternate, &occupied),
            Some(Save::Alternate)
        );
        assert_eq!(prepared(preference, &occupied), None);
    }

    #[test]
    fn each_path_is_offered_once_and_a_saved_copy_only_for_replacement() {
        use reelign_app::{Publication, SaveState, Verdict};
        let mut edition = crate::library::shelf::tests::edition(1, Verdict::InSync);
        edition.path = "/films/Moon.mkv".into();
        let usual = Path::new("/films/Moon.en.srt");
        let second = Path::new("/films/Moon.reelign.en.srt");
        let elsewhere = Path::new("/films/Subs/Moon.reelign.en.srt");
        let offered = |edition: &Edition, alternate, preferred| {
            let actions = options(
                Proposal::Offset,
                alternate,
                edition,
                Target::English,
                preferred,
            );
            actions
                .into_iter()
                .map(|(_, save)| save)
                .collect::<Vec<_>>()
        };
        use Save::{Alternate, BesideVideo, Export, Replace};
        let beside = SavePreference::BesideVideo;
        for (taken, alternate, preferred, expected) in [
            (
                [false; 2],
                second,
                beside,
                &[BesideVideo, Alternate, Export][..],
            ),
            ([true, false], second, beside, &[BesideVideo, Export]),
            (
                [true, false],
                second,
                SavePreference::Alternate,
                &[Alternate, Export],
            ),
            (
                [true, false],
                elsewhere,
                beside,
                &[BesideVideo, Alternate, Export],
            ),
            ([false, true], second, beside, &[BesideVideo, Export]),
            ([true; 2], second, beside, &[Export]),
            ([true; 2], elsewhere, beside, &[Alternate, Export]),
        ] {
            edition.results[0].taken = taken;
            assert_eq!(
                offered(&edition, alternate, preferred),
                expected,
                "{taken:?}"
            );
        }
        for (path, taken, alternate, expected) in [
            (second, [true, false], second, &[Replace(7), Export][..]),
            (
                second,
                [true, false],
                elsewhere,
                &[Replace(7), Alternate, Export],
            ),
            (usual, [false; 2], second, &[Replace(7), Alternate, Export]),
            (usual, [false, true], second, &[Replace(7), Export]),
        ] {
            edition.results[0].taken = taken;
            edition.publications = vec![Publication {
                id: 7,
                target: Target::English,
                path: path.into(),
                state: SaveState::Saved,
                detail: None,
                needs_refresh: false,
                refreshed: false,
                has_backup: false,
            }];
            assert_eq!(offered(&edition, alternate, beside), expected, "{path:?}");
        }
    }
}
