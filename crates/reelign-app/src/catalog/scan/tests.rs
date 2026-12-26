use std::os::unix::{
    ffi::OsStrExt,
    fs::{PermissionsExt, symlink},
    net::UnixListener,
};

use super::*;

fn scan(root: &Path) -> io::Result<Vec<Found>> {
    walk(root, &mut HashSet::new(), &HashSet::new())
}

fn files(names: &[&str]) -> io::Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    for file in names {
        let path = dir.path().join(file);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, [])?;
    }
    Ok(dir)
}

#[test]
fn scans_regular_videos_once_in_path_order() -> io::Result<()> {
    let dir = files(&[
        "Zoo.MKV",
        "Films/Film.mp4",
        "Films/Film.en.srt",
        ".hidden/Film.mp4",
        "Films/._Film.mp4",
        "@eaDir/extra.mp4",
        "lost+found/junk.mkv",
        "System Volume Information/junk.avi",
        "Disc/VIDEO_TS/VTS_01_1.VOB",
        "Disc/BDMV/test.m2ts",
        "Film/sample.mkv",
        "#snapshot/old.mp4",
    ])?;
    let root = dir.path();
    symlink(root, root.join("Films/cycle"))?;
    symlink(root.join("Zoo.MKV"), root.join("Alias.mkv"))?;
    let _socket = UnixListener::bind(root.join("socket.mkv"))?;
    let paths: Vec<_> = scan(root)?.into_iter().map(|f| f.path).collect();
    assert_eq!(paths, [root.join("Films/Film.mp4"), root.join("Zoo.MKV")]);
    assert!(matches!(scan(&root.join("lost")), Err(e) if e.kind() == io::ErrorKind::NotFound));
    Ok(())
}

#[test]
fn groups_editions_but_preserves_remakes_and_numeric_titles() -> io::Result<()> {
    let dir = files(&[
        "1917.2019.1080p.mkv",
        "Dune (1984)/Dune - Director's Cut.mp4",
        "Dune (2021) {edition-Theatrical}.mkv",
        "Dune.2021.WEB-DL.1080p.mp4",
        "Dune.2021.2160p.mkv",
        "Extended Family 1920x1080.mp4",
        "Film {edition-Alternate Ending}.mkv",
        "Heat (1995) [imdbid=tt0113277].mkv",
        "Heat (1995) {tmdb-1949}.mkv",
        "Film Series 2/Journey Episode 4 The Return (1977).mkv",
        "The Final Cut (2004).mkv",
    ])?;
    let movies = scan(dir.path())?;
    assert!(movies.iter().all(|m| m.episode.is_none() && !m.ambiguous));
    assert_eq!(
        movies.iter().map(|f| f.title.as_str()).collect::<Vec<_>>(),
        [
            "1917 (2019)",
            "Dune (1984)",
            "Dune (2021)",
            "Dune (2021)",
            "Dune (2021)",
            "Extended Family",
            "Journey Episode 4 The Return (1977)",
            "Film",
            "Heat (1995)",
            "Heat (1995)",
            "The Final Cut (2004)"
        ]
    );
    for (name, title) in [
        ("Heat.1995.DVDRip.XviD-GRP", "Heat (1995)"),
        ("Heat (1995) DVD", "Heat (1995)"),
        ("Dune.2021.PROPER.WEB.H264-GRP", "Dune (2021)"),
        ("Parasite.2019.KOREAN.1080p.BluRay.x264", "Parasite (2019)"),
        (
            "The.Italian.Job.1969.German.DL.1080p",
            "The Italian Job (1969)",
        ),
        (
            "Blade.Runner.2049.2017.UHD.BluRay",
            "Blade Runner 2049 (2017)",
        ),
        ("Dune (2021) [Dual Audio] [1080p]", "Dune (2021)"),
        ("Joker.2019.German.DTS.DL.1080p", "Joker (2019)"),
        ("2001.A.Space.Odyssey.DVDRip", "2001 A Space Odyssey"),
        ("2010 - Step Up 3D", "2010 Step Up 3D"),
        ("2022 - Dual", "2022 Dual"),
        // Without these words, different videos would get the same title.
        (
            "The Daily Show 2024 01 15 Guest WEB",
            "The Daily Show 2024 01 15 Guest WEB",
        ),
        (
            "London 2012 Opening Ceremony",
            "London 2012 Opening Ceremony",
        ),
        ("Formula1.2021.Round01.1080p", "Formula1 2021 Round01"),
        (
            "Formula1.2021.Italian.Grand.Prix.1080p",
            "Formula1 2021 Italian Grand Prix",
        ),
        ("World Cup 2022 FRA ENG 1080p", "World Cup 2022 FRA ENG"),
        (
            "NCAAF.2021.AAC.Championship.1080p",
            "NCAAF 2021 AAC Championship",
        ),
        (
            "Class of 1999 II The Substitute",
            "Class of 1999 II The Substitute",
        ),
        ("Step Up 3D", "Step Up 3D"),
    ] {
        let dir = files(&[&format!("{name}.mkv")])?;
        assert_eq!(scan(dir.path())?[0].title, title, "{name}");
    }
    Ok(())
}

