mod places;

use super::*;
use reelign_app::{Episode, Gap, Outcome, Publication, Series, Shared, Target};

pub(in crate::library) fn edition(id: i64, verdict: Verdict) -> Edition {
    Edition {
        id,
        root_id: 1,
        path: format!("/media/{id}.mkv").into(),
        unavailable: false,
        state: EditionState::Checked,
        results: vec![Outcome {
            target: Target::English,
            verdict,
            files: vec![0],
            taken: [false; 2],
            downloaded: false,
            gaps: vec![],
            guess: false,
            untimed: vec![],
            ai: false,
            detail: String::new(),
        }],
        error: None,
        has_preview: true,
        publications: vec![],
        audio: None,
        search_target: None,
        source_summary: None,
        generation: 1,
        current: true,
        left: vec![],
        needs: Needs::default(),
        skipped: false,
        ai: None,
    }
}

pub(in crate::library) fn film(id: i64, title: &str, verdict: Verdict) -> Item {
    Item {
        title: title.into(),
        episode: None,
        unnumbered_season: None,
        ambiguous: false,
        series: None,
        editions: vec![edition(id, verdict)],
    }
}

fn episode(id: i64, show: &str, season: u16, number: u16, verdict: Verdict) -> Item {
    Item {
        episode: Some(Episode {
            season: Some(season),
            number,
        }),
        ..film(id, show, verdict)
    }
}

fn part(name: &str, position: usize, item: Item) -> Item {
    Item {
        series: Some(Series {
            name: name.into(),
            part: position.to_string(),
            position,
            evidence: Shared::Titles,
        }),
        ..item
    }
}

fn late(ms: i64) -> Verdict {
    Verdict::Fix(Change::Shift(-ms))
}

fn shelf(items: Vec<Item>) -> Shelf {
    Shelf::new(Catalog {
        items,
        ..Catalog::default()
    })
}

/// Every item with a problem, once.
fn all(shelf: &Shelf) -> Vec<usize> {
    let mut items: Vec<_> = shelf
        .decisions
        .iter()
        .flat_map(|d| &d.cases)
        .map(|c| c.item)
        .collect();
    items.dedup();
    items
}

fn titles(shelf: &Shelf) -> Vec<String> {
    shelf.decisions.iter().map(|d| shelf.title(d)).collect()
}

#[test]
fn a_season_with_nearly_the_same_delay_is_one_decision() {
    let shelf = shelf(vec![
        episode(1, "Harbor", 1, 1, Verdict::InSync),
        episode(2, "Harbor", 2, 1, late(2_400)),
        episode(3, "Harbor", 2, 2, late(2_430)),
        episode(4, "Harbor", 2, 3, late(900)),
        episode(5, "Harbor", 3, 1, late(2_400)),
    ]);
    assert_eq!(
        titles(&shelf),
        [
            "Harbor, season 2",
            "Harbor, season 2, episode 3",
            "Harbor, season 3, episode 1",
        ]
    );
    let first = &shelf.decisions[0];
    assert_eq!(shelf.brief(first), "2 episodes, 2.4 s late");
    assert_eq!(
        shelf.sentence(first),
        "Subtitles appear about 2.4 seconds late."
    );
    assert_eq!(shelf.count.needs_user(), 4);
}

#[test]
fn films_in_a_series_are_decided_one_at_a_time() {
    let shelf = shelf(vec![
        part(
            "Lantern Street",
            2,
            film(2, "Lantern Street 2 (1997)", late(1_800)),
        ),
        part(
            "Lantern Street",
            1,
            film(1, "Lantern Street (1994)", late(1_800)),
        ),
        film(3, "The Salt Road (2008)", late(1_800)),
    ]);
    assert_eq!(
        titles(&shelf),
        [
            "Lantern Street (1994)",
            "Lantern Street 2 (1997)",
            "The Salt Road (2008)",
        ]
    );
    let keys: Vec<_> = shelf.rows.iter().map(|row| row.kind()).collect();
    assert_eq!(keys, [Kind::Series, Kind::Film]);
}

#[test]
fn a_summary_names_shows_and_series_once() {
    let shelf = shelf(vec![
        episode(1, "Harbor", 2, 1, late(2_400)),
        episode(2, "Harbor", 2, 2, late(2_400)),
        episode(3, "City Desk", 1, 1, late(500)),
        episode(4, "City Desk", 1, 2, Verdict::InSync),
        part("Lantern Street", 1, film(5, "Lantern Street", late(500))),
        part("Lantern Street", 2, film(6, "Lantern Street 2", late(900))),
        film(7, "Salt Flats (1998)", late(500)),
    ]);
    assert_eq!(
        shelf.describe(&all(&shelf)),
        "An episode of City Desk, 2 episodes of Harbor, 2 Lantern Street films and Salt Flats"
    );
    // A single film goes by its own name.
    let second = shelf
        .catalog
        .items
        .iter()
        .position(|i| i.title == "Lantern Street 2");
    assert_eq!(
        second.map(|i| shelf.describe(&[i])).as_deref(),
        Some("Lantern Street 2")
    );
    let seasons = self::shelf(vec![
        episode(1, "Harbor", 1, 1, late(2_400)),
        episode(2, "Harbor", 2, 1, late(2_400)),
        episode(3, "Harbor", 2, 2, late(900)),
    ]);
    assert_eq!(seasons.decisions.len(), 3);
    assert_eq!(seasons.describe(&all(&seasons)), "3 episodes of Harbor");
}

