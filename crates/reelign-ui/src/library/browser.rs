use gpui::{
    Context, Div, FocusHandle, FontWeight, KeyDownEvent, ListAlignment, ListOffset, ListState,
    Role, Stateful, Window, div, list, prelude::*, px, relative, rgb,
};
use reelign_app::{
    Command, Edition, EditionState, LibraryRoot, Publication, SaveState, Target, Verdict,
};

use super::{
    ACCENT, LINE, Library, MUTED, WARNING, button,
    groups::{Filter, Group, Listing, Progress, season_label},
    inspector::Inspector,
    secondary_button, waveform,
};

#[derive(Default)]
pub(super) struct Browser {
    pub current: Page,
    history: Vec<Page>,
}

pub(super) struct Page {
    pub route: Route,
    pub rows: ListState,
    buttons: Vec<FocusHandle>,
}

pub(super) enum Route {
    Browse(Group, Filter),
    Folders { confirm: Option<Removal> },
    Targets(Vec<Target>),
    Inspect(Inspector),
}

#[derive(Clone)]
pub(super) enum Removal {
    Folder(i64),
    Unavailable(i64, Vec<i64>),
}

impl Removal {
    fn folder_id(&self) -> i64 {
        match self {
            Self::Folder(id) | Self::Unavailable(id, _) => *id,
        }
    }

    fn command(&self) -> Command {
        match self {
            Self::Folder(id) => Command::Forget(*id),
            Self::Unavailable(_, ids) => Command::RemoveUnavailable(ids.clone()),
        }
    }
}

impl Default for Page {
    fn default() -> Self {
        Self {
            route: Route::Browse(Group::Library, Filter::All),
            rows: ListState::new(0, ListAlignment::Top, px(400.)),
            buttons: Vec::new(),
        }
    }
}

enum Row {
    Group(Group, Progress),
    Edition(Edition),
    Folder(LibraryRoot),
    Target(Target),
}

