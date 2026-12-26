//! The state of the library in one line, with the next step beside it.

use std::time::Instant;

use gpui::{Context, Div, FontWeight, Role, Stateful, div, prelude::*, px, relative, rgb};
use reelign_app::{Command, EditionState, Target};

use super::{
    Library, Pace, View,
    panel::alert,
    shelf::{Kind, list, number, plural, skipping},
};
use crate::theme::{
    HOVER, INK, LINE, OUTLINE, PAPER, SOFT, TODO, link, primary, quiet, soft, title,
};

/// The button beside the headline. One identity lets the pointer state survive a change of label.
const NEXT: &str = "next";

impl Library {
    pub(super) fn head(&self, narrow: bool, panel: bool, cx: &Context<Self>) -> Div {
        let shelf = &self.shelf;
        let count = shelf.count;
        let catalog = &shelf.catalog;
        let unchecked = shelf.titles_in(&[EditionState::Idle]);
        let away = shelf.away();
        let mut action = None;
        let mut asks = false;
        let mut also = None;
        let check_more = || {
            let label = format!("Check {} more", number(unchecked));
            self.action(link("check-more", label), cx, |view, _, cx| {
                view.check_unchecked(cx)
            })
        };
        let (headline, text) = if catalog.active || catalog.paused {
            let label = if catalog.active { "Pause" } else { "Resume" };
            let resume = catalog.paused && !catalog.active;
            action = Some(self.action(quiet(NEXT, label), cx, move |view, _, cx| {
                view.send(
                    if resume {
                        Command::Resume
                    } else {
                        Command::Cancel
                    },
                    cx,
                );
            }));
            // AI timing can take days. Checks need not wait for it.
            let waits = shelf.titles_in(&[EditionState::Paused]) > 0;
            let mut then = "You can close Reelign and it carries on next time.";
            if waits && catalog.active && !catalog.checking {
                then = "The checks are paused.";
                also = Some(self.action(
                    link("resume-checks", "Resume them"),
                    cx,
                    |view, _, cx| view.send(Command::Resume, cx),
                ));
            } else if unchecked > 0 && !waits && !catalog.checking {
                also = Some(check_more());
            }
            let text = if resume {
                "Paused.".into()
            } else {
                let timed = shelf.timed_by_ai();
                let left = if timed > 0 {
                    Some(format!("AI is timing {}.", plural(timed, "title")))
                } else {
                    self.pace.and_then(|pace| {
                        let left = shelf.titles_in(&[EditionState::Queued, EditionState::Checking]);
                        time_left(pace, count.done(), left)
                    })
                };
                left.map_or_else(|| then.into(), |left| format!("{left} {then}"))
            };
            (
                format!(
                    "{} of {} checked",
                    number(count.done()),
                    number(count.total)
                ),
                text,
            )
        } else if self.scanning() {
            let found = self.backend.videos_found();
            (plural(found, "video"), "Still looking.".to_owned())
        } else if count.needs_user() > 0 {
            // Decisions come from the whole library, not from what a search found.
            if !panel && self.find.query().is_empty() {
                action = Some(
                    primary(NEXT, "Start")
                        .cursor_pointer()
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.show_decision(0, window, cx);
                        })),
                );
            }
            also = (unchecked > 0).then(check_more);
            (
                format!(
                    "{} of {} need{} you",
                    number(count.needs_user()),
                    number(count.total),
                    if count.needs_user() == 1 { "s" } else { "" }
                ),
                format!(
                    "{}. Episodes with the same problem count as one. {}",
                    plural(shelf.decisions.len(), "decision"),
                    reconnect(away)
                )
                .trim_end()
                .into(),
            )
        } else if unchecked > 0 {
            asks = true;
            action = self.languages.is_none().then(|| self.check_button(cx));
            let kinds = if unchecked == count.total {
                format!("{}. ", self.kinds())
            } else {
                String::new()
            };
            let languages: Vec<_> = catalog
                .targets
                .iter()
                .map(|t| t.label().to_owned())
                .collect();
            (
                if unchecked == count.total {
                    plural(count.total, "title")
                } else {
                    format!("{} to check", plural(unchecked, "new title"))
                },
                format!("{kinds}Check them for {} subtitles?", list(&languages)),
            )
        } else if count.timing + away > 0 {
            (
                format!(
                    "{} of {} checked",
                    number(count.done()),
                    number(count.total)
                ),
                // If AI timing stopped, the reason follows with the number of titles.
                reconnect(match catalog.ai_stopped {
                    Some(_) => away,
                    None => count.timing + away,
                }),
            )
        } else if count.all() == 0 {
            action = Some(self.folder_action(
                primary(NEXT, "Choose folders"),
                cx,
                |view, _, cx| view.choose_folder(cx),
            ));
            (
                "No videos found".into(),
                "Choose another folder, or look for new videos in Settings.".into(),
            )
        } else {
            (
                "Nothing needs you".into(),
                match count.skipped {
                    0 => format!("{} checked.", plural(count.total, "title")),
                    n => format!("{} checked. {}.", plural(count.total, "title"), skipping(n)),
                },
            )
        };
        let running = catalog.active;
        div()
            .flex_shrink_0()
            .px(px(if narrow { 20. } else { 32. }))
            .pt(px(if narrow { 0. } else { 14. }))
            .pb_2()
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap_6()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                title(headline.clone())
                                    .id("headline")
                                    .role(Role::Heading)
                                    .aria_level(1)
                                    .aria_label(headline),
                            )
                            .child(
                                div()
                                    .mt(px(3.))
                                    .flex()
                                    .flex_wrap()
                                    .gap_x_2()
                                    .text_color(rgb(SOFT))
                                    .child(div().max_w_full().child(text))
                                    .when(asks && self.languages.is_none(), |el| {
                                        el.child(self.change_languages("Change languages", cx))
                                    })
                                    .children(also),
                            ),
                    )
                    .children(action),
            )
            .when(asks && self.languages.is_some(), |el| {
                el.child(self.language_picker(cx).mt_3())
            })
            .when(running, |el| {
                let done = count.done() as f32 / count.total.max(1) as f32;
                el.child(
                    div()
                        .mt_4()
                        .h(px(2.))
                        .rounded_full()
                        .bg(rgb(LINE))
                        .child(div().h_full().rounded_full().bg(rgb(INK)).w(relative(done))),
                )
            })
            .children(
                (catalog.ai_stopped.as_ref()).map(|reason| self.ai_stopped(reason, cx).mt_3()),
            )
            .when(!panel, |el| {
                el.children(self.error.as_ref().map(|error| alert(error).mt_3()))
                    .children(self.taken_back(cx).map(|undo| undo.mt_3()))
            })
            .when(
                self.find.query().is_empty() && !shelf.rows.is_empty(),
                |el| {
                    el.child(
                        div()
                            .mt_4()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_x_6()
                            .gap_y_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_x_4()
                                    .child(self.view_switch(cx))
                                    .child(self.tick_link(cx)),
                            )
                            .when(self.view == View::Map, |el| el.child(self.legend())),
                    )
                },
            )
    }

    /// One problem keeps AI timing from going on, however many titles wait for it.
    pub(super) fn ai_stopped(&self, reason: &str, cx: &Context<Self>) -> Div {
        let waiting = match self.shelf.count.with_ai {
            0 => None,
            1 => Some("1 title is waiting for AI timing.".to_owned()),
            n => Some(format!("{} are waiting for AI timing.", plural(n, "title"))),
        };
        let retry = self.action(link("start-ai", "Try again"), cx, |view, _, cx| {
            view.send(Command::StartAi, cx);
        });
        let next = div().flex().flex_wrap().gap_x_2();
        div().child(alert(reason).child(next.children(waiting.map(soft)).child(retry)))
    }

    fn kinds(&self) -> String {
        let count = |kind| self.shelf.wanted(kind).len();
        let name = |n: usize, one: &str, many: &str| {
            (n > 0).then(|| format!("{} {}", number(n), if n == 1 { one } else { many }))
        };
        let kinds: Vec<_> = [
            name(count(Kind::Show), "TV show", "TV shows"),
            name(count(Kind::Series), "film series", "film series"),
            name(count(Kind::Film), "film", "films"),
        ]
        .into_iter()
        .flatten()
        .collect();
        list(&kinds)
    }

    fn check_button(&self, cx: &Context<Self>) -> Stateful<Div> {
        self.action(primary(NEXT, "Check"), cx, |view, _, cx| {
            view.check_unchecked(cx);
        })
    }

    fn check_unchecked(&mut self, cx: &mut Context<Self>) {
        let editions = self.shelf.unchecked();
        self.languages = None;
        self.send(
            Command::Check {
                editions,
                recheck: false,
            },
            cx,
        );
    }

    fn view_switch(&self, cx: &Context<Self>) -> Div {
        let tab = |id: &'static str, label: &'static str, view: View| {
            let on = self.view == view;
            div()
                .id(id)
                .focusable()
                .tab_stop(true)
                .role(Role::Tab)
                .aria_label(label)
                .aria_selected(on)
                .px(px(13.))
                .py(px(3.))
                .rounded(px(6.))
                .border_1()
                .border_color(gpui::transparent_black())
                .focus_visible(|el| el.border_color(rgb(TODO)))
                .cursor_pointer()
                .map(|el| {
                    if on {
                        el.bg(rgb(PAPER)).font_weight(FontWeight::SEMIBOLD)
                    } else {
                        el.text_color(rgb(SOFT)).hover(|el| el.text_color(rgb(INK)))
                    }
                })
                .child(label)
                .on_click(cx.listener(move |library, _, _, cx| {
                    library.view = view;
                    cx.notify();
                }))
        };
        div()
            .flex()
            .p(px(3.))
            .rounded(px(8.))
            .bg(rgb(HOVER))
            .child(tab("map-view", "Map", View::Map))
            .child(tab("summary-view", "Summary", View::Summary))
    }

    pub(super) fn change_languages(
        &self,
        label: &'static str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        link("languages", label)
            .cursor_pointer()
            .on_click(cx.listener(|view, _, _, cx| {
                view.languages = Some(view.shelf.catalog.targets.clone());
                cx.notify();
            }))
    }

    /// Every language as a switch. Results already found depend on the choice, so it needs a confirmation.
    pub(super) fn language_picker(&self, cx: &Context<Self>) -> Div {
        let current = &self.shelf.catalog.targets;
        let picked = self.languages.as_ref().unwrap_or(current);
        let choices = Target::ALL.iter().map(|&target| {
            let on = picked.contains(&target);
            div()
                .id(("language", target as usize))
                .focusable()
                .tab_stop(true)
                .role(Role::CheckBox)
                .aria_label(target.label())
                .aria_toggled(on.into())
                .px(px(10.))
                .py(px(3.))
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(if on { INK } else { OUTLINE }))
                .focus_visible(|el| el.border_color(rgb(TODO)))
                .cursor_pointer()
                .map(|el| {
                    if on {
                        el.bg(rgb(INK)).text_color(rgb(PAPER))
                    } else {
                        el.hover(|el| el.bg(rgb(HOVER)))
                    }
                })
                .child(target.label())
                .on_click(cx.listener(move |view, _, _, cx| {
                    let current = &view.shelf.catalog.targets;
                    let picked = view.languages.get_or_insert_with(|| current.clone());
                    if !picked.contains(&target) {
                        picked.push(target);
                    } else if picked.len() > 1 {
                        picked.retain(|t| *t != target);
                    }
                    cx.notify();
                }))
        });
        let changed = picked.len() != current.len() || picked.iter().any(|t| !current.contains(t));
        let apply = picked.clone();
        div()
            .child(div().flex().flex_wrap().gap(px(6.)).children(choices))
            .child(
                div()
                    .mt_3()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .when(changed, |el| {
                        el.child(self.action(
                            primary("apply-languages", "Use these languages"),
                            cx,
                            move |view, _, cx| {
                                view.languages = None;
                                view.send(Command::Targets(apply.clone()), cx);
                            },
                        ))
                    })
                    .child(
                        quiet("close-languages", if changed { "Cancel" } else { "Close" })
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.languages = None;
                                cx.notify();
                            })),
                    )
                    .when(changed && self.shelf.has_results(), |el| {
                        el.child(
                            div()
                                .text_color(rgb(SOFT))
                                .child("Everything will need checking again."),
                        )
                    }),
            )
    }
}

