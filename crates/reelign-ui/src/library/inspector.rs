use gpui::{Context, Div, Task, Window, div, list, prelude::*, rgb};
use reelign_app::{Cue, Preview};

use super::{
    Library, WARNING,
    browser::{Route, note, panel, path_title, row},
    comparison::{cue_row, interval},
    secondary_button,
};

pub(super) enum Inspector {
    Loading {
        _task: Task<()>,
    },
    Message(String),
    Ready {
        name: String,
        files: Vec<Preview>,
        current: usize,
    },
}

impl Library {
    pub(super) fn inspect_edition(
        &mut self,
        id: i64,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let response = self.backend.inspect(id);
        let task = cx.spawn(async move |this, cx| {
            let result = response.await;
            let _ = this.update(cx, |view, cx| {
                let page = &mut view.browser.current;
                let Route::Inspect(state) = &mut page.route else {
                    return;
                };
                *state = match result {
                    Ok(files) => {
                        page.rows.reset(files[0].cues.len() + 1);
                        Inspector::Ready {
                            name,
                            files,
                            current: 0,
                        }
                    }
                    Err(error) => Inspector::Message(error.to_string()),
                };
                cx.notify();
            });
        });
        self.open(
            Route::Inspect(Inspector::Loading { _task: task }),
            window,
            cx,
        );
    }

    pub(super) fn inspect_content(&self, inspector: &Inspector, cx: &Context<Self>) -> Div {
        let body = div().flex().flex_col().flex_1().min_h_0();
        let Inspector::Ready {
            name,
            files,
            current,
        } = inspector
        else {
            let title = self.title_bar("Subtitle candidates".into(), cx);
            let message = div().p_4();
            let message = if let Inspector::Message(error) = inspector {
                message.text_color(rgb(WARNING)).child(error.clone())
            } else {
                message.child("Loading cues…")
            };
            return body.child(panel().child(title)).child(message);
        };
        let mut title = self.title_bar(name.clone(), cx).child(note(format!(
            "Candidate {} of {}",
            current + 1,
            files.len()
        )));
        if files.len() > 1 {
            title = title.child(
                secondary_button("next-candidate", "Next candidate")
                    .py_1()
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _, _, cx| {
                        let page = &mut view.browser.current;
                        if let Route::Inspect(Inspector::Ready { files, current, .. }) =
                            &mut page.route
                        {
                            *current = (*current + 1) % files.len();
                            page.rows.reset(files[*current].cues.len() + 1);
                            cx.notify();
                        }
                    })),
            );
        }
        body.child(
            panel()
                .child(title)
                .child(path_title(files[*current].source.clone())),
        )
        .child(
            list(
                self.browser.current.rows.clone(),
                cx.processor(|view, index: usize, _, _| {
                    let Route::Inspect(Inspector::Ready { files, current, .. }) =
                        &view.browser.current.route
                    else {
                        return div().into_any_element();
                    };
                    let file = &files[*current];
                    if index == 0 {
                        return row()
                            .child(file.detail.clone())
                            .child(note(format!("{} cues", file.cues.len())))
                            .into_any_element();
                    }
                    let line = &file.cues[index - 1];
                    let cue = Cue {
                        timing: line.original.clone(),
                        text: line.text.clone(),
                    };
                    let proposed = line
                        .proposed
                        .as_ref()
                        .map(|time| interval(time.start, time.end));
                    row()
                        .child(cue_row(index - 1, &cue, proposed))
                        .into_any_element()
                }),
            )
            .flex_1()
            .min_h_0()
            .w_full(),
        )
    }
}
