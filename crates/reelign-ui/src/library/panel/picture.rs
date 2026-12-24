//! Speech in the video next to the subtitle times, and a few lines to read along.

use std::ops::Range;

use gpui::{Div, Role, Stateful, div, prelude::*, px, relative, rgb};
use reelign_app::{Line, Preview, Proposal};

use crate::theme::{INK, LINE, SOFT, WAVE};

/// Stretch of the video the picture covers.
pub(super) const PICTURE_MS: i64 = 45_000;
const BARS: i64 = 80;

fn excerpt_start(line: usize, count: usize) -> usize {
    line.saturating_sub(2).min(count.saturating_sub(3))
}

/// Show the disputed line, start of a cut, or an excerpt a third of the way through.
fn focus(file: &Preview) -> usize {
    if let Proposal::Conflict(line) = file.proposal {
        return excerpt_start(line, file.cues.len());
    }
    let shift = |i: usize| {
        let line = &file.cues[i];
        line.proposed
            .as_ref()
            .map(|p| i64::from(p.start) - i64::from(line.original.start))
    };
    let cut = (file.proposal == Proposal::Sections)
        .then(|| (1..file.cues.len()).find(|&i| shift(i) != shift(i - 1)))
        .flatten();
    cut.map_or(file.cues.len() / 3, |i| i.saturating_sub(2))
}

fn wide(range: &Range<u32>) -> Range<i64> {
    i64::from(range.start)..i64::from(range.end)
}

fn proposed(line: &Line, shift: i64) -> Option<Range<i64>> {
    let range = wide(line.proposed.as_ref()?);
    Some(range.start + shift..range.end + shift)
}

fn moves(file: &Preview, shift: i64) -> bool {
    let moved = |line: &Line| proposed(line, shift).is_some_and(|p| p != wide(&line.original));
    file.cues.iter().any(moved)
}

/// Says what the rows of the picture are.
pub(super) fn legend(file: &Preview, shift: i64, fixable: bool) -> Div {
    let text = match moves(file, shift) {
        true if fixable => "Speech, the subtitles now, and after the fix.",
        true => "Speech, the subtitles now, and at the right time.",
        false => "Speech and subtitles.",
    };
    div().mt_1().text_sm().text_color(rgb(SOFT)).child(text)
}

/// Bars for speech, then the original times if they change, then the proposed ones.
pub(super) fn picture(file: &Preview, speech: &[u8], shift: i64) -> Stateful<Div> {
    let Some(first) = file.cues.get(focus(file)) else {
        return div().id("picture");
    };
    let start = |line: &Line| {
        let original = i64::from(line.original.start);
        line.proposed
            .as_ref()
            .map_or(original, |p| original.min(i64::from(p.start)))
    };
    let from = (start(first) - 3_000).max(0);
    let lane = |range: &dyn Fn(&Line) -> Option<Range<i64>>, color, height: f32| {
        let blocks: Vec<_> = file
            .cues
            .iter()
            .filter_map(range)
            .map(|r| (r.start - from, r.end - from))
            .filter(|&(a, b)| b > 0 && a < PICTURE_MS)
            .map(|(a, b)| {
                let (a, b) = (a.max(0), b.min(PICTURE_MS));
                div()
                    .absolute()
                    .left(relative(a as f32 / PICTURE_MS as f32))
                    .w(relative((b - a) as f32 / PICTURE_MS as f32))
                    .h_full()
                    .rounded(px(2.))
                    .bg(rgb(color))
            })
            .collect();
        div()
            .relative()
            .w_full()
            .h(px(height))
            .overflow_hidden()
            .children(blocks)
    };
    let proposed = |line: &Line| proposed(line, shift);
    let bar = |i: i64| {
        let at = |i: i64| (((from + i * PICTURE_MS / BARS) / 100) as usize).min(speech.len());
        let frames = &speech[at(i)..at(i + 1)];
        let level =
            frames.iter().map(|&n| f32::from(n)).sum::<f32>() / (10 * frames.len().max(1)) as f32;
        div()
            .flex_1()
            .h(px(3. + level.min(1.) * 41.))
            .rounded(px(1.))
            .bg(rgb(WAVE))
    };
    div()
        .id("picture")
        .role(Role::Image)
        .aria_label("Speech in the video compared with the subtitle times")
        .relative()
        .mt_5()
        .flex()
        .flex_col()
        .gap(px(7.))
        .when(!speech.is_empty(), |el| {
            el.child(
                div()
                    .h(px(44.))
                    .flex()
                    .items_center()
                    .gap(px(1.))
                    .children((0..BARS).map(bar)),
            )
        })
        .when(moves(file, shift), |el| {
            el.child(lane(&|line| Some(wide(&line.original)), LINE, 6.))
        })
        .child(lane(
            &|line| proposed(line).or_else(|| Some(wide(&line.original))),
            INK,
            12.,
        ))
}