#[test]
fn uses_series_and_season_folders_for_missing_hints() -> io::Result<()> {
    let dir = files(&[
        "TV/The.Show (2024)/Season 01/03 - Home.mov",
        "TV/The.Show (2024)/Season 01/E02.mkv",
        "TV/The.Show (2024)/Season 01/Episode 04.mkv",
        "TV/The.Show (2024)/Season 01/The.Show.s01e01.Pilot.mp4",
        "TV/The.Show (2024)/Season 02/S02E01.mkv",
        "TV/The.Show (2024)/The Show 1x02 720p.avi",
    ])?;
    let episodes = scan(dir.path())?;
    assert!(
        episodes
            .iter()
            .all(|f| f.title == "The Show (2024)" && !f.ambiguous)
    );
    assert_eq!(
        episodes
            .iter()
            .map(|f| f.season.zip(f.episode))
            .collect::<Vec<_>>(),
        [(1, 3), (1, 2), (1, 4), (1, 1), (2, 1), (1, 2)].map(Some)
    );
    Ok(())
}

#[test]
fn isolates_ranges_conflicts_and_lossy_names() -> io::Result<()> {
    let dir = files(&[
        "Show/Show.S01E01-E02.mp4",
        "Show/Show.S01E01+02.mp4",
        "Show/Show.S01E01 - 02.mp4",
        "Show/Show.S01E01-E02v2.mp4",
        "Show/Show.S01E01E02.mkv",
        "Show/Show.1x01-02.avi",
        "Show/Show.S01E01.S01E02.mkv",
        "Show/Season 2/S01E02.mkv",
        "TV/S01E02.mkv",
    ])?;
    let bad = dir
        .path()
        .join(std::ffi::OsStr::from_bytes(b"Film-\xff.mp4"));
    fs::write(&bad, [])?;
    let files = scan(dir.path())?;
    assert_eq!(files.len(), 10);
    for file in &files {
        assert!(file.ambiguous, "{:?}", file.path);
    }
    assert!(files.iter().any(|f| f.path == bad));
    Ok(())
}

#[test]
fn resolves_series_from_packs_ancestors_and_mixed_collections() -> io::Result<()> {
    for (path, show, season, number) in [
        ("Harbor/Specials/Harbor.S00E01", "Harbor", Some(0), 1),
        ("Harbor/Series 2/Harbor.S02E03", "Harbor", Some(2), 3),
        ("Harbor/Staffel 3/Harbor.S03E05", "Harbor", Some(3), 5),
        ("Harbor/Season 4 Extras/Harbor.S04E06", "Harbor", Some(4), 6),
        (
            "Harbor.S02.1080p.WEB-DL/Harbor.S02E01",
            "Harbor",
            Some(2),
            1,
        ),
        ("Harbor Season 2/Harbor.S02E02", "Harbor", Some(2), 2),
        ("Harbor.S01-S03.1080p/Harbor.S02E02", "Harbor", Some(2), 2),
        ("Harbor/Season 02/Disc 1/E03", "Harbor", Some(2), 3),
        ("Harbor.S02E03.720p/Harbor.S02E03", "Harbor", Some(2), 3),
        ("Harbor/Archive/Harbor.S2023E01", "Harbor", Some(2023), 1),
        ("Daily/Daily.E201 - Today", "Daily", None, 201),
        ("Daily/Daily.Episode 01", "Daily", None, 1),
        ("Incoming/Valley.S01E03", "Valley", Some(1), 3),
        ("海岸/海岸.Shore.E101", "海岸 Shore", None, 101),
        ("Sky/Sky.North.S01E03v2", "Sky North", Some(1), 3),
        ("Sky/Sky.South.S01.E03", "Sky South", Some(1), 3),
        (
            "Harbor (2019) {tvdb-355567}/Season 02/Harbor (2019) - S02E03",
            "Harbor (2019)",
            Some(2),
            3,
        ),
        (
            "Harbor [tvdbid-1234]/Harbor [tvdbid-1234] - S02E03",
            "Harbor",
            Some(2),
            3,
        ),
        (
            "Harbor [tvmaze-82] [anidb-69]/Season 02/Harbor - S02E03",
            "Harbor",
            Some(2),
            3,
        ),
    ] {
        let dir = files(&[&format!("{path}.mkv")])?;
        let found = scan(dir.path())?;
        assert_eq!(found[0].title, show, "{path}");
        assert_eq!((found[0].season, found[0].episode), (season, Some(number)));
        assert!(!found[0].ambiguous);
    }
    let dir = files(&[
        "Shelf/Valley.S01E01.mkv",
        "Shelf/Harbor.S01E01.mkv",
        "Island/Island.S02E01.mkv",
        "Island/Unknown.S01E01.mkv",
        "Island/Unknown.S01E02.mkv",
    ])?;
    let found = scan(dir.path())?;
    assert_eq!(found.iter().filter(|f| f.ambiguous).count(), 2);
    assert_eq!(found[1].title, found[2].title);
    Ok(())
}