#[test]
fn a_summary_names_groups_in_the_order_they_first_appear() {
    let mut items = vec![
        film(1, "Salt Flats (1998)", Verdict::Missing),
        episode(2, "Harbor", 1, 1, Verdict::Missing),
        part("Moon", 1, film(3, "Moon (2009)", Verdict::Missing)),
        // A film with the name of a show is not one of its episodes.
        film(4, "Harbor (1950)", Verdict::Missing),
        episode(5, "Harbor", 1, 2, Verdict::Missing),
        film(6, "Salt Flats (2015)", Verdict::Missing),
        part("Moon", 2, film(7, "Moon Rise (2012)", Verdict::Missing)),
        episode(8, "Harbor", 2, 1, Verdict::Missing),
    ];
    let described = |items: &[Item]| {
        let every: Vec<_> = (0..items.len()).collect();
        shelf(items.to_vec()).describe(&every)
    };
    assert_eq!(
        described(&items),
        "2 Salt Flats films, 3 episodes of Harbor, 2 Moon films and Harbor"
    );
    items.push(film(9, "City Desk (1987)", Verdict::Missing));
    assert_eq!(
        described(&items),
        "2 Salt Flats films, 3 episodes of Harbor, 2 Moon films and 2 more"
    );
}

#[test]
fn rows_ignore_articles_and_tell_remakes_apart() {
    let shelf = shelf(vec![
        film(1, "Solaris (1972)", Verdict::InSync),
        film(2, "Solaris (2002)", Verdict::InSync),
        film(3, "The Amber Road (2001)", Verdict::InSync),
    ]);
    let names: Vec<_> = shelf.rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(
        names,
        ["The Amber Road", "Solaris (1972)", "Solaris (2002)"]
    );
}

#[test]
fn unnumbered_tv_files_stay_out_of_the_films() {
    let mut extra = film(1, "TV/Harbor/Season 01/Bonus", Verdict::InSync);
    extra.unnumbered_season = Some(1);
    let shelf = shelf(vec![extra]);
    assert_eq!(shelf.rows[0].key, Key::Loose);
    assert_eq!(shelf.rows[0].kind(), Kind::Show);
}

#[test]
fn a_mark_shows_the_first_open_problem_of_any_file() {
    let mut item = film(1, "Film", Verdict::InSync);
    assert_eq!(mark(&item), Mark::Fine);
    item.editions.push(edition(2, Verdict::Missing));
    assert_eq!(mark(&item), Mark::Stuck);
    item.editions[1].left = vec![Some(Target::English)];
    assert_eq!(
        (mark(&item), status(&item)),
        (Mark::Fine, "left as it was".into())
    );
    item.editions[1].state = EditionState::Checking;
    assert_eq!(mark(&item), Mark::Checking);
    for edition in &mut item.editions {
        edition.unavailable = true;
    }
    assert_eq!(mark(&item), Mark::Gone);
    assert_eq!(shelf(vec![item]).count.total, 0);
}

#[test]
fn numbers_read_naturally() {
    assert_eq!(number(1_234_567), "1,234,567");
    assert_eq!(seconds(-1_000), "1 second");
    assert_eq!(seconds(1_250), "1.25 seconds");
    assert_eq!(plural(1, "title"), "1 title");
    assert_eq!(list(&["a".into(), "b".into(), "c".into()]), "a, b and c");
}

#[test]
fn two_languages_of_one_film_are_separate_decisions() {
    let mut moon = film(1, "Moon (2009)", late(2_400));
    moon.editions[0].results.push(Outcome {
        target: Target::French,
        verdict: late(900),
        files: vec![1],
        taken: [false; 2],
        downloaded: false,
        gaps: vec![],
        guess: false,
        untimed: vec![],
        ai: false,
        detail: String::new(),
    });
    let shelf = Shelf::new(Catalog {
        items: vec![moon, film(2, "Salt Flats (1998)", late(500))],
        targets: vec![Target::English, Target::French],
        ..Catalog::default()
    });
    for (index, decision) in shelf.decisions.iter().enumerate() {
        let subject = shelf.subject(decision.cases[0]);
        assert_eq!(shelf.decision_for(subject), Some(index));
    }
    assert_eq!(shelf.brief(&shelf.decisions[1]), "French 0.9 s late");
    // One title, whatever the number of its problems.
    assert_eq!(shelf.describe(&all(&shelf)), "Moon and Salt Flats");
}

#[test]
fn a_title_opens_the_copy_that_has_a_problem() {
    let mut item = film(1, "Moon (2009)", Verdict::InSync);
    item.editions.push(edition(2, late(1_800)));
    assert_eq!(subject(&item), (2, Some(Target::English)));
    let shelf = shelf(vec![item]);
    assert_eq!(shelf.decision_for((2, Some(Target::English))), Some(0));
}

