//! How the open row or title looks.

use gpui::{
    AnyElement, Context, Div, FontWeight, MouseButton, Role, Stateful, div, prelude::*, px, rgb,
};
use reelign_app::{
    Change, Command, Doubt, Edition, Fix, Item, Preview, Problem, Proposal, Save, SaveState,
    Shared, Target, Verdict,
};

use super::{
    Answer, Library, Loaded, PANEL_PADDING, Panel,
    picture::{picture, sample},
};
use crate::{
    library::{
        map::group_name,
        shelf::{
            Decision, Key, Kind, Mark, brief, destination, item_name, mark, number, plural,
            seconds, status,
        },
        summary::choice,
    },
    theme::{LINE, PAPER, SOFT, link, primary, quiet, soft},
};

/// The panel's main button. One identity lets the pointer state survive the next decision.
const ANSWER: &str = "answer";

impl Library {
    pub(in crate::library) fn side(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let content = match self.panel.as_ref()? {
            Panel::Row(key) => self.row_panel(key, cx)?,
            Panel::Title(id) => match self.shelf.decision_for(*id) {
                Some(index) => self.decision(index, cx),
                None => {
                    let (item, edition) = self.shelf.find(*id)?;
                    self.settled(item, edition, cx)
                }
            },
        };
        let close = quiet("close-panel", "Close")
            .cursor_pointer()
            .on_click(cx.listener(|view, _, window, cx| view.show(None, window, cx)));
        Some(
            div()
                .id("panel")
                .size_full()
                .overflow_y_scroll()
                .bg(rgb(PAPER))
                .px(px(PANEL_PADDING))
                .pt(px(18.))
                .pb_8()
                .child(
                    div()
                        .relative()
                        .child(content)
                        .child(close.absolute().top(px(-7.)).right(px(-11.))),
                )
                .children(self.error.as_ref().map(|error| alert(error).mt_4()))
                .children(self.taken_back(cx).map(|undo| undo.mt_5()))
                .into_any_element(),
        )
    }

    /// Says what the last answer did, with a way back.
    pub(in crate::library) fn taken_back(&self, cx: &Context<Self>) -> Option<Div> {
        let name = |id: i64| {
            self.shelf
                .find(id)
                .map_or_else(String::new, |(item, _)| item_name(item))
        };
        let titles = |mut ids: Vec<i64>| {
            ids.dedup();
            match ids.as_slice() {
                [only] => name(*only),
                many => plural(many.len(), "title"),
            }
        };
        let answer = self.last.as_ref()?;
        let exported = match answer {
            Answer::Saved(saved) => saved
                .iter()
                .filter_map(|&(id, target)| self.copy(id, target))
                .find(|copy| copy.state == SaveState::Exported)
                .map(|copy| copy.path.clone()),
            _ => None,
        };
        let text = match answer {
            Answer::Saved(saved) if exported.is_some() => format!(
                "Saved {} in Reelign’s exports folder.",
                match saved.len() {
                    1 => "a fixed copy".into(),
                    n => format!("{} fixed copies", number(n)),
                }
            ),
            Answer::Saved(saved) => {
                format!("Fixed {}.", titles(saved.iter().map(|s| s.0).collect()))
            }
            Answer::Left(left) => {
                format!(
                    "Left {} as is.",
                    titles(left.iter().map(|q| q.edition).collect())
                )
            }
            Answer::Split(name) => format!("{name} is now listed as separate films."),
        };
        Some(
            div()
                .flex()
                .flex_wrap()
                .gap_x_2()
                .text_color(rgb(SOFT))
                .child(text)
                .when_some(exported, |el, path| {
                    el.child(
                        link("show-copy", "Show")
                            .aria_label("Show the copy in its folder")
                            .cursor_pointer()
                            .on_click(move |_, _, cx| cx.reveal_path(&path)),
                    )
                })
                .child(
                    self.folder_action(link("undo", "Undo"), cx, |view, window, cx| {
                        view.take_back(window, cx)
                    }),
                ),
        )
    }

