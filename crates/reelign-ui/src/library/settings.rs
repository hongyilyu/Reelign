use gpui::{
    ClipboardItem, Context, Div, FocusHandle, FontWeight, KeyDownEvent, MouseButton, Role, Task,
    Window, div, prelude::*, px, rgb,
};
use reelign_app::parse_check_limit;

use super::{ACCENT, LINE, Library, MUTED, WARNING, button, secondary_button};

pub(super) struct Settings {
    input: FocusHandle,
    saved: Option<String>,
    draft: String,
    // The field starts selected so the first digit replaces the previous count.
    caret: Option<usize>,
    pending: Option<Task<()>>,
    error: Option<String>,
}

impl Library {
    pub(super) fn settings_button(&self, narrow: bool, cx: &Context<Self>) -> Div {
        let controls = div().flex().items_center().gap_2();
        if let Some(settings) = &self.settings {
            let changed = settings.changed();
            let close = secondary_button("close-settings", if changed { "Cancel" } else { "Done" });
            if settings.saving() {
                return controls.child("Saving…");
            }
            return controls
                .child(
                    close
                        .cursor_pointer()
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.close_settings(window, cx);
                        })),
                )
                .when(changed, |el| {
                    el.child(button("save-settings", "Save").map(|button| {
                        if parse_check_limit(&settings.draft).is_ok() {
                            button
                                .cursor_pointer()
                                .on_click(cx.listener(|view, _, _, cx| view.save_settings(cx)))
                        } else {
                            button.tab_stop(false).opacity(0.4)
                        }
                    }))
                });
        }
        let shortcut = if cfg!(target_os = "macos") {
            "⌘,"
        } else {
            "Ctrl+,"
        };
        controls.child(
            secondary_button("settings", "Settings")
                .aria_keyshortcuts(shortcut)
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
        if self.settings.is_none() {
            window.focus(&self.focus, cx);
            self.settings = Some(Settings {
                input: cx.focus_handle().tab_stop(true),
                saved: None,
                draft: String::new(),
                caret: None,
                pending: None,
                error: None,
            });
            self.check_limit(None, cx);
        }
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
        if let Some(settings) = &self.settings
            && settings.changed()
            && parse_check_limit(&settings.draft).is_ok()
        {
            self.check_limit(Some(settings.draft.clone()), cx);
        }
    }

    fn check_limit(&mut self, change: Option<String>, cx: &mut Context<Self>) {
        let Some(settings) = &mut self.settings else {
            return;
        };
        if settings.pending.is_some() {
            return;
        }
        settings.error = None;
        let saving = change.is_some();
        let response = self.backend.check_limit(change);
        settings.pending = Some(cx.spawn(async move |this, cx| {
            let result = response.await;
            let _ = this.update_in(cx, |view, window, cx| {
                let Some(settings) = &mut view.settings else {
                    return;
                };
                settings.pending = None;
                match result {
                    Ok(_) if saving => view.close_settings(window, cx),
                    Ok(limit) => {
                        settings.draft = limit.to_string();
                        settings.saved = Some(settings.draft.clone());
                        window.focus(&settings.input, cx);
                    }
                    Err(error) => {
                        eprintln!("Settings request failed: {error}");
                        let message = match error {
                            reelign_app::Error::Invalid(message) => message,
                            _ if saving => {
                                "Could not save settings to the local catalog. Try again."
                            }
                            _ => "Could not load settings. Close Settings and try again.",
                        };
                        settings.error = Some(message.into());
                    }
                }
                cx.notify();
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
        let Some(settings) = &mut self.settings else {
            return;
        };
        if event.keystroke.key == "escape" {
            self.close_settings(window, cx);
        } else if settings.input.is_focused(window) && settings.pending.is_none() {
            if event.keystroke.key == "enter" {
                if settings.changed() {
                    self.save_settings(cx);
                } else {
                    self.close_settings(window, cx);
                }
            } else if settings.edit(event, cx) {
                settings.error = None;
                cx.notify();
            }
        }
    }
}

impl Settings {
    fn changed(&self) -> bool {
        self.saved
            .as_ref()
            .is_some_and(|value| value != &self.draft)
    }

    fn saving(&self) -> bool {
        self.pending.is_some() && self.saved.is_some()
    }

    fn edit(&mut self, event: &KeyDownEvent, cx: &mut Context<Library>) -> bool {
        let stroke = &event.keystroke;
        let key = stroke.key.as_str();
        let text = if stroke.modifiers.secondary(cx) {
            match key {
                "a" => {
                    self.caret = None;
                    return true;
                }
                "c" | "x" if self.caret.is_none() => {
                    cx.write_to_clipboard(ClipboardItem::new_string(self.draft.clone()));
                    if key == "c" {
                        return false;
                    }
                    String::new()
                }
                "v" => {
                    let Some(value) = cx.read_from_clipboard().and_then(|item| item.text()) else {
                        return false;
                    };
                    value.trim().to_owned()
                }
                _ => return false,
            }
        } else if stroke.modifiers.platform || stroke.modifiers.control || stroke.modifiers.alt {
            return false;
        } else {
            let len = self.draft.len();
            match key {
                "home" => {
                    self.caret = Some(0);
                    return true;
                }
                "end" => {
                    self.caret = Some(len);
                    return true;
                }
                "left" => {
                    let at = self.caret.unwrap_or(0).saturating_sub(1);
                    self.caret = Some(self.draft.floor_char_boundary(at));
                    return true;
                }
                "right" => {
                    let at = self.caret.unwrap_or(len) + 1;
                    self.caret = Some(self.draft.ceil_char_boundary(at));
                    return true;
                }
                "backspace" | "delete" => {
                    if let Some(mut at) = self.caret {
                        if key == "backspace" {
                            if at == 0 {
                                return false;
                            }
                            at = self.draft.floor_char_boundary(at - 1);
                        }
                        if at == len {
                            return false;
                        }
                        self.draft.remove(at);
                        self.caret = Some(at);
                        return true;
                    }
                    String::new()
                }
                _ => {
                    let text = stroke.key_char.as_deref().unwrap_or(key);
                    if text.chars().count() != 1 || text.contains(char::is_control) {
                        return false;
                    }
                    text.to_owned()
                }
            }
        };
        // Keep invalid input visible. Dropping the minus or decimal point could
        // turn an invalid request into a large, valid one.
        let at = self.caret.unwrap_or_else(|| {
            self.draft.clear();
            0
        });
        let single_line = text.replace(char::is_control, " ");
        self.draft.insert_str(at, &single_line);
        self.caret = Some(at + single_line.len());
        true
    }

    fn field(&self, window: &Window, cx: &Context<Library>) -> impl IntoElement + use<> {
        let focused = self.input.is_focused(window) && !self.saving();
        let (left, right) = self.draft.split_at(self.caret.unwrap_or(self.draft.len()));
        div()
            .id("check-limit")
            .track_focus(&self.input)
            .tab_stop(true)
            .role(Role::NumberInput)
            .aria_label("Videos checked at a time")
            .aria_value(self.draft.clone())
            .aria_min_numeric_value(1.)
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    if let Some(settings) = &mut view.settings {
                        settings.caret = None;
                        window.focus(&settings.input, cx);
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
                    .flex_shrink_0()
                    .when(focused && self.caret.is_none(), |el| el.bg(rgb(0x415c37)))
                    .child(left.to_owned()),
            )
            .when(focused && self.caret.is_some(), |row| {
                row.child(div().w_px().h_5().bg(rgb(ACCENT)))
            })
            .child(right.to_owned())
    }

    pub(super) fn panel(&self, active: bool, window: &Window, cx: &Context<Library>) -> Div {
        let timing = if active {
            "Changes apply to the next batch. To switch sooner, save, then choose Cancel all and Resume."
        } else {
            "Changes apply to the next batch of library checks."
        };
        let mut panel = div()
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
        if self.saved.is_some() {
            panel = panel
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Videos checked at a time"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(self.field(window, cx))
                        .child(div().text_color(rgb(MUTED)).child("Default is 1")),
                );
        } else if self.pending.is_some() {
            panel = panel.child("Loading settings…");
        }
        let validation = self
            .saved
            .as_ref()
            .and_then(|_| parse_check_limit(&self.draft).err());
        if let Some(error) = self
            .error
            .clone()
            .or_else(|| validation.map(|e| e.to_string()))
        {
            panel = panel.child(
                div()
                    .id("settings-error")
                    .role(Role::Alert)
                    .text_color(rgb(WARNING))
                    .child(error),
            );
        }
        if self.saved.is_some() {
            panel = panel
                .child(div().text_color(rgb(MUTED)).child(
                    "Checks run on this computer. Higher counts can increase CPU and memory use, plus network traffic for shared files."
                ))
                .child(timing);
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .justify_center()
            .px_6()
            .child(panel)
    }
}
