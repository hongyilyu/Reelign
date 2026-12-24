//! Where a copy goes, and what the panel says about it beforehand.

use super::*;
use reelign_app::{Publication, SavePreference};
use std::path::PathBuf;

/// What a copy adds to the name of its video, or where else it goes.
fn end(place: Place) -> String {
    let (Place::Usual(path) | Place::Second(path)) = place else {
        return "exports".into();
    };
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.split_once('.').map_or("", |(_, end)| end).into()
}

fn saved(id: i64, target: Target, state: SaveState, path: PathBuf) -> Publication {
    Publication {
        id,
        target,
        path,
        state,
        detail: None,
        needs_refresh: false,
        refreshed: false,
        has_backup: false,
    }
}

#[test]
fn a_taken_name_is_saved_apart_and_decided_apart() {
    let episodes = [
        [false, false],
        [false, false],
        [true, false],
        [true, false],
        [false, true],
        [true, true],
    ];
    let episodes = (1..).zip(episodes).map(|(number, taken)| {
        let mut item = episode(number, "Harbor", 1, number as u16, late(2_400));
        item.editions[0].results[0].taken = taken;
        item
    });
    let shelf = shelf(episodes.collect());
    let saves = shelf.decisions.iter().map(|decision| {
        let case = decision.cases[0];
        let save = shelf.fix(case, None, 0).map(|fix| fix.save);
        (decision.cases.len(), end(shelf.place(case)), save)
    });
    assert!(saves.eq([
        (3, "en.srt".into(), Some(Save::BesideVideo)),
        (2, "reelign.en.srt".into(), Some(Save::BesideVideo)),
        (1, "exports".into(), Some(Save::Export)),
    ]));
}

#[test]
fn a_copy_for_another_language_can_hold_the_usual_name_too() {
    let mut item = film(1, "Moon (2009)", Verdict::InSync);
    let edition = &mut item.editions[0];
    let outcome = edition.results.remove(0);
    let chinese = [Target::Simplified, Target::Traditional, Target::Bilingual];
    edition.results.extend(chinese.map(|target| Outcome {
        target,
        verdict: late(900),
        ..outcome.clone()
    }));
    let mut places = vec![];
    for (id, target) in (1..).zip(chinese) {
        let shelf = shelf(vec![item.clone()]);
        let place = shelf.place(shelf.decisions[0].cases[0]);
        places.push(end(place.clone()));
        let (Place::Usual(path) | Place::Second(path)) = place else {
            break;
        };
        let copy = saved(id, target, SaveState::Saved, path);
        item.editions[0].publications.push(copy);
    }
    assert_eq!(places, ["zh.srt", "reelign.zh.srt", "exports"]);
    // Undo gives the name back.
    item.editions[0].publications[0].state = SaveState::Undone;
    let shelf = shelf(vec![item]);
    assert_eq!(end(shelf.place(shelf.decisions[0].cases[0])), "zh.srt");
}

#[test]
fn the_panel_names_the_place_before_a_save() {
    let mut item = film(1, "Moon (2009)", late(900));
    item.editions[0].path = "/films/Moon (2009).mkv".into();
    let mut say = |taken, chosen| {
        item.editions[0].results[0].taken = taken;
        let shelf = shelf(vec![item.clone()]);
        let case = shelf.decisions[0].cases[0];
        let save = shelf.fix(case, None, 0).map(|fix| fix.save);
        save.map(|save| [false, true].map(|many| shelf.destination(case, save, many, chosen)))
            .unwrap_or_else(|| panic!("no fix"))
    };
    let beside = SavePreference::BesideVideo;
    assert_eq!(
        say([false, false], beside),
        [
            "Saves Moon (2009).en.srt next to the video. Your files stay as they are.",
            "Saves a new file next to each video. Your files stay as they are.",
        ]
    );
    let [one, many] = say([true, false], beside);
    assert!(one.contains("this saves Moon (2009).reelign.en.srt next to the video."));
    assert!(many.contains("another name next to its video."));
    for text in say([true, true], beside) {
        assert!(text.contains("to Reelign’s exports folder."), "{text}");
    }
    let [chosen, _] = say([true, true], SavePreference::Export);
    assert!(chosen.contains("as selected in Settings"));
}

#[test]
fn the_panel_names_the_place_after_a_save() {
    let shelf = shelf(vec![
        film(1, "Moon (2009)", late(900)),
        film(2, "Dog (2018)", late(900)),
    ]);
    let copy = |id, state, path: &str| (id, saved(id, Target::English, state, path.into()));
    let beside = |id| copy(id, SaveState::Saved, "/media/x.en.srt");
    let apart = |id| copy(id, SaveState::Saved, "/media/Subs/x.reelign.en.srt");
    let exported = |id| copy(id, SaveState::Exported, "/data/exports/x.en.srt");
    let mut waiting = beside(1);
    waiting.1.needs_refresh = true;
    for (copies, expected) in [
        (vec![beside(1)], "Saved Moon (2009) next to the video."),
        (
            vec![beside(1), beside(2)],
            "Saved 2 titles next to the videos.",
        ),
        (vec![apart(1)], "Saved Moon (2009) next to the subtitle."),
        (vec![apart(1), beside(2)], "Saved 2 titles."),
        (
            vec![exported(1)],
            "Saved Moon (2009) in Reelign’s exports folder.",
        ),
        (
            vec![exported(1), exported(2)],
            "Saved 2 titles in Reelign’s exports folder.",
        ),
        (
            vec![beside(1), exported(2)],
            "Saved 2 titles. 1 went to Reelign’s exports folder.",
        ),
        (
            vec![waiting],
            "Saved Moon (2009) next to the video. Plex refresh pending. Retry from the saved copy.",
        ),
    ] {
        let copies: Vec<_> = copies.iter().map(|(id, copy)| (*id, copy)).collect();
        assert_eq!(shelf.saved(&copies), expected);
    }
}