    fn row_panel(&self, key: &Key, cx: &Context<Self>) -> Option<Div> {
        let row = self.shelf.row(key)?;
        let items = &self.shelf.catalog.items;
        let count = self.shelf.tally(row.items());
        let mut text = match row.kind() {
            Kind::Series => format!(
                "{}, each with its own timing.",
                plural(row.items().count(), "film")
            ),
            _ if *key == Key::Loose => format!("{}.", plural(row.items().count(), "file")),
            _ => format!(
                "{}, {}.",
                plural(row.groups.len(), "season"),
                plural(row.items().count(), "episode")
            ),
        };
        match count.needs_user() {
            0 => {}
            1 => text.push_str(" 1 needs you."),
            n => text.push_str(&format!(" {} need you.", number(n))),
        }
        let entry = |index: usize, name: String, group: &[usize]| {
            let decision = self
                .shelf
                .decisions
                .iter()
                .filter(|d| d.cases.iter().any(|case| group.contains(&case.item)));
            let state = match decision.clone().count() {
                0 => match self.shelf.tally(group.iter().copied()) {
                    count if count.total == 0 => "not found".into(),
                    count if count.waiting + count.checking > 0 => "to check".into(),
                    _ if group.len() == 1 => status(&items[group[0]]),
                    _ => "in sync".into(),
                },
                1 => decision
                    .clone()
                    .next()
                    .map_or_else(String::new, |d| self.shelf.brief(d)),
                n => plural(n, "problem"),
            };
            let target = decision
                .clone()
                .next()
                .map(|d| self.shelf.edition(d.cases[0]).id)
                .or_else(|| Some(items[*group.first()?].editions.first()?.id));
            choice(("part", index), name, state).on_click(cx.listener(
                move |view, _, window, cx| {
                    view.show(target.map(Panel::Title), window, cx);
                },
            ))
        };
        let parts: Vec<_> = match row.kind() {
            Kind::Series => row
                .items()
                .enumerate()
                .map(|(n, i)| entry(n, items[i].title.clone(), &[i]))
                .collect(),
            _ => row
                .groups
                .iter()
                .enumerate()
                .map(|(n, (season, group))| entry(n, group_name(row, *season), group))
                .collect(),
        };
        let editions: Vec<_> = row
            .items()
            .flat_map(|i| &items[i].editions)
            .filter(|e| !e.unavailable)
            .map(|e| e.id)
            .collect();
        let series = row
            .items()
            .next()
            .and_then(|i| items[i].series.clone())
            .filter(|_| row.kind() == Kind::Series);
        Some(
            heading(row.name.clone(), text)
                .child(div().mt_4().children(parts))
                .when(!editions.is_empty(), |el| {
                    el.child(div().mt_3().flex().child(self.action(
                        link("recheck-row", "Check all again"),
                        cx,
                        move |view, _, cx| view.recheck(editions.clone(), cx),
                    )))
                })
                .when_some(series, |el, series| {
                    let why = match series.evidence {
                        Shared::Folder => "Grouped because they share a folder.",
                        Shared::Titles => "Grouped because their titles match.",
                    };
                    el.child(
                        div()
                            .mt_4()
                            .flex()
                            .flex_wrap()
                            .gap_x_2()
                            .child(soft(why))
                            .child(self.action(
                                link("split", "Not a series"),
                                cx,
                                move |view, window, cx| {
                                    let series = series.name.clone();
                                    view.show(None, window, cx);
                                    view.begin(Answer::Split(series.clone()));
                                    let together = false;
                                    view.send(Command::GroupFilms { series, together }, cx);
                                },
                            )),
                    )
                }),
        )
    }

    fn decision(&self, index: usize, cx: &Context<Self>) -> Div {
        let decision = &self.shelf.decisions[index];
        let case = decision.cases[0];
        let (item, edition) = (self.shelf.item(case), self.shelf.edition(case));
        let scope = self.scope(decision, item);
        let sentence = self.shelf.sentence(decision);
        let mut content = heading(self.shelf.title(decision), join(&scope, &sentence));
        if item.editions.len() > 1 {
            content = content.child(soft(file_name(edition)).text_sm());
        }
        let files = match self.evidence.as_ref().map(|e| &e.state) {
            Some(Loaded::Ready(inspection)) => inspection.files.as_slice(),
            _ => &[],
        };
        let shown = self.shown(edition, case.problem, files);
        if let (Some(evidence), Some(file)) = (&self.evidence, shown.and_then(|i| files.get(i)))
            && let Loaded::Ready(inspection) = &evidence.state
        {
            let draggable = self.can_adjust(case.problem);
            content = content
                .child(
                    picture(file, &inspection.speech, evidence.shift)
                        .when(draggable, |lanes| lanes.child(self.handle(cx))),
                )
                .child(sample(file, evidence.shift));
        } else if matches!(
            self.evidence.as_ref().map(|e| &e.state),
            Some(Loaded::Loading { .. })
        ) {
            content = content.child(soft("Loading the timing…").mt_4());
        }
        if let Problem::Result(target, Verdict::Review(Doubt::Choice)) = case.problem {
            content = content.child(self.file_choice(edition, target, files, shown, cx));
        }
        if self.evidence.as_ref().is_some_and(|e| e.adjusting) {
            content = content.child(self.adjustment(cx));
        }
        content
            .child(self.buttons(index, decision, files, shown, cx))
            .children(
                self.outcome(decision, files, shown)
                    .map(|text| soft(text).mt_3().text_sm()),
            )
            .child(self.links(edition, cx))
    }

