//! Where a copy goes, and what the panel says about it beforehand.

use super::*;
use reelign_app::SavePreference;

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
        (decision.cases.len(), shelf.place(case), save)
    });
    assert!(saves.eq([
        (3, Place::Usual, Some(Save::BesideVideo)),
        (2, Place::Second, Some(Save::BesideVideo)),
        (1, Place::Exports, Some(Save::Export)),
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
        places.push(shelf.place(shelf.decisions[0].cases[0]));
        let edition = &mut item.editions[0];
        let path = edition
            .copy_path(target)
            .unwrap_or("/exports/1.zh.srt".into());
        edition.publications.push(reelign_app::Publication {
            id,
            target,
            path,
            state: SaveState::Saved,
            detail: None,
            needs_refresh: false,
            refreshed: false,
            has_backup: false,
        });
    }
    assert_eq!(places, [Place::Usual, Place::Second, Place::Exports]);
    // Undo gives the name back.
    item.editions[0].publications[0].state = SaveState::Undone;
    let shelf = shelf(vec![item]);
    assert_eq!(shelf.place(shelf.decisions[0].cases[0]), Place::Usual);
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
