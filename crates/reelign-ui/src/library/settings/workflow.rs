use gpui::{Context, Div, FontWeight, Role, Stateful, div, prelude::*, rgb};
use reelign_app::{
    PAUSE_BEFORE_CHANGING_SOURCES, ProviderKey, ProviderKeys, SavePreference, SettingsSnapshot,
    SourceChoices,
};

use super::{Library, Settings, WorkflowEdit, alert};
use crate::theme::{LINE, PAPER, SOFT, TODO, secondary, soft};

fn options() -> Div {
    div().flex().flex_col().gap_2()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Provider {
    OpenSubtitles,
    SubDL,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::OpenSubtitles => "OpenSubtitles",
            Self::SubDL => "SubDL",
        }
    }

    fn selected(self, choices: SourceChoices) -> bool {
        match self {
            Self::OpenSubtitles => choices.opensubtitles,
            Self::SubDL => choices.subdl,
        }
    }

    fn key_status(self, edit: &WorkflowEdit) -> (bool, bool) {
        match self {
            Self::OpenSubtitles => (
                edit.saved.keys.opensubtitles,
                edit.keys.opensubtitles.is_some(),
            ),
            Self::SubDL => (edit.saved.keys.subdl, edit.keys.subdl.is_some()),
        }
    }

    fn enabled(self, choices: &mut SourceChoices) -> &mut bool {
        match self {
            Self::OpenSubtitles => &mut choices.opensubtitles,
            Self::SubDL => &mut choices.subdl,
        }
    }

    fn key<T>(self, keys: &mut ProviderKeys<T>) -> &mut T {
        match self {
            Self::OpenSubtitles => &mut keys.opensubtitles,
            Self::SubDL => &mut keys.subdl,
        }
    }
}

impl WorkflowEdit {
    pub(super) fn new(saved: SettingsSnapshot) -> Self {
        Self {
            saved,
            draft: saved,
            keys: ProviderKeys::default(),
            paste_error: None,
        }
    }

    pub(super) fn sources_changed(&self) -> bool {
        self.draft.sources != self.saved.sources
            || self.keys.opensubtitles.is_some()
            || self.keys.subdl.is_some()
    }

    pub(super) fn changed(&self) -> bool {
        self.draft.workflow != self.saved.workflow || self.sources_changed()
    }

    pub(super) fn missing_key(&self) -> Option<&'static str> {
        let draft = self.draft.sources?;
        let saved = self.saved.sources?;
        let missing = |provider: Provider| {
            provider.selected(draft)
                && !provider.selected(saved)
                && provider.key_status(self) == (false, false)
        };
        if missing(Provider::OpenSubtitles) {
            Some("Paste an OpenSubtitles API key or turn off OpenSubtitles.")
        } else if missing(Provider::SubDL) {
            Some("Paste a SubDL API key or turn off SubDL.")
        } else {
            None
        }
    }

    fn sources(&self, active: bool, cx: &Context<Library>) -> Div {
        let Some(choices) = self.draft.sources else {
            return options().child(alert(
                "Check the format and owner-only permissions of sources.json, then reopen Settings. Saving, review and refresh preferences are still available.",
            ));
        };
        if active {
            return options()
                .child(if choices.library {
                    "Online library search is on."
                } else {
                    "Online library search is off."
                })
                .child(soft(PAUSE_BEFORE_CHANGING_SOURCES));
        }
        let search = "Includes configured Plex folders. Providers receive titles and languages and may use your quota.";
        options()
            .child(choice(
                "Search online during library checks",
                choices.library,
                Role::CheckBox,
                |settings| {
                    if let Some(sources) = &mut settings.sources {
                        sources.library = !sources.library;
                    }
                },
                cx,
            ))
            .child(soft(search))
            .when(
                choices.library && !choices.opensubtitles && !choices.subdl && !self.saved.plex,
                |row| {
                    row.child(alert(
                        "Checks will stay local until you enable a provider or configure Plex.",
                    ))
                },
            )
            .child(self.provider(Provider::OpenSubtitles, choices, cx))
            .child(self.provider(Provider::SubDL, choices, cx))
            .children(self.missing_key().map(alert))
            .child(soft(
                "Paste a key to add or replace it on Save. Keys stay in owner-only files.",
            ))
    }

    pub(super) fn sections(&self, active: bool, cx: &Context<Library>) -> [Div; 3] {
        let toggle = |label, field: fn(&mut reelign_app::WorkflowSettings) -> &mut bool| {
            let mut draft = self.draft.workflow;
            choice(
                label,
                *field(&mut draft),
                Role::CheckBox,
                move |settings| {
                    let selected = field(&mut settings.workflow);
                    *selected = !*selected;
                },
                cx,
            )
        };
        let saving = options()
            .children(
                [
                    (SavePreference::BesideVideo, "Save beside the video"),
                    (
                        SavePreference::Alternate,
                        "Keep an alternate beside the subtitle",
                    ),
                    (
                        SavePreference::Replace,
                        "Prefer replacement when reviewing a saved copy",
                    ),
                    (SavePreference::Export, "Export a local copy"),
                ]
                .map(|(value, label)| {
                    choice(
                        label,
                        self.draft.workflow.destination == value,
                        Role::RadioButton,
                        move |settings| settings.workflow.destination = value,
                        cx,
                    )
                }),
            )
            .child(soft(
                "Alternates of downloads go beside the video. Replace only from the file review, with a backup.",
            ));
        let automation = options()
            .child(toggle("Prepare a single clear match automatically", |s| {
                &mut s.prepare
            }))
            .child(soft(
                "Shows the proposed action for review. You still confirm each save.",
            ))
            .child(toggle("Refresh the exact Plex item after saving", |s| {
                &mut s.refresh
            }))
            .child(soft(
                "Requires a verified item in a configured Plex folder.",
            ));
        [self.sources(active, cx), saving, automation]
    }

    fn provider(
        &self,
        provider: Provider,
        choices: SourceChoices,
        cx: &Context<Library>,
    ) -> Stateful<Div> {
        let name = provider.name();
        let toggle = choice(
            name,
            provider.selected(choices),
            Role::CheckBox,
            move |settings| {
                if let Some(sources) = &mut settings.sources {
                    let selected = provider.enabled(sources);
                    *selected = !*selected;
                }
            },
            cx,
        );
        let (stored, staged) = provider.key_status(self);
        let status = if staged {
            "•••• New key"
        } else if stored {
            "Key saved"
        } else {
            "No key"
        };
        let row = div()
            .flex()
            .items_center()
            .gap_2()
            .child(toggle.flex_1())
            .child(div().text_color(rgb(SOFT)).child(status))
            .child(
                secondary(("paste-key", provider as usize), "Paste key")
                    .aria_label(format!("Paste {name} API key"))
                    .aria_description(status)
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let Some(editor) = view.settings.as_mut().and_then(Settings::editor_mut)
                        else {
                            return;
                        };
                        if editor.saving.is_some() || view.shelf.catalog.active {
                            return;
                        }
                        let Some(edit) = &mut editor.workflow else {
                            return;
                        };
                        let text = cx
                            .read_from_clipboard()
                            .and_then(|item| item.text())
                            .unwrap_or_default();
                        let result = ProviderKey::parse(text);
                        edit.paste_error = result
                            .as_ref()
                            .err()
                            .map(|error| (provider, format!("{name}. {error}")));
                        *provider.key(&mut edit.keys) = result.ok();
                        editor.error = None;
                        cx.notify();
                    })),
            );
        let error = self
            .paste_error
            .as_ref()
            .filter(|(field, _)| *field == provider);
        div()
            .id(("provider", provider as usize))
            .child(row)
            .children(error.map(|(_, message)| alert(message)))
    }
}