    fn scope(&self, decision: &Decision, item: &Item) -> String {
        match self.shelf.titles(decision) {
            1 => self.place(item),
            n => format!("{}.", plural(n, "episode")),
        }
    }

    /// "Film 2 of 3 in Lantern Street."
    fn place(&self, item: &Item) -> String {
        item.series.as_ref().map_or_else(String::new, |series| {
            let films = self
                .shelf
                .row(&Key::Series(series.name.clone()))
                .map_or(0, |row| row.items().count());
            format!("Film {} of {films} in {}.", series.position, series.name)
        })
    }

    /// The candidate behind the current problem.
    fn shown(&self, edition: &Edition, problem: Problem, files: &[Preview]) -> Option<usize> {
        let first = |test: &dyn Fn(&Preview) -> bool| files.iter().position(test);
        match problem {
            Problem::Result(_, Verdict::Fix { candidate, .. }) => Some(candidate),
            Problem::Result(target, Verdict::Review(Doubt::Choice)) => self
                .evidence
                .as_ref()
                .and_then(|e| e.picked)
                .or_else(|| fitting(edition, target, files).next()),
            Problem::Result(_, Verdict::Review(Doubt::Cut)) => {
                first(&|f| f.proposal == Proposal::Sections)
            }
            Problem::Result(_, Verdict::Review(_)) => first(&|f| !f.cues.is_empty()),
            _ => None,
        }
    }

    fn can_adjust(&self, problem: Problem) -> bool {
        matches!(
            problem,
            Problem::Result(
                _,
                Verdict::Fix { .. } | Verdict::Review(Doubt::Choice | Doubt::Cut)
            )
        )
    }

