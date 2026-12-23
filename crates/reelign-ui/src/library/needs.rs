//! Which titles need subtitles at all: a question when none are found, and ticks on the map.

use std::collections::HashSet;

use gpui::{
    App, Bounds, Context, Div, PathBuilder, Pixels, Stateful, Toggled, Window, canvas, div, point,
    prelude::*, px, rgb,
};
use reelign_app::{Command, Edition, Item, Needs, Target};

use super::{
    Library,
    panel::{Answer, Sent, alert},
    shelf::{Case, list, plural},
};
use crate::theme::{INK, OUTLINE, PAPER, link, primary, quiet, soft, title};

impl Library {
    /// The way in, from any state of the library.
    pub(super) fn tick_link(&self, cx: &Context<Self>) -> impl IntoElement {
        link("tick", "Some don’t need subtitles")
            .cursor_pointer()
            .on_click(cx.listener(|view, _, window, cx| {
                view.show(None, window, cx);
                view.ticking = Some(HashSet::new());
                view.rows.scroll_to(gpui::ListOffset::default());
            }))
    }

    /// Takes the place of the headline while the map is a list to tick.
    pub(super) fn tick_head(
        &self,
        changed: &HashSet<i64>,
        narrow: bool,
        cx: &Context<Self>,
    ) -> Div {
        let ticked = |item: &&Item| item.editions.iter().all(|e| ticked(e, changed));
        let count = self.shelf.catalog.items.iter().filter(ticked).count();
        let text = if count == 0 {
            "Tick films, shows or single episodes. ".into()
        } else {
            format!("{} ticked. ", plural(count, "title"))
        };
        div()
            .flex_shrink_0()
            .px(px(if narrow { 20. } else { 32. }))
            .pt(px(if narrow { 0. } else { 14. }))
            .pb_2()
            .child(title("Which ones don’t need subtitles?"))
            .child(soft(format!(
                "{text}Reelign won’t check these or ask about them."
            )))
            .child(
                div()
                    .mt_3()
                    .flex()
                    .gap_1()
                    .child(
                        self.action(primary("store-ticks", "Done"), cx, |view, _, cx| {
                            view.store_ticks(cx);
                        }),
                    )
                    .child(
                        quiet("cancel-ticks", "Cancel")
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.ticking = None;
                                cx.notify();
                            })),
                    ),
            )
            .children(self.error.as_ref().map(|error| alert(error).mt_3()))
    }

    /// Tick all of these files, or clear them if all of them were ticked.
    pub(super) fn tick(&mut self, files: &[i64], cx: &mut Context<Self>) {
        let Some(changed) = &mut self.ticking else {
            return;
        };
        let editions = self.shelf.editions().filter(|e| files.contains(&e.id));
        let editions: Vec<_> = editions.collect();
        let clear = editions.iter().all(|e| ticked(e, changed));
        for edition in editions {
            if edition.skipped == clear {
                changed.insert(edition.id);
            } else {
                changed.remove(&edition.id);
            }
        }
        cx.notify();
    }

    /// `None` when the map is not a list to tick.
    pub(super) fn ticks<'a>(&self, files: impl Iterator<Item = &'a Edition>) -> Option<Toggled> {
        let changed = self.ticking.as_ref()?;
        let (on, off): (Vec<_>, Vec<_>) = files.partition(|e| ticked(e, changed));
        Some(match (on.is_empty(), off.is_empty()) {
            (true, _) => Toggled::False,
            (_, true) => Toggled::True,
            _ => Toggled::Mixed,
        })
    }

    fn store_ticks(&mut self, cx: &mut Context<Self>) {
        let changed = self.ticking.take().unwrap_or_default();
        let answers = self.shelf.reversed(&changed);
        let what = match answers.iter().filter(|(_, needs)| needs.nothing).count() {
            0 => "Subtitles needed for",
            n if n == answers.len() => "No subtitles needed for",
            _ => "Updated",
        };
        if !answers.is_empty() {
            self.need(what, answers, cx);
        }
    }

    /// A button that says whether the user needs the subtitles these cases lack.
    pub(super) fn answer(
        &self,
        button: Stateful<Div>,
        cases: &[Case],
        needed: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let answers = self.shelf.answered(cases, needed);
        let answer = if needed { "yes" } else { "no" };
        // All of them lack the same language.
        let language = cases.first().and_then(|&case| self.shelf.language(case));
        let what = match language {
            Some(language) => format!("Answered {answer} to {language} for"),
            None => format!("Answered {answer} for"),
        };
        self.action(button, cx, move |view, _, cx| {
            view.need(&what, answers.clone(), cx);
        })
    }

    /// Changes the answer for everything the panel is about. `None` while it asks anyway.
    pub(super) fn change_need(
        &self,
        editions: &[&Edition],
        asks: bool,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let targets = &self.shelf.catalog.targets;
        let refused = |e: &Edition, target: &Target| e.needs.languages.get(target) == Some(&false);
        let skipped = editions.iter().any(|e| e.skipped);
        let mut languages = targets.clone();
        if !skipped {
            languages.retain(|target| editions.iter().any(|e| refused(e, target)));
        }
        let needed = !languages.is_empty();
        if asks && !needed {
            return None;
        }
        let names: Vec<_> = languages.iter().map(|t| t.label().to_owned()).collect();
        let names = list(&names);
        let (label, what) = match (needed, skipped) {
            (false, _) => ("I don’t need subtitles", "No subtitles needed for"),
            (true, true) => ("I do need subtitles", "Subtitles needed for"),
            (true, false) => (
                &*format!("I do need {names} subtitles"),
                &*format!("{names} subtitles needed for"),
            ),
        };
        let what = what.to_owned();
        let files = editions.iter();
        let answers: Vec<_> = if needed {
            let changes = |e: &&&Edition| e.skipped || languages.iter().any(|t| refused(e, t));
            let files = files.filter(changes);
            files.map(|e| (e.id, e.needs.with(&languages))).collect()
        } else {
            files.map(|e| (e.id, e.needs.without_any())).collect()
        };
        Some(
            self.action(link("needs", label.to_owned()), cx, move |view, _, cx| {
                view.need(&what, answers.clone(), cx);
            }),
        )
    }

    /// Store new answers and keep the earlier ones for Undo.
    pub(super) fn need(&mut self, what: &str, answers: Vec<(i64, Needs)>, cx: &mut Context<Self>) {
        let files: HashSet<_> = answers.iter().map(|&(id, _)| id).collect();
        let before = self.shelf.editions().filter(|e| files.contains(&e.id));
        self.begin(Sent::Answer(Answer::Needs {
            text: format!("{what} {}.", self.shelf.names(&files)),
            before: before.map(|e| (e.id, e.needs.clone())).collect(),
        }));
        self.send(Command::Need(answers), cx);
    }
}