fn choice(
    label: &'static str,
    active: bool,
    role: Role,
    edit: impl Fn(&mut SettingsSnapshot) + 'static,
    cx: &Context<Library>,
) -> Stateful<Div> {
    div()
        .id(label)
        .role(role)
        .aria_label(label)
        .aria_toggled(active.into())
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .flex()
        .items_center()
        .gap_2()
        .py_1()
        .px_2()
        .border_1()
        .border_color(rgb(LINE))
        .rounded_md()
        .hover(|el| el.bg(rgb(LINE)))
        .focus_visible(|el| el.border_color(rgb(TODO)))
        .child(
            div()
                .size_4()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(PAPER))
                .border_1()
                .border_color(rgb(if active { TODO } else { SOFT }))
                .when(role == Role::RadioButton, |el| el.rounded_full())
                .when(active, |el| {
                    el.bg(rgb(TODO)).child(if role == Role::RadioButton {
                        "●"
                    } else {
                        "✓"
                    })
                }),
        )
        .child(label)
        .on_click(cx.listener(move |view, _, _, cx| {
            if let Some(editor) = view.settings.as_mut().and_then(Settings::editor_mut)
                && editor.saving.is_none()
                && let Some(workflow) = &mut editor.workflow
            {
                let mut draft = workflow.draft;
                edit(&mut draft);
                // The worker can start between rendering a source control and its click.
                if view.shelf.catalog.active && draft.sources != workflow.draft.sources {
                    return;
                }
                workflow.draft = draft;
                editor.error = None;
                cx.notify();
            }
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_providers_require_their_own_stored_or_pasted_key() -> Result<(), reelign_app::Error> {
        let mut saved = SettingsSnapshot::default();
        saved.sources = Some(SourceChoices::default());
        let mut edit = WorkflowEdit::new(saved);
        assert_eq!(edit.missing_key(), None);
        edit.draft.sources = Some(SourceChoices {
            opensubtitles: true,
            subdl: true,
            library: true,
        });
        assert!(
            edit.missing_key()
                .is_some_and(|msg| msg.contains("OpenSubtitles"))
        );
        edit.keys.opensubtitles = Some(ProviderKey::parse("open".into())?);
        assert!(edit.missing_key().is_some_and(|msg| msg.contains("SubDL")));
        edit.keys.subdl = Some(ProviderKey::parse("subdl".into())?);
        assert_eq!(edit.missing_key(), None);

        saved.keys.subdl = true;
        let mut stored = WorkflowEdit::new(saved);
        stored.draft.sources = edit.draft.sources;
        assert!(
            stored
                .missing_key()
                .is_some_and(|msg| msg.contains("OpenSubtitles"))
        );
        stored.draft.sources = Some(SourceChoices {
            subdl: true,
            ..SourceChoices::default()
        });
        assert_eq!(stored.missing_key(), None);
        Ok(())
    }

    #[test]
    fn missing_existing_key_does_not_block_local_changes_or_opt_out() {
        let mut saved = SettingsSnapshot::default();
        saved.sources = Some(SourceChoices {
            opensubtitles: true,
            subdl: true,
            library: true,
        });
        let mut edit = WorkflowEdit::new(saved);
        edit.draft.workflow.destination = SavePreference::Export;
        assert!(edit.changed() && !edit.sources_changed());
        assert_eq!(edit.missing_key(), None);
        edit.draft.sources = Some(SourceChoices::default());
        assert!(edit.sources_changed());
        assert_eq!(edit.missing_key(), None);
    }
}
