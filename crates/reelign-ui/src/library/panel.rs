//! One decision at a time. This module keeps what is open and carries out the answers.

mod picture;
mod view;

use gpui::{Context, Pixels, Task, Window};
use reelign_app::{
    Command, EditionState, Fix, Inspection, Needs, Publication, Question, SaveState, Target,
};

use super::{
    Library,
    map::Entry,
    shelf::{Key, Subject},
};
pub(super) use view::alert;

pub(super) const PANEL_PADDING: f32 = 30.;

/// What the side panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Panel {
    Row(Key),
    Title(Subject),
}

/// Stored timing evidence for the open title.
pub(super) struct Evidence {
    about: Subject,
    /// Check the evidence came from. `None` while one was still running.
    checked: Option<i64>,
    state: Loaded,
    /// File picked by the user when several fit.
    picked: Option<usize>,
    /// Milliseconds the user added to the proposed times.
    pub shift: i64,
    adjusting: bool,
    /// Pointer position and shift at the start of a drag.
    drag: Option<(Pixels, i64)>,
}

enum Loaded {
    Loading { _task: Task<()> },
    Ready(Inspection),
    Nothing,
}

/// A decision that has been sent and waits for the next snapshot.
pub(super) struct Step {
    sent: Sent,
    /// Where to continue, when the user is working through the panel.
    position: Option<usize>,
}

pub(super) enum Sent {
    /// Files and languages. The snapshot tells which copies came out of it.
    Saves(Vec<(i64, Target)>),
    Answer(Answer),
}

/// The last answer, while it can be taken back in one click.
pub(super) enum Answer {
    /// Files and the copies saved for them.
    Saved(Vec<(i64, i64)>),
    Left(Vec<Question>),
    /// What was stored for these files before and after.
    Needs {
        text: String,
        before: Vec<(i64, Needs)>,
        after: Vec<(i64, Needs)>,
    },
    Split(String),
}

impl Library {
    pub(super) fn show(
        &mut self,
        panel: Option<Panel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.find.focus.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        self.error = None;
        self.panel = panel;
        self.evidence = None;
        self.settle_panel(cx);
    }

    pub(super) fn show_decision(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show(self.decision_panel(index), window, cx);
        self.reveal();
    }

    pub(super) fn decision_panel(&self, index: usize) -> Option<Panel> {
        let decision = self.shelf.decisions.get(index)?;
        Some(Panel::Title(self.shelf.subject(decision.cases[0])))
    }

