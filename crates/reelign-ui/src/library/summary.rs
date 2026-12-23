//! The library in a few sentences, with one action for each kind of problem.

use std::collections::HashSet;

use gpui::{AnyElement, Context, Div, FontWeight, Role, Stateful, div, prelude::*, px, rgb};

use super::{
    Library, Panel,
    shelf::{Decision, Kind, Topic, list, number, plural},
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
        if self.shelf.decisions.is_empty() && count.waiting > 0 {
            for (kind, one, many, unit) in [
                (Kind::Show, "TV show", "TV shows", Some("episode")),
                (Kind::Series, "film series", "film series", Some("film")),
                (Kind::Film, "film", "films", None),
            ] {
                let rows: Vec<_> = self
                    .shelf
                    .rows
                    .iter()
                    .filter(|r| r.kind() == kind)
                    .collect();
                if rows.is_empty() {
                    continue;
                }
                let mut what = format!(
                    "{} {}",
                    number(rows.len()),
                    if rows.len() == 1 { one } else { many }
                );
                if let Some(unit) = unit {
                    let items = rows.iter().map(|row| row.items().count()).sum();
                    what.push_str(&format!(", {}", plural(items, unit)));
                }
                let mut names: Vec<_> = rows.iter().take(4).map(|r| r.name.clone()).collect();
                if rows.len() > 4 {
                    names.truncate(3);
                    names.push(format!("{} more", number(rows.len() - 3)));
                }
                lines = lines.child(line().py(px(13.)).child(sentence(what, list(&names))));
            }
            return lines.into_any_element();
        }
        for topic in [
            Topic::Unconfirmed,
            Topic::Shift,
            Topic::Speed,
            Topic::Copy,
            Topic::Look,
            Topic::Missing,
            Topic::Blocked,
        ] {
            let decisions: Vec<_> = self
                .shelf
                .decisions
                .iter()
                .filter(|d| Topic::of(d.cases[0].problem) == topic)
                .collect();
            if !decisions.is_empty() {
                lines = lines.child(self.topic(topic, &decisions, cx));
            }
        }
        lines
            .when(count.fine > 0, |el| {
                el.child(div().py(px(13.)).child(soft(format!(
                    "{} {} in sync or settled",
                    number(count.fine),
                    if count.fine == 1 { "is" } else { "are" }
                ))))
            })
            .into_any_element()
    }

    fn topic(&self, topic: Topic, decisions: &[&Decision], cx: &Context<Self>) -> Div {
        let items: HashSet<_> = decisions
            .iter()
            .flat_map(|d| d.cases.iter().map(|case| case.item))
            .collect();
        let titles = items.len();
        let what = topic.headline(titles);
        let names = self.shelf.describe(decisions.iter().copied());
        let current = match self.panel {
            Some(Panel::Title(subject)) => self.shelf.decision_for(subject),
            _ => None,
        };
        let current = current.map(|i| &self.shelf.decisions[i]);
        let chosen = |d: &&Decision| current.is_some_and(|current| std::ptr::eq(*d, current));
        let open = self.open == Some(topic) || decisions.iter().any(chosen);
        let action = self.topic_action(topic, titles, cx);
        line()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        sentence(what.clone(), names.clone())
                            .id(("topic", topic as usize))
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

    fn topic_action(&self, topic: Topic, titles: usize, cx: &Context<Self>) -> Stateful<Div> {
        let all = titles > 1;
        let label = match topic {
            Topic::Unconfirmed | Topic::Look => "Look",
            Topic::Shift | Topic::Speed if all => "Fix all",
            Topic::Shift | Topic::Speed => "Fix",
            Topic::Copy if all => "Copy all",
            Topic::Copy => "Copy",
            Topic::Missing | Topic::Blocked => "Check again",
        };
        let button = quiet(("topic-action", topic as usize), label)
            .mr(px(-12.))
            .text_color(rgb(INK))
            .font_weight(FontWeight::SEMIBOLD);
        let of = move |view: &Self| -> Vec<usize> {
            let decisions = view.shelf.decisions.iter().enumerate();
            decisions
                .filter(|(_, d)| Topic::of(d.cases[0].problem) == topic)
                .map(|(i, _)| i)
                .collect()
        };
        match topic {
            Topic::Unconfirmed | Topic::Look => {
                button
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if let Some(&first) = of(view).first() {
                            view.show_decision(first, window, cx);
                        }
                    }))
            }
            Topic::Shift | Topic::Speed | Topic::Copy => {
                self.folder_action(button, cx, move |view, _, cx| view.save(&of(view), cx))
            }
            Topic::Missing | Topic::Blocked => self.action(button, cx, move |view, _, cx| {
                view.check_again(&of(view), cx)
            }),
        }
    }

    fn decision_row(&self, decision: &Decision, chosen: bool, cx: &Context<Self>) -> Stateful<Div> {
        let title = self.shelf.title(decision);
        let brief = self.shelf.brief(decision);
        let subject = self.shelf.subject(decision.cases[0]);
        let id = format!("decision-{subject:?}");
        choice(gpui::SharedString::from(id), title, brief)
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