/// What brings back titles whose video is not there.
fn reconnect(titles: usize) -> String {
    let what = match titles {
        0 => return String::new(),
        1 => "1 video isn’t".into(),
        n => format!("{} videos aren’t", number(n)),
    };
    format!("{what} there. Reconnect the drive, or look for new videos in Settings.")
}

fn time_left(pace: Pace, done: usize, left: usize) -> Option<String> {
    let finished = done.checked_sub(pace.done).filter(|&n| n > 0)?;
    let elapsed = Instant::now().duration_since(pace.since).as_secs_f64();
    estimate(elapsed / finished as f64 * left as f64)
}

fn estimate(seconds: f64) -> Option<String> {
    if !seconds.is_finite() {
        return None;
    }
    let minutes = (seconds / 60.).ceil() as u64;
    Some(match (minutes / 60, minutes % 60) {
        (0, 0 | 1) => "Almost done.".into(),
        (0, minutes) => format!("About {minutes} min left."),
        (hours, 0) => format!("About {hours} h left."),
        (hours, minutes) => format!("About {hours} h {minutes} min left."),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        super::shelf::{Shelf, tests::film},
        *,
    };
    use reelign_app::{Catalog, Verdict};

    #[test]
    fn titles_that_wait_for_their_drive_are_named_unless_checks_are_running() {
        let text = |checking| {
            let mut items = vec![film(1, "Harbor", Verdict::InSync); 3];
            items[1].editions[0].state = EditionState::Queued;
            items[2].editions[0].state = EditionState::Queued;
            let shelf = Shelf::new(Catalog {
                items,
                checking,
                away: true,
                ..Catalog::default()
            });
            assert_eq!((shelf.count.done(), shelf.count.total), (1, 3));
            reconnect(shelf.away())
        };
        assert_eq!(
            text(false),
            "2 videos aren’t there. Reconnect the drive, or look for new videos in Settings."
        );
        assert_eq!(text(true), "");
    }

    #[test]
    fn estimates_round_up_to_a_minute() {
        let text = |seconds| estimate(seconds).unwrap_or_default();
        assert_eq!(text(12.), "Almost done.");
        assert_eq!(text(3_301.), "About 56 min left.");
        assert_eq!(text(7_200.), "About 2 h left.");
        assert_eq!(text(7_800.), "About 2 h 10 min left.");
        assert!(estimate(f64::INFINITY).is_none());
    }
}
