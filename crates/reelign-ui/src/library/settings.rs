use std::num::NonZeroU16;

use gpui::{
    Context, Div, FocusHandle, FontWeight, KeyDownEvent, MouseButton, Role, Task, Window, div,
    prelude::*, px, rgb,
};
use reelign_app::{Command, LibraryRoot, parse_check_limit};

use super::{
    Library,
    panel::alert,
    shelf::{list, plural},
};
use crate::theme::{
    INK, LINE, OUTLINE, PAPER, SOFT, TODO, link, primary, quiet, secondary, soft, title,
};

const RESOURCES: &str = "More at once finishes sooner, but uses more of this computer and of the network for shared folders.";
const TIMING: &str = "A change applies after you pause and resume the current check.";

pub(super) struct Settings {
    checks: Checks,
    /// Removal the user still has to confirm.
    confirm: Option<Removal>,
}

/// How many videos are checked at a time. The other settings do not wait for it.
enum Checks {
    Loading { _task: Task<()> },
    LoadFailed,
    Ready(Editor),
}

struct Editor {
    input: FocusHandle,
    count: Count,
    saving: Option<Task<()>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Removal {
    Folder(i64),
    Missing(i64),
}

struct Count {
    saved: String,
    draft: String,
    selected: bool,
    value: Result<NonZeroU16, String>,
    save_failed: bool,
}

impl Count {
    fn new(saved: i64) -> Self {
        let saved = saved.to_string();
        Self {
            draft: saved.clone(),
            value: parse_check_limit(&saved).map_err(|e| e.to_string()),
            saved,
            selected: true,
            save_failed: false,
        }
    }

    fn changed(&self) -> bool {
        self.saved != self.draft
    }

    fn insert(&mut self, text: &str) {
        if self.selected {
            self.draft.clear();
        }
        self.draft.push_str(text);
        self.validate();
    }

    fn erase(&mut self) {
        if self.selected {
            self.draft.clear();
        } else {
            self.draft.pop();
        }
        self.validate();
    }

    // Dropping punctuation could turn -1 or 1.5 into a different valid count.
    fn validate(&mut self) {
        self.selected = false;
        self.save_failed = false;
        self.value = parse_check_limit(&self.draft).map_err(|e| e.to_string());
        if let Ok(count) = self.value {
            self.draft = count.to_string();
        }
    }