    /// Bring the open title's row into view.
    pub(super) fn reveal(&self) {
        let Some(&edition) = self.chosen.first() else {
            return;
        };
        let holds = |key: &Key| {
            self.shelf.row(key).is_some_and(|row| {
                row.items().any(|i| {
                    let editions = &self.shelf.catalog.items[i].editions;
                    editions.iter().any(|e| e.id == edition)
                })
            })
        };
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| matches!(entry, Entry::Row(key) if holds(key)))
        {
            self.rows.scroll_to_reveal_item(index);
        }
    }

    /// Match the panel to the current snapshot and load evidence it lacks.
    pub(super) fn settle_panel(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        self.chosen = match &self.panel {
            None => vec![],
            Some(Panel::Row(key)) => self.shelf.row(key).map_or_else(Vec::new, |row| {
                row.items()
                    .flat_map(|i| &self.shelf.catalog.items[i].editions)
                    .map(|e| e.id)
                    .collect()
            }),
            Some(Panel::Title(subject)) => match self.shelf.decision_for(*subject) {
                Some(index) => {
                    let cases = self.shelf.decisions[index].cases.iter();
                    let shown: Vec<_> = cases.map(|&case| self.shelf.subject(case)).collect();
                    // Name what is shown, which may be another problem of the same file.
                    let same = shown.iter().find(|shown| shown.0 == subject.0);
                    self.panel = same.map(|&same| Panel::Title(same));
                    shown.iter().map(|shown| shown.0).collect()
                }
                None => self
                    .shelf
                    .find(subject.0)
                    .map_or_else(Vec::new, |(item, _)| {
                        item.editions.iter().map(|e| e.id).collect()
                    }),
            },
        };
        if self.chosen.is_empty() {
            self.panel = None;
        }
        let Some(Panel::Title(about)) = self.panel else {
            self.evidence = None;
            return;
        };
        let id = about.0;
        let Some((_, edition)) = self.shelf.find(id) else {
            return;
        };
        // A paused or queued check finishes under the generation it already has.
        let finished = matches!(edition.state, EditionState::Checked | EditionState::Blocked);
        let checked = finished.then_some(edition.generation);
        let readable = edition.has_preview;
        if self
            .evidence
            .as_ref()
            .is_some_and(|e| e.about == about && (!finished || e.checked == checked))
        {
            return;
        }
        let state = if readable {
            let response = self.backend.inspect(id);
            Loaded::Loading {
                _task: cx.spawn(async move |this, cx| {
                    let result = response.await;
                    let _ = this.update(cx, |view, cx| {
                        if let Some(evidence) = &mut view.evidence {
                            evidence.state = match result {
                                Ok(inspection) => Loaded::Ready(inspection),
                                Err(error) => {
                                    view.error = Some(error.to_string());
                                    Loaded::Nothing
                                }
                            };
                            cx.notify();
                        }
                    });
                }),
            }
        } else {
            Loaded::Nothing
        };
        self.evidence = Some(Evidence {
            about,
            checked,
            state,
            picked: None,
            shift: 0,
            adjusting: false,
            drag: None,
        });
    }

    pub(super) fn publish(&mut self, fixes: Vec<(i64, Fix)>, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        if fixes.is_empty() {
            self.error = Some("These results are out of date. Check again before saving.".into());
            cx.notify();
            return;
        }
        let saved = fixes.iter().map(|(id, fix)| (*id, fix.target)).collect();
        self.begin(Sent::Saves(saved));
        let fixes = fixes.into_iter().map(|(_, fix)| fix).collect();
        self.send(Command::Publish(fixes), cx);
    }

    fn leave(&mut self, questions: Vec<Question>, cx: &mut Context<Self>) {
        self.begin(Sent::Answer(Answer::Left(questions.clone())));
        self.send(Command::Leave(questions), cx);
    }

    pub(super) fn begin(&mut self, sent: Sent) {
        let position = match self.panel {
            Some(Panel::Title(subject)) => self.shelf.decision_for(subject),
            _ => None,
        };
        self.step = Some(Step { sent, position });
    }

    /// Continue once the snapshot shows what the last answer changed.
    pub(super) fn finish_step(&mut self, cx: &mut Context<Self>) {
        let Some(Step { sent, position }) = self.step.take() else {
            return;
        };
        let answer = match sent {
            Sent::Saves(saves) => Answer::Saved(
                saves
                    .into_iter()
                    .filter_map(|(id, target)| Some((id, self.saved(id, target)?)))
                    .collect(),
            ),
            Sent::Answer(answer) => answer,
        };
        // After a failure the previous answer can still be taken back.
        if !self.stands(&answer) {
            return;
        }
        self.last = Some(answer);
        // An answer about other titles leaves the open one where it is.
        let settled = |panel: &Panel| match panel {
            Panel::Title(open) => self.shelf.position(|subject| subject == *open).is_none(),
            Panel::Row(_) => false,
        };
        if let Some(position) = position
            && self.panel.as_ref().is_some_and(settled)
        {
            self.panel = self
                .decision_panel(position)
                .or_else(|| self.decision_panel(0));
            self.evidence = None;
            self.settle_panel(cx);
            self.reveal();
        }
    }

    /// Whether the snapshot shows this answer. Failed and undone ones leave no trace.
    fn stands(&self, answer: &Answer) -> bool {
        match answer {
            Answer::Saved(saved) => saved
                .iter()
                .any(|&(id, copy)| self.copy(id, copy).is_some()),
            Answer::Left(questions) => questions.iter().any(|q| {
                self.shelf.find(q.edition).is_some_and(|(_, edition)| {
                    edition.generation == q.generation && edition.left.contains(&q.target)
                })
            }),
            Answer::Needs { after, .. } => after.iter().any(|(id, needs)| {
                let found = self.shelf.find(*id);
                found.is_some_and(|(_, edition)| edition.needs == *needs)
            }),
            Answer::Split(series) => self.shelf.row(&Key::Series(series.clone())).is_none(),
        }
    }

    /// Newest copy in place for this language.
    fn saved(&self, edition: i64, target: Target) -> Option<i64> {
        let (_, edition) = self.shelf.find(edition)?;
        let mut copies = edition.publications.iter();
        Some(copies.find(|p| p.target == target && in_place(p))?.id)
    }

    fn copy(&self, edition: i64, copy: i64) -> Option<&Publication> {
        let (_, edition) = self.shelf.find(edition)?;
        edition
            .publications
            .iter()
            .find(|p| p.id == copy && in_place(p))
    }

    fn take_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (command, subject) = match &self.last {
            None => return,
            Some(Answer::Saved(saved)) => {
                let copies = saved.iter().filter_map(|&(id, copy)| self.copy(id, copy));
                let first = copies.clone().next().map(|copy| copy.target);
                let ids = copies.map(|copy| copy.id).collect();
                (Command::Undo(ids), Some((saved[0].0, first)))
            }
            Some(Answer::Left(questions)) => {
                let first = questions.first().map(|q| (q.edition, q.target));
                (Command::Reopen(questions.clone()), first)
            }
            Some(Answer::Needs { before, .. }) => {
                let first = before.first().map(|(id, _)| (*id, None));
                (Command::Need(before.clone()), first)
            }
            Some(Answer::Split(series)) => {
                let (series, together) = (series.clone(), true);
                (Command::GroupFilms { series, together }, None)
            }
        };
        if self.panel.is_some() {
            self.show(subject.map(Panel::Title), window, cx);
        }
        self.send(command, cx);
    }

    pub(super) fn recheck(&mut self, editions: Vec<i64>, cx: &mut Context<Self>) {
        self.send(
            Command::Check {
                editions,
                recheck: true,
            },
            cx,
        );
    }

    /// Follow the pointer while it holds the subtitles. `None` lets go.
    pub(super) fn drag(&mut self, x: Option<Pixels>, width: Pixels, cx: &mut Context<Self>) {
        let Some(evidence) = &mut self.evidence else {
            return;
        };
        let Some((start, shift)) = evidence.drag else {
            return;
        };
        let Some(x) = x else {
            evidence.drag = None;
            return;
        };
        let lane = f32::from(width) - 2. * PANEL_PADDING;
        let moved = f32::from(x - start) / lane.max(1.) * picture::PICTURE_MS as f32;
        // Steps the reader can hear, and few enough to land on a round number.
        evidence.shift = shift + (moved / 50.).round() as i64 * 50;
        cx.notify();
    }
}

fn in_place(copy: &Publication) -> bool {
    matches!(copy.state, SaveState::Saved | SaveState::Exported)
}
