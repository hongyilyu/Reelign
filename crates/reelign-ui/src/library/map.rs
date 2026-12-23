//! Every title at a glance. Rows that need nothing fold away once a library is large.

use std::rc::Rc;

use gpui::{
    AnyElement, Context, Div, FontWeight, Role, SharedString, Stateful, Window, div, list,
    prelude::*, px, rgb,
};
use reelign_app::Item;

use super::{
    Library, Panel,
    shelf::{Key, Kind, Mark, Row, item_name, mark, number, plural, season_name, status},
};
use crate::theme::{INK, LINE, OUTLINE, SOFT, TODO, Tip, link, soft};

const FOLD_ROWS: usize = 12;
const FOLD_FILMS: usize = 60;
const FOUND_ROWS: usize = 40;

/// One line of the scrolling map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Entry {
    Heading(Kind),
    Row(Key),
    /// Single films in sync, drawn as unnamed bars.
    Films(Vec<usize>),
    /// Rows left out, or shown on request.
    More(Kind, usize),
    Nothing,
}

impl Library {
    fn lines(&self) -> Vec<Entry> {
        let find = self.find.query();
        let mut entries = vec![];
        for kind in [Kind::Show, Kind::Series, Kind::Film] {
            let rows: Vec<&Row> = self
                .shelf
                .rows
                .iter()
                .filter(|row| row.kind() == kind)
                .filter(|row| find.is_empty() || self.matches(row, &find))
                .collect();
            if !rows.is_empty() {
                entries.push(Entry::Heading(kind));
                if find.is_empty() {
                    self.section(kind, &rows, &mut entries);
                } else {
                    let shown = rows.iter().take(FOUND_ROWS);
                    entries.extend(shown.map(|row| Entry::Row(row.key.clone())));
                    if rows.len() > FOUND_ROWS {
                        entries.push(Entry::More(kind, rows.len() - FOUND_ROWS));
                    }
                }
            }
        }
        if entries.is_empty() {
            entries.push(Entry::Nothing);
        }
        entries
    }

    /// Rows that need the user always show. The rest folds once there are many.
    fn section(&self, kind: Kind, rows: &[&Row], entries: &mut Vec<Entry>) {
        let active = |row: &&&Row| {
            row.items().any(|i| {
                let mark = mark(&self.shelf.catalog.items[i]);
                mark.needs_user() || mark == Mark::Checking
            })
        };
        let quiet = rows.iter().filter(|row| !active(row)).count();
        let limit = if kind == Kind::Film {
            FOLD_FILMS
        } else {
            FOLD_ROWS
        };
        let folds = if kind == Kind::Film {
            quiet
        } else {
            rows.len()
        } > limit;
        let folded = folds && !self.unfolded.contains(&kind);
        // Leave a few rows of shows and series, so a finished library keeps its shape.
        let mut spare = match (kind, folded) {
            (Kind::Film, _) => 0,
            (_, true) => 5usize.saturating_sub(rows.len() - quiet),
            (_, false) => rows.len(),
        };
        let mut hidden = vec![];
        for row in rows {
            if active(&row) || spare > 0 {
                spare = spare.saturating_sub(usize::from(!active(&row)));
                entries.push(Entry::Row(row.key.clone()));
            } else {
                hidden.push(row);
            }
        }
        if folded {
            if !hidden.is_empty() {
                entries.push(Entry::More(kind, hidden.len()));
            }
            return;
        }
        if !hidden.is_empty() {
            entries.push(Entry::Films(
                hidden.iter().flat_map(|row| row.items()).collect(),
            ));
        }
        if folds {
            entries.push(Entry::More(kind, 0));
        }
    }

    fn matches(&self, row: &Row, find: &str) -> bool {
        row.name.to_lowercase().contains(find)
            || row.items().any(|i| {
                self.shelf.catalog.items[i]
                    .title
                    .to_lowercase()
                    .contains(find)
            })
    }