    // Limit only the text shaped by GPUI. Backspace and validation still see
    // every digit, including after a long paste.
    fn preview(&self) -> String {
        let mut chars = self.draft.chars();
        let mut text = chars
            .by_ref()
            .take(9)
            .collect::<String>()
            .replace(char::is_control, " ");
        if chars.next().is_some() {
            text.push('…');
        }
        text
    }
}

impl Library {
    pub(super) fn settings_buttons(&self, cx: &Context<Self>) -> Div {
        let controls = div().flex().items_center().gap_1();
        let Some(settings) = &self.settings else {
            return controls;
        };
        if settings.saving() {
            return controls.child("Saving…");
        }
        let count = settings.editor().map(|editor| &editor.count);
        let changed = count.is_some_and(Count::changed);
        controls
            .child(
                quiet("close-settings", if changed { "Cancel" } else { "Done" })
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _, window, cx| view.close_settings(window, cx))),
            )
            .when(changed, |el| {
                let save = primary("save-settings", "Save");
                el.child(if count.is_some_and(|count| count.value.is_ok()) {
                    save.cursor_pointer()
                        .on_click(cx.listener(|view, _, _, cx| view.save_settings(cx)))
                } else {
                    save.tab_stop(false)
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .aria_description("Unavailable until the count is valid.")
                        .opacity(0.4)
                })
            })
    }

    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            return;
        }
        window.focus(&self.focus, cx);
        let response = self.backend.check_limit();
        let task = cx.spawn(async move |this, cx| {
            let result = response.await;
            let _ = this.update(cx, |view, cx| {
                let Some(settings) = &mut view.settings else {
                    return;
                };
                settings.checks = match result {
                    Ok(saved) => Checks::Ready(Editor {
                        input: cx.focus_handle().tab_stop(true),
                        count: Count::new(saved),
                        saving: None,
                    }),
                    Err(err) => {
                        eprintln!("Cannot read settings: {err}");
                        Checks::LoadFailed
                    }
                };
                cx.notify();
            });
        });
        self.settings = Some(Settings {
            checks: Checks::Loading { _task: task },
            confirm: None,
        });
        self.languages = None;
        cx.notify();
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.as_ref().is_some_and(Settings::saving) {
            return;
        }
        window.focus(&self.focus, cx);
        self.settings = None;
        self.languages = None;
        cx.notify();
    }

    fn save_settings(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.settings.as_mut().and_then(Settings::editor_mut) else {
            return;
        };
        let Ok(count) = editor.count.value else {
            return;
        };
        let response = self.backend.set_check_limit(count);
        editor.saving = Some(cx.spawn(async move |this, cx| {
            let result = response.await;
            let _ = this.update_in(cx, |view, window, cx| {
                let Some(editor) = view.settings.as_mut().and_then(Settings::editor_mut) else {
                    return;
                };
                editor.saving = None;
                if let Err(err) = result {
                    eprintln!("Cannot save settings: {err}");
                    editor.count.save_failed = true;
                    window.focus(&editor.input, cx);
                    cx.notify();
                } else {
                    view.close_settings(window, cx);
                }
            });
        }));
        cx.notify();
    }

    pub(super) fn settings_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stroke = &event.keystroke;
        let key = stroke.key.as_str();
        if key == "escape" {
            self.close_settings(window, cx);
            return;
        }
        let Some(editor) = self.settings.as_mut().and_then(Settings::editor_mut) else {
            return;
        };
        if !editor.input.is_focused(window) || editor.saving.is_some() {
            return;
        }
        let count = &mut editor.count;
        if stroke.modifiers.secondary(cx) {
            match key {
                "a" => count.selected = true,
                "v" => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                        && !text.trim().is_empty()
                    {
                        count.insert(text.trim());
                    }
                }
                _ => return,
            }
        } else if !stroke.modifiers.platform && !stroke.modifiers.control && !stroke.modifiers.alt {
            match key {
                "enter" if count.changed() => return self.save_settings(cx),
                "enter" => return self.close_settings(window, cx),
                "backspace" => count.erase(),
                "delete" if count.selected => count.erase(),
                "end" | "right" => count.selected = false,
                _ => {
                    let text = stroke.key_char.as_deref().unwrap_or(key);
                    if text.chars().count() == 1 && !text.contains(char::is_control) {
                        count.insert(text);
                    }
                }
            }
        }
        cx.notify();
    }
}

impl Settings {
    fn editor(&self) -> Option<&Editor> {
        match &self.checks {
            Checks::Ready(editor) => Some(editor),
            _ => None,
        }
    }

    fn editor_mut(&mut self) -> Option<&mut Editor> {
        match &mut self.checks {
            Checks::Ready(editor) => Some(editor),
            _ => None,
        }
    }

    fn saving(&self) -> bool {
        self.editor().is_some_and(|editor| editor.saving.is_some())
    }

    fn checks(&self, active: bool, window: &Window, cx: &Context<Library>) -> Div {
        let content = div().flex().flex_col().gap_2();
        let editor = match &self.checks {
            Checks::Loading { .. } => return content.child("Loading…"),
            Checks::LoadFailed => {
                return content.child(alert(
                    "Could not load settings. Close Settings and try again.",
                ));
            }
            Checks::Ready(editor) => editor,
        };
        let error = if editor.count.save_failed {
            Some("Could not save settings to the local catalog. Try again.")
        } else {
            editor.count.value.as_ref().err().map(String::as_str)
        };
        content
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(editor.field(active, window, cx))
                    .child("at a time"),
            )
            .children(error.map(alert))
            .child(soft(RESOURCES))
            .when(active, |el| el.child(soft(TIMING)))
    }
}

