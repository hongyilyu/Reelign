mod browser;
mod comparison;
mod groups;
mod inspector;
mod settings;

use std::{path::PathBuf, time::Duration};

use browser::Browser;
use comparison::Screen;
use gpui::{
    Context, Div, ElementId, FocusHandle, FontWeight, PathPromptOptions, Role, Stateful, Task,
    Window, div, prelude::*, px, rgb,
};
use reelign_app::{Backend, Catalog, Command};
use settings::Settings;

const ACCENT: u32 = 0xc4ed83;
const MUTED: u32 = 0xa2acaf;
const WARNING: u32 = 0xffae94;
const LINE: u32 = 0x30373a;

#[derive(Default)]
enum Request {
    #[default]
    Idle,
    Reading,
    Queued(Command),
    Writing(&'static str),
}

#[derive(Clone, Copy)]
enum FolderWork {
    Choosing,
    Scanning,
}

pub struct Library {
    backend: Backend,
    focus: FocusHandle,
    review_focus: FocusHandle,
    catalog: Catalog,
    browser: Browser,
    screen: Screen,
    settings: Option<Settings>,
    request: Request,
    folder_work: Option<FolderWork>,
    refresh_pending: bool,
    poll: Option<Task<()>>,
    error: Option<String>,
}

impl Library {
    pub fn new(backend: Backend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // Check, Cancel and Resume can disappear while focused. Refocus after
        // drawing so GPUI sees the restored focus before the next loss.
        cx.on_focus_lost(window, |_, window, cx| {
            cx.defer_in(window, |view, window, cx| window.focus(&view.focus, cx));
        })
        .detach();
        let mut view = Self {
            backend,
            focus,
            review_focus: cx.focus_handle(),
            catalog: Catalog::default(),
            browser: Browser::default(),
            screen: Screen::setup(None),
            settings: None,
            request: Request::Idle,
            folder_work: None,
            refresh_pending: false,
            poll: None,
            error: None,
        };
        let path = std::env::args_os()
            .nth(1)
            .filter(|arg| !arg.as_encoded_bytes().starts_with(b"-"))
            .map(PathBuf::from);
        view.send(Command::List, cx);
        if let Some(path) = path {
            let resolve = cx.background_executor().spawn(async move {
                let is_dir = path.is_dir();
                (path, is_dir)
            });
            view.screen = Screen::Waiting {
                previous: Box::new(Screen::setup(None)),
                activity: "Opening media…",
                _task: cx.spawn(async move |this, cx| {
                    let (path, is_dir) = resolve.await;
                    let _ = this.update(cx, |view, cx| {
                        if is_dir {
                            view.screen = Screen::Library;
                            view.send(Command::Add(vec![path]), cx);
                        } else {
                            view.read_video(path, cx);
                        }
                    });
                }),
            };
        }
        view
    }

    fn busy(&self) -> bool {
        matches!(self.request, Request::Writing(_) | Request::Queued(_))
    }

