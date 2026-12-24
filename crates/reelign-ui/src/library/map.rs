//! Every title at a glance. Rows that need nothing fold away once a library is large.

use std::rc::Rc;

use gpui::{
    AnyElement, Context, Div, FontWeight, Role, SharedString, Stateful, Toggled, Window, div, list,
    prelude::*, px, rgb,
};
use reelign_app::{AiTiming, Item};

use super::{
    Library, Panel,
    needs::tick_box,
    shelf::{Key, Kind, Mark, Row, item_name, mark, number, plural, season_name, status, subject},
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
    /// Single films that need nothing, drawn as unnamed bars.
    Films(Vec<usize>),
    /// Number of rows left out. Zero once the user has unfolded them.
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
        if entries.is_empty() && !find.is_empty() {
            entries.push(Entry::Nothing);
        }
        entries
    }

    /// Rows that need the user always show. The rest folds once there are many.
    fn section(&self, kind: Kind, rows: &[&Row], entries: &mut Vec<Entry>) {
        // Every title needs its name while they are being ticked.
        if self.ticking.is_some() {
            entries.extend(rows.iter().map(|row| Entry::Row(row.key.clone())));
            return;
        }
        let active = |row: &&&Row| {
            row.items().any(|i| {
                let mark = mark(&self.shelf.catalog.items[i]);
                mark.needs_user()
                    || matches!(mark, Mark::Checking | Mark::Timing(AiTiming::Running))
            })
        };
        if kind == Kind::Film {
            let (needed, rest): (Vec<&&Row>, Vec<&&Row>) = rows.iter().partition(active);
            entries.extend(needed.iter().map(|row| Entry::Row(row.key.clone())));
            if !rest.is_empty() {
                entries.push(Entry::Films(
                    rest.iter().flat_map(|row| row.items()).collect(),
                ));
            }
            return;
        }
        let folds = rows.len() > FOLD_ROWS;
        let folded = folds && !self.unfolded.contains(&kind);
        // Leave a few rows, so a finished library keeps its shape.
        let mut spare = if folded {
            5usize.saturating_sub(rows.iter().filter(active).count())
        } else {
            rows.len()
        };
        let start = entries.len();
        for row in rows {
            let needed = active(&row);
            if needed || spare > 0 {
                spare -= usize::from(!needed);
                entries.push(Entry::Row(row.key.clone()));
            }
        }
        let hidden = rows.len() - (entries.len() - start);
        if folds && (hidden > 0 || !folded) {
            entries.push(Entry::More(kind, hidden));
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
                let label = match (count.waiting, count.timing) {
                    (0, 0) => format!("{} settled", number(count.fine + count.skipped)),
                    (0, n) => format!("{} waiting for AI", number(n)),
                    (n, _) => format!("{} to check", number(n)),
                };
                let folds = films.len() > FOLD_FILMS;
                let folded = folds && !self.unfolded.contains(&Kind::Film);
                let marks = div()
                    .flex()
                    .flex_wrap()
                    .when(!folded, |el| {
                        let items = &self.shelf.catalog.items;
                        el.children(films.iter().map(|&i| self.mark(&items[i], None, cx)))
                    })
                    .when(folds, |el| el.child(self.fold(Kind::Film, folded, cx)));
                line.child(self.columns(stacked, soft(label), marks))
            }
            Entry::More(kind, hidden) => {
                let label = match hidden {
                    0 => String::new(),
                    n => format!("{} more", number(*n)),
                };
                let fold = self.find.query().is_empty();
                line.child(
                    self.columns(
                        stacked,
                        soft(label),
                        div()
                            .flex()
                            .when(fold, |el| el.child(self.fold(*kind, *hidden > 0, cx))),
                    ),
                )
            }
            Entry::Row(key) => match self.shelf.row(key) {
                Some(row) => line.child(self.row(index, row, stacked, cx)),
                None => line,
            },
        }
    }

    fn fold(&self, kind: Kind, folded: bool, cx: &Context<Self>) -> Stateful<Div> {
        link(
            ("fold", kind as usize),
            if folded { "Show" } else { "Hide" },
        )
        .cursor_pointer()
        .on_click(cx.listener(move |view, _, _, cx| {
            if folded {
                view.unfolded.insert(kind);
            } else {
                view.unfolded.remove(&kind);
            }
            cx.notify();
        }))
    }

    fn columns(&self, stacked: bool, name: impl IntoElement, marks: Div) -> Div {
        // Names matter most while they are being ticked.
        let width = if self.ticking.is_some() { 280. } else { 176. };
        div()
            .flex()
            .when(stacked, |el| el.flex_col().gap(px(3.)))
            .when(!stacked, |el| el.gap(px(14.)))
            .child(
                div()
                    .when(!stacked, |el| el.w(px(width)).flex_shrink_0())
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
            kind => format!(
                "{}, {} need you",
                plural(
                    count.all(),
                    if kind == Kind::Show {
                        "episode"
                    } else {
                        "film"
                    }
                ),
                count.needs_user()
            ),
        };
        let opens = match &row.key {
            Key::Film(_) => Panel::Title(subject(&items[row.groups[0].1[0]])),
            key => Panel::Row(key.clone()),
        };
        let editions = || row.items().flat_map(|i| &items[i].editions);
        let files: Vec<_> = editions().map(|e| e.id).collect();
        let tick = self.ticks(editions());
        let mut name = div()
            .id(("row", index))
            .role(Role::Button)
            .aria_label(format!("{}, {summary}", row.name))
            .when_some(tick, |el, tick| {
                el.role(Role::CheckBox)
                    .aria_toggled(tick)
                    .child(tick_box(tick))
            })
            .flex()
            .items_center()
            .gap(px(8.))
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
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_ellipsis_middle()
                    .child(row.name.clone()),
            )
            .on_click(cx.listener(move |view, _, window, cx| {
                if view.ticking.is_some() {
                    return view.tick(&files, cx);
                }
                let panel = (view.panel.as_ref() != Some(&opens)).then(|| opens.clone());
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
            Kind::Film => cells.children(row.items().map(|i| {
                // While ticking, the box says whether a film needs subtitles.
                let ticking = tick.is_some() && mark(&items[i]) == Mark::Skipped;
                let label = (!ticking).then(|| status(&items[i]).into());
                self.mark(&items[i], label, cx)
            })),
        };
        // Tab leaves the row from any of its marks.
        self.columns(stacked, name, marks)
            .on_action(cx.listener(move |view, _: &crate::Tab, window, cx| {
                view.focus_entry(index, true, window, cx);
            }))
            .on_action(cx.listener(move |view, _: &crate::BackTab, window, cx| {
                view.focus_entry(index, false, window, cx);
            }))
    }

    fn mark(&self, item: &Item, label: Option<SharedString>, cx: &Context<Self>) -> Stateful<Div> {
        let kind = mark(item);
        let opens = subject(item);
        let chosen = self
            .chosen
            .iter()
            .any(|&e| item.editions.iter().any(|f| f.id == e));
        // The panel can be about a whole season. The outline shows which episode is open.
        let open = match self.panel {
            Some(Panel::Title((id, _))) => item.editions.iter().any(|e| e.id == id),
            _ => false,
        };
        let dimmed = !self.chosen.is_empty() && !chosen && kind.needs_user();
        let tip: SharedString = format!("{}: {}", item_name(item), status(item)).into();
        let film = item.episode.is_none() && !item.is_tv();
        let square = div()
            .h(px(14.))
            .w(px(if film { 32. } else { 14. }))
            .flex_shrink_0()
            .rounded(px(3.));
        let files: Vec<_> = item.editions.iter().map(|e| e.id).collect();
        let tick = self.ticks(item.editions.iter());
        let square = match kind {
            _ if tick == Some(Toggled::True) => square.bg(rgb(INK)),
            Mark::Fine | Mark::Skipped => square.bg(rgb(LINE)),
            Mark::Decide => square.bg(rgb(TODO)),
            Mark::Stuck => square.border_2().border_color(rgb(TODO)),
            Mark::Checking | Mark::Timing(AiTiming::Running) => {
                square.border_2().border_color(rgb(INK))
            }
            Mark::Waiting | Mark::Timing(_) => square.border_1().border_color(rgb(OUTLINE)),
            Mark::Gone => square.border_1().border_dashed().border_color(rgb(OUTLINE)),
        };
        div()
            .id(("mark", opens.0 as usize))
            .role(Role::Button)
            .aria_label(tip.clone())
            .when_some(tick, |el, tick| {
                el.role(Role::CheckBox)
                    .aria_toggled(tick)
                    .focusable()
                    .tab_stop(true)
                    .rounded(px(5.))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .focus_visible(|el| el.border_color(rgb(TODO)))
            })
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
                    .border_color(if open {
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
                if view.ticking.is_some() {
                    return view.tick(&files, cx);
                }
                view.show(Some(Panel::Title(opens)), window, cx);
            }))
    }

    /// Explains the most common shapes while they are on the map. Pointing at a mark names the rest.
    pub(super) fn legend(&self) -> Div {
        let count = self.shelf.count;
        let square = || div().size(px(12.)).rounded(px(3.));
        let entry = |square: Div, text: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(px(7.))
                .child(square)
                .child(text)
        };
        div()
            .flex()
            .flex_wrap()
            .gap_x(px(18.))
            .text_sm()
            .text_color(rgb(SOFT))
            .when(count.decide > 0, |el| {
                el.child(entry(square().bg(rgb(TODO)), "Needs a decision"))
            })
            .when(count.stuck > 0, |el| {
                let outline = square().border_2().border_color(rgb(TODO));
                el.child(entry(outline, "No subtitles, or couldn’t be checked"))
            })
            .when(count.fine > 0, |el| {
                el.child(entry(square().bg(rgb(LINE)), "Fine"))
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