#[test]
fn movie_fallback_and_ranges_preserve_only_unambiguous_matches() -> io::Result<()> {
    let dir = files(&[
        "Film (2023)/2160p.mkv",
        "Film.2023.IMAX.2160p.mkv",
        "Film (2023)/{edition-Extended}.mkv",
        "Film (2023)/Film.1980.mkv",
        "Movies/1080p.mkv",
        "TV/Harbor.S01E01 + 02.mkv",
        "Harbor/Season 1/E01 + 02.mkv",
    ])?;
    let found = scan(dir.path())?;
    assert_eq!(found.iter().filter(|f| f.ambiguous).count(), 4);
    assert!(
        found
            .iter()
            .filter(|f| !f.ambiguous)
            .all(|f| f.title == "Film (2023)")
    );
    Ok(())
}

#[test]
fn preserves_series_evidence_for_directly_selected_folders() -> io::Result<()> {
    let dir = files(&[
        "Grey's Anatomy/Season 01/Greys.Anatomy.S01E01.720p.mkv",
        "Law & Order/Season 1/Law.and.Order.S01E02.5.1.Atmos.mkv",
        "Island/Season 1/Unknown.S01E01.mkv",
        "Harbor (2025)/Harbor.S01E06 - 12 Angry Fish.mkv",
        "Movies/10x10 (2018).mkv",
    ])?;
    for folder in ["Grey's Anatomy", "Law & Order", "Harbor (2025)"] {
        let found = scan(&dir.path().join(folder))?;
        assert_eq!(found[0].title, folder);
        assert!(!found[0].ambiguous);
    }
    assert!(scan(&dir.path().join("Island"))?[0].ambiguous);
    assert!(scan(&dir.path().join("Movies"))?[0].episode.is_none());
    Ok(())
}

#[test]
fn matching_markers_keep_one_season_and_range_packs_defer_to_the_file() -> io::Result<()> {
    for folder in [
        "Harbor/Season 02 (S02)",
        "Harbor Season 2 (S02)",
        "Harbor/Series 2 (S02)",
        "Harbor/Season 2",
    ] {
        let dir = files(&[
            &format!("{folder}/01 - Pilot.mkv"),
            &format!("{folder}/Bonus.mp4"),
            &format!("{folder}/E02.mp4"),
        ])?;
        let found = scan(dir.path())?;
        assert!(found.iter().all(|f| f.season == Some(2)), "{folder}");
        assert_eq!(
            found.iter().map(|f| f.episode).collect::<Vec<_>>(),
            [Some(1), None, Some(2)]
        );
        assert!(found[1].ambiguous);
    }
    for folder in [
        "Harbor Season 1-3",
        "Harbor Seasons 1-3",
        "Harbor S01-S03",
        "Harbor S01-03",
    ] {
        let dir = files(&[&format!("{folder}/Harbor.S02E03.mkv")])?;
        let found = scan(dir.path())?;
        assert_eq!(found[0].title, "Harbor", "{folder}");
        assert!(!found[0].ambiguous);
        assert_eq!(found[0].season, Some(2));
    }
    Ok(())
}

