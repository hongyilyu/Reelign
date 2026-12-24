use gpui::{Context, Div, FontWeight, Role, Stateful, Window, div, prelude::*, rgb};
use reelign_app::{
    PAUSE_BEFORE_CHANGING_SOURCES, ProviderKey, ProviderKeys, SavePreference, SettingsSnapshot,
};

use super::{Editor, Library, MEMORY, Settings, WorkflowEdit, alert};
use crate::theme::{LINE, PAPER, SOFT, TODO, secondary, soft};

fn options() -> Div {
    div().flex().flex_col().gap_2()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Provider {
    OpenSubtitles,
    SubDL,
    OpenAI,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::OpenSubtitles => "OpenSubtitles",
            Self::SubDL => "SubDL",
            Self::OpenAI => "OpenAI",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::OpenAI => "Try AI when a check can’t fix the timing",
            _ => self.name(),
        }
    }

    fn selected(self, mut settings: SettingsSnapshot) -> bool {
        self.enabled(&mut settings).is_some_and(|on| *on)
    }

    fn key_status(self, edit: &WorkflowEdit) -> (bool, bool) {
        match self {
            Self::OpenSubtitles => (
                edit.saved.keys.opensubtitles,
                edit.keys.opensubtitles.is_some(),
            ),
            Self::SubDL => (edit.saved.keys.subdl, edit.keys.subdl.is_some()),
            Self::OpenAI => (edit.saved.keys.openai, edit.keys.openai.is_some()),
        }
    }

    /// Missing while the file that holds the choice cannot be read.
    fn enabled(self, settings: &mut SettingsSnapshot) -> Option<&mut bool> {
        match self {
            Self::OpenSubtitles => settings.sources.as_mut().map(|s| &mut s.opensubtitles),
            Self::SubDL => settings.sources.as_mut().map(|s| &mut s.subdl),
            Self::OpenAI => Some(&mut settings.workflow.ai),
        }
    }

    fn key<T>(self, keys: &mut ProviderKeys<T>) -> &mut T {
        match self {
            Self::OpenSubtitles => &mut keys.opensubtitles,
            Self::SubDL => &mut keys.subdl,
            Self::OpenAI => &mut keys.openai,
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
        self.draft.workflow != self.saved.workflow
            || self.keys.openai.is_some()
            || self.sources_changed()
    }

    pub(super) fn missing_key(&self) -> Option<&'static str> {
        let mut providers =
            [Provider::OpenSubtitles, Provider::SubDL, Provider::OpenAI].into_iter();
        providers.find_map(|provider| self.needs_key(provider))
    }

    fn needs_key(&self, provider: Provider) -> Option<&'static str> {
        let missing = provider.selected(self.draft)
            && !provider.selected(self.saved)
            && provider.key_status(self) == (false, false);
        missing.then_some(match provider {
            Provider::OpenSubtitles => "Paste an OpenSubtitles API key or turn off OpenSubtitles.",
            Provider::SubDL => "Paste a SubDL API key or turn off SubDL.",
            Provider::OpenAI => "Paste an OpenAI API key or turn off AI timing.",
        })
    }

    fn sources(&self, checking: bool, cx: &Context<Library>) -> Div {
        let Some(choices) = self.draft.sources else {
            return options().child(alert(
                "Check the format and owner-only permissions of sources.json, then reopen Settings. Saving, review and refresh preferences are still available.",
            ));
        };
        if checking {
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
            .child(self.provider(Provider::OpenSubtitles, cx))
            .child(self.provider(Provider::SubDL, cx))
            .children(
                (self.needs_key(Provider::OpenSubtitles))
                    .or_else(|| self.needs_key(Provider::SubDL))
                    .map(alert),
            )
            .child(soft(
                "Paste a key to add or replace it on Save. Keys stay in owner-only files.",
            ))
    }

    pub(super) fn sections(&self, checking: bool, cx: &Context<Library>) -> [Div; 3] {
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
        [self.sources(checking, cx), saving, automation]
    }

    fn provider(&self, provider: Provider, cx: &Context<Library>) -> Stateful<Div> {
        let name = provider.name();
        let toggle = choice(
            provider.label(),
            provider.selected(self.draft),
            Role::CheckBox,
            move |settings| {
                if let Some(selected) = provider.enabled(settings) {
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
            .child(toggle.flex_1().min_w_0())
            .child(div().flex_shrink_0().text_color(rgb(SOFT)).child(status))
            .child(
                secondary(("paste-key", provider as usize), "Paste key")
                    .flex_shrink_0()
                    .aria_label(format!("Paste {name} API key"))
                    .aria_description(status)
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let Some(editor) = view.settings.as_mut().and_then(Settings::editor_mut)
                        else {
                            return;
                        };
                        // Searches must not lose their key halfway. AI timing reads its own each time.
                        let busy = view.shelf.catalog.checking && provider != Provider::OpenAI;
                        if editor.saving.is_some() || busy {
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

impl Library {
    pub(super) fn ai_section(
        &self,
        editor: &Editor,
        edit: &WorkflowEdit,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let field = editor
            .films
            .view(
                "film-limit",
                "Films timed with AI at a time",
                format!("Default is 1. {MEMORY}"),
                |editor| &mut editor.films,
                editor.saving.is_none() && editor.films.input.is_focused(window),
                cx,
            )
            .aria_max_numeric_value(16.);
        let on = edit.saved.workflow.ai && !edit.changed();
        let stopped = self.shelf.catalog.ai_stopped.as_ref().filter(|_| on);
        options()
            .child(edit.provider(Provider::OpenAI, cx))
            .children(edit.needs_key(Provider::OpenAI).map(alert))
            .children(stopped.map(|reason| self.ai_stopped(reason, cx)))
            .child(soft("Speech becomes text on this computer. OpenAI gets that text and the subtitle lines, never the audio."))
            .child(soft("Needs an OpenAI API key and uses its credit, usually a few cents a film. Saving downloads a 574 MB speech model once."))
            .child(
                div()
                    .mt_1()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(field)
                    .child("films at a time"),
            )
            .children(editor.films.count.error().map(alert))
            .child(soft(MEMORY))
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
        .child(div().min_w_0().child(label))
        .on_click(cx.listener(move |view, _, _, cx| {
            if let Some(editor) = view.settings.as_mut().and_then(Settings::editor_mut)
                && editor.saving.is_none()
                && let Some(workflow) = &mut editor.workflow
            {
                let mut draft = workflow.draft;
                edit(&mut draft);
                // The worker can start between rendering a source control and its click.
                if view.shelf.catalog.checking && draft.sources != workflow.draft.sources {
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
    use reelign_app::SourceChoices;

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

    #[test]
    fn ai_timing_needs_its_own_key_even_without_readable_sources() -> Result<(), reelign_app::Error>
    {
        let mut edit = WorkflowEdit::new(SettingsSnapshot::default());
        assert!(edit.draft.sources.is_none() && !edit.changed());
        edit.draft.workflow.ai = true;
        assert!(edit.missing_key().is_some_and(|msg| msg.contains("OpenAI")));
        edit.keys.openai = Some(ProviderKey::parse("sk-test".into())?);
        assert_eq!(edit.missing_key(), None);
        // A running check keeps its sources. AI timing has no part in them.
        assert!(edit.changed() && !edit.sources_changed());
        let mut saved = SettingsSnapshot::default();
        saved.workflow.ai = true;
        let mut edit = WorkflowEdit::new(saved);
        edit.draft.workflow.ai = false;
        assert_eq!(edit.missing_key(), None);
        Ok(())
    }
}