#[test]
fn a_result_from_an_outdated_check_offers_no_fix() {
    let mut item = film(1, "Moon (2009)", late(1_800));
    let case = |shelf: &Shelf| shelf.decisions[0].cases[0];
    let current = shelf(vec![item.clone()]);
    assert!(current.fix(case(&current), None, 0).is_some());
    let picked = current.fix(case(&current), Some(3), 0);
    assert_eq!(picked.map(|fix| fix.approval), item.editions[0].approval(3));
    item.editions[0].current = false;
    let stale = shelf(vec![item]);
    assert!(stale.fix(case(&stale), None, 0).is_none());
}

#[test]
fn stepping_follows_the_rows() {
    let shelf = shelf(vec![
        film(1, "Salt Flats (1998)", Verdict::InSync),
        film(2, "Moon (2009)", late(500)),
    ]);
    let (moon, salt) = ((2, Some(Target::English)), (1, None));
    assert_eq!(shelf.beside(None, true), Some(moon));
    assert_eq!(shelf.beside(Some(2), true), Some(salt));
    assert_eq!(shelf.beside(Some(1), false), Some(moon));
    assert_eq!(shelf.beside(Some(1), true), None);
    // Without a problem of its own, French opens what the file does have.
    assert_eq!(shelf.decision_for((2, Some(Target::French))), Some(0));
}

#[test]
fn a_new_copy_of_a_checked_title_still_counts_as_unchecked() {
    let mut item = film(1, "Moon (2009)", Verdict::Missing);
    item.editions.push(edition(2, Verdict::InSync));
    item.editions[1].state = EditionState::Idle;
    let shelf = shelf(vec![item]);
    assert_eq!(shelf.titles_in(&[EditionState::Idle]), 1);
    assert_eq!(shelf.unchecked(), [2]);
    let mut item = shelf.catalog.items[0].clone();
    assert_eq!(mark(&item), Mark::Stuck);
    // Once its check is requested, the title counts as unfinished.
    for state in [EditionState::Queued, EditionState::Paused] {
        item.editions[1].state = state;
        assert_eq!(mark(&item), Mark::Waiting);
    }
}

#[test]
fn extras_of_different_shows_are_settled_separately() {
    let extras = [
        (1, "TV/Harbor/Season 01/Bonus"),
        (2, "TV/City Desk/Season 01/Bonus"),
    ];
    let items = extras.map(|(id, title)| Item {
        unnumbered_season: Some(1),
        ..film(id, title, Verdict::Missing)
    });
    assert_eq!(shelf(items.into()).decisions.len(), 2);
}

#[test]
fn a_question_about_subtitles_is_asked_once() {
    let shelf = shelf(vec![
        episode(1, "Harbor", 1, 1, Verdict::Missing),
        episode(2, "Harbor", 1, 2, Verdict::Missing),
        film(3, "Moon (2009)", Verdict::Missing),
    ]);
    let topics = |shelf: &Shelf| -> Vec<_> {
        let topic = |d: &Decision| (shelf.topic(d.cases[0]), d.cases.len());
        shelf.decisions.iter().map(topic).collect()
    };
    let (target, tried) = (Target::English, false);
    let (ask, missing) = (
        Topic::Ask { target, tried },
        Topic::Missing { target, tried },
    );
    assert_eq!(topics(&shelf), [(ask, 2), (ask, 1)]);
    // Yes for one episode leaves the question about the other.
    let yes = shelf.answered(&shelf.decisions[0].cases[..1], true);
    let no = shelf.answered(&shelf.decisions[1].cases, false);
    let mut catalog = shelf.catalog;
    catalog.items[0].editions[0].needs = yes[0].1.clone();
    catalog.items[2].editions[0].needs = no[0].1.clone();
    let shelf = Shelf::new(catalog);
    assert_eq!(topics(&shelf), [(missing, 1), (ask, 1)]);
}

#[test]
fn a_skipped_title_does_not_count() {
    let mut moon = film(1, "Moon (2009)", Verdict::Missing);
    moon.editions[0].skipped = true;
    let mut salt = film(2, "Salt Flats (1998)", Verdict::InSync);
    salt.editions[0].skipped = true;
    salt.editions[0].state = EditionState::Queued;
    let shelf = shelf(vec![moon, salt, film(3, "Dog (2018)", Verdict::InSync)]);
    let (moon, salt) = (&shelf.catalog.items[0], &shelf.catalog.items[1]);
    assert_eq!((mark(moon), mark(salt)), (Mark::Skipped, Mark::Skipped));
    assert_eq!(status(moon), "no subtitles needed");
    assert_eq!((shelf.count.total, shelf.count.skipped), (1, 2));
    assert_eq!(shelf.wanted(Kind::Film).len(), 1);
    assert_eq!(shelf.titles_in(&[EditionState::Queued]), 0);
    assert!(shelf.unchecked().is_empty() && shelf.decisions.is_empty());
}