#[test]
fn nested_season_folders_use_the_parsed_series_within_the_selected_tree() -> io::Result<()> {
    for (pack, title) in [
        ("Valley/Seasons 1-3", "Valley"),
        ("Valley/Valley.S01-S03.COMPLETE", "Valley"),
        ("Valley/Valley Season 1-3", "Valley"),
        ("Harbor (1998)/Harbor.S01-S03.1080p", "Harbor (1998)"),
        ("Harbor (2024)/Harbor.S01-S03.1080p", "Harbor (2024)"),
    ] {
        let dir = files(&[
            &format!("{pack}/Season 2/02 - Pilot.mkv"),
            &format!("{pack}/Season 2/E03.mkv"),
        ])?;
        let found = scan(dir.path())?;
        assert_eq!(found.len(), 2);
        for (f, number) in found.iter().zip([2, 3]) {
            assert_eq!(f.title, title, "{pack}");
            assert_eq!(f.season.zip(f.episode), Some((2, number)));
            assert!(!f.ambiguous);
        }
    }
    let dir = files(&[
        "TV/Seasons 1-3/Season 2/E01.mkv",
        "Show/Extras/Season 1/01.mkv",
        "Show/Season 1/Season 2/01.mkv",
    ])?;
    assert!(scan(dir.path())?.iter().all(|f| f.ambiguous));
    let selected = dir.path().join("Show/Season 1/Season 2");
    assert!(scan(&selected)?[0].ambiguous);

    let dir = files(&[
        "TV/Extras/Season 1/Extras.S01E01.mkv",
        "TV/Extras/Season 1/02.mkv",
        "TV/24/Season 1/24.S01E03.mkv",
    ])?;
    let found = scan(dir.path())?;
    assert_eq!(
        found
            .iter()
            .map(|f| (f.title.as_str(), f.episode, f.ambiguous))
            .collect::<Vec<_>>(),
        [
            ("24", Some(3), false),
            ("Extras", Some(2), false),
            ("Extras", Some(1), false)
        ]
    );
    Ok(())
}

#[test]
fn season_context_does_not_override_a_nested_title_or_create_episodes() -> io::Result<()> {
    for file in [
        "Disc 1/01",
        "Disc 2/01",
        "Extras/01 Making Of",
        "Featurettes/1. Deleted Scenes",
    ] {
        let dir = files(&[&format!("Harbor/Season 2/{file}.mkv")])?;
        let found = scan(dir.path())?;
        assert_eq!(
            (found[0].season, found[0].episode, found[0].ambiguous),
            (Some(2), None, true),
            "{file}"
        );
    }
    for (file, title) in [
        (
            "Harbor/Season 2/Harbor (1998)/Harbor.S02E03",
            "Harbor (1998)",
        ),
        ("Harbor/Season 2/Harbor (2024)/E03", "Harbor (2024)"),
        ("Harbor/Season 2/Harbor (2024)/Disc 2/E03", "Harbor (2024)"),
        ("Harbor/Disc 1/S02E03", "Harbor"),
        ("Valley/Complete/S02E03", "Valley"),
    ] {
        let dir = files(&[&format!("{file}.mkv")])?;
        let found = scan(dir.path())?;
        assert_eq!(found[0].title, title, "{file}");
        assert_eq!(
            (found[0].season, found[0].episode, found[0].ambiguous),
            (Some(2), Some(3), false)
        );
    }
    for file in [
        "Island/S02E03",
        "Island/Island.S02E03",
        "Harbor (1998)/Harbor.2024.S02E03",
    ] {
        let dir = files(&[&format!("Harbor/Season 2/{file}.mkv")])?;
        assert!(scan(dir.path())?[0].ambiguous, "{file}");
    }
    Ok(())
}

