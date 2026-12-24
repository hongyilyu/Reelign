use super::*;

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
    assert_eq!(
        proposal(Alignment::Parts),
        "Parts are off by different amounts"
    );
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