    fn file_choice(
        &self,
        edition: &Edition,
        target: Target,
        files: &[Preview],
        shown: Option<usize>,
        cx: &Context<Self>,
    ) -> Div {
        div()
            .mt_4()
            .flex()
            .flex_col()
            .children(fitting(edition, target, files).map(|i| {
                let selected = shown == Some(i);
                let folder = std::path::Path::new(&files[i].source);
                let name = folder.file_name().map_or_else(
                    || files[i].source.clone(),
                    |name| name.to_string_lossy().into_owned(),
                );
                choice(("file", i), name, change(&files[i]))
                    .aria_selected(selected)
                    .when(selected, |el| {
                        el.font_weight(FontWeight::SEMIBOLD).border_color(rgb(LINE))
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(evidence) = &mut view.evidence {
                            evidence.picked = Some(i);
                            evidence.shift = 0;
                            cx.notify();
                        }
                    }))
            }))
    }

    /// An invisible strip over the picture that moves the subtitles sideways.
    fn handle(&self, cx: &Context<Self>) -> Stateful<Div> {
        div()
            .id("drag")
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .h(px(28.))
            .cursor_col_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &gpui::MouseDownEvent, _, cx| {
                    if let Some(evidence) = &mut view.evidence {
                        evidence.adjusting = true;
                        evidence.drag = Some((event.position.x, evidence.shift));
                        cx.notify();
                    }
                }),
            )
    }

    fn adjustment(&self, cx: &Context<Self>) -> Div {
        let shift = self.evidence.as_ref().map_or(0, |e| e.shift);
        let text = match shift {
            0 => "As proposed".into(),
            ms => format!(
                "{} {}",
                seconds(ms),
                if ms < 0 {
                    "earlier than proposed"
                } else {
                    "later than proposed"
                }
            ),
        };
        let nudge = |id: &'static str, sign: &'static str, name: &'static str, ms: i64| {
            quiet(id, sign)
                .aria_label(name)
                .cursor_pointer()
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Some(evidence) = &mut view.evidence {
                        evidence.shift += ms;
                        cx.notify();
                    }
                }))
        };
        div()
            .mt_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .ml(px(-11.))
                    .child(nudge(
                        "earlier",
                        "−",
                        "Show a tenth of a second earlier",
                        -100,
                    ))
                    .child(
                        div()
                            .id("shift")
                            .role(Role::Status)
                            .min_w(px(150.))
                            .text_center()
                            .child(text),
                    )
                    .child(nudge("later", "+", "Show a tenth of a second later", 100)),
            )
            .child(soft("Or drag the dark bars.").text_sm())
    }

    fn buttons(
        &self,
        index: usize,
        decision: &Decision,
        files: &[Preview],
        shown: Option<usize>,
        cx: &Context<Self>,
    ) -> Div {
        let case = decision.cases[0];
        let titles = self.shelf.titles(decision);
        let edition = self.shelf.edition(case);
        let shift = self.evidence.as_ref().map_or(0, |e| e.shift);
        let row = div().mt_5().flex().flex_wrap().items_center().gap_1();
        let leave = |label| {
            self.action(quiet("leave", label), cx, move |view, _, cx| {
                view.leave(index, cx)
            })
        };
        let again = || {
            self.action(primary(ANSWER, "Check again"), cx, move |view, _, cx| {
                view.check_again(&[index], cx)
            })
        };
        let open = |button: Stateful<Div>| {
            let path = edition.path.clone();
            button
                .cursor_pointer()
                .on_click(cx.listener(move |view, _, window, cx| {
                    window.focus(&view.focus, cx);
                    view.read_video(path.clone(), cx);
                    cx.notify();
                }))
        };
        let row = match case.problem {
            Problem::Unconfirmed(id) => {
                let interrupted = edition
                    .publications
                    .iter()
                    .any(|p| p.id == id && p.state == SaveState::Interrupted);
                let label = if interrupted {
                    "Check what was saved"
                } else {
                    "Undo the save"
                };
                return row.child(self.folder_action(
                    primary(ANSWER, label),
                    cx,
                    move |view, _, cx| {
                        view.send(
                            if interrupted {
                                Command::Recover(id)
                            } else {
                                Command::Undo(vec![id])
                            },
                            cx,
                        )
                    },
                ));
            }
            Problem::Blocked => return row.child(again()).child(leave("Ignore")),
            Problem::Result(_, Verdict::Missing) => {
                return row.child(again()).child(leave("Leave without"));
            }
            Problem::Result(_, Verdict::Fix { change, .. }) => {
                let verb = if change == Change::Copy && shift == 0 {
                    "Copy"
                } else {
                    "Fix"
                };
                let label = if titles > 1 {
                    format!("{verb} all {}", number(titles))
                } else {
                    verb.to_owned()
                };
                row.child(
                    self.folder_action(primary(ANSWER, label), cx, move |view, _, cx| {
                        view.save(&[index], shift, cx)
                    }),
                )
            }
            Problem::Result(target, Verdict::Review(Doubt::Choice | Doubt::Cut)) => {
                let fix = shown.and_then(|i| {
                    let file = files.get(i)?;
                    Some(Fix {
                        approval: file.approval?,
                        target,
                        save: self.save_as(edition, target, file, files),
                        shift_ms: shift,
                    })
                });
                let id = edition.id;
                match fix {
                    Some(fix) => row.child(self.folder_action(
                        primary(
                            ANSWER,
                            if fix.save == Save::Export {
                                "Save a fixed copy"
                            } else {
                                "Use this file"
                            },
                        ),
                        cx,
                        move |view, _, cx| view.publish(vec![(id, fix)], cx),
                    )),
                    None => row.child(open(primary(ANSWER, "Open video"))),
                }
            }
            Problem::Result(..) => row.child(open(primary(ANSWER, "Open video"))),
        };
        row.child(leave("Leave as is")).when(
            self.can_adjust(case.problem)
                && !files.is_empty()
                && self.evidence.as_ref().is_some_and(|e| !e.adjusting),
            |row| {
                row.child(
                    quiet("adjust", "Adjust")
                        .cursor_pointer()
                        .on_click(cx.listener(|view, _, _, cx| {
                            if let Some(evidence) = &mut view.evidence {
                                evidence.adjusting = true;
                                cx.notify();
                            }
                        })),
                )
            },
        )
    }

    fn save_as(
        &self,
        edition: &Edition,
        target: Target,
        file: &Preview,
        files: &[Preview],
    ) -> Save {
        if file.proposal == Proposal::Sections {
            return Save::Export;
        }
        destination(
            files
                .iter()
                .any(|f| f.occupies_destination(&edition.path, target)),
        )
    }

    /// Where the fix will go. The original always stays as it is.
    fn outcome(
        &self,
        decision: &Decision,
        files: &[Preview],
        shown: Option<usize>,
    ) -> Option<String> {
        let case = decision.cases[0];
        let edition = self.shelf.edition(case);
        let (target, save) = match case.problem {
            Problem::Result(target, Verdict::Fix { name_taken, .. }) => {
                (target, destination(name_taken))
            }
            Problem::Result(target, Verdict::Review(Doubt::Choice | Doubt::Cut)) => {
                let file = files.get(shown?)?;
                file.approval?;
                (target, self.save_as(edition, target, file, files))
            }
            _ => return None,
        };
        let many = self.shelf.titles(decision) > 1;
        Some(match save {
            Save::Export
                if case.problem == Problem::Result(target, Verdict::Review(Doubt::Cut)) =>
            {
                "Check the lines around each cut first. The copy goes to Reelign’s exports folder."
                    .into()
            }
            Save::Export => format!(
                "Your own {} the name a player looks for, so the fixed {} to Reelign’s exports folder.",
                if many {
                    "files already have"
                } else {
                    "file already has"
                },
                if many { "copies go" } else { "copy goes" },
            ),
            _ if many => "Saves a new file next to each video. Your files stay as they are.".into(),
            _ => format!(
                "Saves {} next to the video. Your files stay as they are.",
                target
                    .sidecar_path(&edition.path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            ),
        })
    }

    /// A title with nothing left to decide.
    fn settled(&self, item: &Item, edition: &Edition, cx: &Context<Self>) -> Div {
        let state = mark(item);
        let text = match state {
            Mark::Waiting => "Not checked yet.".into(),
            Mark::Checking => "Being checked now.".into(),
            Mark::Gone => {
                "The last scan didn’t find this file. Reconnect the drive, then look for new videos in Settings.".into()
            }
            _ => sentence_case(&status(item)),
        };
        let mut content = heading(item_name(item), join(&self.place(item), &text));
        if let Some(evidence) = &self.evidence
            && let Loaded::Ready(inspection) = &evidence.state
            && state == Mark::Fine
            && let Some(file) = inspection
                .files
                .iter()
                .find(|f| f.proposal == Proposal::InSync)
                .or_else(|| inspection.files.first().filter(|f| !f.cues.is_empty()))
        {
            content = content.child(picture(file, &inspection.speech, 0));
        }
        let editions: Vec<_> = item
            .editions
            .iter()
            .filter(|e| !e.unavailable)
            .map(|e| e.id)
            .collect();
        content
            .children(
                item.editions
                    .iter()
                    .flat_map(|e| &e.publications)
                    .filter(|p| p.state != SaveState::Undone)
                    .map(|p| self.publication_row(p, cx).mt_4()),
            )
            .when(!editions.is_empty() && state != Mark::Checking, |el| {
                let label = if state == Mark::Waiting {
                    "Check now"
                } else {
                    "Check again"
                };
                el.child(div().mt_5().flex().ml(px(-11.)).child(self.action(
                    quiet("check-title", label),
                    cx,
                    move |view, _, cx| view.recheck(editions.clone(), cx),
                )))
            })
            .child(self.links(edition, cx))
    }

    fn links(&self, edition: &Edition, cx: &Context<Self>) -> Div {
        let id = edition.id;
        div().mt_6().flex().child(
            link("details", "Files and details")
                .cursor_pointer()
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.open_details(id, window, cx);
                })),
        )
    }
}