#[test]
fn explicit_range_endpoints_do_not_become_single_episodes() -> io::Result<()> {
    for name in [
        "S02E03 + 04v2",
        "S02E03 - 4",
        "S02E03 - 04 - Pilot",
        "S01 Episode 01 - 02",
        "S02.Ep.02+03v2",
        "S01E01 - E02v2",
        "1x01 + 02",
        "E03 - 04",
        "S02E01 - 02 1080p",
        "S01E01 + S02 E02",
        "S01E01 + S02 E01",
        "S01E01 + Episode 02",
        "S01E01 + Ep 02v2",
        "S01E01 - 02v2 Pilot",
        "S02E03 - Episode 27",
        "S01 E01 + S01E02",
        "E01 + Ep 02",
    ] {
        let dir = files(&[&format!("Harbor/Harbor.{name}.mkv")])?;
        assert!(scan(dir.path())?[0].ambiguous, "{name}");
    }
    for (name, season, number) in [
        ("S01E06 - 12 Angry Fish", 1, 6),
        ("S01E05.5.1.Atmos", 1, 5),
        ("S01E05 - 2022", 1, 5),
        ("S2024E03 - Pilot", 2024, 3),
        ("S01E02 - Episode 2", 1, 2),
        ("S01E02 S01 E02", 1, 2),
        ("S01E02 - Ep 2", 1, 2),
        ("S01E02 - E02", 1, 2),
    ] {
        let dir = files(&[&format!("Harbor/Harbor.{name}.mkv")])?;
        let found = scan(dir.path())?;
        let file = &found[0];
        assert_eq!(
            (file.season, file.episode, file.ambiguous),
            (Some(season), Some(number), false),
            "{name}"
        );
    }
    Ok(())
}

#[test]
fn episode_labels_and_dated_movie_folders_keep_their_context() -> io::Result<()> {
    for (name, season) in [
        ("Harbor.S02.Ep.03.2024", Some(2)),
        ("Harbor.Ep.03.2024.1080p", None),
        ("Harbor Episode 3 (2006)", None),
    ] {
        let dir = files(&[&format!("Harbor/{name}.mkv")])?;
        let found = scan(dir.path())?;
        assert_eq!(
            (found[0].season, found[0].episode),
            (season, Some(3)),
            "{name}"
        );
    }
    for name in [
        "Open Season 2 (2008)",
        "Series 7 The Contenders (2001)",
        "Journey Episode 4 The Return (1977)",
        "Open Season (2006)",
        "Killing Season (2013)",
        "The Four Seasons (1981)",
        "A Man for All Seasons (1966)",
        "Seasons (2015)",
        "Season of the Witch (2011)",
    ] {
        let dir = files(&[
            &format!("{name}/{name}.mp4"),
            &format!("{name}/Extras/trailer.mp4"),
        ])?;
        let found = scan(dir.path())?;
        assert!(
            found
                .iter()
                .all(|f| f.season.is_none() && f.episode.is_none() && !f.ambiguous),
            "{name}"
        );
    }
    for folder in ["Daily/Season 2003", "Daily Season 2003", "Daily/S2003"] {
        let dir = files(&[
            &format!("{folder}/01.mkv"),
            &format!("{folder}/Bonus.mkv"),
            &format!("{folder}/Daily.S2003E04.mkv"),
        ])?;
        let found = scan(dir.path())?;
        assert!(found.iter().all(|f| f.season == Some(2003)), "{folder}");
        assert_eq!(found[0].episode, Some(1));
        assert_eq!(found[1].episode, None);
        assert_eq!(found[2].episode, Some(4));
    }
    Ok(())
}

#[test]
fn previously_populated_aliases_reject_the_scan() -> io::Result<()> {
    let dir = files(&["Saved/movie.mkv"])?;
    let saved = dir.path().join("Saved");
    let identity = super::super::inputs::identity(&saved)?;
    let mut visited = HashSet::from([identity]);
    let result = walk(dir.path(), &mut visited, &HashSet::from([saved]));
    assert!(matches!(result, Err(err) if err.to_string().contains("overlap")));
    Ok(())
}

#[test]
fn folders_listed_together_still_take_turns() -> io::Result<()> {
    // More folders than one round lists, and subfolders that come in between.
    let names: Vec<_> = (10..50)
        .flat_map(|n| {
            [
                format!("{n}/A{n}.mkv"),
                format!("{n}/S1/B{n}.mkv"),
                format!("{n}/S2/C{n}.mkv"),
            ]
        })
        .collect();
    let dir = files(&names.iter().map(String::as_str).collect::<Vec<_>>())?;
    let found = scan(dir.path())?.into_iter().map(|f| f.path);
    assert!(found.eq(names.iter().map(|name| dir.path().join(name))));
    // A known folder comes first, so its trouble counts and not that of the first name.
    let known = dir.path().join("49");
    let mut visited = HashSet::from([identity(&known)?]);
    fs::set_permissions(dir.path().join("10"), fs::Permissions::from_mode(0o000))?;
    let result = walk(dir.path(), &mut visited, &HashSet::from([known]));
    fs::set_permissions(dir.path().join("10"), fs::Permissions::from_mode(0o700))?;
    assert!(matches!(result, Err(err) if err.to_string().contains("overlap")));
    Ok(())
}
