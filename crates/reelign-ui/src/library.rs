mod comparison;
mod details;
mod find;
mod head;
mod inspector;
mod map;
mod needs;
mod panel;
mod settings;
mod shelf;
mod summary;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::{Duration, Instant},
};

use comparison::Screen;
use details::Page;
use find::Find;
use gpui::{
    ClickEvent, Context, Div, FocusHandle, KeyDownEvent, ListAlignment, ListOffset, ListState,
    PathPromptOptions, Pixels, Role, SharedString, Stateful, Task, Window, div, prelude::*, px,
    rgb,
};
use map::Entry;
use panel::{Answer, Evidence, Panel, Step, alert};
use reelign_app::{
    Backend, Catalog, Command, Error, Problem, SettingsSnapshot, Target, Verdict, WorkflowSettings,
};
use settings::Settings;
use shelf::{Key, Kind, Shelf, Subject, Topic};

use crate::theme::{FONT, GROUND, INK, SOFT, primary, quiet, soft, title};

#[derive(Default)]
enum Request {
    #[default]
    Idle,
    Reading,
    Queued(Command),
    Writing(&'static str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FolderWork {
    Choosing,
    Scanning,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Map,
    Summary,
}

/// Where the current run started, for a time estimate.
#[derive(Clone, Copy)]
struct Pace {
    since: Instant,
    done: usize,
}

enum Preferences {
    Loading { _task: Task<()> },
    Ready(SettingsSnapshot),
    Invalid(String),
}

pub struct Library {
    backend: Backend,
    focus: FocusHandle,
    review_focus: FocusHandle,
    /// Holds the focus of an opened panel, so Tab continues with its controls.
    panel_focus: FocusHandle,
    /// Unknown until the first snapshot arrives.
    loaded: bool,
    /// The first snapshot takes so long that the window says what it waits for.
    slow: bool,
    /// Why the library could not be read so far.
    unread: Option<String>,
    shelf: Shelf,
    view: View,
    find: Find,
    panel: Option<Panel>,
    prepare_panel: bool,
    evidence: Option<Evidence>,
    /// Files the panel is about.
    chosen: Vec<i64>,
    /// Files whose tick for "needs no subtitles" was changed, while the map is a list to tick.
    ticking: Option<HashMap<i64, bool>>,
    /// Problem listed in full in the summary.
    open: Option<Topic>,
    unfolded: HashSet<Kind>,
    /// Lines of the map as last drawn.
    entries: Vec<Entry>,
    rows: ListState,
    handles: HashMap<Key, FocusHandle>,
    step: Option<Step>,
    /// The last answer, and what was open when it was given.
    last: Option<(Answer, Option<Subject>)>,
    pace: Option<Pace>,
    page: Page,
    screen: Screen,
    settings: Option<Settings>,
    preferences: Preferences,
    /// Languages picked but not applied yet, while the picker is open.
    languages: Option<Vec<Target>>,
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
        // Check, Pause and Resume can disappear while focused. Refocus after
        // drawing so GPUI sees the restored focus before the next loss.
        cx.on_focus_lost(window, |_, window, cx| {
            cx.defer_in(window, |view, window, cx| window.focus(&view.focus, cx));
        })
        .detach();
        let mut view = Self {
            preferences: Self::load_preferences(&backend, cx),
            backend,
            focus,
            review_focus: cx.focus_handle(),
            panel_focus: cx.focus_handle(),
            loaded: false,
            slow: false,
            unread: None,
            shelf: Shelf::default(),
            view: View::Map,
            find: Find::new(cx),
            panel: None,
            prepare_panel: false,
            evidence: None,
            chosen: vec![],
            ticking: None,
            open: None,
            unfolded: HashSet::new(),
            entries: vec![],
            rows: ListState::new(0, ListAlignment::Top, px(400.)),
            handles: HashMap::new(),
            step: None,
            last: None,
            pace: None,
            page: Page::Overview,
            screen: Screen::Library,
            settings: None,
            languages: None,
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
        // Most starts are over sooner. A large library on a slow disk can take minutes.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |view, cx| {
                view.slow = true;
                cx.notify();
            });
        })
        .detach();
        if let Some(path) = path {
            let resolve = cx.background_executor().spawn(async move {
                let is_dir = path.is_dir();
                (path, is_dir)
            });
            view.screen = Screen::Waiting {
                previous: Box::new(Screen::Library),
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

    fn load_preferences(backend: &Backend, cx: &mut Context<Self>) -> Preferences {
        let settings = backend.workflow_settings();
        Preferences::Loading {
            _task: cx.spawn(async move |this, cx| {
                let result = settings.await;
                let _ = this.update(cx, |view, cx| {
                    view.apply_preferences(&result);
                    cx.notify();
                });
            }),
        }
    }

    fn apply_preferences(&mut self, result: &Result<SettingsSnapshot, Error>) {
        self.preferences = match result {
            Ok(snapshot) => Preferences::Ready(*snapshot),
            Err(err) => Preferences::Invalid(err.to_string()),
        };
    }

    fn saved_settings(&self) -> Option<SettingsSnapshot> {
        match self.preferences {
            Preferences::Ready(settings) => Some(settings),
            Preferences::Loading { .. } | Preferences::Invalid(_) => None,
        }
    }

    fn workflow(&self) -> Option<WorkflowSettings> {
        self.saved_settings().map(|settings| settings.workflow)
    }

    fn busy(&self) -> bool {
        matches!(self.request, Request::Writing(_) | Request::Queued(_))
    }

    fn scanning(&self) -> bool {
        self.folder_work == Some(FolderWork::Scanning)
    }

    fn should_prepare(&self) -> bool {
        let [decision] = self.shelf.decisions.as_slice() else {
            return false;
        };
        let [case] = decision.cases.as_slice() else {
            return false;
        };
        self.workflow().is_some_and(|workflow| workflow.prepare)
            && matches!(case.problem, Problem::Result(_, Verdict::Fix(_)))
            && self.shelf.gaps(*case).is_empty()
            && self.panel.is_none()
            && self.settings.is_none()
            && matches!(self.page, Page::Overview)
            && matches!(self.screen, Screen::Library)
            && self.languages.is_none()
            && self.ticking.is_none()
    }

    fn receive(&mut self, catalog: Catalog, cx: &mut Context<Self>) {
        self.loaded = true;
        if catalog != self.shelf.catalog {
            let finished = self.shelf.catalog.active && !catalog.active && !catalog.paused;
            self.shelf = Shelf::new(catalog);
            self.prepare_panel = finished && self.should_prepare();
            self.rows.remeasure();
            self.settle_panel(cx);
        }
        let done = self.shelf.count.done();
        self.pace = match self.pace {
            // How long AI timing takes says nothing about checks.
            _ if !self.shelf.catalog.checking || self.shelf.count.with_ai > 0 => None,
            Some(pace) if pace.done <= done => Some(pace),
            _ => Some(Pace {
                since: Instant::now(),
                done,
            }),
        };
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
        // The scan answers once. Redraw to show how many videos it has seen.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let scanning = this.update(cx, |view, cx| {
                    cx.notify();
                    view.scanning()
                });
                if !scanning.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    fn send(&mut self, command: Command, cx: &mut Context<Self>) {
        let request = match &command {
            Command::List => Request::Reading,
            Command::Add(_) | Command::Rescan(_) => return self.scan(command, cx),
            Command::Forget(_) => Request::Writing("Removing the folder…"),
            Command::RemoveUnavailable(_) => Request::Writing("Removing missing videos…"),
            Command::Targets(_) => Request::Writing("Updating languages…"),
            Command::Check { .. } | Command::AskAgain(_) | Command::Search(_) => {
                Request::Writing("Starting the check…")
            }
            Command::Publish(_) if self.workflow().is_some() => Request::Writing("Saving…"),
            Command::RetryRefresh(_) if self.workflow().is_some_and(|s| s.refresh) => {
                Request::Writing("Asking Plex to refresh…")
            }
            Command::Publish(_) | Command::RetryRefresh(_) => return,
            Command::Undo(_) => Request::Writing("Undoing…"),
            Command::Recover(_) => Request::Writing("Checking what was saved…"),
            Command::Cancel => Request::Writing("Pausing…"),
            Command::Resume => Request::Writing("Resuming…"),
            Command::StartAi => Request::Writing("Starting AI timing…"),
            Command::Leave(_)
            | Command::Reopen(_)
            | Command::Need(_)
            | Command::GroupFilms { .. } => Request::Writing("Updating…"),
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
            Command::Publish(_) | Command::Undo(_) | Command::Recover(_)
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
                let failed = match &result {
                    Err(Error::Partial { failed, total, .. }) => failed == total,
                    result => result.is_err(),
                };
                match result {
                    Ok(catalog) => view.receive(catalog, cx),
                    Err(err) if !view.loaded && !matches!(request, Request::Writing(_)) => {
                        view.unread = Some(err.to_string());
                    }
                    Err(err) => {
                        view.error = Some(err.to_string());
                        view.refresh_pending |= publication;
                    }
                }
                if failed && !matches!(request, Request::Queued(_)) {
                    view.fail_step();
                }
                if let Request::Queued(command) = request {
                    view.send(command, cx);
                } else if std::mem::take(&mut view.refresh_pending) {
                    view.send(Command::List, cx);
                } else {
                    view.finish_step(cx);
                    let catalog = &view.shelf.catalog;
                    let busy = catalog.active || view.model_download().is_some();
                    let wait = if busy { 800 } else { 5_000 };
                    if busy || catalog.away || !view.loaded {
                        view.poll = Some(cx.spawn(async move |this, cx| {
                            cx.background_executor()
                                .timer(Duration::from_millis(wait))
                                .await;
                            let _ = this.update(cx, |view, cx| view.send(Command::List, cx));
                        }));
                    }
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

    fn action(
        &self,
        button: Stateful<Div>,
        cx: &Context<Self>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        if self.busy() {
            button.opacity(0.5).tab_stop(false)
        } else {
            button.cursor_pointer().on_click(cx.listener(
                move |view, event: &ClickEvent, window, cx| {
                    // The panel moves on after an answer. The second half of a
                    // double click must not answer the next decision too.
                    if event.click_count() < 2 {
                        run(view, window, cx);
                        cx.notify();
                    }
                },
            ))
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

    /// What the app is doing right now, when it is worth waiting for.
    fn activity(&self) -> Option<SharedString> {
        match (&self.request, self.folder_work) {
            (Request::Writing(status), _) => Some((*status).into()),
            (_, Some(FolderWork::Choosing)) => Some("Choosing folders…".into()),
            (_, Some(FolderWork::Scanning)) => Some("Looking for videos…".into()),
            _ if self.slow && !self.loaded && self.unread.is_none() => {
                Some("Reading your library…".into())
            }
            _ => self.model_download().map(|(received, total)| {
                let mb = |bytes: u64| bytes / 1_000_000;
                let progress = match mb(received) {
                    0 => String::new(),
                    received => format!(" {received} of {} MB", mb(total)),
                };
                format!("Downloading the speech model…{progress}").into()
            }),
        }
    }

    /// The speech model AI timing still has to get, unless something keeps it from trying.
    fn model_download(&self) -> Option<(u64, u64)> {
        let catalog = &self.shelf.catalog;
        let on = self.workflow().is_some_and(|workflow| workflow.ai);
        (on && catalog.wants_speech_model())
            .then(|| self.backend.model_download())
            .flatten()
    }

    fn bar(&self, narrow: bool, window: &Window, cx: &Context<Self>) -> Div {
        let bar = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .h(px(if narrow { 52. } else { 60. }))
            .px(px(if narrow { 9. } else { 21. }))
            .child(
                div()
                    .id("activity")
                    .role(Role::Status)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .pl(px(11.))
                    .text_color(rgb(SOFT))
                    .children(self.activity()),
            );
        if self.settings.is_some() {
            return bar.child(self.settings_buttons(cx));
        }
        let shortcut = if cfg!(target_os = "macos") {
            "Meta+,"
        } else {
            "Control+,"
        };
        bar.when(
            matches!(self.page, Page::Overview) && !self.shelf.rows.is_empty(),
            |bar| bar.child(self.find_field(window, cx)),
        )
        .child(
            quiet("settings", "Settings")
                .aria_keyshortcuts(shortcut)
                .cursor_pointer()
                .on_click(cx.listener(|view, _, window, cx| view.open_settings(window, cx))),
        )
    }

    /// The library is there but cannot be read right now. It must not look like an empty one.
    fn unread(&self, reason: &str) -> Div {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px_6()
            .child(title("Your library can’t be read yet"))
            .child(soft("Reelign keeps trying.").mt_1())
            .child(alert(reason).mt_6())
    }

    /// The first screen: nothing to look at yet, and two ways to start.
    fn welcome(&self, cx: &Context<Self>) -> Div {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px_6()
            .child(map::ghost())
            .child(title("Add your films and shows").mt_8())
            .child(soft("Each one gets a place on the map.").mt_1())
            .child(
                div()
                    .mt_6()
                    .flex()
                    .gap_1()
                    .child(self.folder_action(
                        primary("choose-folders", "Choose folders"),
                        cx,
                        |view, _, cx| view.choose_folder(cx),
                    ))
                    .child(
                        quiet("one-video", "Check one video")
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.check_one_video(window, cx);
                            })),
                    ),
            )
            .children(self.error.as_ref().map(|error| alert(error).mt_6()))
    }

    fn check_one_video(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.as_ref().is_some_and(Settings::saving) {
            return;
        }
        window.focus(&self.focus, cx);
        self.settings = None;
        self.screen = Screen::setup(None);
        cx.notify();
    }

    fn overview(&mut self, narrow: bool, window: &Window, cx: &mut Context<Self>) -> Div {
        let width = window.viewport_size().width;
        // The smallest windows have no room for both.
        let alone = narrow && window.viewport_size().height < px(COMPACT);
        let side = self.side(alone, cx);
        if alone && side.is_some() {
            return div().flex_1().min_h_0().children(side);
        }
        let main = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.bar(narrow, window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .max_w(px(900.))
                    .mx_auto()
                    .flex()
                    .flex_col()
                    .child(match &self.ticking {
                        Some(changed) => self.tick_head(changed, narrow, cx),
                        None => self.head(narrow, side.is_some(), cx),
                    })
                    .child(
                        if self.view == View::Map
                            || self.ticking.is_some()
                            || !self.find.query().is_empty()
                        {
                            self.map(narrow, narrow || (side.is_some() && width < px(1100.)), cx)
                        } else {
                            self.summary(narrow, cx)
                        },
                    ),
            );
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .when(narrow, |el| el.flex_col())
            .child(main)
            .when_some(side, |el, side| {
                let height = window.viewport_size().height * 0.56;
                el.child(
                    div()
                        .flex_shrink_0()
                        .when(narrow, |el| el.w_full().h(height))
                        .when(!narrow, |el| el.h_full().w(panel_width(width)))
                        .child(side),
                )
            })
    }

    fn library_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.find_key(event, window, cx) {
            return;
        }
        let stroke = &event.keystroke;
        if stroke.modifiers.secondary(cx) && stroke.key == "f" {
            if matches!(self.page, Page::Overview) {
                window.focus(&self.find.focus, cx);
                cx.notify();
            }
            return;
        }
        if stroke.modifiers.modified() {
            return;
        }
        let key = stroke.key.as_str();
        // Keys pressed in the search field are about the search, not about the open title.
        let searching = self.find.focus.is_focused(window);
        if key == "escape" {
            if !matches!(self.page, Page::Overview) {
                self.back(window, cx);
            } else if self.panel.is_some() && !searching {
                self.show(None, window, cx);
            } else {
                self.find.clear();
                window.focus(&self.focus, cx);
                cx.notify();
            }
            return;
        }
        if searching && matches!(key, "left" | "right") {
            return;
        }
        // Left and right reach the single marks of a row while they are being ticked.
        if self.ticking.is_some() && matches!(key, "left" | "right") {
            match key {
                "right" => window.focus_next(cx),
                _ => window.focus_prev(cx),
            }
            return;
        }
        // Up and down step through the decisions, left and right through every title.
        if matches!(self.page, Page::Overview) && self.ticking.is_none() && !searching {
            let open = match &self.panel {
                Some(Panel::Title(subject)) => Some(*subject),
                _ => None,
            };
            let next = match (key, open) {
                ("up", Some(open)) => (self.shelf.decision_for(open))
                    .and_then(|at| self.decision_panel(at.checked_sub(1)?)),
                ("down", Some(open)) => {
                    (self.shelf.decision_for(open)).and_then(|at| self.decision_panel(at + 1))
                }
                ("left" | "right", _) => {
                    (self.shelf.beside(open.map(|s| s.0), key == "right")).map(Panel::Title)
                }
                _ => None,
            };
            if next.is_some() {
                self.show(next, window, cx);
                self.reveal();
                return;
            }
            if open.is_some() && matches!(key, "up" | "down") {
                return;
            }
        }
        let rows = match &self.page {
            Page::Inspect { rows, .. } => rows,
            _ => &self.rows,
        };
        let page = (rows.viewport_bounds().size.height - px(30.)).max(px(40.));
        match key {
            "up" => rows.scroll_by(-px(40.)),
            "down" => rows.scroll_by(px(40.)),
            "pageup" => rows.scroll_by(-page),
            "pagedown" => rows.scroll_by(page),
            "home" => rows.scroll_to(ListOffset::default()),
            "end" => rows.scroll_to_end(),
            _ => return,
        }
        cx.notify();
    }
}

const COMPACT: f32 = 430.;

fn panel_width(window: Pixels) -> Pixels {
    if window < px(720.) {
        window
    } else if window < px(1100.) {
        px(350.)
    } else {
        px(420.)
    }
}

impl Render for Library {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.prepare_panel) && self.should_prepare() {
            self.show_decision(0, window, cx);
        }
        let size = window.viewport_size();
        let compact = size.height < px(COMPACT);
        let narrow = size.width < px(720.);
        let panel = panel_width(size.width);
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
            .bg(rgb(GROUND))
            .text_color(rgb(INK))
            .font_family(FONT)
            .text_size(px(15.))
            .line_height(px(22.));

        if self.settings.is_some() {
            return body
                .on_key_down(cx.listener(Self::settings_key))
                .child(self.bar(narrow, window, cx))
                .child(self.settings_page(narrow, window, cx));
        }
        if !matches!(self.screen, Screen::Library) {
            return body
                .on_key_down(cx.listener(Self::comparison_key))
                .child(self.comparison_bar(cx))
                .child(self.comparison(compact, cx));
        }
        let body = body.on_key_down(cx.listener(Self::library_key));
        let body = match &self.preferences {
            Preferences::Loading { .. } => body.child(soft("Loading save preferences…").mx_4()),
            Preferences::Invalid(reason) => body.child(
                alert(&format!("Subtitle saving is unavailable. {reason}"))
                    .mx_4()
                    .mt_2(),
            ),
            Preferences::Ready(_) => body,
        };
        if !matches!(self.page, Page::Overview) {
            return body
                .child(self.bar(narrow, window, cx))
                .child(self.details(cx));
        }
        if !self.loaded {
            return body
                .child(self.bar(narrow, window, cx))
                .children(self.unread.as_ref().map(|reason| self.unread(reason)));
        }
        if self.shelf.catalog.roots.is_empty() && !self.scanning() {
            return body
                .child(self.bar(narrow, window, cx))
                .child(self.welcome(cx));
        }
        body.on_mouse_move(
            cx.listener(move |view, event: &gpui::MouseMoveEvent, _, cx| {
                let held = event.pressed_button == Some(gpui::MouseButton::Left);
                view.drag(held.then_some(event.position.x), panel, cx);
            }),
        )
        .on_mouse_up(
            gpui::MouseButton::Left,
            cx.listener(move |view, _, _, cx| view.drag(None, panel, cx)),
        )
        .child(self.overview(narrow, window, cx))
    }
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
            div()
                .w(px(4.))
                .h(px(height as f32))
                .rounded_full()
                .bg(rgb(crate::theme::WAVE))
        }))
}