fn heading(name: String, text: String) -> Div {
    div()
        .child(
            div()
                .text_size(px(19.))
                .line_height(px(25.))
                .font_weight(FontWeight::SEMIBOLD)
                // Leave room for the close button.
                .pr(px(56.))
                .child(name),
        )
        .child(soft(text).mt_1())
}

pub(in crate::library) fn alert(error: &str) -> Stateful<Div> {
    div()
        .id("error")
        .role(Role::Alert)
        .aria_label(error.to_owned())
        .pl_3()
        .border_l_2()
        .border_color(rgb(crate::theme::TODO))
        .child(error.to_owned())
}

fn join(a: &str, b: &str) -> String {
    [a, b]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn sentence_case(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string());
    format!("{}{}.", first.unwrap_or_default(), chars.as_str())
}

fn file_name(edition: &Edition) -> String {
    edition
        .path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn fitting(edition: &Edition, target: Target, files: &[Preview]) -> impl Iterator<Item = usize> {
    files
        .iter()
        .enumerate()
        .filter(move |(_, f)| f.change().is_some() && f.supports_target(&edition.path, target))
        .map(|(i, _)| i)
}

fn change(file: &Preview) -> String {
    file.change().map_or_else(String::new, |change| {
        brief(Problem::Result(
            Target::English,
            Verdict::Fix {
                candidate: 0,
                change,
                name_taken: false,
            },
        ))
    })
}