#[test]
fn a_changed_tick_says_what_the_user_wants() {
    let mut catalog = Catalog {
        items: vec![
            film(1, "Moon (2009)", Verdict::Missing),
            film(2, "Salt Flats (1998)", Verdict::Missing),
            film(3, "Dog (2018)", Verdict::InSync),
        ],
        targets: vec![Target::English, Target::French],
        ..Catalog::default()
    };
    // French was added after this no, so the film is not skipped any more.
    catalog.items[1].editions[0].needs.languages = [(Target::English, false)].into();
    let shelf = Shelf::new(catalog);
    let answers = shelf.ticked(&[(1, true), (2, false)].into());
    let none = Needs {
        nothing: true,
        ..Needs::default()
    };
    let all = Needs {
        nothing: false,
        languages: [(Target::English, true), (Target::French, true)].into(),
    };
    assert_eq!(answers, [(1, none), (2, all)]);
    assert_eq!(shelf.names(&[1].into()), "Moon (2009)");
    assert_eq!(shelf.names(&[1, 2].into()), "2 titles");
}

#[test]
fn a_ruled_out_language_can_be_taken_back_alone() {
    let mut moon = film(1, "Moon (2009)", Verdict::Missing);
    moon.editions[0].needs.languages = [(Target::French, false), (Target::German, false)].into();
    let mut skipped = edition(2, Verdict::InSync);
    skipped.skipped = true;
    let shelf = Shelf::new(Catalog {
        items: vec![moon.clone()],
        targets: vec![Target::English, Target::French],
        ..Catalog::default()
    });
    // German was requested once, but not any more.
    assert_eq!(shelf.refused(&[&moon.editions[0]]), [Target::French]);
    let both = [&moon.editions[0], &skipped];
    assert_eq!(shelf.refused(&both), [Target::English, Target::French]);
    assert!(shelf.refused(&[&edition(3, Verdict::Missing)]).is_empty());
}

#[test]
fn missing_episodes_share_local_decisions_but_online_retries_stay_individual() {
    let mut episodes = vec![
        episode(1, "Harbor", 1, 1, Verdict::Missing),
        episode(2, "Harbor", 1, 2, Verdict::Missing),
    ];
    for item in &mut episodes {
        item.editions[0]
            .needs
            .languages
            .insert(Target::English, true);
    }
    let grouped = shelf(episodes.clone());
    assert_eq!(grouped.decisions.len(), 1);
    assert_eq!(grouped.decisions[0].cases.len(), 2);
    for item in &mut episodes {
        let edition = &mut item.editions[0];
        edition.state = EditionState::Blocked;
        edition.error = Some("Service unavailable".into());
        edition.search_target = Some(Target::English);
    }
    assert_eq!(shelf(episodes).decisions.len(), 2);
}

/// A title with a good or fixable Chinese subtitle, whose English one has a gap.
fn half(mut item: Item, chinese: Verdict, gap: Gap) -> Item {
    let results = &mut item.editions[0].results;
    results.push(Outcome {
        target: Target::Simplified,
        verdict: chinese,
        ..results[0].clone()
    });
    results[0].gaps = vec![gap];
    item
}

fn two_languages(items: Vec<Item>) -> Shelf {
    Shelf::new(Catalog {
        items,
        targets: vec![Target::English, Target::Simplified],
        ..Catalog::default()
    })
}

#[test]
fn a_language_that_could_not_be_checked_is_the_only_problem() {
    let gap = || Gap::File("Cannot check Moon.en.srt (Expected a UTF-8 subtitle).".into());
    let film = |chinese| half(film(1, "Moon (2009)", Verdict::Blocked), chinese, gap());
    let shelf = two_languages(vec![film(Verdict::InSync)]);
    let [decision] = shelf.decisions.as_slice() else {
        panic!("expected one decision")
    };
    assert_eq!(
        shelf.sentence(decision),
        "Cannot check Moon.en.srt (Expected a UTF-8 subtitle). \
         Simplified Chinese is available for playback."
    );
    assert_eq!(shelf.brief(decision), "English couldn’t be checked");
    assert_eq!(
        status(&shelf.catalog.items[0]),
        "English couldn’t be checked"
    );
    assert_eq!(mark(&shelf.catalog.items[0]), Mark::Stuck);
    let topic = shelf.topic(decision.cases[0]);
    assert_eq!(
        topic.headline(1, shelf.language(decision.cases[0])),
        "1 couldn’t be checked for English subtitles"
    );
    // No text passes a guess off as the language.
    let guessed = |verdict| {
        let mut film = film(verdict);
        film.editions[0].results[1].guess = true;
        film
    };
    let shelf = two_languages(vec![guessed(late(1_800))]);
    let text = "Simplified Chinese (a guess) 1.8 s late";
    assert_eq!(shelf.brief(&shelf.decisions[0]), text);
    assert_eq!(status(&shelf.catalog.items[0]), text);
    let shelf = two_languages(vec![guessed(Verdict::InSync)]);
    assert_eq!(
        shelf.sentence(&shelf.decisions[0]),
        "Cannot check Moon.en.srt (Expected a UTF-8 subtitle). \
         Simplified Chinese (a guess) is available for playback."
    );
    // A fix that is ready comes before the language that needs another file.
    let shelf = two_languages(vec![film(late(1_800))]);
    assert_eq!(shelf.decisions.len(), 2);
    assert_eq!(mark(&shelf.catalog.items[0]), Mark::Decide);
    assert_eq!(
        subject(&shelf.catalog.items[0]),
        (1, Some(Target::Simplified))
    );
    let fix = &shelf.decisions[0];
    assert_eq!(shelf.sentence(fix), "Subtitles appear 1.8 seconds late.");
    assert!(shelf.fix(fix.cases[0], None, 0).is_some());
    assert!(shelf.fix(shelf.decisions[1].cases[0], None, 0).is_none());
}