    /// `stacked` puts each name above its marks, for when a panel or a small window leaves little room.
    pub(super) fn map(
        &mut self,
        narrow: bool,
        stacked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.sync_entries(cx);
        let entries = Rc::new(self.entries.clone());
        list(
            self.rows.clone(),
            cx.processor(move |view, index: usize, _, cx| {
                view.entry(index, &entries[index], stacked, cx)
                    .px(px(if narrow { 20. } else { 32. }))
                    .into_any_element()
            }),
        )
        .flex_1()
        .min_h_0()
        .w_full()
        .into_any_element()
    }

    /// Replace only the lines that changed, which keeps the scroll position and focus.
    fn sync_entries(&mut self, cx: &mut Context<Self>) {
        let next = self.lines();
        if next == self.entries {
            return;
        }
        let start = next
            .iter()
            .zip(&self.entries)
            .take_while(|(a, b)| a == b)
            .count();
        let end = next[start..]
            .iter()
            .rev()
            .zip(self.entries[start..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let handles: Vec<_> = next[start..next.len() - end]
            .iter()
            .map(|entry| match entry {
                Entry::Row(key) => Some(
                    self.handles
                        .entry(key.clone())
                        .or_insert_with(|| cx.focus_handle().tab_stop(true))
                        .clone(),
                ),
                _ => None,
            })
            .collect();
        self.rows
            .splice_focusable(start..self.entries.len() - end, handles);
        self.entries = next;
    }

    /// Tab moves between rows even when the next one is outside the viewport.
    fn focus_entry(&self, from: usize, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let next = if forward {
            (from + 1..self.entries.len()).find(|&i| matches!(self.entries[i], Entry::Row(_)))
        } else {
            (0..from).rfind(|&i| matches!(self.entries[i], Entry::Row(_)))
        };
        if let Some(index) = next
            && let Entry::Row(key) = &self.entries[index]
            && let Some(handle) = self.handles.get(key)
        {
            self.rows.scroll_to_reveal_item(index);
            window.focus(handle, cx);
            cx.notify();
        } else {
            cx.propagate();
        }
    }

    fn entry(&self, index: usize, entry: &Entry, stacked: bool, cx: &Context<Self>) -> Div {
        let line = div().w_full().pb(px(10.));
        match entry {
            Entry::Nothing => line.pt_4().child(soft("No title matches.")),
            Entry::Heading(kind) => line
                .pt(px(if index == 0 { 8. } else { 20. }))
                .font_weight(FontWeight::SEMIBOLD)
                .child(match kind {
                    Kind::Show => "TV shows",
                    Kind::Series => "Film series",
                    Kind::Film => "Films",
                }),
            Entry::Films(films) => {
                let count = self.shelf.tally(films.iter().copied());
                let label = if count.waiting > 0 {
                    format!("{} to check", number(count.waiting))
                } else {
                    format!("{} in sync", number(films.len()))
                };
                line.child(
                    self.columns(
                        stacked,
                        soft(label),
                        div().flex().flex_wrap().children(
                            films
                                .iter()
                                .map(|&i| self.mark(&self.shelf.catalog.items[i], None, cx)),
                        ),
                    ),
                )
            }
            Entry::More(kind, hidden) => {
                let kind = *kind;
                let find = !self.find.query().is_empty();
                let done = self
                    .shelf
                    .rows
                    .iter()
                    .filter(|row| row.kind() == kind)
                    .all(|row| {
                        let count = self.shelf.tally(row.items());
                        count.waiting == 0
                    });
                let label = match hidden {
                    0 => String::new(),
                    n if done && !find && kind == Kind::Film => format!("{} in sync", number(*n)),
                    n if done && !find => format!("{} more in sync", number(*n)),
                    n if kind == Kind::Film && !find => format!("{} to check", number(*n)),
                    n => format!("{} more", number(*n)),
                };
                line.child(self.columns(
                    stacked,
                    soft(label),
                    div().flex().when(!find, |el| {
                        el.child(
                            link(
                                ("fold", kind as usize),
                                if *hidden == 0 { "Hide" } else { "Show" },
                            )
                            .cursor_pointer()
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    if !view.unfolded.remove(&kind) {
                                        view.unfolded.insert(kind);
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                    }),
                ))
            }
            Entry::Row(key) => match self.shelf.row(key) {
                Some(row) => line.child(self.row(index, row, stacked, cx)),
                None => line,
            },
        }
    }

    fn columns(&self, stacked: bool, name: impl IntoElement, marks: Div) -> Div {
        div()
            .flex()
            .when(stacked, |el| el.flex_col().gap(px(3.)))
            .when(!stacked, |el| el.gap(px(14.)))
            .child(
                div()
                    .when(!stacked, |el| el.w(px(176.)).flex_shrink_0())
                    .min_w_0()
                    .child(name),
            )
            .child(marks.flex_1().min_w_0())
    }

    fn row(&self, index: usize, row: &Row, stacked: bool, cx: &Context<Self>) -> Div {
        let items = &self.shelf.catalog.items;
        let count = self.shelf.tally(row.items());
        let current = matches!(&self.panel, Some(Panel::Row(key)) if *key == row.key);
        let film = row.kind() == Kind::Film;
        let summary = match row.kind() {
            Kind::Film => row
                .items()
                .next()
                .map_or_else(String::new, |i| status(&items[i])),
            Kind::Show => format!(
                "{}, {} need you",
                plural(count.total, "episode"),
                count.needs_user()
            ),
            Kind::Series => format!(
                "{}, {} need you",
                plural(count.total, "film"),
                count.needs_user()
            ),
        };
        let key = row.key.clone();
        let mut name = div()
            .id(("row", index))
            .role(Role::Button)
            .aria_label(format!("{}, {summary}", row.name))
            .truncate()
            .text_ellipsis_middle()
            .ml(px(-1.))
            .rounded(px(4.))
            .border_1()
            .border_color(gpui::transparent_black())
            .text_color(rgb(if current || (film && count.needs_user() > 0) {
                INK
            } else {
                SOFT
            }))
            .when(current, |el| el.font_weight(FontWeight::SEMIBOLD))
            .hover(|el| el.text_color(rgb(INK)))
            .focus_visible(|el| el.border_color(rgb(TODO)).text_color(rgb(INK)))
            .cursor_pointer()
            .child(row.name.clone())
            .on_action(cx.listener(move |view, _: &crate::Tab, window, cx| {
                view.focus_entry(index, true, window, cx);
            }))
            .on_action(cx.listener(move |view, _: &crate::BackTab, window, cx| {
                view.focus_entry(index, false, window, cx);
            }))
            .on_click(cx.listener(move |view, _, window, cx| {
                let panel = match &key {
                    Key::Film(edition) => Panel::Title(*edition),
                    key => Panel::Row(key.clone()),
                };
                let panel = (view.panel.as_ref() != Some(&panel)).then_some(panel);
                view.show(panel, window, cx);
            }));
        if let Some(handle) = self.handles.get(&row.key) {
            name = name.track_focus(handle);
        }
        let cells = div().flex().flex_wrap().items_center();
        let marks = match row.kind() {
            Kind::Show => cells
                .gap_x(px(16.))
                .gap_y(px(2.))
                .children(row.groups.iter().map(|(_, items_in_season)| {
                    div().flex().flex_wrap().children(
                        items_in_season
                            .iter()
                            .map(|&i| self.mark(&items[i], None, cx)),
                    )
                })),
            Kind::Series => cells
                .gap_x(px(14.))
                .gap_y(px(4.))
                .children(row.items().map(|i| {
                    let part = items[i].series.as_ref().map(|s| s.part.clone().into());
                    self.mark(&items[i], part, cx)
                })),
            Kind::Film => cells.children(
                row.items()
                    .map(|i| self.mark(&items[i], Some(status(&items[i]).into()), cx)),
            ),
        };
        self.columns(stacked, name, marks)
    }

    fn mark(&self, item: &Item, label: Option<SharedString>, cx: &Context<Self>) -> Stateful<Div> {
        let kind = mark(item);
        let id = item.editions.first().map_or(0, |e| e.id);
        let chosen = self
            .chosen
            .iter()
            .any(|&e| item.editions.iter().any(|f| f.id == e));
        // A whole row needs no outline. Its marks already stand out from the faded ones.
        let single = matches!(self.panel, Some(Panel::Title(_)));
        let dimmed = !self.chosen.is_empty() && !chosen && kind.needs_user();
        let tip: SharedString = format!("{}: {}", item_name(item), status(item)).into();
        let film = item.episode.is_none() && !item.is_tv();
        let square = div()
            .h(px(14.))
            .w(px(if film { 32. } else { 14. }))
            .flex_shrink_0()
            .rounded(px(3.));
        let square = match kind {
            Mark::Fine => square.bg(rgb(LINE)),
            Mark::Decide => square.bg(rgb(TODO)),
            Mark::Stuck => square.border_2().border_color(rgb(TODO)),
            Mark::Checking => square.border_2().border_color(rgb(INK)),
            Mark::Waiting => square.border_1().border_color(rgb(OUTLINE)),
            Mark::Gone => square.border_1().border_dashed().border_color(rgb(OUTLINE)),
        };
        div()
            .id(("mark", id as usize))
            .role(Role::Button)
            .aria_label(tip.clone())
            .flex()
            .items_center()
            .gap(px(6.))
            .max_w_full()
            .cursor_pointer()
            .child(
                div()
                    .p(px(1.))
                    .border_1()
                    .rounded(px(5.))
                    .border_color(if chosen && film && single {
                        rgb(INK).into()
                    } else {
                        gpui::transparent_black()
                    })
                    .hover(|el| el.border_color(rgb(INK)))
                    .child(square)
                    .when(dimmed, |el| el.opacity(0.35)),
            )
            .when_some(label, |el, label| {
                el.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(if kind.needs_user() { INK } else { SOFT }))
                        .child(label),
                )
            })
            .tooltip(move |_, cx| {
                let tip = tip.clone();
                cx.new(|_| Tip(tip)).into()
            })
            .tooltip_show_delay(std::time::Duration::from_millis(80))
            .on_click(cx.listener(move |view, _, window, cx| {
                view.show(Some(Panel::Title(id)), window, cx);
            }))
    }

    /// Explains the two blue shapes while any of them is on the map.
    pub(super) fn legend(&self) -> Div {
        let count = self.shelf.count;
        let entry = |filled: bool, text: &'static str| {
            let square = div().size(px(12.)).rounded(px(3.));
            div()
                .flex()
                .items_center()
                .gap(px(7.))
                .child(if filled {
                    square.bg(rgb(TODO))
                } else {
                    square.border_2().border_color(rgb(TODO))
                })
                .child(text)
        };
        div()
            .flex()
            .flex_wrap()
            .gap_x(px(18.))
            .text_sm()
            .text_color(rgb(SOFT))
            .when(count.decide > 0, |el| {
                el.child(entry(true, "Needs a decision"))
            })
            .when(count.stuck > 0, |el| {
                el.child(entry(false, "No subtitles, or couldn’t check"))
            })
    }
}

/// Squares that show what the map will look like before any folder is added.
pub(super) fn ghost() -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(5.))
        .children((0..4).map(|_| {
            div().flex().gap(px(5.)).children((0..12).map(|_| {
                div()
                    .size(px(14.))
                    .rounded(px(3.))
                    .border_1()
                    .border_color(rgb(LINE))
            }))
        }))
}

/// Label for a season inside a row's panel.
pub(super) fn group_name(row: &Row, season: Option<u16>) -> String {
    match row.key {
        Key::Loose => season.map_or_else(|| "Other".into(), |n| season_name(Some(n))),
        _ => season_name(season),
    }
}