impl Editor {
    fn field(
        &self,
        active: bool,
        window: &Window,
        cx: &Context<Library>,
    ) -> impl IntoElement + use<> {
        let focused = self.input.is_focused(window) && self.saving.is_none();
        let preview = self.count.preview();
        let timing = if active { TIMING } else { "" };
        div()
            .id("check-limit")
            .track_focus(&self.input)
            .tab_stop(true)
            .role(Role::NumberInput)
            .aria_label("Videos checked at a time")
            .aria_description(format!("Default is 1. {RESOURCES} {timing}"))
            .aria_value(preview.clone())
            .when_some(self.count.value.as_ref().ok(), |field, count| {
                field.aria_numeric_value(f64::from(count.get()))
            })
            .aria_min_numeric_value(1.)
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    if let Some(editor) = view.settings.as_mut().and_then(Settings::editor_mut) {
                        editor.count.selected = true;
                        window.focus(&editor.input, cx);
                        cx.notify();
                    }
                }),
            )
            .flex()
            .items_center()
            .w(px(120.))
            .h(px(36.))
            .px_3()
            .rounded_md()
            .border_1()
            .border_color(rgb(if focused { INK } else { OUTLINE }))
            .bg(rgb(PAPER))
            .overflow_hidden()
            .child(
                div()
                    .when(focused && self.count.selected, |el| el.bg(rgb(LINE)))
                    .child(preview),
            )
            .when(focused && !self.count.selected, |row| {
                row.child(div().w_px().h_5().bg(rgb(INK)))
            })
    }
}