#[test]
fn with_one_language_every_failed_check_shares_a_line() {
    let mut whole = film(1, "Moon (2009)", Verdict::InSync);
    whole.editions[0].state = EditionState::Blocked;
    let shelf = shelf(vec![whole, film(2, "Dog (2018)", Verdict::Blocked)]);
    let topics = shelf.decisions.iter().map(|d| shelf.topic(d.cases[0]));
    assert!(topics.eq([Topic::Blocked(None), Topic::Blocked(None)]));
    assert_eq!(status(&shelf.catalog.items[1]), "couldn’t be checked");
}

#[test]
fn episodes_share_a_failed_check_only_for_the_same_reason() {
    let gap = |source: &str| Gap::Search(format!("{source} is unavailable."));
    let season = |chinese, sources: [&str; 2]| {
        let episode = |id, source| {
            let item = episode(id, "Harbor", 1, id as u16, Verdict::Blocked);
            half(item, chinese, gap(source))
        };
        two_languages(vec![episode(1, sources[0]), episode(2, sources[1])])
    };
    let shelf = season(Verdict::InSync, ["Plex", "Plex"]);
    assert_eq!(shelf.decisions.len(), 1);
    assert_eq!(shelf.sentence(&shelf.decisions[0]), "Plex is unavailable.");
    let shelf = season(Verdict::InSync, ["Plex", "SubDL"]);
    assert_eq!(shelf.decisions.len(), 2);
}

#[test]
fn a_guessed_language_is_never_fixed_with_the_rest_of_the_season() {
    let mut guess = episode(2, "Harbor", 1, 2, late(1_800));
    guess.editions[0].results[0].guess = true;
    let season = |second| shelf(vec![episode(1, "Harbor", 1, 1, late(1_800)), second]);
    let searched = Gap::Search("Plex is unavailable.".into());
    let mut found = episode(2, "Harbor", 1, 2, late(1_800));
    found.editions[0].results[0].gaps = vec![searched];
    assert_eq!(season(found).decisions.len(), 1);
    let apart = season(guess);
    assert_eq!(apart.decisions.len(), 2);
    assert!(apart.needs_own_look(apart.decisions[1].cases[0]));
    // The others need not wait for it in the summary either.
    let topics = apart.decisions.iter().map(|d| apart.topic(d.cases[0]));
    assert!(topics.eq([Topic::Shift, Topic::Look]));
}

#[test]
fn a_failed_search_stays_in_view_once_its_title_is_settled() {
    let found = |verdict| {
        let mut film = film(1, "Moon (2009)", verdict);
        film.editions[0].results[0].gaps = vec![Gap::Search("Plex is unavailable.".into())];
        film
    };
    let open = |film: &Item| open_search(film).is_some();
    assert!(open(&found(Verdict::InSync)));
    // Its panel says so while there is something to decide.
    let mut late = found(late(500));
    assert!(!open(&late));
    // Another source found this file, and it was settled.
    late.editions[0].left.push(Some(Target::English));
    assert!(open(&late));
    // Nobody asks for it any more.
    let needs = &mut late.editions[0].needs.languages;
    needs.insert(Target::English, false);
    assert!(!open(&late));
}

