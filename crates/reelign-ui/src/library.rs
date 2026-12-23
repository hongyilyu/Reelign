mod comparison;

use comparison::Screen;
use gpui::{
    Context, Div, ElementId, FocusHandle, FontWeight, PathPromptOptions, Role, Stateful, Window,
    div, prelude::*, px, rgb,
};
use reelign_app::{Backend, Command, LibraryRoot};

const ACCENT: u32 = 0xc4ed83;
const MUTED: u32 = 0xa2acaf;
const LINE: u32 = 0x30373a;

pub struct Library {
    backend: Backend,
    focus: FocusHandle,
    roots: Vec<LibraryRoot>,
    screen: Screen,
    busy: bool,
    error: Option<String>,
}

impl Library {
    pub fn new(backend: Backend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut view = Self {
            backend,
            focus,
            roots: vec![],
            screen: Screen::setup(None),
            busy: false,
            error: None,
        };
        view.send(Command::List, cx);
        if let Some(path) = std::env::args_os()
            .nth(1)
            .filter(|arg| !arg.as_encoded_bytes().starts_with(b"-"))
        {
            view.read_video(path.into(), cx);
        }
        view
    }

    fn send(&mut self, command: Command, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let response = self.backend.execute(command);
        cx.spawn(async move |this, cx| {
            let result = response.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(roots) => view.roots = roots,
                    Err(err) => view.error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = selection.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(Ok(Some(mut paths))) => {
                        if let Some(path) = paths.pop() {
                            view.send(Command::Add(path), cx);
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(err)) => view.error = Some(err.to_string()),
                    Err(_) => view.error = Some("The folder picker closed unexpectedly.".into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        button("add-folder", "+  Add folder")
            .aria_label("Add folder")
            .when(self.busy, |el| el.opacity(0.55))
            .when(!self.busy, |el| {
                el.cursor_pointer()
                    .on_click(cx.listener(|view, _, _, cx| view.choose_folder(cx)))
            })
    }

    fn row(&self, root: &LibraryRoot, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = root.id;
        let name = root
            .path
            .file_name()
            .unwrap_or(root.path.as_os_str())
            .to_string_lossy();
        div()
            .flex()
            .items_center()
            .gap_4()
            .py_4()
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name.into_owned()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_color(rgb(MUTED))
                            .child(root.path.display().to_string()),
                    ),
            )
            .child(
                div()
                    .id(format!("forget-{id}"))
                    .focusable()
                    .tab_stop(true)
                    .focus_visible(|el| el.bg(rgb(LINE)).text_color(rgb(ACCENT)))
                    .role(Role::Button)
                    .aria_label(format!("Forget {}", root.path.display()))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .text_color(rgb(MUTED))
                    .when(!self.busy, |el| {
                        el.cursor_pointer()
                            .hover(|el| el.bg(rgb(LINE)).text_color(rgb(0xffffff)))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                window.focus(&view.focus, cx);
                                view.send(Command::Forget(id), cx)
                            }))
                    })
                    .child("Forget"),
            )
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mark = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().w_5().h_1().rounded_sm().bg(rgb(ACCENT)))
            .child(div().ml_2().w_5().h_1().rounded_sm().bg(rgb(ACCENT)));
        div()
            .flex()
            .items_center()
            .gap_3()
            .h_16()
            .flex_shrink_0()
            .px_6()
            .border_b_1()
            .border_color(rgb(LINE))
            .child(mark)
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::BOLD)
                    .child("Reelign"),
            )
            .child(div().h_4().w_px().bg(rgb(LINE)))
            .child(div().text_color(rgb(MUTED)).child(self.screen.title()))
            .child(div().flex_1())
            .child(self.navigation(cx))
    }

    fn content(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        if self.roots.is_empty() {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .justify_center()
                .items_center()
                .child(waveform())
                .child(
                    div()
                        .mt_6()
                        .text_2xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Your media library"),
                )
                .child(
                    div()
                        .mt_2()
                        .mb_6()
                        .text_color(rgb(MUTED))
                        .child("Choose a local folder or a mounted network share."),
                )
                .child(self.add_button(cx))
                .into_any_element();
        }

        div()
            .flex_1()
            .id("folders")
            .overflow_y_scroll()
            .px_6()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_4()
                    .pb_2()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Media folders"),
                    )
                    .child(self.add_button(cx)),
            )
            .children(self.roots.iter().map(|root| self.row(root, cx)))
            .into_any_element()
    }
}

impl Render for Library {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = div()
            .track_focus(&self.focus)
            .on_action(|_: &crate::Tab, window, cx| window.focus_next(cx))
            .on_action(|_: &crate::BackTab, window, cx| window.focus_prev(cx))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x161b1e))
            .text_color(rgb(0xf0f3ed))
            .text_sm()
            .child(self.header(cx));

        if !matches!(self.screen, Screen::Library) {
            return body
                .on_key_down(cx.listener(Self::comparison_key))
                .child(self.comparison(window.viewport_size().height < px(430.), cx));
        }

        let footer = div()
            .px_6()
            .py_3()
            .border_t_1()
            .border_color(rgb(LINE))
            .text_xs()
            .text_color(rgb(MUTED))
            .child("Reelign stores folder paths locally and leaves your media untouched.");

        body.child(self.content(cx))
            .when_some(self.error.as_ref(), |body, error| {
                body.child(
                    div()
                        .px_6()
                        .py_2()
                        .text_color(rgb(0xffae94))
                        .child(error.clone()),
                )
            })
            .child(footer)
    }
}

fn button_base(id: impl Into<ElementId>, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(label)
        .flex_shrink_0()
        .px_3()
        .py_2()
        .rounded_md()
        .border_1()
        .font_weight(FontWeight::SEMIBOLD)
        .child(label)
}

fn button(id: impl Into<ElementId>, label: &'static str) -> Stateful<Div> {
    button_base(id, label)
        .border_color(rgb(ACCENT))
        .bg(rgb(ACCENT))
        .text_color(rgb(0x14210e))
        .hover(|el| el.bg(rgb(0xd6fa9e)))
        .focus_visible(|el| el.border_color(rgb(0xffffff)).bg(rgb(0xf0ffcc)))
}

fn secondary_button(id: impl Into<ElementId>, label: &'static str) -> Stateful<Div> {
    button_base(id, label)
        .bg(rgb(0x1d2527))
        .border_color(rgb(0x475458))
        .text_color(rgb(ACCENT))
        .hover(|el| el.bg(rgb(LINE)))
        .focus_visible(|el| el.bg(rgb(LINE)).border_color(rgb(ACCENT)))
}

fn waveform() -> impl IntoElement {
    let heights = [
        4, 8, 14, 7, 20, 30, 18, 42, 56, 36, 16, 24, 10, 5, 14, 28, 52, 38, 64, 44, 22, 10, 16, 26,
        12, 6, 4,
    ];
    div()
        .flex()
        .gap(px(4.))
        .h_16()
        .items_center()
        .children(heights.into_iter().map(|height| {
            let color = if height >= 16 { ACCENT } else { 0x628061 };
            div()
                .w(px(4.))
                .h(px(height as f32))
                .rounded_full()
                .bg(rgb(color))
        }))
}