impl Library {
    pub(super) fn settings_page(&self, narrow: bool, window: &Window, cx: &Context<Self>) -> Div {
        let Some(settings) = &self.settings else {
            return div();
        };
        let section = |name: &'static str, content: Div| {
            div()
                .py_5()
                .flex()
                .when(narrow, |el| el.flex_col().gap_2())
                .child(
                    div()
                        .w(px(150.))
                        .flex_shrink_0()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(name),
                )
                .child(content.flex_1().min_w_0())
        };
        let checks = settings.checks(self.shelf.catalog.active, window, cx);
        let page = div()
            .id("settings-page")
            .size_full()
            .overflow_y_scroll()
            .px(px(if narrow { 20. } else { 32. }))
            .pb_8()
            .child(title("Settings"))
            .child(section("Folders", self.folders(settings, cx)).mt_1())
            .when(!self.shelf.catalog.roots.is_empty(), |el| {
                el.child(section("Subtitles", self.languages_section(cx)))
            })
            .child(section("Checking", checks))
            .child(section(
                "One video",
                div().flex().child(
                    link("one-video", "Check one video")
                        .cursor_pointer()
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.check_one_video(window, cx);
                        })),
                ),
            ))
            .children(self.error.as_ref().map(|error| alert(error).mt_3()));
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .max_w(px(900.))
            .mx_auto()
            .child(page)
    }

    fn languages_section(&self, cx: &Context<Self>) -> Div {
        let targets = &self.shelf.catalog.targets;
        if self.languages.is_some() {
            return self.language_picker(cx);
        }
        let names: Vec<_> = targets.iter().map(|t| t.label().to_owned()).collect();
        div()
            .flex()
            .flex_wrap()
            .gap_x_3()
            .child(list(&names))
            .child(self.change_languages("Change", cx))
    }

    fn folders(&self, settings: &Settings, cx: &Context<Self>) -> Div {
        let roots = &self.shelf.catalog.roots;
        let paths: Vec<_> = roots.iter().map(|root| root.path.clone()).collect();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .when(roots.is_empty(), |el| el.child(soft("None yet.")))
            .children(roots.iter().map(|root| self.folder(root, settings, cx)))
            .child(
                div()
                    .mt_2()
                    .flex()
                    .flex_wrap()
                    .gap_x_5()
                    .child(self.folder_action(
                        link("add-folder", "Add a folder"),
                        cx,
                        |view, _, cx| view.choose_folder(cx),
                    ))
                    .when(!paths.is_empty(), |el| {
                        el.child(self.folder_action(
                            link("rescan", "Look for new videos"),
                            cx,
                            // Adding a saved folder scans it again.
                            move |view, _, cx| view.send(Command::Add(paths.clone()), cx),
                        ))
                    }),
            )
    }

    fn folder(&self, root: &LibraryRoot, settings: &Settings, cx: &Context<Self>) -> Div {
        let id = root.id;
        let path = root.path.display().to_string();
        let files = self.shelf.editions().filter(|e| e.root_id == id);
        let (missing, found): (Vec<_>, Vec<_>) = files.partition(|e| e.unavailable);
        let missing: Vec<_> = missing.iter().map(|e| e.id).collect();
        let ask = |key: &'static str, label: &'static str, removal: Removal| {
            self.folder_action(link((key, id as usize), label), cx, move |view, _, _| {
                if let Some(settings) = &mut view.settings {
                    settings.confirm = Some(removal);
                }
            })
            .aria_label(format!("{label}: {path}"))
        };
        let row = div().child(
            div()
                .flex()
                .gap_4()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(path.clone())
                        .child(soft(plural(found.len(), "video"))),
                )
                .child(ask("remove", "Remove", Removal::Folder(id))),
        );
        let row = if missing.is_empty() {
            row
        } else {
            row.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_3()
                    .text_color(rgb(SOFT))
                    .child(format!("{} not found.", plural(missing.len(), "video")))
                    .child(ask(
                        "forget-missing",
                        "Remove from the library",
                        Removal::Missing(id),
                    )),
            )
        };
        let Some(removal) = settings
            .confirm
            .filter(|r| matches!(r, Removal::Folder(f) | Removal::Missing(f) if *f == id))
        else {
            return row;
        };
        let (question, label) = match removal {
            Removal::Folder(_) => (
                "Remove this folder and its results? Your files stay where they are, but Reelign can no longer undo its saves there.",
                "Remove folder",
            ),
            Removal::Missing(_) => (
                "Remove the videos that weren’t found, and their results? Any with a saved copy stay.",
                "Remove videos",
            ),
        };
        row.child(
            div()
                .my_2()
                .pl_3()
                .border_l_2()
                .border_color(rgb(TODO))
                .child(question)
                .child(
                    div()
                        .mt_2()
                        .flex()
                        .gap_1()
                        .child(self.folder_action(
                            secondary(("confirm", id as usize), label),
                            cx,
                            move |view, _, cx| {
                                if let Some(settings) = &mut view.settings {
                                    settings.confirm = None;
                                }
                                let missing = missing.clone();
                                view.send(
                                    match removal {
                                        Removal::Folder(id) => Command::Forget(id),
                                        Removal::Missing(_) => Command::RemoveUnavailable(missing),
                                    },
                                    cx,
                                );
                            },
                        ))
                        .child(
                            quiet(("keep", id as usize), "Keep")
                                .cursor_pointer()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if let Some(settings) = &mut view.settings {
                                        settings.confirm = None;
                                    }
                                    cx.notify();
                                })),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_replaces_selection_and_validates_the_whole_number() {
        let mut count = Count::new(3);
        count.insert("2");
        count.insert("0");
        assert_eq!(count.value.as_ref().map(|n| n.get()), Ok(20));
        count.erase();
        assert_eq!(count.draft, "2");
        for bad in ["0", "-1", "1.5", "١", "1\n2", "65536"] {
            count.selected = true;
            count.insert(bad);
            assert!(count.value.is_err());
        }
        assert!(count.value.as_ref().is_err_and(|e| e.contains("Laravel")));
        count.selected = true;
        count.erase();
        assert_eq!(count.draft, "");
        assert!(count.value.is_err());
    }

    #[test]
    fn long_pastes_preserve_significant_digits_or_remain_invalid() {
        let mut count = Count::new(1);
        count.insert(&format!("{}24", "0".repeat(100_000)));
        assert_eq!(count.draft, "24");
        assert_eq!(
            count.value,
            parse_check_limit("24").map_err(|e| e.to_string())
        );
        count.selected = true;
        count.insert(&"9".repeat(100_000));
        assert!(count.value.as_ref().is_err_and(|e| e.contains("Laravel")));
        assert_eq!(count.preview(), "999999999…");
        count.insert("2");
        assert!(count.value.as_ref().is_err_and(|e| e.contains("Laravel")));
        count.erase();
        assert_eq!(count.draft.len(), 100_000);
    }

    #[test]
    fn overflow_stays_a_queue_error_until_corrected() {
        let mut count = Count::new(1);
        for _ in 0..11 {
            count.insert("9");
        }
        assert!(count.value.as_ref().is_err_and(|e| e.contains("Laravel")));
        for _ in 0..6 {
            count.erase();
            assert!(count.value.as_ref().is_err_and(|e| e.contains("Laravel")));
        }
        count.erase();
        assert_eq!(count.draft, "9999");
        assert_eq!(count.value.as_ref().map(|n| n.get()), Ok(9999));
    }
}
