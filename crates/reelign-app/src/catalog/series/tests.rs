use super::*;
use crate::{Edition, EditionState};

fn library(paths: &[&str]) -> Vec<Item> {
    paths
        .iter()
        .enumerate()
        .map(|(id, path)| {
            let path = Path::new("/films").join(path);
            let title =
                scan::filename_title(&path.file_stem().unwrap_or_default().to_string_lossy());
            Item {
                title,
                episode: None,
                unnumbered_season: None,
                ambiguous: false,
                series: None,
                editions: vec![Edition {
                    id: id as i64,
                    root_id: 1,
                    path,
                    unavailable: false,
                    state: EditionState::Idle,
                    results: vec![],
                    error: None,
                    has_preview: false,
                    publications: vec![],
                    audio: None,
                    search_target: None,
                    source_summary: None,
                    generation: 0,
                    current: false,
                    left: vec![],
                    needs: Default::default(),
                    skipped: false,
                    ai: None,
                }],
            }
        })
        .collect()
}

/// Series name and own part of each film, in the order given.
fn grouped<const N: usize>(paths: [&str; N]) -> [Option<(String, String)>; N] {
    let mut items = library(&paths);
    let roots = [LibraryRoot {
        id: 1,
        path: "/films".into(),
    }];
    group(&mut items, &roots, &HashSet::new());
    let mut found = items
        .into_iter()
        .map(|i| i.series.map(|s| (s.name, s.part)));
    std::array::from_fn(|_| found.next().flatten())
}

fn within(name: &str, part: &str) -> Option<(String, String)> {
    Some((name.into(), part.into()))
}

#[test]
fn numbers_and_subtitles_continue_a_title() {
    assert_eq!(
        grouped([
            "Lantern Street (1994)/Lantern Street (1994).mkv",
            "Lantern Street 2 (1997).mkv",
            "Lantern Street Part III (2001).mkv",
            "Captain Pell - First Watch (2006).mkv",
            "Captain Pell - Homeport (2012).mkv",
        ]),
        [
            within("Lantern Street", "1"),
            within("Lantern Street", "2"),
            within("Lantern Street", "3"),
            within("Captain Pell", "First Watch"),
            within("Captain Pell", "Homeport"),
        ]
    );
}

#[test]
fn a_trilogy_folder_groups_unrelated_titles() {
    assert_eq!(
        grouped([
            "Tin Harbour Trilogy/The Salt Road (2008)/The Salt Road (2008).mkv",
            "Tin Harbour Trilogy/North of Nowhere (2015).mkv",
        ]),
        [
            within("Tin Harbour", "The Salt Road"),
            within("Tin Harbour", "North of Nowhere"),
        ]
    );
}

#[test]
fn a_folder_that_only_sorts_films_is_not_a_series() {
    let sorted = grouped([
        "Spielberg Collection/Jurassic Park (1993)/Jurassic Park (1993).mkv",
        "Spielberg Collection/Jaws (1975)/Jaws (1975).mkv",
        "Marvel Collection/Iron Man (2008).mkv",
        "Marvel Collection/Captain Marvel (2019).mkv",
        "Christmas Collection/A Christmas Carol (1999).mkv",
        "Christmas Collection/White Christmas (2000).mkv",
        "Solaris Collection/Solaris (1972).mkv",
        "Solaris Collection/Solaris (2002).mkv",
        "Christmas/A Christmas Carol (2009).mkv",
        "Christmas/White Christmas (1954).mkv",
        "A/A Beautiful Mind (2001).mkv",
        "A/A Quiet Place (2018).mkv",
        "The/The Matrix (1999).mkv",
        "The/The Fly (1986).mkv",
        "#/9 (2009).mkv",
        "#/1917 (2019).mkv",
        "A-F/Heat (1995).mkv",
        "A-F/Brazil (1985).mkv",
        "2010s/Whiplash (2014).mkv",
        "2010s/Arrival (2016).mkv",
    ]);
    assert_eq!(sorted, [const { None }; 20]);
}

#[test]
fn sequels_follow_the_latest_version_before_them() {
    assert_eq!(
        grouped([
            "Dune (1984).mkv",
            "Dune (2021).mkv",
            "Dune Part Two (2024).mkv"
        ]),
        [None, within("Dune", "1"), within("Dune", "2")]
    );
    assert_eq!(
        grouped([
            "Dune (1984).mkv",
            "Dune Collection/Dune (2021).mkv",
            "Dune Collection/Dune Part Two (2024).mkv",
        ]),
        [None, within("Dune", "1"), within("Dune", "2")]
    );
}

#[test]
fn a_shared_first_word_or_a_number_alone_is_not_a_series() {
    let films = [
        "Up (2009).mkv",
        "Up in the Air (2009).mkv",
        "Blade (1998).mkv",
        "Blade Runner (1982).mkv",
        "Frozen (2013).mkv",
        "Frozen River (2008).mkv",
        "Black (2005).mkv",
        "Black Swan (2010).mkv",
        "Black Panther (2018).mkv",
        "Last Night (2010).mkv",
        "Last Night in Soho (2021).mkv",
        "Apollo 11 (2019).mkv",
        "Apollo 13 (1995).mkv",
        "District 9 (2009).mkv",
        "Malcolm X (1992).mkv",
        "American History X (1998).mkv",
        "Solaris (1972).mkv",
        "Solaris (2002).mkv",
        "It (2017).mkv",
        "It Follows (2014).mkv",
    ];
    assert_eq!(grouped(films), films.map(|_| None));
}

#[test]
fn a_genre_folder_is_not_a_series_when_one_title_contains_its_name() {
    let films = [
        "War/War Horse (2011).mkv",
        "War/Dunkirk (2017).mkv",
        "War/Das Boot (1981).mkv",
    ];
    assert_eq!(grouped(films), films.map(|_| None));
}

#[test]
fn films_of_one_series_join_across_folders() {
    let mut items = library(&[
        "Lantern Street Collection/Lantern Street (1994).mkv",
        "Lantern Street Collection/Lantern Street 2 (1997).mkv",
        "New/Lantern Street 3 (2001).mkv",
    ]);
    let roots = [LibraryRoot {
        id: 1,
        path: "/films".into(),
    }];
    group(&mut items, &roots, &HashSet::new());
    let positions: Vec<_> = items
        .iter()
        .filter_map(|i| Some(i.series.as_ref()?.position))
        .collect();
    assert_eq!(positions, [1, 2, 3]);
}

#[test]
fn the_user_can_split_a_series() {
    let mut items = library(&["Lantern Street (1994).mkv", "Lantern Street 2 (1997).mkv"]);
    let roots = [LibraryRoot {
        id: 1,
        path: "/films".into(),
    }];
    let separate = HashSet::from([scan::series_key("Lantern Street")]);
    group(&mut items, &roots, &separate);
    assert!(items.iter().all(|item| item.series.is_none()));
}