#[test]
fn another_form_of_chinese_is_named_and_accepted_once_per_season() {
    let only = |found| Verdict::Review(Doubt::Only { found, ready: true });
    let chinese = |mut item: Item| {
        item.editions[0].results[0].target = Target::Simplified;
        item
    };
    let simplified = |items: Vec<Item>| {
        Shelf::new(Catalog {
            items: items.into_iter().map(chinese).collect(),
            targets: vec![Target::Simplified],
            ..Catalog::default()
        })
    };
    let shelf = simplified(vec![
        episode(1, "Harbor", 1, 1, only(Target::Traditional)),
        episode(2, "Harbor", 1, 2, only(Target::Traditional)),
        episode(3, "Harbor", 1, 3, only(Target::Bilingual)),
        film(4, "Moon (2009)", only(Target::Traditional)),
    ]);
    let briefs: Vec<_> = shelf.decisions.iter().map(|d| shelf.brief(d)).collect();
    assert_eq!(
        briefs,
        [
            "2 episodes, Traditional Chinese instead",
            "Chinese + English instead",
            "Traditional Chinese instead",
        ]
    );
    let film = &shelf.decisions[2];
    assert_eq!(
        shelf.sentence(film),
        "Traditional Chinese was found instead of Simplified Chinese."
    );
    let topic = shelf.topic(film.cases[0]);
    assert_eq!(topic, shelf.topic(shelf.decisions[0].cases[0]));
    assert_eq!(
        topic.headline(3, None),
        "3 have Traditional Chinese instead of Simplified Chinese"
    );
    assert_eq!(mark(&shelf.catalog.items[3]), Mark::Decide);
    assert!(shelf.fix(film.cases[0], None, 0).is_none());
    assert!(!shelf.needs_own_look(film.cases[0]));
    // A file that does not play yet is never accepted along with the others.
    let late = Verdict::Review(Doubt::Only {
        found: Target::Traditional,
        ready: false,
    });
    let shelf = simplified(vec![
        episode(1, "Harbor", 1, 1, late),
        episode(2, "Harbor", 1, 2, late),
        episode(3, "Harbor", 1, 3, only(Target::Traditional)),
    ]);
    assert_eq!(shelf.decisions.len(), 3);
    let first = &shelf.decisions[0];
    assert_eq!(
        shelf.sentence(first),
        "Traditional Chinese was found instead of Simplified Chinese, and that file can’t be used as it is."
    );
    assert!(shelf.needs_own_look(first.cases[0]));
}

#[test]
fn another_form_of_chinese_reads_well_beside_other_languages_and_failures() {
    let only = Verdict::Review(Doubt::Only {
        found: Target::Traditional,
        ready: true,
    });
    let fine = film(1, "Moon (2009)", Verdict::InSync);
    let simplified = |verdict, gaps| {
        let mut item = fine.clone();
        let results = &mut item.editions[0].results;
        results.push(Outcome {
            target: Target::Simplified,
            verdict,
            gaps,
            ..results[0].clone()
        });
        two_languages(vec![item])
    };
    for (verdict, text) in [
        (only, "Traditional Chinese instead"),
        (Verdict::Review(Doubt::Script), "unclear kind of Chinese"),
    ] {
        let shelf = simplified(verdict, vec![]);
        assert_eq!(shelf.brief(&shelf.decisions[0]), text);
        assert_eq!(status(&shelf.catalog.items[0]), text);
    }
    let shelf = simplified(only, vec![]);
    assert!(!shelf.needs_own_look(shelf.decisions[0].cases[0]));
    // A failed search hides no file.
    let gap = Gap::Search("SubDL is offline.".into());
    let shelf = simplified(only, vec![gap]);
    assert!(!shelf.needs_own_look(shelf.decisions[0].cases[0]));
    // The unreadable file could be the right one, so nobody accepts this unseen.
    let gap = Gap::File("Cannot check Moon.chs.srt.".into());
    let shelf = simplified(only, vec![gap]);
    assert!(shelf.needs_own_look(shelf.decisions[0].cases[0]));
}

#[test]
fn a_problem_names_its_language_before_a_sentence_that_does_not() {
    let gap = Gap::Search("SubDL is offline.".into());
    let only = Verdict::Review(Doubt::Only {
        found: Target::Traditional,
        ready: true,
    });
    for (verdict, gaps, expected) in [
        (Verdict::Blocked, vec![gap], Some("English")),
        (only, vec![], None),
        (Verdict::Missing, vec![], None),
    ] {
        let mut item = film(1, "Moon (2009)", verdict);
        let results = &mut item.editions[0].results;
        results[0].gaps = gaps;
        results.push(Outcome {
            target: Target::Bilingual,
            verdict: Verdict::InSync,
            gaps: vec![],
            ..results[0].clone()
        });
        let shelf = two_languages(vec![item]);
        let decision = &shelf.decisions[0];
        assert_eq!(shelf.prefix(decision.cases[0]), expected);
        // The sentence can name another language that is fine.
        let sentence = shelf.sentence(decision);
        let fine = sentence.contains("Chinese + English");
        assert_eq!(fine, verdict == Verdict::Blocked);
        assert!(fine || sentence.contains("English"));
    }
}

#[test]
fn a_text_can_be_accepted_at_once_if_there_is_nothing_to_open() {
    let only = |ready| {
        Verdict::Review(Doubt::Only {
            found: Target::Traditional,
            ready,
        })
    };
    assert!(text_only(only(true), false));
    assert!(text_only(only(false), true));
    assert!(!text_only(only(false), false));
    assert!(text_only(Verdict::Review(Doubt::Script), false));
    assert!(!text_only(Verdict::Review(Doubt::ReadOnly), true));
}

#[test]
fn a_copy_for_an_older_text_format_goes_where_players_will_use_it() {
    let encode = Verdict::Fix(Change::Encode);
    let mut taken = film(2, "Dog (2018)", encode);
    taken.editions[0].results[0].taken = [true, false];
    let shelf = shelf(vec![film(1, "Moon (2009)", encode), taken]);
    let places = shelf.decisions.iter().map(|d| {
        assert!(shelf.sentence(d).contains("text format"));
        assert_eq!(shelf.topic(d.cases[0]), Topic::Copy);
        let save = shelf.fix(d.cases[0], None, 0).map(|fix| fix.save);
        assert_eq!(save, Some(Save::BesideVideo));
        matches!(shelf.place(d.cases[0]), Place::Second(_))
    });
    assert!(places.eq([true, false]));
}

