use std::num::NonZeroU16;

use gpui::{
    Context, Div, FocusHandle, FontWeight, KeyDownEvent, MouseButton, Role, Task, Window, div,
    prelude::*, px, rgb,
};
use reelign_app::parse_check_limit;

use super::{ACCENT, LINE, Library, MUTED, WARNING, button, secondary_button};

const LABEL: &str = "Videos checked at a time";
const RESOURCES: &str = "Checks run on this computer. Higher counts can increase CPU and memory use, plus network traffic for shared files.";

pub(super) enum Settings {
    Loading { _task: Task<()> },
    LoadFailed,
    Ready(Editor),
}

pub(super) struct Editor {
    input: FocusHandle,
    count: Count,
    saving: Option<Task<()>>,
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
    pub(super) fn settings_button(&self, narrow: bool, cx: &Context<Self>) -> Div {
        let controls = div().flex().items_center().gap_2();
        if let Some(settings) = &self.settings {
            if settings.saving() {
                return controls.child("Saving…");
            }
            let changed = matches!(settings, Settings::Ready(editor) if editor.count.changed());
            let close = secondary_button("close-settings", if changed { "Cancel" } else { "Done" });
            return controls
                .child(
                    close
                        .cursor_pointer()
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.close_settings(window, cx);
                        })),
                )
                .when(changed, |el| {
                    let save = button("save-settings", "Save");
                    el.child(
                        if matches!(settings, Settings::Ready(editor) if editor.count.value.is_ok())
                        {
                            save.cursor_pointer()
                                .on_click(cx.listener(|view, _, _, cx| view.save_settings(cx)))
                        } else {
                            save.tab_stop(false)
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default()
                                })
                                .aria_description("Unavailable until the count is valid.")
                                .opacity(0.4)
                        },
                    )
                });
        }
        let (shortcut, accessible) = if cfg!(target_os = "macos") {
            ("⌘,", "Meta+,")
        } else {
            ("Ctrl+,", "Control+,")
        };
        controls.child(
            secondary_button("settings", "Settings")
                .aria_keyshortcuts(accessible)
                .when(!narrow, |el| {
                    el.flex()
                        .items_center()
                        .gap_2()
                        .child(div().text_xs().text_color(rgb(MUTED)).child(shortcut))
                })
                .cursor_pointer()
                .on_click(cx.listener(|view, _, window, cx| view.open_settings(window, cx))),
        )
    }

    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            return;
        }
        window.focus(&self.focus, cx);
        let response = self.backend.check_limit();
        let task = cx.spawn(async move |this, cx| {
            let result = response.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.settings = Some(match result {
                    Ok(saved) => {
                        let input = cx.focus_handle().tab_stop(true);
                        window.focus(&input, cx);
                        Settings::Ready(Editor {
                            input,
                            count: Count::new(saved),
                            saving: None,
                        })
                    }
                    Err(err) => {
                        eprintln!("Cannot read settings: {err}");
                        Settings::LoadFailed
                    }
                });
                cx.notify();
            });
        });
        self.settings = Some(Settings::Loading { _task: task });
        cx.notify();
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.as_ref().is_some_and(Settings::saving) {
            return;
        }
        window.focus(&self.focus, cx);
        self.settings = None;
        cx.notify();
    }

    fn save_settings(&mut self, cx: &mut Context<Self>) {
        let Some(Settings::Ready(editor)) = &mut self.settings else {
            return;
        };
        let Ok(count) = editor.count.value else {
            return;
        };
        let response = self.backend.set_check_limit(count);
        editor.saving = Some(cx.spawn(async move |this, cx| {
            let result = response.await;
            let _ = this.update_in(cx, |view, window, cx| {
                let Some(Settings::Ready(editor)) = &mut view.settings else {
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
        let Some(Settings::Ready(editor)) = &mut self.settings else {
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

impl Editor {
    fn field(
        &self,
        timing: &str,
        window: &Window,
        cx: &Context<Library>,
    ) -> impl IntoElement + use<> {
        let focused = self.input.is_focused(window) && self.saving.is_none();
        let preview = self.count.preview();
        div()
            .id("check-limit")
            .track_focus(&self.input)
            .tab_stop(true)
            .role(Role::NumberInput)
            .aria_label(LABEL)
            .aria_description(format!("Default is 1. {timing} {RESOURCES}"))
            .aria_value(preview.clone())
            .when_some(self.count.value.as_ref().ok(), |field, count| {
                field.aria_numeric_value(f64::from(count.get()))
            })
            .aria_min_numeric_value(1.)
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    if let Some(Settings::Ready(editor)) = &mut view.settings {
                        editor.count.selected = true;
                        window.focus(&editor.input, cx);
                        cx.notify();
                    }
                }),
            )
            .flex()
            .items_center()
            .w(px(152.))
            .h_10()
            .px_3()
            .rounded_md()
            .border_1()
            .border_color(rgb(if focused { ACCENT } else { LINE }))
            .bg(rgb(0x101517))
            .overflow_hidden()
            .text_lg()
            .child(
                div()
                    .when(focused && self.count.selected, |el| el.bg(rgb(0x415c37)))
                    .child(preview),
            )
            .when(focused && !self.count.selected, |row| {
                row.child(div().w_px().h_5().bg(rgb(ACCENT)))
            })
    }
}

impl Settings {
    fn saving(&self) -> bool {
        matches!(self, Self::Ready(editor) if editor.saving.is_some())
    }

    pub(super) fn panel(&self, active: bool, window: &Window, cx: &Context<Library>) -> Div {
        let timing = if active {
            "Changes apply to the next batch. To switch sooner, save, then choose Cancel all and Resume."
        } else {
            "Changes apply to the next batch of library checks."
        };
        let panel = div()
            .id("settings-panel")
            .overflow_y_scroll()
            .w_full()
            .max_w(px(540.))
            .py_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Library checks"),
            )
            .child(div().h_px().bg(rgb(LINE)));
        let alert = |error: &str| {
            div()
                .id("settings-error")
                .role(Role::Alert)
                .aria_label(error.to_owned())
                .text_color(rgb(WARNING))
                .child(error.to_owned())
        };
        let panel = match self {
            Self::Loading { .. } => panel.child("Loading settings…"),
            Self::LoadFailed => panel.child(alert(
                "Could not load settings. Close Settings and try again.",
            )),
            Self::Ready(editor) => {
                let error = if editor.count.save_failed {
                    Some("Could not save settings to the local catalog. Try again.")
                } else {
                    editor.count.value.as_ref().err().map(String::as_str)
                };
                panel
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(LABEL))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(editor.field(timing, window, cx))
                            .child(div().text_color(rgb(MUTED)).child("Default is 1")),
                    )
                    .when_some(error, |panel, message| panel.child(alert(message)))
                    .child(div().text_color(rgb(MUTED)).child(RESOURCES))
                    .child(timing)
            }
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .justify_center()
            .px_6()
            .child(panel)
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