/// A changed file has the opposite of its stored answer.
fn ticked(edition: &Edition, changed: &HashSet<i64>) -> bool {
    edition.skipped != changed.contains(&edition.id)
}

pub(super) fn tick_box(state: Toggled) -> Div {
    let tick = div()
        .size(px(16.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border_1();
    match state {
        Toggled::False => tick.border_color(rgb(OUTLINE)),
        Toggled::True => tick
            .border_color(rgb(INK))
            .bg(rgb(INK))
            .child(canvas(|_, _, _| (), check_mark).size(px(10.))),
        Toggled::Mixed => tick
            .border_color(rgb(INK))
            .child(div().w(px(8.)).h(px(2.)).bg(rgb(INK))),
    }
}

/// Drawn, since the font has no such character.
fn check_mark(bounds: Bounds<Pixels>, (): (), window: &mut Window, _: &mut App) {
    let at = |x: f32, y: f32| bounds.origin + point(bounds.size.width * x, bounds.size.height * y);
    let mut stroke = PathBuilder::stroke(px(1.6));
    stroke.move_to(at(0.05, 0.55));
    stroke.line_to(at(0.38, 0.85));
    stroke.line_to(at(0.95, 0.15));
    if let Ok(path) = stroke.build() {
        window.paint_path(path, rgb(PAPER));
    }
}
