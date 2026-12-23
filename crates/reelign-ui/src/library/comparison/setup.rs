use super::super::waveform;
use super::{
    FileRole, LINE, Library, MUTED, Screen, WARNING, button, file_header, footer, secondary_button,
};
use gpui::{Context, Div, FontWeight, Stateful, div, prelude::*, px, rgb};
use reelign_app::Video;

pub(super) fn render(
    body: Div,
    video: Option<&Video>,
    error: Option<&str>,
    compact: bool,
    has_sources: bool,
    cx: &mut Context<Library>,
) -> Div {
    let pick = |action: Stateful<Div>, role| {
        action
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, window, cx| {
                window.focus(&view.focus, cx);
                view.pick(role, cx);
            }))
    };
    let setup = if let Some(video) = video {
        let change = pick(secondary_button("change", "Change video"), FileRole::Video);
        let found = video.found_count();
        let choose = pick(
            if found > 0 {
                secondary_button("candidates", "Add subtitles")
            } else {
                button("candidates", "Choose subtitles")
            },
            FileRole::Candidates,
        );
        let actions = div()
            .flex()
            .gap_2()
            .when(found > 0, |el| {
                el.child(
                    button("analyze", "Check subtitles")
                        .cursor_pointer()
                        .on_click(cx.listener(|view, _, window, cx| {
                            if let Screen::Setup {
                                video: Some(video), ..
                            } = &view.screen
                            {
                                window.focus(&view.focus, cx);
                                view.compare_files(video.clone(), video.nearby().to_vec(), cx);
                            }
                        })),
                )
            })
            .child(choose)
            .when(has_sources, |actions| {
                actions.child(super::search_button(false, cx))
            });
        let tracks = div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_color(rgb(MUTED))
                    .child(video.audio_label()),
            )
            .when(video.multiple_tracks(), |el| {
                el.child(
                    secondary_button("track", "Next track")
                        .cursor_pointer()
                        .on_click(cx.listener(|view, _, _, cx| {
                            if let Screen::Setup {
                                video: Some(v),
                                error,
                            } = &mut view.screen
                            {
                                v.next_track();
                                *error = None;
                                cx.notify();
                            }
                        })),
                )
            });
        let (title, description) = match found {
            0 if has_sources => (
                "No matching local subtitles found".to_owned(),
                "Choose a file or search your configured sources.",
            ),
            0 => (
                "No matching subtitles found".to_owned(),
                "Checked this folder, Subs, Subtitles and supported embedded text tracks. Choose a subtitle from another location.",
            ),
            n => (
                format!("Found {n} subtitle{}", if n == 1 { "" } else { "s" }),
                "Choose the dialogue track to check these subtitles against, or add more subtitles.",
            ),
        };
        div()
            .w_full()
            .max_w(px(640.))
            .flex()
            .flex_col()
            .gap_3()
            .child(file_header("Video", video.path()).child(change))
            .child(tracks)
            .child(
                div()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .pt_4()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_lg()
                    .child(title),
            )
            .when(!compact, |el| {
                el.child(div().text_color(rgb(MUTED)).child(description))
            })
            .child(actions)
    } else {
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap_3()
            .when(!compact, |el| el.child(waveform()))
            .child(
                div()
                    .mt_2()
                    .text_2xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Sync subtitles to a video"),
            )
            .child(
                div().text_center().text_color(rgb(MUTED)).child(
                    "Choose a movie or episode. Reelign finds nearby and embedded subtitles.",
                ),
            )
            .child(
                div()
                    .mt_2()
                    .flex()
                    .child(pick(button("video", "Choose video"), FileRole::Video)),
            )
    };
    body.child(
        div()
            .id("setup")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                div()
                    .min_h_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .px_6()
                    .py(if compact { px(4.) } else { px(16.) })
                    .child(setup)
                    .when_some(error, |el, error| {
                        el.child(
                            div()
                                .mt_4()
                                .text_color(rgb(WARNING))
                                .child(error.to_owned()),
                        )
                    }),
            ),
    )
    .child(footer(
        "Audio is analyzed locally. Your original files stay unchanged.",
    ))
}