fn timed_by_ai(id: i64, title: &str, verdict: Verdict) -> Item {
    let mut item = film(id, title, verdict);
    item.editions[0].results[0].ai = true;
    item
}

#[test]
fn ai_fixes_have_their_own_line_and_downloads_among_them_need_no_look() {
    let matched = Verdict::Fix(Change::Matched);
    let mut download = timed_by_ai(2, "Moon", matched);
    download.editions[0].results[0].downloaded = true;
    let mut guess = timed_by_ai(3, "Paper Lanterns", matched);
    guess.editions[0].results[0].guess = true;
    let copy = timed_by_ai(4, "Winter Wiring", Verdict::Fix(Change::Copy));
    let shelf = shelf(vec![film(1, "Harbor", late(2_100)), download, guess, copy]);
    let case = |i: usize| shelf.decisions[i].cases[0];
    let topics: Vec<_> = (0..4).map(|i| shelf.topic(case(i))).collect();
    assert_eq!(topics, [Topic::Shift, Topic::Ai, Topic::Look, Topic::Ai]);
    assert_eq!(Topic::Ai.headline(3, None), "3 can be fixed with AI timing");
    assert_eq!(shelf.brief(&shelf.decisions[1]), "AI fix ready");
    assert_eq!(
        shelf.sentence(&shelf.decisions[1]),
        "AI matched these subtitles to the speech."
    );
    let looks: Vec<_> = (0..4).map(|i| shelf.needs_own_look(case(i))).collect();
    assert_eq!(looks, [false, false, true, false]);
    assert!(shelf.fix(case(1), None, 0).is_some());
}

#[test]
fn parts_off_by_different_amounts_are_a_fix_like_any_other() {
    let parts = Verdict::Fix(Change::Matched);
    let episodes = (1..=3).map(|n| episode(n, "Harbor", 1, n as u16, parts));
    let shelf = shelf(episodes.collect());
    assert_eq!(shelf.decisions.len(), 1);
    let decision = &shelf.decisions[0];
    assert_eq!(shelf.topic(decision.cases[0]), Topic::Shift);
    assert_eq!(
        shelf.brief(decision),
        "3 episodes, off by different amounts"
    );
    assert_eq!(
        shelf.sentence(decision),
        "Parts of these subtitles are off by different amounts."
    );
    assert!(shelf.fix(decision.cases[0], None, 0).is_some());
}

#[test]
fn episodes_timed_by_ai_share_a_decision() {
    let shelf = shelf(
        (1..=3)
            .map(|n| {
                let mut item = episode(n, "Harbor", 1, n as u16, Verdict::Fix(Change::Matched));
                item.editions[0].results[0].ai = true;
                item
            })
            .collect(),
    );
    assert_eq!(shelf.decisions.len(), 1);
    assert_eq!(shelf.brief(&shelf.decisions[0]), "3 episodes, AI fix ready");
}

#[test]
fn a_download_in_another_form_needs_a_look_even_after_ai() {
    let only = Verdict::Review(Doubt::Only {
        found: Target::Traditional,
        ready: true,
    });
    let mut item = timed_by_ai(1, "Moon (2009)", only);
    item.editions[0].results[0].downloaded = true;
    let shelf = shelf(vec![item]);
    assert!(shelf.needs_own_look(shelf.decisions[0].cases[0]));
}

#[test]
fn a_file_ai_could_time_but_not_save_says_why() {
    let read_only = Verdict::Review(Doubt::ReadOnly);
    for (item, reason) in [
        (film(1, "Moon (2009)", read_only), "embedded"),
        (timed_by_ai(1, "Moon (2009)", read_only), "file name"),
    ] {
        let shelf = shelf(vec![item]);
        let sentence = shelf.sentence(&shelf.decisions[0]);
        assert!(sentence.contains(reason), "{sentence}");
        assert_eq!(shelf.brief(&shelf.decisions[0]), "can’t save here");
    }
}

#[test]
fn what_ai_found_names_its_language_once() {
    let matched = Verdict::Fix(Change::Matched);
    for (verdict, prefix, list) in [
        (matched, Some("English"), "English AI fix ready"),
        (
            Verdict::Fix(Change::Copy),
            Some("English"),
            "English copy as is",
        ),
        (Verdict::Missing, None, "English no good subtitle"),
    ] {
        let mut item = timed_by_ai(1, "Moon (2009)", verdict);
        let results = &mut item.editions[0].results;
        results.push(Outcome {
            target: Target::Simplified,
            verdict: Verdict::InSync,
            ai: false,
            ..results[0].clone()
        });
        let shelf = two_languages(vec![item]);
        let decision = &shelf.decisions[0];
        let case = decision.cases[0];
        assert_eq!(shelf.prefix(case), prefix);
        assert_eq!(shelf.brief(decision), list);
        assert_eq!(status(&shelf.catalog.items[0]), list);
        let sentence = shelf.sentence(decision);
        assert_eq!(sentence.contains("English"), prefix.is_none(), "{sentence}");
    }
}