    fn scan(&mut self, command: Command, cx: &mut Context<Self>) {
        self.folder_work = Some(FolderWork::Scanning);
        self.error = None;
        cx.notify();
        let response = self.backend.execute(command);
        cx.spawn(async move |this, cx| {
            let result = response.await;
            let _ = this.update(cx, |view, cx| {
                // A poll or cancellation may have overtaken the scan's own snapshot.
                view.folder_work = None;
                if let Err(err) = result {
                    view.error = Some(err.to_string());
                }
                if matches!(view.request, Request::Idle) {
                    view.send(Command::List, cx);
                } else {
                    view.refresh_pending = true;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn send(&mut self, command: Command, cx: &mut Context<Self>) {
        let request = match command {
            Command::List => Request::Reading,
            Command::Add(_) | Command::Rescan(_) => return self.scan(command, cx),
            Command::Forget(_) => Request::Writing("Forgetting folder…"),
            Command::RemoveUnavailable(_) => Request::Writing("Removing unavailable entries…"),
            Command::Targets(_) => Request::Writing("Updating targets…"),
            Command::Check { .. } => Request::Writing("Queuing checks…"),
            Command::Publish { .. } => Request::Writing("Verifying and saving…"),
            Command::Undo(_) => Request::Writing("Verifying and undoing…"),
            Command::RetryRefresh(_) => Request::Writing("Requesting a Plex refresh…"),
            Command::Recover(_) => Request::Writing("Checking the destination…"),
            Command::Cancel => Request::Writing("Canceling checks…"),
            Command::Resume => Request::Writing("Resuming checks…"),
        };
        self.poll = None;
        if matches!(self.request, Request::Reading) {
            self.request = Request::Queued(command);
            cx.notify();
            return;
        }
        if self.busy() {
            return;
        }
        let publication = matches!(
            command,
            Command::Publish { .. } | Command::Undo(_) | Command::Recover(_)
        );
        self.request = request;
        if self.busy() {
            self.error = None;
            cx.notify();
        }
        let response = self.backend.execute(command);
        cx.spawn(async move |this, cx| {
            let result = response.await;
            let _ = this.update(cx, |view, cx| {
                let request = std::mem::take(&mut view.request);
                match result {
                    Ok(catalog) => view.catalog = catalog,
                    Err(err) => {
                        view.error = Some(err.to_string());
                        view.refresh_pending |= publication;
                    }
                }
                if let Request::Queued(command) = request {
                    view.send(command, cx);
                } else if std::mem::take(&mut view.refresh_pending) {
                    view.send(Command::List, cx);
                } else if view.catalog.active {
                    view.poll = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(800))
                            .await;
                        let _ = this.update(cx, |view, cx| view.send(Command::List, cx));
                    }));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        self.folder_work = Some(FolderWork::Choosing);
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Add folders".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = selection.await;
            let _ = this.update(cx, |view, cx| {
                view.folder_work = None;
                match result {
                    Ok(Ok(Some(paths))) => view.send(Command::Add(paths), cx),
                    Ok(Ok(None)) => {}
                    Ok(Err(err)) => view.error = Some(err.to_string()),
                    Err(_) => view.error = Some("The folder picker closed unexpectedly.".into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn header(
        &self,
        compact: bool,
        narrow: bool,
        settings: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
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
            .h(if compact { px(48.) } else { px(64.) })
            .flex_shrink_0()
            .px_6()
            .border_b_1()
            .border_color(rgb(LINE))
            .child(mark)
            .when(!narrow, |header| {
                header
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::BOLD)
                            .child("Reelign"),
                    )
                    .child(div().h_4().w_px().bg(rgb(LINE)))
            })
            .child(div().text_color(rgb(MUTED)).child(if settings {
                "Settings"
            } else {
                self.screen.title()
            }))
            .child(div().flex_1())
            .when(!settings, |header| header.child(self.navigation(cx)))
            .child(self.settings_button(narrow, cx))
    }

    fn action(
        &self,
        button: Stateful<Div>,
        cx: &Context<Self>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        if self.busy() {
            button.opacity(0.5).tab_stop(false)
        } else {
            button
                .cursor_pointer()
                .on_click(cx.listener(move |view, _, window, cx| {
                    run(view, window, cx);
                    cx.notify();
                }))
        }
    }

    fn folder_action(
        &self,
        button: Stateful<Div>,
        cx: &Context<Self>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        if self.folder_work.is_some() {
            button.opacity(0.5).tab_stop(false)
        } else {
            self.action(button, cx, run)
        }
    }

    fn footer(&self, cx: &Context<Self>) -> Div {
        let mut footer = div()
            .px_4()
            .py_2()
            .flex()
            .gap_2()
            .items_center()
            .flex_shrink_0()
            .border_t_1()
            .border_color(rgb(LINE))
            .text_xs()
            .text_color(rgb(MUTED))
            .child(
                div()
                    .flex_1()
                    .child("Automatic saving is off · Review before saving."),
            );
        if let Request::Writing(status) = self.request {
            footer = footer.child(status);
        } else if let Some(status) = self.folder_work {
            footer = footer.child(match status {
                FolderWork::Choosing => "Choosing folders…",
                FolderWork::Scanning => "Scanning folders…",
            });
        }
        if self.catalog.active {
            footer = footer.child(self.action(
                secondary_button("cancel-all", "Cancel all").py_1(),
                cx,
                |view, _, cx| view.send(Command::Cancel, cx),
            ));
        }
        if self.catalog.paused {
            footer = footer.child(self.action(
                secondary_button("resume", "Resume").py_1(),
                cx,
                |view, _, cx| view.send(Command::Resume, cx),
            ));
        }
        footer
    }
}

impl Render for Library {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = window.viewport_size().height < px(430.);
        let narrow = window.viewport_size().width < px(670.);
        let settings = self.settings.is_some();
        let body = div()
            .track_focus(&self.focus)
            .on_action(cx.listener(|view, _: &crate::OpenSettings, window, cx| {
                view.open_settings(window, cx);
            }))
            .on_action(|_: &crate::Tab, window, cx| window.focus_next(cx))
            .on_action(|_: &crate::BackTab, window, cx| window.focus_prev(cx))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x161b1e))
            .text_color(rgb(0xf0f3ed))
            .text_sm()
            .child(self.header(
                compact && (settings || matches!(self.screen, Screen::Library)),
                narrow,
                settings,
                cx,
            ));

        if let Some(settings) = &self.settings {
            return body
                .on_key_down(cx.listener(Self::settings_key))
                .child(settings.panel(self.catalog.active, window, cx));
        }

        if !matches!(self.screen, Screen::Library) {
            return body
                .on_key_down(cx.listener(Self::comparison_key))
                .child(self.comparison(compact, cx));
        }

        body.on_key_down(cx.listener(Self::library_key))
            .child(self.content(narrow, cx))
            .when_some(self.error.as_ref(), |body, error| {
                body.child(
                    div()
                        .id("catalog-alert")
                        .role(Role::Alert)
                        .aria_label(error.clone())
                        .overflow_y_scroll()
                        .max_h(px(54.))
                        .px_4()
                        .py_1()
                        .text_xs()
                        .text_color(rgb(WARNING))
                        .child(error.clone()),
                )
            })
            .child(self.footer(cx))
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