pub(super) fn sample(file: &Preview, shift: i64) -> Div {
    let first = focus(file);
    div().mt_4().flex().flex_col().gap(px(6.)).children(
        file.cues
            .iter()
            .enumerate()
            .skip(first)
            .take(3)
            .map(|(index, line)| {
                let original = i64::from(line.original.start);
                let proposed = line.proposed.as_ref().map(|p| i64::from(p.start) + shift);
                div()
                    .flex()
                    .when(file.proposal == Proposal::Conflict(index + 1), |el| {
                        el.font_weight(gpui::FontWeight::SEMIBOLD)
                    })
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .line_clamp(2)
                            .child(plain(&line.text)),
                    )
                    .child(
                        time_column(original).when(proposed.is_some_and(|p| p != original), |el| {
                            el.line_through().text_color(rgb(SOFT))
                        }),
                    )
                    .when_some(proposed.filter(|&p| p != original), |el, time| {
                        el.child(time_column(time))
                    })
            }),
    )
}

fn time_column(ms: i64) -> Div {
    div()
        .w(px(66.))
        .flex_shrink_0()
        .text_right()
        .child(clock(ms))
}

fn clock(ms: i64) -> String {
    let tenths = ms.max(0) / 100;
    let (hours, minutes, seconds) = (tenths / 36_000, tenths / 600 % 60, tenths / 10 % 60);
    let tail = format!("{minutes:02}:{seconds:02}.{}", tenths % 10);
    if hours > 0 {
        format!("{hours}:{tail}")
    } else {
        tail
    }
}

/// Dialogue without styling tags, on one line.
fn plain(text: &str) -> String {
    let mut rest = text;
    let mut out = String::new();
    while let Some(at) = rest.find(['<', '{']) {
        let (before, tag) = rest.split_at(at);
        out.push_str(before);
        // "I <3 you" opens no tag.
        let named =
            tag[1..].starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '\\'));
        let end = tag.find(if tag.starts_with('<') { '>' } else { '}' });
        match end.filter(|_| named) {
            Some(end) => rest = &tag[end + 1..],
            None => {
                out.push_str(&tag[..1]);
                rest = &tag[1..];
            }
        }
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpt_includes_the_disputed_line_even_at_either_end() {
        for count in [1usize, 2, 3, 72] {
            for line in 1..=count {
                let first = super::excerpt_start(line, count);
                assert!((first..first + 3).contains(&(line - 1)));
            }
        }
    }

    #[test]
    fn dialogue_loses_tags_but_not_words() {
        assert_eq!(
            plain("<i>Keep</i>\r\n{\\an8}this <b>line</b>, I <3 it"),
            "Keep this line, I <3 it"
        );
    }

    #[test]
    fn times_show_hours_only_when_needed() {
        assert_eq!(clock(669_040), "11:09.0");
        assert_eq!(clock(5_025_600), "1:23:45.6");
        assert_eq!(clock(-20), "00:00.0");
    }
}