#[test]
fn ai_is_only_asked_again_where_it_would_answer() {
    let copy = |state| Publication {
        id: 7,
        target: Target::English,
        path: "/media/1.en.srt".into(),
        state,
        detail: None,
        needs_refresh: false,
        refreshed: false,
        has_backup: false,
    };
    let offered = |change: &dyn Fn(&mut Edition)| {
        let mut item = timed_by_ai(1, "Harbor", Verdict::Fix(Change::Matched));
        change(&mut item.editions[0]);
        [false, true].map(|online| item.editions[0].can_ask_again(online))
    };
    for change in [
        &(|_: &mut Edition| {}) as &dyn Fn(&mut Edition),
        &|e| e.results[0].verdict = Verdict::InSync,
        &|e| e.left.push(Some(Target::English)),
        &|e| e.publications.push(copy(SaveState::Undone)),
    ] {
        assert_eq!(offered(change), [true; 2]);
    }
    assert_eq!(
        offered(&|e| e.source_summary = Some("1 found".into())),
        [false, true]
    );
    for (n, change) in [
        &(|e: &mut Edition| e.results[0].ai = false) as &dyn Fn(&mut Edition),
        &|e| e.publications.push(copy(SaveState::Saved)),
        &|e| {
            e.needs.languages.insert(Target::English, false);
        },
        &|e| e.state = EditionState::Queued,
        &|e| e.ai = Some(AiTiming::Running),
        &|e| e.unavailable = true,
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(offered(change), [false; 2], "{n}");
    }
}

#[test]
fn a_title_on_its_way_through_ai_timing_asks_for_nothing() {
    let on_its_way = |ai| {
        let mut item = film(1, "Harbor", Verdict::Review(Doubt::Timing));
        let edition = &mut item.editions[0];
        edition.ai = Some(ai);
        edition.results[0].untimed = vec![reelign_app::Untimed {
            file: 0,
            guess: false,
        }];
        item
    };
    for (ai, text) in [
        (AiTiming::Running, "timing with AI"),
        (AiTiming::Waiting, "waiting for AI timing"),
        (AiTiming::Away, "waiting for its video"),
        (AiTiming::Paused, "waiting for AI timing"),
    ] {
        let mut item = on_its_way(ai);
        assert_eq!(
            (mark(&item), status(&item).as_str()),
            (Mark::Timing(ai), text)
        );
        let one = shelf(vec![item.clone(), film(2, "Moon", Verdict::InSync)]);
        assert!(one.decisions.is_empty());
        assert_eq!((one.count.done(), one.count.timing), (1, 1));
        // A fix for another language is ready meanwhile.
        let mut other = edition(1, late(2_100)).results.remove(0);
        other.target = Target::French;
        item.editions[0].results.push(other);
        assert_eq!(mark(&item), Mark::Decide);
        let one = shelf(vec![item]);
        assert_eq!((one.decisions.len(), one.count.done()), (1, 0));
        assert_eq!((one.count.with_ai, one.count.timing), (1, 0));
        // A check of another copy comes first.
        let mut item = on_its_way(ai);
        let mut copy = edition(3, Verdict::InSync);
        copy.state = EditionState::Queued;
        item.editions.push(copy);
        assert_eq!(mark(&item), Mark::Waiting);
        item.editions[1].state = EditionState::Checked;
        item.editions[1].ai = Some(AiTiming::Running);
        assert_eq!(mark(&item), Mark::Timing(AiTiming::Running));
    }
    let both = shelf(vec![
        on_its_way(AiTiming::Running),
        on_its_way(AiTiming::Waiting),
    ]);
    assert_eq!((both.timed_by_ai(), both.count.with_ai), (1, 2));
}

#[test]
fn a_title_whose_subtitles_were_all_tried_lacks_good_ones() {
    let mut answered = timed_by_ai(2, "Moon", Verdict::Missing);
    answered.editions[0]
        .needs
        .languages
        .insert(Target::English, true);
    let shelf = shelf(vec![
        film(1, "Harbor", Verdict::Missing),
        answered,
        timed_by_ai(3, "Second Unit", Verdict::Missing),
    ]);
    let text = |i: usize| {
        let decision = &shelf.decisions[i];
        let headline = shelf.topic(decision.cases[0]).headline(1, None);
        [headline, shelf.brief(decision), shelf.sentence(decision)]
    };
    assert_eq!(
        text(0),
        [
            "1 has no subtitles. Do you need any?",
            "no subtitles",
            "No matching subtitle file. Do you need subtitles?",
        ]
    );
    assert_eq!(
        text(1),
        [
            "1 still needs good subtitles",
            "no good subtitle",
            "Still no good subtitle. Add one beside this video or check your sources.",
        ]
    );
    assert_eq!(
        text(2),
        [
            "1 has no good subtitles. Do you need any?",
            "no good subtitle",
            "No good subtitle found. Do you need subtitles?",
        ]
    );
}
