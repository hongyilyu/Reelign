//! How the open row or title looks.

use gpui::{
    AnyElement, Context, Div, FontWeight, MouseButton, Role, SharedString, Stateful, div,
    prelude::*, px, rgb,
};
use reelign_app::{
    AiTiming, Change, Command, Doubt, Edition, Fix, Gap, Item, Outcome, Preview, Problem, Proposal,
    Save, SavePreference, SaveState, Shared, Target, Verdict,
};

use super::{
    Answer, Library, Loaded, PANEL_PADDING, Panel, Sent,
    picture::{legend, picture, sample},
};
use crate::{
    library::{
        map::group_name,
        shelf::{
            Case, Decision, Key, Kind, Mark, Topic, brief_change, item_name, mark, number,
            open_search, plural, reasons, seconds, status, subject, text_only,
        },
        summary::choice,
    },
    theme::{LINE, PAPER, SOFT, link, primary, quiet, soft},
};

/// The panel's main button. One identity lets the pointer state survive the next decision.
const ANSWER: &str = "answer";

impl Library {
    /// What there is to read scrolls. Controls stay below it, in view at any height,
    /// except those of a guess, see `decision`.
    /// `alone` means that the panel fills a small window.
    pub(in crate::library) fn side(&self, alone: bool, cx: &Context<Self>) -> Option<AnyElement> {
        // Room for the picture matters most while the subtitles are being moved.
        let tight = alone && self.adjusting();
        let mut error = self.error.as_ref();
        let (content, controls) = match self.panel.as_ref()? {
            Panel::Row(key) => (self.row_panel(key, cx)?, div()),
            Panel::Title(subject) => match self.shelf.decision_for(*subject) {
                Some(index) => {
                    let decision = &self.shelf.decisions[index];
                    // A failed undo is already the sentence above.
                    error = error.filter(|error| **error != self.shelf.sentence(decision));
                    self.decision(decision, subject.0, tight, cx)
                }
                None => {
                    let (item, edition) = self.shelf.find(subject.0)?;
                    self.settled(item, edition, cx)
                }
            },
        };
        let undo = (!tight).then(|| self.taken_back(cx)).flatten();
        // Its own ground, since the picture can scroll below it.
        let close = quiet("close-panel", "Close")
            .bg(rgb(PAPER))
            .cursor_pointer()
            .on_click(cx.listener(|view, _, window, cx| view.show(None, window, cx)));
        Some(
            div()
                .track_focus(&self.panel_focus)
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .bg(rgb(PAPER))
                .py(px(18.))
                .child(
                    div()
                        // Every title starts at its top.
                        .id(SharedString::from(format!("panel {:?}", self.panel)))
                        .min_h_0()
                        .overflow_y_scroll()
                        .px(px(PANEL_PADDING))
                        .child(content),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(PANEL_PADDING))
                        .child(controls)
                        .children(error.map(|error| alert(error).mt_4()))
                        .children(undo.map(|undo| undo.mt_5())),
                )
                .child(close.absolute().top(px(11.)).right(px(PANEL_PADDING - 11.)))
                .into_any_element(),
        )
    }

    /// Says what the last answer did, with a way back.
    pub(in crate::library) fn taken_back(&self, cx: &Context<Self>) -> Option<Div> {
        let (answer, _) = self
            .last
            .as_ref()
            .filter(|(answer, _)| self.stands(answer))?;
        let mut exported = None;
        let text = match answer {
            Answer::Saved(saved) => {
                let copies = || {
                    let copy = |&(id, copy): &(i64, i64)| Some((id, self.copy(id, copy)?));
                    saved.iter().filter_map(copy)
                };
                let mut exports = copies().filter(|(_, c)| c.state == SaveState::Exported);
                exported = exports.next().map(|(_, copy)| copy.path.clone());
                let away = usize::from(exported.is_some()) + exports.count();
                let files = copies().map(|(id, _)| id).collect();
                let mut text = format!("Saved {}.", self.shelf.names(&files));
                if copies().any(|(_, copy)| copy.needs_refresh) {
                    text.push_str(" Plex refresh pending. Retry from the saved copy.");
                }
                match away {
                    0 => {}
                    n if n == copies().count() => {
                        text.push_str(" Saved in Reelign’s exports folder.");
                    }
                    n => {
                        text.push_str(&format!(" {} went to Reelign’s exports folder.", number(n)))
                    }
                }
                text
            }
            Answer::Left(left) => {
                let files = left.iter().map(|q| q.edition).collect();
                format!("Left {} as is.", self.shelf.names(&files))
            }
            Answer::Needs { text, .. } => text.clone(),
            Answer::Split(name) => format!("{name} is now listed as separate films."),
        };
        Some(
            div()
                .flex()
                .flex_wrap()
                .gap_x_2()
                .text_color(rgb(SOFT))
                .child(div().max_w_full().child(text))
                .when_some(exported, |el, path| {
                    el.child(
                        link("show-copy", "Show")
                            .aria_label("Show the copy in its folder")
                            .cursor_pointer()
                            .on_click(move |_, _, cx| cx.reveal_path(&path)),
                    )
                })
                .child(
                    self.folder_action(link("undo", "Undo"), cx, |view, _, cx| view.take_back(cx)),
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
                    count if count.all() == 0 => "not found".into(),
                    count if count.waiting + count.checking > 0 => "to check".into(),
                    _ if group.len() == 1 => status(&items[group[0]]),
                    count if count.timing > 0 => "waiting for AI timing".into(),
                    count if count.total == 0 => "no subtitles needed".into(),
                    _ => "settled".into(),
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
                .map(|d| self.shelf.subject(d.cases[0]))
                .or_else(|| Some(subject(&items[*group.first()?])));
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
            .filter(|e| e.wanted())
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
                                    view.begin(Sent::Answer(Answer::Split(series.clone())));
                                    let together = false;
                                    view.send(Command::GroupFilms { series, together }, cx);
                                },
                            )),
                    )
                }),
        )
    }

    fn decision(
        &self,
        decision: &Decision,
        open: i64,
        tight: bool,
        cx: &Context<Self>,
    ) -> (Div, Div) {
        // The picture belongs to the open file, so the rest of the panel does too.
        let shown = |&&case: &&Case| self.shelf.edition(case).id == open;
        let case = decision.cases.iter().find(shown).copied();
        let case = case.unwrap_or(decision.cases[0]);
        let (item, edition) = (self.shelf.item(case), self.shelf.edition(case));
        let sentence = self.shelf.sentence(decision);
        let language = self.shelf.prefix(case).map(|name| format!("{name}."));
        let scope = join(&language.unwrap_or_default(), &self.scope(decision, item));
        let mut content = heading(self.shelf.title(decision), join(&scope, &sentence));
        if item.editions.len() > 1 && decision.cases.len() == 1 {
            content = content.child(soft(file_name(edition)).text_sm());
        }
        // The sentence gives them if they are the problem.
        let gaps = self.shelf.gaps(case);
        if !gaps.is_empty() && !matches!(case.problem, Problem::Result(_, Verdict::Blocked)) {
            content = content.child(soft(reasons(gaps)).mt_2());
        }
        let guess = self.shelf.outcome(case).is_some_and(|o| o.guess);
        if guess {
            let doubt = if case.problem.target().is_some_and(Target::chinese) {
                "The text doesn’t show which kind of Chinese it is. Read the lines first."
            } else {
                "The file could be in another of your languages. Read the lines first."
            };
            content = content.child(soft(doubt).mt_2());
        } else if matches!(case.problem, Problem::Result(_, Verdict::Missing)) {
            let other = |r: &&Outcome| r.guess && !r.target.chinese();
            let note = edition.results.iter().find(other).map(guess_note);
            content = content.children(note.map(|note| soft(note).mt_2()));
        }
        let candidates = case
            .problem
            .target()
            .and_then(|target| edition.outcome(target))
            .map_or(&[][..], |outcome| &outcome.files);
        let evidence = self.evidence.as_ref();
        let shift = evidence.map_or(0, |e| e.shift);
        let fixes = self.fixes(&decision.cases);
        match evidence.map(|e| &e.state) {
            Some(Loaded::Ready(inspection)) => {
                let shown = self.shown(case);
                if candidates.len() > 1 && fixes.is_some() {
                    let index = shown.map(|(index, _)| index);
                    content = content.child(file_choice(&inspection.files, candidates, index, cx));
                }
                if let Some((_, file)) = shown {
                    // The picture shows a shift, but not why a file without one needs a look.
                    let looks_fine = matches!(
                        case.problem,
                        Problem::Result(
                            _,
                            Verdict::Review(Doubt::ReadOnly | Doubt::Only { ready: false, .. })
                        )
                    ) && file
                        .cues
                        .iter()
                        .all(|line| line.proposed.as_ref() == Some(&line.original));
                    if file.online {
                        content = content.child(soft(file.source.clone()).mt_2());
                    }
                    let doubted = matches!(file.proposal, Proposal::Conflict(_));
                    // Once AI timing has tried, nobody has to check lines of another form of
                    // Chinese in the video.
                    let other = matches!(
                        case.problem,
                        Problem::Result(_, Verdict::Review(Doubt::Only { .. }))
                    );
                    if (looks_fine || doubted) && !(other && self.shelf.by_ai(case)) {
                        content = content.child(soft(file.detail.clone()).mt_2());
                    }
                    content = content
                        .child(
                            picture(file, &inspection.speech, shift)
                                .when(fixes.is_some(), |lanes| lanes.child(self.handle(cx))),
                        )
                        .when(!tight, |el| el.child(legend(file, shift, fixes.is_some())))
                        .child(sample(file, shift));
                }
            }
            Some(Loaded::Loading { .. }) => {
                content = content.child(soft("Loading the timing…").mt_4());
            }
            _ => {}
        }
        let asks = matches!(
            self.shelf.topic(case),
            Topic::Ask { .. } | Topic::Missing { .. }
        );
        let destination = fixes.as_ref().and_then(|f| self.destination(case, f));
        let controls = div()
            .when(self.adjusting(), |el| el.child(self.adjustment(cx)))
            .child(self.buttons(decision, case, fixes, cx))
            .children(destination.map(|text| soft(text).mt_3().text_sm()))
            .when(!tight, |el| {
                let items = decision.items().into_iter();
                let items = items.map(|i| &self.shelf.catalog.items[i]);
                let editions: Vec<_> = items.flat_map(|item| &item.editions).collect();
                el.child(self.links(edition, &editions, asks, cx))
            });
        if guess {
            // The buttons scroll with the lines, so that the lines come first.
            return (content.child(controls), div());
        }
        (content, controls)
    }

    fn adjusting(&self) -> bool {
        self.evidence.as_ref().is_some_and(|e| e.adjusting)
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
                    .child(nudge("later", "+", "Show a tenth of a second later", 100))
                    .child(div().id("shift").role(Role::Status).ml_2().child(text)),
            )
            .child(soft("Or drag the dark bars.").text_sm())
    }

    /// Each button carries the answer it was drawn for. A newer check makes the backend refuse it.
    fn buttons(
        &self,
        decision: &Decision,
        case: Case,
        fixes: Option<Vec<(i64, Fix)>>,
        cx: &Context<Self>,
    ) -> Div {
        let edition = self.shelf.edition(case);
        let row = div().mt_5().flex().flex_wrap().items_center().gap_1();
        let accept = |button| {
            let questions = self.questions(&decision.cases);
            self.action(button, cx, move |view, _, cx| {
                view.leave(questions.clone(), cx)
            })
        };
        let leave = |label| accept(quiet("leave", label));
        let check = |button| {
            let cases = decision.cases.iter();
            let editions: Vec<_> = cases.map(|&case| self.shelf.edition(case).id).collect();
            self.action(button, cx, move |view, _, cx| {
                view.recheck(editions.clone(), cx)
            })
        };
        let again = || check(primary(ANSWER, "Check again"));
        let online = self.backend.has_sources();
        let gaps = self.shelf.gaps(case);
        let unreadable = gaps.iter().any(|gap| !gap.is_search());
        let failed = gaps.iter().any(Gap::is_search);
        let mut label = if failed {
            "Retry online"
        } else {
            "Search online"
        }
        .to_owned();
        // A search is about one file, even when a season shares the decision.
        let item = self.shelf.item(case);
        if let Some(e) = item.episode.filter(|_| decision.cases.len() > 1) {
            label.push_str(&format!(" for episode {}", e.number));
            if item.editions.len() > 1 {
                label.push_str(&format!(", file {}", case.edition + 1));
            }
        }
        let search = |button| {
            let request = edition.question(case.problem.target().or(edition.search_target));
            self.action(button, cx, move |view, _, cx| {
                view.send(Command::Search(request), cx);
            })
        };
        let verdict = match case.problem {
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
                let action = self.folder_action(primary(ANSWER, label), cx, move |view, _, cx| {
                    view.send(
                        if interrupted {
                            Command::Recover(id)
                        } else {
                            Command::Undo(vec![id])
                        },
                        cx,
                    )
                });
                // A copy the user has edited since cannot be undone, but it can stay.
                return row
                    .child(action)
                    .when(!interrupted, |row| row.child(leave("Leave as is")));
            }
            Problem::Blocked => {
                let retry = online && edition.search_target.is_some();
                return row
                    .when(retry, |row| {
                        row.child(search(quiet("retry-online", "Retry online")))
                    })
                    .child(again())
                    .child(leave("Ignore"));
            }
            Problem::Result(_, Verdict::Blocked) => {
                // Without library search, only a new request can repeat the one that failed.
                let row = if failed && online {
                    row.child(search(primary(ANSWER, label)))
                        .child(check(quiet("check-again", "Check again")))
                } else {
                    row.child(again())
                        .when(online, |row| row.child(search(quiet("search", label))))
                };
                return row.child(leave("Ignore"));
            }
            Problem::Result(_, Verdict::Missing) => {
                let answer = |button, needed| self.answer(button, &decision.cases, needed, cx);
                if matches!(self.shelf.topic(case), Topic::Ask { .. }) {
                    return row
                        .child(answer(primary(ANSWER, "Yes"), true))
                        .child(answer(quiet("no", "No"), false));
                }
                return row
                    .child(again())
                    .when(online, |row| row.child(search(quiet("search", label))))
                    .child(answer(quiet("no", "Not needed"), false));
            }
            Problem::Result(_, verdict) => verdict,
        };
        let other_form = matches!(verdict, Verdict::Review(Doubt::Only { .. }));
        let online_text = self.shown(case).is_some_and(|(_, file)| file.online);
        let text_only = text_only(verdict, online_text);
        let recheck = text_only || other_form || unreadable || failed && !online;
        let retry = |row: Div| {
            row.when(online && (failed || other_form), |row| {
                row.child(search(quiet("search", label.clone())))
            })
            .when(recheck, |row| {
                row.child(check(quiet("check-again", "Check again")))
            })
        };
        let savable = matches!(
            verdict,
            Verdict::Fix(_) | Verdict::Review(Doubt::Choice | Doubt::Cut)
        );
        if !savable {
            let row = if text_only {
                row.child(accept(primary(ANSWER, "Leave as is")))
            } else {
                let path = edition.path.clone();
                let open = primary(ANSWER, "Open video")
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        window.focus(&view.focus, cx);
                        view.read_video(path.clone(), cx);
                        cx.notify();
                    }));
                row.when_some(self.disputed_candidate(case), |row, index| {
                    let name = file_name(edition);
                    let id = edition.id;
                    row.child(self.action(
                        quiet("review-timing", "Review timing"),
                        cx,
                        move |view, window, cx| {
                            view.inspect_candidate(id, name.clone(), index, window, cx);
                        },
                    ))
                })
                .child(open)
                .child(leave("Leave as is"))
            };
            return retry(row);
        }
        if self.workflow().is_none() {
            return row
                .child(soft("Saving unavailable"))
                .child(leave("Leave as is"));
        }
        if self
            .evidence
            .as_ref()
            .is_some_and(|e| matches!(e.state, Loaded::Loading { .. }))
            && self.shelf.needs_own_look(case)
        {
            return row.child(soft("Loading the text…"));
        }
        let Some(fixes) = fixes else {
            return row.child(again()).child(leave("Leave as is"));
        };
        let shift = fixes[0].1.shift_ms;
        let answer = match (verdict, fixes.len()) {
            (Verdict::Review(Doubt::Choice), _) => "Use this file".into(),
            (Verdict::Review(_), _) => "Save a fixed copy".into(),
            (Verdict::Fix(Change::Copy | Change::Encode), 1) if shift == 0 => "Copy".into(),
            (Verdict::Fix(Change::Copy | Change::Encode), n) if shift == 0 => {
                format!("Copy all {}", number(n))
            }
            (_, 1) => "Fix".into(),
            (_, n) => format!("Fix all {}", number(n)),
        };
        let evidence = self.evidence.as_ref();
        let adjustable =
            evidence.is_some_and(|e| matches!(e.state, Loaded::Ready(_)) && !e.adjusting);
        let row = row
            .child(
                self.folder_action(primary(ANSWER, answer), cx, move |view, _, cx| {
                    view.publish(fixes.clone(), cx)
                }),
            )
            .child(leave("Leave as is"))
            .when(adjustable, |row| {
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
            });
        retry(row)
    }

    /// The file whose lines are on screen.
    fn shown(&self, case: Case) -> Option<(usize, &Preview)> {
        let evidence = self.evidence.as_ref()?;
        let Loaded::Ready(inspection) = &evidence.state else {
            return None;
        };
        let first = self.shelf.outcome(case)?.files.first().copied();
        let index = evidence.picked.or(first)?;
        Some((index, inspection.files.get(index)?))
    }

    fn disputed_candidate(&self, case: Case) -> Option<usize> {
        let Problem::Result(target, Verdict::Review(Doubt::Timing)) = case.problem else {
            return None;
        };
        let edition = self.shelf.edition(case);
        let index = *edition.outcome(target)?.files.first()?;
        let Loaded::Ready(inspection) = &self.evidence.as_ref()?.state else {
            return None;
        };
        inspection.timing_review(index)?;
        inspection.files[index]
            .supports_target(&edition.path, target)
            .then_some(index)
    }

    /// Where the fix will go. The original always stays as it is.
    fn destination(&self, case: Case, fixes: &[(i64, Fix)]) -> Option<String> {
        let (_, fix) = fixes.first()?;
        let many = fixes.len() > 1;
        let destination = self.workflow()?.destination;
        let (file, copy) = if many {
            ("files already have", "copies go")
        } else {
            ("file already has", "copy goes")
        };
        Some(match (fix.save, case.problem) {
            (_, Problem::Result(_, Verdict::Review(Doubt::Cut))) => {
                "Check the lines around each cut first. The copy goes to Reelign’s exports folder."
                    .into()
            }
            (Save::Alternate, _) if destination != SavePreference::Alternate => {
                let path = fix.target.alternate_path(&self.shelf.edition(case).path);
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let what = if many {
                    "each copy gets another name".into()
                } else {
                    format!("this saves {name}")
                };
                format!(
                    "Your own {file} the name a player looks for, so {what} next to the video. \
                     A copy whose name is taken too goes to Reelign’s exports folder. Your files stay as they are."
                )
            }
            (Save::Alternate, _) => {
                "Keeps an alternate beside the subtitle or, for downloads, the video. \
                 An occupied name sends the copy to exports."
                    .into()
            }
            (Save::Export, _) if destination == SavePreference::Export => {
                "Saves to Reelign’s exports folder as selected in Settings.".into()
            }
            (Save::Export, _) => format!(
                "Your own {file} the name a player looks for, so the fixed {copy} to Reelign’s exports folder."
            ),
            _ if destination == SavePreference::Replace =>
                "Saves a new file. To replace a saved copy with a backup, review it in the inspector.".into(),
            _ if many => "Saves a new file next to each video. Your files stay as they are.".into(),
            _ => format!(
                "Saves {} next to the video. Your files stay as they are.",
                fix.target
                    .sidecar_path(&self.shelf.edition(case).path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            ),
        })
    }

    /// A title with nothing left to decide.
    fn settled(&self, item: &Item, edition: &Edition, cx: &Context<Self>) -> (Div, Div) {
        let state = mark(item);
        let stopped = (self.shelf.catalog.ai_stopped.as_ref())
            .filter(|_| state == Mark::Timing(AiTiming::Waiting));
        let text = match state {
            _ if let Some(reason) = stopped => reason.clone(),
            Mark::Timing(ai) => {
                let now = match ai {
                    AiTiming::Running => "AI is trying now. This can take several minutes.",
                    AiTiming::Waiting => "It is waiting for AI timing.",
                    AiTiming::Away => {
                        "Its video isn’t there. Reconnect the drive, or look for new videos in Settings."
                    }
                    AiTiming::Paused => "AI timing is paused.",
                };
                format!("The quick check couldn’t time this one. {now}")
            }
            Mark::Waiting => "Not checked yet.".into(),
            Mark::Checking => "Being checked now.".into(),
            Mark::Gone => {
                "The last scan didn’t find this file. Reconnect the drive, then look for new videos in Settings.".into()
            }
            _ => sentence_case(&status(item)),
        };
        let mut content = heading(item_name(item), join(&self.place(item), &text));
        if state == Mark::Fine
            && item.editions.iter().any(|e| {
                !e.unavailable
                    && !e.current
                    && e.results.iter().any(|r| r.verdict == Verdict::InSync)
            })
        {
            content = content.child(
                soft("Available for playback. Check the edition and timing before watching.")
                    .mt_2(),
            );
        }
        let mut results = item
            .editions
            .iter()
            .filter(|e| e.wanted())
            .flat_map(|e| &e.results);
        if state == Mark::Fine
            && let Some(result) = results.find(|r| r.verdict == Verdict::InSync && r.guess)
        {
            content = content.child(soft(guess_note(result)).mt_2());
        }
        let open = open_search(item);
        if let Some((edition, result)) = open {
            let mut text = reasons(&result.gaps);
            if edition.results.len() > 1 {
                text = format!("{}. {text}", result.target.label());
            }
            if item.editions.len() > 1 {
                text = format!("{}. {text}", file_name(edition));
            }
            content = content.child(soft(text).mt_2());
        }
        let retry = open
            .filter(|_| self.backend.has_sources())
            .map(|(edition, result)| edition.question(Some(result.target)));
        if let Some(evidence) = &self.evidence
            && let Loaded::Ready(inspection) = &evidence.state
            && state == Mark::Fine
            && let Some(file) = inspection
                .files
                .iter()
                .find(|f| f.proposal == Proposal::InSync)
                .or_else(|| inspection.files.first().filter(|f| !f.cues.is_empty()))
        {
            content = content
                .child(picture(file, &inspection.speech, 0))
                .child(legend(file, 0, true));
        }
        let wanted = item.editions.iter().filter(|e| e.wanted());
        let editions: Vec<_> = wanted.map(|e| e.id).collect();
        let content = content.children(
            item.editions
                .iter()
                .flat_map(|e| &e.publications)
                .filter(|p| p.state != SaveState::Undone)
                .map(|p| self.publication_row(p, cx).mt_4()),
        );
        let busy = matches!(state, Mark::Checking | Mark::Timing(AiTiming::Running));
        let checkable = !editions.is_empty() && !busy && stopped.is_none();
        let controls = div()
            .when(stopped.is_some(), |el| {
                let waiting = item.editions.iter().filter(|e| e.ai.is_some());
                let ignored: Vec<_> = waiting
                    .flat_map(|e| e.untimed().map(|t| e.question(Some(t))))
                    .collect();
                el.child(
                    div()
                        .mt_5()
                        .flex()
                        .gap_1()
                        .child(
                            self.action(primary(ANSWER, "Try again"), cx, |view, _, cx| {
                                view.send(Command::StartAi, cx)
                            }),
                        )
                        .child(
                            self.action(quiet("leave", "Ignore"), cx, move |view, _, cx| {
                                view.leave(ignored.clone(), cx)
                            }),
                        ),
                )
            })
            .when(checkable, |el| {
                let label = if state == Mark::Waiting {
                    "Check now"
                } else {
                    "Check again"
                };
                let check = self.action(quiet("check-title", label), cx, move |view, _, cx| {
                    view.recheck(editions.clone(), cx)
                });
                let row = div().mt_5().flex().ml(px(-11.)).child(check);
                el.child(row.when_some(retry, |row, request| {
                    let button = quiet("search", "Retry online");
                    row.child(self.action(button, cx, move |view, _, cx| {
                        view.send(Command::Search(request), cx);
                    }))
                }))
            })
            .child(self.links(
                edition,
                &item.editions.iter().collect::<Vec<_>>(),
                false,
                cx,
            ));
        (content, controls)
    }

    fn links(&self, edition: &Edition, all: &[&Edition], asks: bool, cx: &Context<Self>) -> Div {
        let id = edition.id;
        let details = link("details", "Files and details")
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, window, cx| {
                view.open_details(id, window, cx);
            }));
        div()
            .mt_6()
            .flex()
            .flex_wrap()
            .gap_x_4()
            .child(details)
            .children(self.change_need(all, asks, cx))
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
        // Two of them can be on the screen at once.
        .id(SharedString::from(error.to_owned()))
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

fn guess_note(result: &Outcome) -> String {
    let language = result.target.label();
    format!("The file for {language} could be in another of your languages.")
}

fn file_name(edition: &Edition) -> String {
    edition
        .path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn file_choice(
    files: &[Preview],
    candidates: &[usize],
    shown: Option<usize>,
    cx: &Context<Library>,
) -> Div {
    div()
        .mt_4()
        .flex()
        .flex_col()
        .children(candidates.iter().filter_map(|&i| {
            let file = files.get(i)?;
            let selected = shown == Some(i);
            let name = std::path::Path::new(&file.source).file_name().map_or_else(
                || file.source.clone(),
                |name| name.to_string_lossy().into_owned(),
            );
            let state = file.change().map_or_else(String::new, brief_change);
            let row = choice(("file", i), name, state)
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
                }));
            Some(row)
        }))
}
