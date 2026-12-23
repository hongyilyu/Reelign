//! A one-line search field with input method support, so titles in any script can be typed.

use std::ops::Range;

use gpui::{
    Bounds, Context, Div, ElementInputHandler, EntityInputHandler, FocusHandle, KeyDownEvent,
    Pixels, Point, Role, Stateful, UTF16Selection, Window, canvas, div, prelude::*, px, rgb,
};

use super::Library;
use crate::theme::{HOVER, INK, SOFT};

/// The caret stays at the end. Text an input method is still composing is marked.
pub(super) struct Find {
    pub focus: FocusHandle,
    text: String,
    /// Byte offset where the composed text starts.
    marked: Option<usize>,
}

impl Find {
    pub fn new(cx: &mut Context<Library>) -> Self {
        Self {
            focus: cx.focus_handle().tab_stop(true),
            text: String::new(),
            marked: None,
        }
    }

    pub fn query(&self) -> String {
        self.text.trim().to_lowercase()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.marked = None;
    }

    fn byte(&self, utf16: usize) -> usize {
        let mut units = 0;
        self.text
            .char_indices()
            .find(|(_, c)| {
                let here = units >= utf16;
                units += c.len_utf16();
                here
            })
            .map_or(self.text.len(), |(at, _)| at)
    }

    fn utf16(&self, byte: usize) -> usize {
        self.text[..byte].encode_utf16().count()
    }

    fn replace(&mut self, range: Option<Range<usize>>, text: &str) -> usize {
        let range = range.map_or_else(
            || self.marked.unwrap_or(self.text.len())..self.text.len(),
            |r| self.byte(r.start)..self.byte(r.end),
        );
        let start = range.start;
        self.text
            .replace_range(range, &text.replace(char::is_control, " "));
        start
    }

    /// Whether the field used this key. Text arrives through the input handler.
    fn key(&mut self, event: &KeyDownEvent, cx: &mut Context<Library>) -> bool {
        let stroke = &event.keystroke;
        if stroke.modifiers.secondary(cx) && stroke.key == "v" {
            let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
                return false;
            };
            self.replace(None, &text);
            return true;
        }
        if stroke.key == "backspace" && self.marked.is_none() {
            if stroke.modifiers.modified() {
                self.text.clear();
            } else {
                self.text.pop();
            }
            return true;
        }
        false
    }
}

impl Library {
    pub(super) fn find_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let used = self.find.focus.is_focused(window) && self.find.key(event, cx);
        if used {
            self.found(window, cx);
        }
        used
    }

    fn found(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show(None, window, cx);
        window.focus(&self.find.focus, cx);
        self.rows.scroll_to(gpui::ListOffset::default());
        cx.notify();
    }

    pub(super) fn find_field(&self, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let focused = self.find.focus.is_focused(window);
        let empty = self.find.text.is_empty();
        let focus = self.find.focus.clone();
        let entity = cx.entity();
        div()
            .id("find")
            .track_focus(&self.find.focus)
            .role(Role::SearchInput)
            .aria_label("Find a title")
            .aria_value(self.find.text.clone())
            .cursor_text()
            .relative()
            .flex()
            .items_center()
            .h(px(34.))
            .w(px(if focused || !empty { 190. } else { 104. }))
            .px(px(11.))
            .rounded(px(7.))
            .overflow_hidden()
            .whitespace_nowrap()
            .when(focused || !empty, |el| el.bg(rgb(HOVER)))
            .hover(|el| el.bg(rgb(HOVER)))
            .on_click(cx.listener(|view, _, window, cx| {
                window.focus(&view.find.focus, cx);
                cx.notify();
            }))
            .when(!empty, |el| el.child(self.find.text.clone()))
            .when(focused, |el| el.child(div().w_px().h(px(18.)).bg(rgb(INK))))
            .when(empty, |el| {
                el.child(div().text_color(rgb(SOFT)).child("Find a title"))
            })
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        window.handle_input(&focus, ElementInputHandler::new(bounds, entity), cx);
                    },
                )
                .absolute()
                .size_full(),
            )
    }
}

impl EntityInputHandler for Library {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.find.byte(range.start)..self.find.byte(range.end);
        self.find.text.get(range).map(str::to_owned)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self.find.utf16(self.find.text.len());
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let start = self.find.marked?;
        Some(self.find.utf16(start)..self.find.utf16(self.find.text.len()))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.find.marked = None;
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.find.replace(range, text);
        self.find.marked = None;
        self.found(window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = self.find.replace(range, text);
        self.find.marked = (!text.is_empty()).then_some(start);
        self.found(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
