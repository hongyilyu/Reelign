//! One decision at a time. This module keeps what is open and carries out the answers.

mod picture;
mod view;

use gpui::{Context, Pixels, Task, Window};
use reelign_app::{
    Command, EditionState, Fix, Inspection, Problem, Publication, Question, SaveState, Target,
};

use super::{Library, map::Entry, shelf::Key};
pub(super) use view::alert;

pub(super) const PANEL_PADDING: f32 = 30.;

/// What the side panel shows. A title is identified by one of its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Panel {
    Row(Key),
    Title(i64),
}

/// Stored timing evidence for the open title.
pub(super) struct Evidence {
    edition: i64,
    generation: i64,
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
    answer: Answer,
    /// Where to continue, when the user is working through the panel.
    position: Option<usize>,
}

/// The last answer, while it can be taken back in one click.
pub(super) enum Answer {
    Saved(Vec<(i64, Target)>),
    Left(Vec<Question>),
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
        self.last = None;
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

    fn decision_panel(&self, index: usize) -> Option<Panel> {
        let decision = self.shelf.decisions.get(index)?;
        Some(Panel::Title(self.shelf.edition(decision.cases[0]).id))
    }

    /// Bring the open title's row into view.
    fn reveal(&self) {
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
            Some(Panel::Title(id)) => match self.shelf.decision_for(*id) {
                Some(index) => self.shelf.decisions[index]
                    .cases
                    .iter()
                    .map(|&case| self.shelf.edition(case).id)
                    .collect(),
                None => self.shelf.find(*id).map_or_else(Vec::new, |(item, _)| {
                    item.editions.iter().map(|e| e.id).collect()
                }),
            },
        };
        if self.chosen.is_empty() {
            self.panel = None;
        }
        let Some(Panel::Title(id)) = self.panel else {
            self.evidence = None;
            return;
        };
        let Some((_, edition)) = self.shelf.find(id) else {
            return;
        };
        let (generation, readable) = (edition.generation, edition.has_preview);
        let checking = matches!(edition.state, EditionState::Queued | EditionState::Checking);
        if self
            .evidence
            .as_ref()
            .is_some_and(|e| e.edition == id && (e.generation == generation || checking))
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
            edition: id,
            generation,
            state,
            picked: None,
            shift: 0,
            adjusting: false,
            drag: None,
        });
    }

    /// Save the fix of every case in these decisions.
    pub(super) fn save(&mut self, decisions: &[usize], shift: i64, cx: &mut Context<Self>) {
        let cases = decisions
            .iter()
            .filter_map(|&i| self.shelf.decisions.get(i))
            .flat_map(|d| &d.cases);
        let fixes: Vec<_> = cases
            .filter_map(|&case| Some((self.shelf.edition(case).id, self.shelf.fix(case, shift)?)))
            .collect();
        self.publish(fixes, cx);
    }

    fn publish(&mut self, fixes: Vec<(i64, Fix)>, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        if fixes.is_empty() {
            self.error = Some("These results are out of date. Check again before saving.".into());
            cx.notify();
            return;
        }
        let saved = fixes.iter().map(|(id, fix)| (*id, fix.target)).collect();
        self.begin(Answer::Saved(saved));
        let fixes = fixes.into_iter().map(|(_, fix)| fix).collect();
        self.send(Command::Publish(fixes), cx);
    }

    fn leave(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(decision) = self.shelf.decisions.get(index) else {
            return;
        };
        let questions: Vec<_> = decision
            .cases
            .iter()
            .filter_map(|&case| {
                let edition = self.shelf.edition(case);
                match case.problem {
                    Problem::Result(target, _) => Some(edition.question(Some(target))),
                    Problem::Blocked => Some(edition.question(None)),
                    Problem::Unconfirmed(_) => None,
                }
            })
            .collect();
        self.begin(Answer::Left(questions.clone()));
        self.send(Command::Leave(questions), cx);
    }

    fn begin(&mut self, answer: Answer) {
        let position = match self.panel {
            Some(Panel::Title(id)) => self.shelf.decision_for(id),
            _ => None,
        };
        self.last = None;
        self.step = Some(Step { answer, position });
    }

    /// Continue once the snapshot shows what the last answer changed.
    pub(super) fn finish_step(&mut self, cx: &mut Context<Self>) {
        let Some(Step { answer, position }) = self.step.take() else {
            return;
        };
        let answer = match answer {
            Answer::Saved(mut saved) => {
                saved.retain(|&(id, target)| self.copy(id, target).is_some());
                if saved.is_empty() {
                    return;
                }
                Answer::Saved(saved)
            }
            Answer::Left(_) if self.error.is_some() => return,
            other => other,
        };
        self.last = Some(answer);
        if let Some(position) = position {
            let next = self
                .decision_panel(position)
                .or_else(|| self.decision_panel(0));
            self.evidence = None;
            self.panel = next;
            self.settle_panel(cx);
            self.reveal();
        }
    }

    /// The copy Reelign saved for this target, if it is still in place.
    fn copy(&self, edition: i64, target: Target) -> Option<&Publication> {
        let (_, edition) = self.shelf.find(edition)?;
        edition.publications.iter().find(|p| {
            p.target == target && matches!(p.state, SaveState::Saved | SaveState::Exported)
        })
    }

    fn take_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(answer) = self.last.take() else {
            return;
        };
        let (command, edition) = match answer {
            Answer::Saved(saved) => {
                let ids = saved
                    .iter()
                    .filter_map(|&(id, t)| self.copy(id, t).map(|copy| copy.id))
                    .collect();
                (Command::Undo(ids), saved.first().map(|s| s.0))
            }
            Answer::Left(questions) => {
                let edition = questions.first().map(|q| q.edition);
                (Command::Reopen(questions), edition)
            }
            Answer::Split(series) => {
                let together = true;
                (Command::GroupFilms { series, together }, None)
            }
        };
        if self.panel.is_some() {
            self.show(edition.map(Panel::Title), window, cx);
        }
        self.send(command, cx);
    }

    pub(super) fn check_again(&mut self, decisions: &[usize], cx: &mut Context<Self>) {
        let editions = decisions
            .iter()
            .filter_map(|&i| self.shelf.decisions.get(i))
            .flat_map(|d| &d.cases)
            .map(|&case| self.shelf.edition(case).id)
            .collect();
        self.recheck(editions, cx);
    }

    fn recheck(&mut self, editions: Vec<i64>, cx: &mut Context<Self>) {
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
