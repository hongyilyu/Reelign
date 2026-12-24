use super::*;

#[test]
fn inspection_starts_on_the_disputed_line_and_keeps_every_cue_scrollable() {
    for (line, first) in [(None, 0), (Some(1), 0), (Some(28), 27), (Some(72), 71)] {
        let cues = review::cue_list(72, line);
        assert_eq!(cues.logical_scroll_top().item_ix, first);
        assert_eq!(cues.item_count(), 72);
        cues.scroll_to(ListOffset::default());
        assert_eq!(cues.logical_scroll_top().item_ix, 0);
    }
}

#[test]
fn review_names_the_line_and_only_claims_a_measured_difference_when_available() {
    let measured = review::warning(28, Some(120));
    assert!(measured.contains("line 28") && measured.contains("120 ms"));
    let shared = review::warning(56, None);
    assert!(shared.contains("line 56") && !shared.contains(" ms"));
}

#[test]
fn timing_labels_include_the_full_multiplier_and_signed_milliseconds() {
    assert_eq!(proposal(Alignment::Unchanged), "Unchanged");
    assert_eq!(proposal(Alignment::Offset(1200)), "Shift by +1200 ms");
    assert_eq!(proposal(Alignment::Offset(-1800)), "Shift by -1800 ms");
    let drift = Alignment::Drift {
        scale_ppm: 1_041_667,
        offset_ms: -1000,
    };
    assert_eq!(proposal(drift), "Drift · ×1.041667 then -1000 ms");
}

#[test]
fn inspector_maps_both_endpoints_without_replacing_the_original() {
    let cue = Cue {
        timing: 3_599_999..3_601_250,
        text: "Two\nlines".into(),
    };
    assert_eq!(
        mapped(&cue, Alignment::Offset(1)).as_deref(),
        Some("01:00:00.000 → 01:00:01.251")
    );
    assert_eq!(
        mapped(&cue, Alignment::Unchanged).as_deref(),
        Some("00:59:59.999 → 01:00:01.250")
    );
    assert_eq!(mapped(&cue, Alignment::Offset(-3_600_000)), None);
}

#[test]
fn cancel_while_probing_returns_to_video_selection() {
    let mut screen = Screen::Waiting {
        previous: Box::new(Screen::setup(None)),
        activity: "Looking for subtitles and audio tracks…",
        _task: Task::ready(()),
    };
    screen.back();
    assert!(matches!(
        &screen,
        Screen::Setup {
            video: None,
            error: None
        }
    ));
    screen.back();
    assert!(matches!(screen, Screen::Library));
}