impl Library {
    pub(super) fn open(&mut self, route: Route, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let previous = std::mem::take(&mut self.browser.current);
        self.browser.history.push(previous);
        self.browser.current.route = route;
        cx.notify();
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = self.browser.history.pop() {
            self.browser.current = page;
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    pub(super) fn library_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let rows = &self.browser.current.rows;
        let page = (rows.viewport_bounds().size.height - px(30.)).max(px(40.));
        match event.keystroke.key.as_str() {
            "escape" | "backspace" => return self.back(window, cx),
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

    pub(super) fn title_bar(&self, title: String, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .when(!self.browser.history.is_empty(), |el| {
                el.child(
                    secondary_button("back", "Back")
                        .py_1()
                        .cursor_pointer()
                        .on_click(cx.listener(|view, _, window, cx| view.back(window, cx))),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_ellipsis_middle()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
    }

    pub(super) fn content(&mut self, narrow: bool, cx: &mut Context<Self>) -> Div {
        let body = div().flex().flex_col().flex_1().min_h_0();
        let (bar, rows): (_, Vec<_>) = match &self.browser.current.route {
            Route::Inspect(inspector) => return self.inspect_content(inspector, cx),
            Route::Browse(group, filter) => {
                if self.catalog.roots.is_empty() {
                    return body
                        .justify_center()
                        .items_center()
                        .gap_3()
                        .child(waveform())
                        .child(
                            div()
                                .text_xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Your media library"),
                        )
                        .child(
                            div()
                                .text_color(rgb(MUTED))
                                .child("Choose a local folder or a mounted network share."),
                        )
                        .child(self.add_folder(cx));
                }
                let listing = group.list(&self.catalog.items, *filter);
                let bar = self.browse_bar(group, *filter, &listing, narrow, cx);
                if listing.editions.is_empty() {
                    let message = if *filter == Filter::All {
                        "No videos found. Open Folders to add or rescan a folder."
                    } else {
                        "No matching items. Select the active filter to see all items."
                    };
                    return body
                        .child(bar)
                        .child(div().p_4().text_color(rgb(MUTED)).child(message));
                }
                let rows = if matches!(group, Group::Item(..)) {
                    listing
                        .editions
                        .into_iter()
                        .cloned()
                        .map(Row::Edition)
                        .collect()
                } else {
                    listing
                        .groups
                        .into_iter()
                        .map(|(g, p)| Row::Group(g, p))
                        .collect()
                };
                (bar, rows)
            }
            Route::Folders { confirm } => (
                panel()
                    .child(
                        self.title_bar("Media folders".into(), cx)
                            .child(self.add_folder(cx)),
                    )
                    .child(note(match confirm {
                        Some(Removal::Unavailable(_, _)) => "Remove unavailable entries and their checks? Entries with saved or interrupted copies will stay.",
                        _ => "Forgetting removes checks and undo records. Files and hidden backups stay on disk.",
                    })),
                self.catalog
                    .roots
                    .iter()
                    .cloned()
                    .map(Row::Folder)
                    .collect(),
            ),
            Route::Targets(selected) => {
                let mut title =
                    self.title_bar(format!("Subtitle targets · {}", selected.len()), cx);
                if !selected.is_empty() {
                    let selected = selected.clone();
                    title = title.child(
                        button("apply-targets", "Apply targets")
                            .py_1()
                            .when(self.busy(), |el| el.opacity(0.5).tab_stop(false))
                            .when(!self.busy(), |el| {
                                el.cursor_pointer().on_click(cx.listener(
                                    move |view, _, window, cx| {
                                        view.back(window, cx);
                                        view.send(Command::Targets(selected.clone()), cx);
                                    },
                                ))
                            }),
                    );
                }
                let hint = "Changing targets resets all checks. Saved cues remain available.";
                (
                    panel().child(title).child(note(hint)),
                    Target::ALL.iter().copied().map(Row::Target).collect(),
                )
            }
        };

        let page = &mut self.browser.current;
        let old_count = page.buttons.len();
        if rows.len() != old_count {
            let common = rows.len().min(old_count);
            page.buttons
                .resize_with(rows.len(), || cx.focus_handle().tab_stop(true));
            page.rows.splice_focusable(
                common..old_count,
                page.buttons[common..].iter().cloned().map(Some),
            );
        }
        body.child(bar).child(
            list(
                page.rows.clone(),
                cx.processor(move |view, index, _, cx| match &rows[index] {
                    Row::Group(group, progress) => view
                        .group_row(index, group, progress, cx)
                        .into_any_element(),
                    Row::Edition(edition) => {
                        view.edition_row(index, edition, cx).into_any_element()
                    }
                    Row::Folder(root) => view.folder_row(index, root, cx).into_any_element(),
                    Row::Target(target) => view.target_row(index, *target, cx).into_any_element(),
                }),
            )
            .flex_1()
            .min_h_0()
            .w_full(),
        )
    }

    fn browse_bar(
        &self,
        group: &Group,
        filter: Filter,
        listing: &Listing,
        narrow: bool,
        cx: &Context<Self>,
    ) -> Div {
        let progress = &listing.progress;
        let mut title = if *group == Group::Library {
            let targets = self
                .catalog
                .targets
                .iter()
                .map(|t| t.label())
                .collect::<Vec<_>>()
                .join(", ");
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    secondary_button("folders", "Folders")
                        .py_1()
                        .px_2()
                        .cursor_pointer()
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.open(Route::Folders { confirm: None }, window, cx);
                        })),
                )
                .child(
                    secondary_button("targets", "Targets")
                        .py_1()
                        .px_2()
                        .cursor_pointer()
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.open(Route::Targets(view.catalog.targets.clone()), window, cx);
                        })),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_color(rgb(MUTED))
                        .child(targets),
                )
        } else {
            self.title_bar(group.title(), cx)
        };
        let has = |state| {
            listing
                .editions
                .iter()
                .any(|e| !e.unavailable && e.state == state)
        };
        let remaining = has(EditionState::Idle) || has(EditionState::Paused);
        let check = |control, recheck| {
            let editions: Vec<_> = listing
                .editions
                .iter()
                .filter(|e| !e.unavailable)
                .map(|e| e.id)
                .collect();
            self.action(control, cx, move |view, _, cx| {
                view.send(
                    Command::Check {
                        editions: editions.clone(),
                        recheck,
                    },
                    cx,
                )
            })
        };
        if remaining || has(EditionState::Blocked) {
            let label = if remaining {
                "Check remaining"
            } else {
                "Retry blocked"
            };
            title = title.child(check(button("check", label).py_1().px_2(), false));
        }
        if has(EditionState::Checked) {
            title = title.child(check(
                secondary_button("recheck", "Recheck").py_1().px_2(),
                true,
            ));
        }
        let mut bar = panel().child(title);
        if matches!(group, Group::Item(..)) {
            if progress.ambiguous {
                bar = bar.child(
                    div()
                        .text_xs()
                        .text_color(rgb(WARNING))
                        .child("Verify the title and edition. The filename is ambiguous."),
                );
            }
            return bar;
        }
        if progress.total() == 0 && filter == Filter::All {
            return bar;
        }
        let mut filters = div().flex().gap_2();
        for (kind, name, count) in [
            (Filter::Blocked, "Blocked", progress.blocked),
            (Filter::Review, "Review", progress.review),
            (Filter::Missing, "Missing", progress.missing),
        ] {
            let active = filter == kind;
            let label = if active {
                format!("✓ {name} {count}")
            } else {
                format!("{name} {count}")
            };
            filters = filters.child(
                div()
                    .id(name)
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .focusable()
                    .tab_stop(true)
                    .px_2()
                    .py(px(3.))
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(LINE))
                    .text_color(rgb(if count > 0 { WARNING } else { MUTED }))
                    .when(active, |el| el.bg(rgb(ACCENT)).text_color(rgb(0x14210e)))
                    .hover(|el| el.border_color(rgb(MUTED)))
                    .focus_visible(|el| el.border_color(rgb(ACCENT)))
                    .cursor_pointer()
                    .child(label)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        let page = &mut view.browser.current;
                        if let Route::Browse(_, filter) = &mut page.route {
                            *filter = if active { Filter::All } else { kind };
                            page.rows.scroll_to(ListOffset::default());
                            window.focus(&view.focus, cx);
                            cx.notify();
                        }
                    })),
            );
        }
        bar.child(
            div()
                .flex()
                .gap_1()
                .text_xs()
                .text_color(rgb(MUTED))
                .when(narrow, |el| el.flex_col())
                .when(!narrow, |el| el.items_center().justify_between())
                .child(format!(
                    "{} checked · {} waiting · {} checking · {} total",
                    progress.checked,
                    progress.waiting,
                    progress.checking,
                    progress.total()
                ))
                .child(filters),
        )
    }

    fn focus_row(&self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let page = &self.browser.current;
        if let Some(handle) = page.buttons.get(index) {
            page.rows.scroll_to_reveal_item(index);
            window.focus(handle, cx);
            cx.notify();
        } else {
            cx.propagate();
        }
    }

    fn row_button(&self, index: usize, label: String, cx: &Context<Self>) -> Stateful<Div> {
        row()
            .id(("row", index))
            .track_focus(&self.browser.current.buttons[index])
            .role(Role::Button)
            .aria_label(label)
            .cursor_pointer()
            .flex()
            .items_center()
            .gap_3()
            .hover(|el| el.bg(rgb(0x1d2527)))
            .focus_visible(|el| el.bg(rgb(LINE)).border_color(rgb(ACCENT)))
            .on_action(cx.listener(move |view, _: &crate::Tab, window, cx| {
                view.focus_row(index + 1, window, cx);
            }))
            .when(index > 0, |el| {
                el.on_action(cx.listener(move |view, _: &crate::BackTab, window, cx| {
                    view.focus_row(index - 1, window, cx);
                }))
            })
    }

    fn group_row(
        &self,
        index: usize,
        group: &Group,
        p: &Progress,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let title = match group {
            Group::Season(_, season) => season_label(*season),
            _ => group.title(),
        };
        let group = group.clone();
        let count = p.total();
        let mut subtitle = if matches!(group, Group::Item(..)) {
            let editions = if p.editions == 1 {
                "1 edition".into()
            } else {
                format!("{} editions", p.editions)
            };
            let state = if count == 0 {
                "Unavailable"
            } else if p.blocked > 0 {
                "Blocked"
            } else if p.waiting > 0 {
                "Waiting"
            } else if p.checking > 0 {
                "Checking"
            } else {
                "Checked"
            };
            if p.ambiguous {
                format!("Verify identity · {editions} · {state}")
            } else {
                format!("{editions} · {state}")
            }
        } else if count == 0 {
            "No available editions".into()
        } else {
            format!(
                "{}/{} checked · {} waiting · {} checking · {} blocked",
                p.checked, count, p.waiting, p.checking, p.blocked
            )
        };
        if p.ambiguous && matches!(group, Group::Series(_) | Group::Season(..)) {
            subtitle = format!("Verify identity · {subtitle}");
        }
        if p.unavailable > 0 && !(count == 0 && matches!(group, Group::Item(..))) {
            subtitle.push_str(&format!(" · {} unavailable", p.unavailable));
        }
        let exceptions = |name: &'static str, count: usize, filter| {
            let group = group.clone();
            div()
                .id((name, index))
                .text_xs()
                .text_color(rgb(WARNING))
                .child(format!("{count} {name}"))
                .when(!matches!(group, Group::Item(..)), |el| {
                    el.hover(|el| el.underline()).on_click(cx.listener(
                        move |view, _, window, cx| {
                            cx.stop_propagation();
                            view.open(Route::Browse(group.clone(), filter), window, cx);
                        },
                    ))
                })
        };
        let label = format!(
            "{title} · {subtitle} · {} review · {} missing",
            p.review, p.missing
        );
        self.row_button(index, label, cx)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(path_title(title))
                    .child(note(subtitle))
                    .when(!matches!(group, Group::Item(..)), |el| {
                        el.child(
                            div().mt_2().h(px(3.)).bg(rgb(LINE)).rounded_sm().child(
                                div()
                                    .w(relative(p.checked as f32 / count.max(1) as f32))
                                    .h_full()
                                    .rounded_sm()
                                    .bg(rgb(ACCENT)),
                            ),
                        )
                    }),
            )
            .when(p.review > 0, |el| {
                el.child(exceptions("review", p.review, Filter::Review))
            })
            .when(p.missing > 0, |el| {
                el.child(exceptions("missing", p.missing, Filter::Missing))
            })
            .child(div().text_lg().text_color(rgb(ACCENT)).child("›"))
            .on_click(cx.listener(move |view, _, window, cx| {
                view.open(Route::Browse(group.clone(), Filter::All), window, cx);
            }))
    }

    fn add_folder(&self, cx: &Context<Self>) -> Stateful<Div> {
        self.folder_action(
            button("add-folder", "+  Add folders")
                .aria_label("Add folders")
                .py_1(),
            cx,
            |view, _, cx| view.choose_folder(cx),
        )
    }

    fn folder_row(&self, index: usize, root: &LibraryRoot, cx: &Context<Self>) -> Div {
        let id = root.id;
        let editions = self
            .catalog
            .items
            .iter()
            .flat_map(|item| &item.editions)
            .filter(|e| e.root_id == id);
        let count = editions.clone().count();
        let unavailable: Vec<_> = editions.filter(|e| e.unavailable).map(|e| e.id).collect();
        let path = root.path.display().to_string();
        let confirmation = match &self.browser.current.route {
            Route::Folders { confirm } => confirm.as_ref().filter(|r| r.folder_id() == id).cloned(),
            _ => None,
        };
        let confirm = confirmation.is_some();
        let forgetting = matches!(confirmation, Some(Removal::Folder(_)));
        let (action, label) = match &confirmation {
            Some(Removal::Unavailable(..)) => ("Keep", "Confirm removal"),
            Some(Removal::Folder(_)) => ("Keep folder", "Forget folder"),
            None => ("Rescan", "Forget"),
        };
        let first = self.folder_action(
            secondary_button(("rescan", index), action)
                .py_1()
                .aria_label(format!("{action} {path}"))
                .track_focus(&self.browser.current.buttons[index]),
            cx,
            move |view, _, cx| {
                if confirm {
                    view.browser.current.route = Route::Folders { confirm: None };
                } else {
                    view.send(Command::Rescan(id), cx);
                }
            },
        );
        let second = self.folder_action(
            secondary_button((if confirm { "confirm" } else { "forget" }, index), label)
                .py_1()
                .aria_label(format!("{label} {path}"))
                .text_color(rgb(if confirm { WARNING } else { MUTED })),
            cx,
            move |view, window, cx| {
                if let Some(removal) = &confirmation {
                    window.focus(&view.focus, cx);
                    view.browser.current.route = Route::Folders { confirm: None };
                    view.send(removal.command(), cx);
                } else {
                    view.browser.current.route = Route::Folders {
                        confirm: Some(Removal::Folder(id)),
                    };
                    view.focus_row(index, window, cx);
                }
            },
        );
        let mut summary = if count == 1 {
            "1 edition".into()
        } else {
            format!("{count} editions")
        };
        let mut controls = div().mt_2().flex().items_center().gap_2();
        if !unavailable.is_empty() {
            summary.push_str(&format!(" · {} unavailable", unavailable.len()));
        }
        controls = controls.child(div().flex_1().min_w_0().child(note(summary)));
        if !confirm && !unavailable.is_empty() {
            controls = controls.child(
                self.folder_action(
                    secondary_button(("remove-unavailable", index), "Remove unavailable")
                        .py_1()
                        .aria_label(format!("Remove unavailable entries from {path}")),
                    cx,
                    move |view, window, cx| {
                        view.browser.current.route = Route::Folders {
                            confirm: Some(Removal::Unavailable(id, unavailable.clone())),
                        };
                        view.focus_row(index, window, cx);
                    },
                ),
            );
        }
        row().child(path_title(path)).child(if forgetting {
            controls.child(second).child(first)
        } else {
            controls.child(first).child(second)
        })
    }

    fn target_row(&self, index: usize, target: Target, cx: &Context<Self>) -> Stateful<Div> {
        let enabled = matches!(&self.browser.current.route, Route::Targets(selected) if selected.contains(&target));
        let label = target.label();
        let name = format!("{} {label}", if enabled { "Remove" } else { "Add" });
        self.row_button(index, name, cx)
            .py_2()
            .child(
                div()
                    .size_4()
                    .border_1()
                    .rounded_sm()
                    .border_color(rgb(if enabled { ACCENT } else { MUTED }))
                    .when(enabled, |el| {
                        el.bg(rgb(ACCENT))
                            .text_color(rgb(0x14210e))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child("✓")
                    }),
            )
            .child(div().flex_1().child(label))
            .when(target == Target::Bilingual, |el| {
                el.child(note("One bilingual track"))
            })
            .when(target == Target::PreferSimplified, |el| {
                el.child(note("Prefer Simplified Chinese"))
            })
            .on_click(cx.listener(move |view, _, _, cx| {
                if let Route::Targets(selected) = &mut view.browser.current.route {
                    if selected.contains(&target) {
                        selected.retain(|t| *t != target);
                    } else {
                        selected.push(target);
                    }
                    cx.notify();
                }
            }))
    }

    fn edition_row(&self, index: usize, edition: &Edition, cx: &Context<Self>) -> Div {
        let (state, color) = if edition.unavailable {
            (
                "Unavailable · Reconnect and rescan, or use Remove unavailable in Folders",
                WARNING,
            )
        } else {
            match edition.state {
                EditionState::Idle => ("Waiting", MUTED),
                EditionState::Queued => ("Queued", MUTED),
                EditionState::Paused => ("Paused", MUTED),
                EditionState::Checking => ("Checking", ACCENT),
                EditionState::Blocked => ("Blocked", WARNING),
                EditionState::Checked => ("Checked", ACCENT),
            }
        };
        let id = edition.id;
        let path = edition.path.clone();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let mut actions = div()
            .flex()
            .gap_2()
            .items_center()
            .child(div().text_color(rgb(color)).flex_1().min_w_0().child(state))
            .when(!edition.unavailable, |el| {
                el.child(
                    secondary_button(("open-video", index), "Open video")
                        .py_1()
                        .track_focus(&self.browser.current.buttons[index])
                        .aria_label(format!("Open {name} in Sync subtitles"))
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            window.focus(&view.focus, cx);
                            view.read_video(path.clone(), cx);
                            cx.notify();
                        })),
                )
            });
        if edition.has_preview {
            actions = actions.child(
                button(("preview", index), "Inspect")
                    .when(edition.unavailable, |el| {
                        el.track_focus(&self.browser.current.buttons[index])
                    })
                    .py_1()
                    .cursor_pointer()
                    .aria_label(format!("Inspect {name}"))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.inspect_edition(id, name.clone(), window, cx);
                    })),
            );
        }
        row()
            .flex()
            .flex_col()
            .gap_1()
            .child(path_title(edition.path.display().to_string()))
            .child(actions)
            .when(
                edition.state != EditionState::Checked
                    && (edition.has_preview || !edition.results.is_empty()),
                |el| el.child(note("Last available evidence · Check incomplete")),
            )
            .when_some(edition.audio.as_ref(), |el, audio| {
                el.child(note(audio.clone()))
            })
            .when_some(edition.source_summary.as_ref(), |el, summary| {
                el.child(note(summary.clone()))
            })
            .when_some(edition.error.as_ref(), |el, error| {
                el.child(div().text_color(rgb(WARNING)).child(error.clone()))
            })
            .children(
                edition
                    .publications
                    .iter()
                    .filter(|p| p.state != SaveState::Undone)
                    .map(|p| self.publication_row(p, cx)),
            )
            .children(edition.results.iter().map(|result| {
                let verdict = match result.verdict {
                    Verdict::Missing => "Missing",
                    Verdict::Review => "Review",
                };
                div()
                    .mt_1()
                    .child(
                        div()
                            .text_color(rgb(WARNING))
                            .child(format!("{} · {verdict}", result.target.label())),
                    )
                    .child(note(result.detail.clone()))
            }))
    }

    pub(super) fn publication_row(&self, publication: &Publication, cx: &Context<Self>) -> Div {
        let id = publication.id;
        let state = publication.state;
        let status = match state {
            SaveState::Saved => "Saved",
            SaveState::Unverified => "Could not verify saved copy · Check the file and its backup",
            SaveState::Exported => "Local export only",
            SaveState::Blocked => "Save failed",
            SaveState::Interrupted => "Verify interrupted save",
            SaveState::Undone => "Undone",
        };
        let mut line = div().flex().items_center().gap_2().child(
            div()
                .flex_1()
                .min_w_0()
                .child(note(format!("{} · {status}", publication.target.label())))
                .child(path_title(publication.path.display().to_string()))
                .when_some(publication.detail.as_ref(), |el, detail| {
                    el.child(note(detail.clone()))
                }),
        );
        if matches!(
            state,
            SaveState::Interrupted | SaveState::Saved | SaveState::Unverified | SaveState::Exported
        ) {
            let interrupted = state == SaveState::Interrupted;
            let action = if interrupted { "Verify" } else { "Undo" };
            line = line.child(
                self.folder_action(
                    secondary_button(("publication", id as usize), action)
                        .aria_label(format!(
                            "{action} {} · {}",
                            publication.target.label(),
                            publication.path.display()
                        ))
                        .py_1(),
                    cx,
                    move |view, window, cx| {
                        window.focus(&view.focus, cx);
                        view.send(
                            if interrupted {
                                Command::Recover(id)
                            } else {
                                Command::Undo(id)
                            },
                            cx,
                        )
                    },
                ),
            );
        }
        if publication.needs_refresh {
            line = line.child(
                self.folder_action(
                    secondary_button(("retry-refresh", id as usize), "Retry Plex refresh")
                        .aria_label(format!(
                            "Retry Plex refresh for {}",
                            publication.path.display()
                        ))
                        .py_1(),
                    cx,
                    move |view, window, cx| {
                        window.focus(&view.focus, cx);
                        view.send(Command::RetryRefresh(id), cx);
                    },
                ),
            );
        }
        line
    }
}

pub(super) fn panel() -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .px_4()
        .py_2()
        .flex_shrink_0()
        .border_b_1()
        .border_color(rgb(LINE))
}

pub(super) fn row() -> Div {
    div()
        .w_full()
        .px_4()
        .py_3()
        .border_b_1()
        .border_color(rgb(LINE))
}

pub(super) fn note(text: impl IntoElement) -> Div {
    div().text_xs().text_color(rgb(MUTED)).child(text)
}

pub(super) fn path_title(path: String) -> Div {
    div()
        .truncate()
        .text_ellipsis_middle()
        .font_weight(FontWeight::SEMIBOLD)
        .child(path)
}
