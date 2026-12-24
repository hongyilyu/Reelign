//! The library in a few sentences, with one action for each kind of problem.

use std::collections::{BTreeMap, HashSet};

use gpui::{
    AnyElement, Context, Div, FontWeight, Role, SharedString, Stateful, div, prelude::*, px, rgb,
};

use super::{
    Library, Panel,
    shelf::{Decision, Kind, Topic, list, number, plural, skipping},
};
use crate::theme::{HOVER, INK, LINE, SOFT, TODO, quiet, soft};

impl Library {
    pub(super) fn summary(&self, narrow: bool, cx: &Context<Self>) -> AnyElement {
        let mut lines = div()
            .id("summary")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(if narrow { 20. } else { 32. }))
            .pb_6();
        let count = self.shelf.count;
        if self.shelf.decisions.is_empty() && count.waiting + count.timing > 0 {
            for (kind, one, many, unit) in [
                (Kind::Show, "TV show", "TV shows", Some("episode")),
                (Kind::Series, "film series", "film series", Some("film")),
                (Kind::Film, "film", "films", None),
            ] {
                let rows = self.shelf.wanted(kind);
                if rows.is_empty() {
                    continue;
                }
                let mut what = format!(
                    "{} {}",
                    number(rows.len()),
                    if rows.len() == 1 { one } else { many }
                );
                if let Some(unit) = unit {
                    let titles = rows.iter().map(|(_, titles)| titles).sum();
                    what.push_str(&format!(", {}", plural(titles, unit)));
                }
                let mut names: Vec<_> = rows.iter().take(4).map(|r| r.0.name.clone()).collect();
                if rows.len() > 4 {
                    names.truncate(3);
                    names.push(format!("{} more", number(rows.len() - 3)));
                }
                lines = lines.child(line().py(px(13.)).child(sentence(what, list(&names))));
            }
        } else {
            let mut topics = BTreeMap::<Topic, Vec<&Decision>>::new();
            for decision in &self.shelf.decisions {
                let topic = self.shelf.topic(decision.cases[0]);
                topics.entry(topic).or_default().push(decision);
            }
            lines = lines
                .children(
                    topics
                        .iter()
                        .map(|(topic, list)| self.topic(*topic, list, cx)),
                )
                .when(count.fine > 0, |el| {
                    el.child(div().py(px(13.)).child(soft(format!(
                        "{} {} playable or settled",
                        number(count.fine),
                        if count.fine == 1 { "is" } else { "are" }
                    ))))
                });
        }
        lines
            .when(count.skipped > 0, |el| {
                el.child(div().py(px(13.)).child(soft(skipping(count.skipped))))
            })
            .into_any_element()
    }

    fn topic(&self, topic: Topic, decisions: &[&Decision], cx: &Context<Self>) -> Div {
        let mut items: Vec<_> = decisions
            .iter()
            .flat_map(|d| d.cases.iter().map(|case| case.item))
            .collect();
        let mut seen = HashSet::new();
        items.retain(|&item| seen.insert(item));
        let titles = items.len();
        let what = topic.headline(titles, self.shelf.language(decisions[0].cases[0]));
        let names = self.shelf.describe(&items);
        let current = match self.panel {
            Some(Panel::Title(subject)) => self.shelf.decision_for(subject),
            _ => None,
        };
        let current = current.map(|i| &self.shelf.decisions[i]);
        let chosen = |d: &&Decision| current == Some(*d);
        let open = self.open == Some(topic) || decisions.iter().any(chosen);
        let action = self.topic_action(topic, titles, decisions, cx);
        line()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        sentence(what.clone(), names.clone())
                            .id(SharedString::from(format!("topic-{topic:?}")))
                            .focusable()
                            .tab_stop(true)
                            .role(Role::Button)
                            .aria_label(format!("{what}. {names}"))
                            .aria_expanded(open)
                            .ml(px(-1.))
                            .py(px(12.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(gpui::transparent_black())
                            .focus_visible(|el| el.border_color(rgb(TODO)))
                            .cursor_pointer()
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.open = (view.open != Some(topic)).then_some(topic);
                                cx.notify();
                            })),
                    )
                    .child(action),
            )
            .when(open, |el| {
                el.child(
                    div().pb_3().children(
                        decisions
                            .iter()
                            .map(|d| self.decision_row(d, chosen(d), cx)),
                    ),
                )
            })
    }

    fn topic_action(
        &self,
        topic: Topic,
        titles: usize,
        decisions: &[&Decision],
        cx: &Context<Self>,
    ) -> Div {
        let all = titles > 1;
        let cases: Vec<_> = decisions.iter().flat_map(|d| d.cases.clone()).collect();
        let fixes = self.fixes(&cases);
        let review = cases
            .iter()
            .copied()
            .find(|&case| self.shelf.needs_own_look(case));
        let action = if review.is_some() { Topic::Look } else { topic };
        if matches!(
            action,
            Topic::Shift | Topic::Speed | Topic::Copy | Topic::Ai
        ) && self.workflow().is_none()
        {
            return div().child(soft("Saving unavailable"));
        }
        let label = match action {
            Topic::Unconfirmed | Topic::Look => "Look",
            Topic::Shift | Topic::Speed | Topic::Copy | Topic::Ai if fixes.is_none() => {
                "Check again"
            }
            Topic::Shift | Topic::Speed | Topic::Ai if all => "Fix all",
            Topic::Shift | Topic::Speed | Topic::Ai => "Fix",
            Topic::Copy if all => "Copy all",
            Topic::Copy => "Copy",
            Topic::Only(..) => "Leave as is",
            Topic::Ask { .. } => "Yes",
            Topic::Missing { .. } | Topic::Blocked(_) => "Check again",
        };
        let strong = |button: Stateful<Div>| {
            let button = button.text_color(rgb(INK));
            button.font_weight(FontWeight::SEMIBOLD)
        };
        let button = strong(quiet(
            SharedString::from(format!("answer-{topic:?}")),
            label,
        ));
        let row = div().flex().flex_shrink_0().mr(px(-12.));
        let button = match (action, fixes) {
            (Topic::Unconfirmed | Topic::Look, _) => {
                let first = self.shelf.subject(review.unwrap_or(decisions[0].cases[0]));
                button
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.show(Some(Panel::Title(first)), window, cx);
                    }))
            }
            (Topic::Shift | Topic::Speed | Topic::Copy | Topic::Ai, Some(fixes)) => self
                .folder_action(button, cx, move |view, _, cx| {
                    view.publish(fixes.clone(), cx)
                }),
            (Topic::Only(..), _) => {
                let questions = self.questions(&cases);
                self.action(button, cx, move |view, _, cx| {
                    view.leave(questions.clone(), cx)
                })
            }
            (Topic::Ask { .. }, _) => {
                let no = strong(quiet(SharedString::from(format!("no-{topic:?}")), "No"));
                return row
                    .child(self.answer(button, &cases, true, cx))
                    .child(self.answer(no, &cases, false, cx));
            }
            _ => {
                let editions = cases.iter().map(|&case| self.shelf.edition(case).id);
                let editions: Vec<_> = editions.collect();
                self.action(button, cx, move |view, _, cx| {
                    view.recheck(editions.clone(), cx)
                })
            }
        };
        row.child(button)
    }

    fn decision_row(&self, decision: &Decision, chosen: bool, cx: &Context<Self>) -> Stateful<Div> {
        let title = self.shelf.title(decision);
        let brief = self.shelf.brief(decision);
        let subject = self.shelf.subject(decision.cases[0]);
        let id = format!("decision-{subject:?}");
        choice(SharedString::from(id), title, brief)
            .when(chosen, |el| el.bg(rgb(HOVER)))
            .on_click(cx.listener(move |view, _, window, cx| {
                view.show(Some(Panel::Title(subject)), window, cx);
            }))
    }
}

fn line() -> Div {
    div().w_full().border_b_1().border_color(rgb(LINE))
}

fn sentence(what: String, names: String) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .child(div().font_weight(FontWeight::SEMIBOLD).child(what))
        .child(soft(names))
}

/// A line that opens something: a name on the left, its state on the right.
pub(super) fn choice(id: impl Into<gpui::ElementId>, name: String, state: String) -> Stateful<Div> {
    div()
        .id(id)
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(format!("{name}, {state}"))
        .mx(px(-10.))
        .px(px(9.))
        .py(px(5.))
        .flex()
        .justify_between()
        .gap_4()
        .rounded(px(6.))
        .border_1()
        .border_color(gpui::transparent_black())
        .hover(|el| el.bg(rgb(HOVER)))
        .focus_visible(|el| el.border_color(rgb(TODO)))
        .cursor_pointer()
        .child(div().min_w_0().truncate().child(name))
        .child(div().flex_shrink_0().text_color(rgb(SOFT)).child(state))
}
