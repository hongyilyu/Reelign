use std::{fs, os::unix::fs::PermissionsExt, path::Path};

use super::*;

fn show(root: &Path, source: &[u8]) -> io::Result<()> {
    for season in 1..=3 {
        let dir = root.join(format!("Harbor/Season {season}"));
        fs::create_dir_all(&dir)?;
        for e in 1..=10 {
            let episode = format!("Harbor.S{season:02}E{e:02}");
            fs::write(dir.join(format!("{episode}.1080p.mp4")), source)?;
            if e == 1 {
                fs::write(dir.join(format!("{episode}.2160p.mp4")), source)?;
                for lang in ["en", "zh.en"] {
                    fs::write(dir.join(format!("{episode}.{lang}.srt")), SRT)?;
                }
            }
        }
    }
    Ok(())
}

const SRT: &str = "1\n00:00:00,100 --> 00:00:00,750\nWhat is this? I cannot see it.\n这是什么？我根本看不清楚。\n";

fn queue(catalog: &Catalog) -> Command {
    Command::Check {
        editions: catalog
            .items
            .iter()
            .flat_map(|i| &i.editions)
            .map(|e| e.id)
            .collect(),
        recheck: false,
    }
}

/// Titles waiting, being checked, checked and blocked.
fn counts(catalog: &Catalog) -> [usize; 4] {
    use EditionState::*;
    let mut counts = [0; 4];
    for item in &catalog.items {
        let any = |states: &[EditionState]| {
            let mut files = item.editions.iter().filter(|e| !e.unavailable);
            files.any(|e| states.contains(&e.state))
        };
        let slot = match () {
            () if any(&[Checking]) => 1,
            () if any(&[Blocked]) => 3,
            () if any(&[Checked]) && !any(&[Idle, Queued, Paused]) => 2,
            () => 0,
        };
        counts[slot] += 1;
    }
    counts
}

/// Compare snapshots across checks of the same files.
fn any_check(mut catalog: Catalog) -> Catalog {
    for edition in catalog.items.iter_mut().flat_map(|i| &mut i.editions) {
        edition.generation = 0;
    }
    catalog
}

fn has(item: &Item, verdict: impl Fn(Verdict) -> bool) -> bool {
    item.editions
        .iter()
        .flat_map(Edition::problems)
        .any(|problem| matches!(problem, Problem::Result(_, found) if verdict(found)))
}

#[test]
fn check_limit_persists_without_changing_targets_or_requests() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    fs::write(media.path().join("Film.mp4"), [])?;
    let start = || Backend::start_in(data.path().into());
    let backend = start()?;
    let read = || backend.runtime.block_on(backend.check_limit());
    let initial = read()?;
    assert_eq!(initial, 1);
    let added = backend.send(Command::Add(vec![media.path().into()]))?;
    backend.send(Command::Targets(vec![Target::French]))?;
    let queued = backend.send(queue(&added))?;
    backend
        .runtime
        .block_on(backend.set_check_limit(parse_check_limit("24")?))?;
    assert_eq!(read()?, 24);
    for value in [
        "",
        "0",
        "-1",
        "3.5",
        "2e3",
        "65536",
        "999999999999999999999",
    ] {
        assert!(matches!(parse_check_limit(value), Err(Error::Invalid(_))));
        assert_eq!(read()?, 24);
    }
    assert_eq!(backend.send(Command::List)?, queued);
    let paused = backend.send(Command::Cancel)?;
    drop(backend);

    let backend = start()?;
    assert_eq!(backend.runtime.block_on(backend.check_limit())?, 24);
    backend
        .runtime
        .block_on(backend.set_check_limit(NonZeroU16::MIN))?;
    assert_eq!(backend.runtime.block_on(backend.check_limit())?, initial);
    assert_eq!(backend.send(Command::List)?, paused);
    Ok(())
}

#[test]
fn catalog_tracks_editions_without_counting_them_as_episodes() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    show(media.path(), b"video")?;
    let backend = Backend::start_in(data.path().into())?;
    let catalog = backend.send(Command::Add(vec![media.path().into()]))?;
    let root = catalog.roots[0].id;
    assert_eq!(counts(&catalog), [30, 0, 0, 0]);
    assert_eq!(
        catalog
            .items
            .iter()
            .map(|i| i.editions.len())
            .sum::<usize>(),
        33
    );
    assert_eq!(
        catalog.items[0].episode,
        Some(Episode {
            season: Some(1),
            number: 1
        })
    );
    assert_eq!(
        catalog.items[29].episode,
        Some(Episode {
            season: Some(3),
            number: 10
        })
    );
    assert_eq!(catalog, backend.send(Command::Rescan(root))?);
    assert!(
        backend
            .send(Command::Add(vec![media.path().join("Harbor")]))
            .is_err()
    );

    let selection = vec![Target::English, Target::Bilingual];
    backend.send(Command::Targets(selection.clone()))?;
    let queued = backend.send(queue(&catalog))?;
    assert!(queued.active);
    assert_eq!(backend.send(queue(&catalog))?, queued);
    let paused = backend.send(Command::Cancel)?;
    assert!(paused.paused && !paused.active);
    drop(backend);

    let backend = Backend::start_in(data.path().into())?;
    assert_eq!(backend.send(Command::List)?, paused);
    let resumed = backend.send(Command::Resume)?;
    assert!(resumed.active && !resumed.paused);
    assert_eq!(resumed.targets, selection);
    assert_eq!(counts(&resumed), [30, 0, 0, 0]);
    let changed = backend.send(Command::Targets(vec![Target::French]))?;
    assert!(!changed.active && !changed.paused);
    assert!(backend.send(Command::Targets(vec![])).is_err());

    let offline = media.path().with_extension("offline");
    fs::rename(media.path(), &offline)?;
    let scan = backend.send(Command::Rescan(root));
    fs::rename(&offline, media.path())?;
    assert!(scan.is_err());
    assert_eq!(backend.send(Command::List)?, changed);
    let forgotten = backend.send(Command::Forget(root))?;
    assert!(forgotten.items.is_empty() && forgotten.roots.is_empty());
    assert_eq!(fs::read(&catalog.items[0].editions[0].path)?, b"video");
    Ok(())
}

#[test]
fn rescanning_movies_keeps_unchanged_ids_and_separates_years() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    for file in [
        "Film.2020.1080p.mkv",
        "Film (2020) Extended.mp4",
        "Film (1984).mkv",
    ] {
        fs::write(media.path().join(file), [])?;
    }
    let backend = Backend::start_in(data.path().into())?;
    let before = backend.send(Command::Add(vec![media.path().into()]))?;
    assert_eq!(before.items.len(), 2);
    assert_eq!(before.items[1].editions.len(), 2);
    let former = &before.items[0].editions[0];
    fs::remove_file(&former.path)?;
    fs::write(media.path().join("New (2024).mkv"), [])?;
    let after = backend.send(Command::Rescan(former.root_id))?;
    assert_eq!(after.items.len(), 3);
    assert!(after.items[0].editions[0].unavailable);
    assert_eq!(after.items[1], before.items[1]);
    assert_ne!(after.items[2].editions[0].id, former.id);
    let cleaned = backend.send(Command::RemoveUnavailable(vec![
        former.id,
        after.items[2].editions[0].id,
    ]))?;
    assert_eq!(cleaned.items, after.items[1..]);
    Ok(())
}

#[tokio::test]
async fn a_rescan_corrects_the_name_of_an_unchanged_file() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let shelf = media.path().join("Shelf");
    fs::create_dir(&shelf)?;
    fs::write(shelf.join("Valley.S01E01.mkv"), [])?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let run = catalog::execute;
        let alone = run(Command::Add(vec![media.path().into()])).await?;
        assert!(alone.items[0].ambiguous);
        let id = alone.items[0].editions[0].id;
        // A second show makes it clear that the folder is not the show.
        fs::write(shelf.join("Harbor.S01E01.mkv"), [])?;
        let rescan = async || run(Command::Rescan(alone.roots[0].id)).await.map(any_check);
        let kept = async || {
            let searches = db::query!("SELECT 1 FROM editions WHERE has_source_retry");
            searches.scalar::<i64>().await.map(|row| row.is_some())
        };
        let named = rescan().await?;
        let valley = &named.items[1];
        assert_eq!((valley.title.as_str(), valley.ambiguous), ("Valley", false));
        assert_eq!(valley.editions[0].id, id);
        for (title, season, episode, ambiguous) in [
            ("Ridge", 1, 1, false),
            ("Valley", 2, 1, false),
            ("Valley", 1, 2, false),
            ("Valley", 1, 1, true),
        ] {
            db::query!(
                "UPDATE editions SET title = {title}, season = {season}, episode = {episode},
                ambiguous = {ambiguous}, has_preview = 1, has_source_retry = 1 WHERE id = {id}"
            )
            .update()
            .await?;
            // What was found under the old name goes.
            assert_eq!(rescan().await?, named);
            assert!(!kept().await?);
        }
        // A new subtitle file says nothing about the last search.
        db::query!("UPDATE editions SET has_source_retry = 1 WHERE id = {id}")
            .update()
            .await?;
        fs::write(shelf.join("Valley.S01E01.en.srt"), SRT)?;
        rescan().await?;
        assert!(kept().await?);
        Ok::<_, Error>(())
    })
    .await
}

#[cfg(target_os = "linux")]
mod supervised;

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires REELIGN_BIN pointing at a Linux desktop build plus FFmpeg"]
fn interrupted_worker() -> Result<(), Box<dyn std::error::Error>> {
    use std::{
        os::unix::fs::PermissionsExt,
        process::Command as Process,
        thread,
        time::{Duration, Instant},
    };

    let exe = fs::canonicalize(std::env::var("REELIGN_BIN")?)?;
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let video = root.join("sample.mp4");
    assert!(
        Process::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=s=32x32:d=1",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=8000:cl=mono",
                "-t",
                "1",
                "-c:v",
                "mpeg4"
            ])
            .arg(&video)
            .status()?
            .success()
    );
    let media = root.join("media");
    show(&media, &fs::read(video)?)?;
    let start = || Backend::start_in(root.join("reelign"));
    let backend = start()?;
    let catalog = backend.send(Command::Add(vec![media.clone()]))?;
    backend.send(Command::Targets(vec![Target::English, Target::Bilingual]))?;
    backend.send(queue(&catalog))?;

    let worker = || {
        let mut cmd = Process::new(&exe);
        cmd.env("XDG_DATA_HOME", root)
            .args(["queue:work", "--stop-when-empty"]);
        cmd
    };
    assert!(worker().arg("--max-jobs=8").status()?.success());
    let partial = backend.send(Command::List)?;
    assert_eq!(counts(&partial), [23, 0, 7, 0]);
    // Hold a real reservation across cancel and a hard stop, without timing the decoder.
    let probe = root.join("ffprobe");
    fs::write(&probe, "#!/bin/sh\nexec sleep 2\n")?;
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o755))?;
    for cancel in [true, false] {
        let mut child = worker()
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(20);
        while counts(&backend.send(Command::List)?) != [22, 1, 7, 0] {
            assert!(
                Instant::now() < deadline,
                "worker never claimed the next edition"
            );
            thread::sleep(Duration::from_millis(20));
        }
        if cancel {
            let stopped = backend.send(Command::Cancel)?;
            assert!(stopped.paused && !stopped.active);
            assert!(child.wait()?.success());
            assert_eq!(backend.send(Command::List)?, stopped);
            backend.send(Command::Resume)?;
        } else {
            child.kill()?;
            child.wait()?;
        }
    }
    drop(backend);
    let backend = start()?;
    assert!(backend.send(Command::List)?.active);
    assert!(worker().status()?.success());
    let done = backend.send(Command::List)?;
    assert_eq!(counts(&done), [0, 0, 30, 0]);
    assert!(!done.active && !done.paused);
    assert_eq!(
        done.items
            .iter()
            .filter(|i| has(i, |v| matches!(v, Verdict::Review(_))))
            .count(),
        3
    );
    assert_eq!(
        done.items
            .iter()
            .filter(|i| has(i, |v| v == Verdict::Missing))
            .count(),
        27
    );
    assert!(
        done.items
            .iter()
            .flat_map(|i| &i.editions)
            .all(|e| e.results.len() == 2)
    );
    assert_eq!(backend.send(queue(&done))?, done);
    let edition = &done.items[0].editions[0];
    fs::rename(&media, root.join("disconnected"))?;
    let previews = backend.runtime.block_on(backend.inspect(edition.id))?.files;
    assert_eq!(previews.len(), 2);
    assert_eq!(
        previews[0].cues[0].text,
        "What is this? I cannot see it.\n这是什么？我根本看不清楚。"
    );
    assert_eq!(previews[0].cues[0].original, 100..750);
    fs::rename(root.join("disconnected"), &media)?;

    let subtitle = media.join("Harbor/Season 1/Harbor.S01E01.en.srt");
    assert_eq!(fs::read_to_string(&subtitle)?, SRT);
    fs::write(&subtitle, "broken")?;
    let changed = backend.send(Command::Rescan(edition.root_id))?;
    assert_eq!(counts(&changed), [1, 0, 29, 0]);
    assert!(
        backend
            .runtime
            .block_on(backend.inspect(edition.id))
            .is_err()
    );
    backend.send(queue(&changed))?;
    assert!(worker().status()?.success());
    let blocked = backend.send(Command::List)?;
    assert_eq!(counts(&blocked), [0, 0, 30, 0]);
    let english = blocked.items[0].editions[0].outcome(Target::English);
    assert_eq!(english.map(|r| r.verdict), Some(Verdict::Blocked));
    assert!(blocked.items[0].editions[0].has_preview);
    assert_eq!(fs::read_to_string(&subtitle)?, "broken");
    let inspect = || backend.runtime.block_on(backend.inspect(edition.id));
    let partial = inspect()?.files;
    let again = || Command::Check {
        editions: blocked.items[0].editions.iter().map(|e| e.id).collect(),
        recheck: true,
    };
    fs::rename(&media, root.join("disconnected"))?;
    backend.send(again())?;
    assert_eq!(inspect()?.files, partial);
    assert!(worker().status()?.success());
    let waiting = backend.send(Command::List)?;
    assert_eq!(counts(&waiting), [1, 0, 29, 0]);
    assert!(waiting.away && !waiting.active);
    assert_eq!(inspect()?.files, partial);
    fs::rename(root.join("disconnected"), &media)?;
    fs::write(&subtitle, SRT)?;
    // Without the desktop's supervisor, only a scan notices that the folder is back.
    backend.send(Command::Rescan(edition.root_id))?;
    backend.send(again())?;
    assert!(worker().status()?.success());
    assert_eq!(
        any_check(backend.send(Command::Rescan(edition.root_id))?),
        any_check(done)
    );
    Ok(())
}

#[test]
fn several_roots_form_one_library_without_merging_conflicting_shows() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let a = media.path().join("East");
    let b = media.path().join("West");
    for relative in [
        "East/Harbor/Season 01/Harbor.S01E01.1080p.mkv",
        "East/Delta/Season 01/S01E01.mkv",
        "East/Valley (2003)/Season 1/Valley.S01E01.mkv",
        "East/Delta/Season 01/Unknown.S01E02.mkv",
        "West/Harbor/Season 01/Harbor.S01E01.2160p.mkv",
        "West/Harbor/Season 02/02 - New Waters.mkv",
        "West/Valley (2024)/Season 1/Valley.S01E01.mkv",
        "West/Island/Season 01/Unknown.S01E02.mkv",
    ] {
        let path = media.path().join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, b"fixture")?;
    }

    let backend = Backend::start_in(data.path().into())?;
    let selection = || Command::Add(vec![a.join("Harbor"), b.clone(), a.clone(), a.join(".")]);
    let saved = backend.send(selection())?;
    assert_eq!(saved.roots.len(), 2);
    assert_eq!(saved.items.len(), 7);
    let harbor: Vec<_> = saved
        .items
        .iter()
        .filter(|item| item.title == "Harbor")
        .collect();
    assert_eq!(harbor.len(), 2);
    assert_eq!(
        harbor[0].episode,
        Some(Episode {
            season: Some(1),
            number: 1
        })
    );
    assert_eq!(harbor[0].editions.len(), 2);
    assert_ne!(harbor[0].editions[0].root_id, harbor[0].editions[1].root_id);
    assert_eq!(
        harbor[1].episode,
        Some(Episode {
            season: Some(2),
            number: 2
        })
    );
    for title in ["Delta", "Valley (2003)", "Valley (2024)"] {
        assert!(saved.items.iter().any(|i| i.title == title && !i.ambiguous));
    }
    let conflicts: Vec<_> = saved.items.iter().filter(|i| i.ambiguous).collect();
    assert_eq!(conflicts.len(), 2);
    assert!(conflicts.iter().all(|item| item.editions.len() == 1));
    assert_eq!(backend.send(selection())?, saved);
    for root in &saved.roots {
        assert_eq!(backend.send(Command::Rescan(root.id))?, saved);
    }
    for overlap in [a.join("Harbor"), media.path().into()] {
        assert!(backend.send(Command::Add(vec![overlap])).is_err());
    }
    drop(backend);
    let backend = Backend::start_in(data.path().into())?;
    assert_eq!(backend.send(Command::List)?, saved);
    let remaining = backend.send(Command::Forget(saved.roots[0].id))?;
    assert_eq!(remaining.roots.len(), 1);
    assert_eq!(remaining.items.len(), 4);
    assert!(remaining.items.iter().all(|item| item.editions.len() == 1));
    Ok(())
}

#[test]
fn nested_packs_preserve_distinct_series_and_remakes_across_roots() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let mut roots = Vec::new();
    for (side, series, year) in [("East", "Valley", 1998), ("West", "Island", 2024)] {
        let root = media.path().join(side);
        for relative in [
            format!("{series}/Seasons 1-3/Season 1"),
            format!("Harbor ({year})/Harbor.S01-S03.1080p/Season 1"),
            format!("Harbor ({year})/Season 1"),
            "Meadow/Seasons 1-3/Season 1".to_owned(),
        ] {
            let folder = root.join(relative);
            fs::create_dir_all(&folder)?;
            fs::write(folder.join("E02.mkv"), [])?;
        }
        roots.push(root);
    }
    let backend = Backend::start_in(data.path().into())?;
    let saved = backend.send(Command::Add(roots))?;
    assert_eq!(
        saved
            .items
            .iter()
            .map(|i| (i.title.as_str(), i.editions.len()))
            .collect::<Vec<_>>(),
        [
            ("Harbor (1998)", 2),
            ("Harbor (2024)", 2),
            ("Island", 1),
            ("Meadow", 2),
            ("Valley", 1)
        ]
    );
    assert!(saved.items.iter().all(|i| !i.ambiguous
        && i.episode
            == Some(Episode {
                season: Some(1),
                number: 2
            })));
    for root in &saved.roots {
        assert_eq!(backend.send(Command::Rescan(root.id))?, saved);
    }
    drop(backend);
    let reopened = Backend::start_in(data.path().into())?;
    assert_eq!(reopened.send(Command::List)?, saved);
    Ok(())
}

#[test]
fn selecting_show_directories_keeps_title_evidence_across_roots() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let mut roots = Vec::new();
    for (show, name) in [
        ("Island", "Unknown.S01E01"),
        ("Delta", "Unknown.S01E01"),
        ("Grey's Anatomy", "Greys.Anatomy.S01E01"),
        ("Greys Anatomy", "Greys.Anatomy.S01E01.1080p"),
    ] {
        let root = media.path().join(show);
        let folder = root.join("Season 01");
        fs::create_dir_all(&folder)?;
        fs::write(folder.join(format!("{name}.mkv")), [])?;
        roots.push(root);
    }
    let backend = Backend::start_in(data.path().into())?;
    let saved = backend.send(Command::Add(roots))?;
    assert_eq!(saved.items.len(), 3);
    for item in &saved.items {
        assert_eq!(item.editions.len(), if item.ambiguous { 1 } else { 2 });
    }
    Ok(())
}

#[test]
fn unmounted_directory_cannot_empty_a_saved_inventory() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let mount = media.path().join("mount");
    let offline = media.path().join("offline");
    fs::create_dir(&mount)?;
    fs::write(mount.join("Film.mkv"), b"test")?;
    let backend = Backend::start_in(data.path().into())?;
    let saved = backend.send(Command::Add(vec![mount.clone()]))?;
    let rescan = || backend.send(Command::Rescan(saved.roots[0].id));
    let held = media.path().join("held.mkv");
    fs::rename(mount.join("Film.mkv"), &held)?;
    let unavailable = rescan()?;
    assert!(unavailable.items[0].editions[0].unavailable);
    assert_eq!(backend.send(queue(&unavailable))?, unavailable);
    fs::rename(&held, mount.join("Film.mkv"))?;
    fs::rename(&mount, &offline)?;
    fs::create_dir(&mount)?;
    assert_eq!(rescan()?, unavailable);
    fs::hard_link(offline.join("Film.mkv"), mount.join("Film.mkv"))?;
    assert_eq!(rescan()?, saved);
    Ok(())
}

#[test]
fn one_unreadable_folder_fails_the_scan_and_keeps_the_library() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let folder = |n: usize| media.path().join(format!("Film {n}"));
    for n in 10..20 {
        fs::create_dir(folder(n))?;
        fs::write(folder(n).join("Film.mkv"), b"test")?;
    }
    let backend = Backend::start_in(data.path().into())?;
    let saved = backend.send(Command::Add(vec![media.path().into()]))?;
    fs::write(folder(10).join("New.mkv"), b"test")?;
    // The files can be listed but not looked at.
    fs::set_permissions(folder(15), fs::Permissions::from_mode(0o444))?;
    let failed = backend.send(Command::Rescan(saved.roots[0].id));
    fs::set_permissions(folder(15), fs::Permissions::from_mode(0o755))?;
    assert!(matches!(failed, Err(Error::Folder(err)) if err.to_string().contains("Film 15")));
    assert_eq!(backend.send(Command::List)?, saved);
    Ok(())
}

#[test]
fn a_folder_under_a_second_path_is_refused_with_the_first_known_one() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let (east, west) = (media.path().join("East"), media.path().join("West"));
    for film in ["One", "Two", "Three"] {
        fs::create_dir_all(east.join(film))?;
        fs::write(east.join(film).join("Film.mkv"), b"test")?;
    }
    let backend = Backend::start_in(data.path().into())?;
    let saved = backend.send(Command::Add(vec![east.clone()]))?;
    fs::create_dir(&west)?;
    fs::rename(&east, west.join("East"))?;
    std::os::unix::fs::symlink(west.join("East"), &east)?;
    let first = saved.roots[0].path.join("One");
    let expected = format!("(Already included through {})", first.display());
    let refused = backend.send(Command::Add(vec![west]));
    assert!(matches!(refused, Err(Error::Scan(text)) if text.ends_with(&expected)));
    assert_eq!(backend.send(Command::List)?, saved);
    Ok(())
}

#[test]
fn flat_show_conflicts_and_movie_punctuation_across_roots() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let a = media.path().join("Delta");
    let b = media.path().join("Island");
    for root in [&a, &b] {
        fs::create_dir(root)?;
        fs::write(root.join("Unknown.S01E01.mkv"), [])?;
    }
    fs::write(a.join("Ocean's Eleven (2001).mkv"), [])?;
    fs::write(b.join("Oceans.Eleven.2001.1080p.BluRay.mkv"), [])?;
    let backend = Backend::start_in(data.path().into())?;
    let library = backend.send(Command::Add(vec![a, b]))?;
    assert_eq!(library.items.len(), 3);
    for item in &library.items {
        if item.episode.is_some() {
            assert!(item.ambiguous);
            assert_eq!(item.editions.len(), 1);
        } else {
            assert!(!item.ambiguous);
            assert_eq!(item.editions.len(), 2);
        }
    }
    Ok(())
}

#[test]
fn a_missing_subtree_keeps_pending_checks_through_restart() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let mount = media.path().join("remote");
    fs::create_dir(&mount)?;
    let video = mount.join("Away.mkv");
    fs::write(&video, b"original")?;
    fs::write(media.path().join("Home.mkv"), b"local")?;
    let start = || Backend::start_in(data.path().into());
    let backend = start()?;
    let saved = backend.send(Command::Add(vec![media.path().into()]))?;
    let id = saved.items[0].editions[0].id;
    let root = saved.roots[0].id;
    backend.send(Command::Check {
        editions: vec![id],
        recheck: false,
    })?;
    let held = media.path().join("away.offline");
    fs::rename(&video, &held)?;
    let offline = backend.send(Command::Rescan(root))?;
    assert!(offline.items[0].editions[0].unavailable);
    assert!(!offline.items[1].editions[0].unavailable);
    assert!(!offline.active);
    drop(backend);
    let backend = start()?;
    assert_eq!(backend.send(Command::List)?, offline);
    fs::rename(held, &video)?;
    let restored = backend.send(Command::Rescan(root))?;
    assert!(restored.active);
    assert!(!restored.items[0].editions[0].unavailable);
    assert_eq!(
        backend.send(Command::RemoveUnavailable(vec![id]))?,
        restored
    );
    Ok(())
}

#[test]
fn folder_evidence_survives_a_catalog_restart() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    for relative in [
        "Valley (2003)/Valley.S01.1080p/Valley.S01E01.mp4",
        "Valley (2024)/Valley.S01.1080p/Valley.S01E01.mp4",
        "Harbor/Season 1/Disc 1/E02.mkv",
        "Harbor/Season 2/Disc 1/E02.mkv",
        "Harbor/Season 1/Bonus.mkv",
        "Harbor/Season 2/Extras/Bonus.mkv",
        "TV/Bonus.mkv",
    ] {
        let file = media.path().join(relative);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(file, [])?;
    }
    let start = || Backend::start_in(data.path().into());
    let saved = start()?.send(Command::Add(vec![media.path().into()]))?;
    assert_eq!(start()?.send(Command::List)?, saved);
    assert_eq!(saved.items.len(), 7);
    let unnumbered = saved
        .items
        .iter()
        .filter(|item| item.episode.is_none() && item.is_tv());
    assert!(unnumbered.clone().all(|item| item.ambiguous));
    assert_eq!(
        unnumbered
            .map(|item| item.unnumbered_season)
            .collect::<Vec<_>>(),
        [Some(1), Some(2)]
    );
    assert_eq!(saved.items.iter().filter(|i| !i.is_tv()).count(), 1);
    let episodes: Vec<_> = saved
        .items
        .iter()
        .filter_map(|i| {
            let e = i.episode?;
            Some((i.title.as_str(), e.season?, e.number))
        })
        .collect();
    assert_eq!(
        episodes,
        [
            ("Harbor", 1, 2),
            ("Harbor", 2, 2),
            ("Valley (2003)", 1, 1),
            ("Valley (2024)", 1, 1)
        ]
    );
    Ok(())
}

#[test]
fn undated_movies_need_directory_context_to_share_editions() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    for folder in ["First (2001)", "Second (2002)"] {
        let dir = media.path().join(folder);
        fs::create_dir_all(dir.join("Featurettes"))?;
        for file in [
            "title_t00.mkv",
            "trailer.mp4",
            "Featurettes/Making Of.mkv",
            "Shared (2010).mkv",
            "Cut.720p.mkv",
            "Cut.1080p.mkv",
        ] {
            fs::write(dir.join(file), [])?;
        }
    }
    let backend = Backend::start_in(data.path().into())?;
    let library = backend.send(Command::Add(vec![media.path().into()]))?;
    assert_eq!(library.items.len(), 9);
    let pairs = library
        .items
        .iter()
        .filter(|item| item.editions.len() == 2)
        .collect::<Vec<_>>();
    assert_eq!(
        pairs
            .iter()
            .map(|item| item.title.as_str())
            .collect::<Vec<_>>(),
        ["Cut", "Cut", "Shared (2010)"]
    );
    for item in pairs {
        let first = item.editions[0].path.parent();
        let second = item.editions[1].path.parent();
        assert_eq!(first == second, item.title == "Cut");
    }
    Ok(())
}

#[tokio::test]
async fn disconnected_subtitles_and_replacement_videos_keep_evidence_until_removed()
-> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let video = media.path().join("Film.mp4");
    let subs = media.path().join("Subs");
    fs::create_dir(&subs)?;
    fs::write(&video, b"original")?;
    fs::write(subs.join("Film.en.srt"), SRT)?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let run = catalog::execute;
        let added = run(Command::Add(vec![media.path().into()])).await?;
        let root = added.roots[0].id;
        let id = added.items[0].editions[0].id;
        let evidence = serde_json::to_vec(&vec![Preview {
            online: false,
            source: "Film.en.srt".into(),
            detail: "English".into(),
            origin: Default::default(),
            approval: None,
            proposal: crate::Proposal::Inspect,
            cues: vec![Line {
                original: 100..750,
                proposed: None,
                text: "Stored line".into(),
            }],
        }])?;
        db::query!("UPDATE editions SET state = 'done' WHERE id = {id}")
            .update()
            .await?;
        catalog::keep_previews(id, &evidence).await?;
        let original = run(Command::List).await?;
        let held = media.path().join("detached");
        fs::rename(&subs, &held)?;
        let missing = run(Command::Rescan(root)).await?;
        assert!(missing.items[0].editions[0].unavailable);
        assert_eq!(
            catalog::inspect(id).await?.files[0].cues[0].text,
            "Stored line"
        );
        fs::rename(&held, &subs)?;
        assert_eq!(run(Command::Rescan(root)).await?, original);
        fs::write(&video, b"different movie")?;
        let replaced = run(Command::Rescan(root)).await?;
        assert!(replaced.items[0].editions[0].unavailable);
        assert_eq!(
            catalog::inspect(id).await?.files[0].cues[0].text,
            "Stored line"
        );
        run(Command::Targets(vec![Target::French])).await?;
        assert_eq!(
            catalog::inspect(id).await?.files[0].cues[0].text,
            "Stored line"
        );
        let rescanned = run(Command::Rescan(root)).await?;
        assert!(rescanned.items[0].editions[0].unavailable);
        assert_eq!(
            catalog::inspect(id).await?.files[0].cues[0].text,
            "Stored line"
        );
        run(Command::RemoveUnavailable(vec![id])).await?;
        let restored = run(Command::Rescan(root)).await?;
        let new = &restored.items[0].editions[0];
        assert_ne!(new.id, id);
        assert!(!new.has_preview && !new.unavailable);
        Ok::<_, Error>(())
    })
    .await
}

#[tokio::test]
async fn the_library_is_read_while_another_program_writes() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    fs::write(media.path().join("Film.mp4"), [])?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let library = catalog::execute(Command::Add(vec![media.path().into()])).await?;
        let writing = db::begin().await?;
        assert_eq!(catalog::execute(Command::List).await?, library);
        writing.commit().await?;
        Ok::<_, Error>(())
    })
    .await
}

/// These texts are most of the database. Loading or writing them made every step below slow in a
/// large library.
#[tokio::test]
async fn the_library_is_read_and_changed_without_the_texts_of_its_subtitles() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    fs::write(media.path().join("Film.mp4"), [])?;
    let start = || boot(data.path().into());
    let app = start().await?;
    app.scope(async || {
        let library = catalog::execute(Command::Add(vec![media.path().into()])).await?;
        catalog::keep_previews(library.items[0].editions[0].id, &[b'x'; 40_000]).await?;
        // The next start is the first after an update that changes the checks.
        db::query!("UPDATE preferences SET check_version = 1000")
            .update()
            .await?;
        db::query!("PRAGMA wal_checkpoint(TRUNCATE)")
            .select()
            .await?;
        Ok::<_, Error>(())
    })
    .await?;
    drop(app);
    // Each full page of text starts with the number of the next one. Send them all astray.
    let file = data.path().join("reelign.sqlite");
    let mut pages = fs::read(&file)?;
    let mut astray = 0;
    for page in pages.chunks_mut(4096) {
        if page[4..].iter().all(|&byte| byte == b'x') {
            page[..4].fill(0xff);
            astray += 1;
        }
    }
    assert!(astray > 0);
    fs::write(&file, pages)?;

    let app = start().await?;
    app.scope(async || {
        let library = catalog::execute(Command::List).await?;
        let film = &library.items[0].editions[0];
        assert!(film.has_preview);
        let nothing = Needs {
            nothing: true,
            ..Needs::default()
        };
        for change in [
            Command::Rescan(film.root_id),
            Command::Targets(vec![Target::French]),
            queue(&library),
            Command::Cancel,
            Command::Resume,
            Command::Need(vec![(film.id, nothing)]),
        ] {
            let library = catalog::execute(change).await?;
            assert!(library.items[0].editions[0].has_preview);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn texts_of_removed_titles_are_read_before_they_are_deleted_in_parts() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    for film in 0..151 {
        fs::write(media.path().join(format!("Film {film}.mp4")), [])?;
    }
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let library = catalog::execute(Command::Add(vec![media.path().into()])).await?;
        let mut films: Vec<_> = library.items.iter().map(|i| i.editions[0].id).collect();
        for &id in &films {
            catalog::keep_previews(id, b"[]").await?;
        }
        db::query!("UPDATE editions SET unavailable = 1")
            .update()
            .await?;
        let kept = films.pop();
        catalog::execute(Command::RemoveUnavailable(films)).await?;
        let (step, mut steps) = mpsc::unbounded_channel();
        db::listen(move |query| {
            let _ = step.send(match query.sql.split_whitespace().next() {
                Some("SELECT") if query.sql.contains("evidence") => "read",
                Some("DELETE") if query.sql.contains("evidence") => "delete",
                Some("BEGIN") => "lock",
                Some("COMMIT") => "unlock",
                _ => return,
            });
        });
        catalog::delete_removed_texts().await?;
        let taken: Vec<_> = std::iter::from_fn(|| steps.try_recv().ok()).collect();
        assert_eq!(taken, ["read", "lock", "delete", "unlock"].repeat(2));
        let left = db::query!("SELECT edition_id FROM evidence").scalar::<i64>();
        assert_eq!(left.await?, kept);
        Ok(())
    })
    .await
}

/// The user removes one more folder while the texts of the first one are being deleted.
#[tokio::test]
async fn texts_of_titles_removed_in_the_meantime_are_not_deleted_unread() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        for sql in [
            "INSERT INTO evidence (edition_id) VALUES (1), (2)",
            "INSERT INTO removed_titles (id) VALUES (2)",
            "CREATE TRIGGER unread BEFORE DELETE ON removed_titles
                WHEN OLD.id = 2 AND NOT EXISTS (SELECT 1 FROM evidence WHERE edition_id = 1)
                BEGIN SELECT RAISE(ABORT, 'Nobody has read the texts of title 1.'); END",
        ] {
            db::connection("sqlite")?.query(sql).statement().await?;
        }
        let mut removal = db::begin().await?;
        db::query!(removal, "INSERT INTO removed_titles (id) VALUES (1)")
            .insert()
            .await?;
        let (step, mut read) = mpsc::unbounded_channel();
        db::listen(move |query| {
            if query.sql.contains("evidence") {
                let _ = step.send(());
            }
        });
        let meantime = async {
            read.recv().await;
            removal.commit().await
        };
        tokio::try_join!(catalog::delete_removed_texts(), meantime)?;
        let left = db::query!("SELECT edition_id FROM evidence").scalar::<i64>();
        assert_eq!(left.await?, None);
        Ok(())
    })
    .await
}

/// The app was closed before it got to them.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_deletes_the_texts_that_an_earlier_run_left() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    let texts = async || {
        app.scope(async || {
            db::query!("SELECT count(*) FROM evidence")
                .scalar::<i64>()
                .await
        })
        .await
    };
    app.scope(async || {
        db::query!("INSERT INTO evidence (edition_id) VALUES (7)")
            .insert()
            .await?;
        db::query!("INSERT INTO removed_titles (id) VALUES (7)")
            .insert()
            .await
    })
    .await?;
    let backend = Backend::launch(data.path().into(), Some("no-worker".into()))?;
    backend.execute(Command::List).await?;
    let started = std::time::Instant::now();
    while texts().await? != Some(0) {
        assert!(
            started.elapsed().as_secs() < 60,
            "the texts are still there"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    tokio::task::block_in_place(|| drop(backend));
    Ok(())
}

#[test]
fn a_start_that_failed_is_tried_again() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let in_the_way = data.path().join("reelign.sqlite");
    fs::create_dir(&in_the_way)?;
    let backend = Backend::start_in(data.path().into())?;
    assert!(matches!(
        backend.send(Command::List),
        Err(Error::Startup(_))
    ));
    fs::remove_dir(in_the_way)?;
    // The second try can still have met the folder.
    let library = backend
        .send(Command::List)
        .or_else(|_| backend.send(Command::List))?;
    assert!(library.roots.is_empty());
    Ok(())
}

#[test]
fn rescan_accepts_a_finished_copy_but_preserves_previous_subtitle_paths() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let video = media.path().join("Film.mp4");
    let sub = media.path().join("Film.en.srt");
    fs::write(&video, b"partial")?;
    fs::write(&sub, SRT)?;
    let backend = Backend::start_in(data.path().into())?;
    let added = backend.send(Command::Add(vec![media.path().into()]))?;
    let root = added.roots[0].id;
    fs::write(&video, b"finished copy")?;
    fs::remove_file(&sub)?;
    let missing = backend.send(Command::Rescan(root))?;
    assert!(missing.items[0].editions[0].unavailable);
    fs::write(&sub, SRT)?;
    let refreshed = backend.send(Command::Rescan(root))?;
    assert_eq!(any_check(refreshed.clone()), any_check(added));
    assert!(backend.send(queue(&refreshed))?.active);
    Ok(())
}

#[test]
fn rescan_before_first_success_preserves_known_subtitles() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let subs = media.path().join("Subs");
    let offline = media.path().join("offline");
    fs::create_dir(&subs)?;
    fs::write(media.path().join("Film.mp4"), b"original")?;
    fs::write(subs.join("Film.en.srt"), SRT)?;
    let backend = Backend::start_in(data.path().into())?;
    let added = backend.send(Command::Add(vec![media.path().into()]))?;
    let root = added.roots[0].id;
    let queued = backend.send(queue(&added))?;
    fs::rename(&subs, &offline)?;
    let detached = backend.send(Command::Rescan(root))?;
    assert!(detached.items[0].editions[0].unavailable);
    assert!(!detached.active && !has(&detached.items[0], |v| v == Verdict::Missing));
    assert_eq!(backend.send(queue(&detached))?, detached);
    fs::rename(&offline, &subs)?;
    assert_eq!(
        any_check(backend.send(Command::Rescan(root))?),
        any_check(queued)
    );
    Ok(())
}

#[test]
fn styled_sidecars_share_the_inventory_fingerprint_and_disconnect_protection() -> Result<(), Error>
{
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let root = media.path();
    let sub = root.join("Subs");
    fs::create_dir(&sub)?;
    let video = root.join("Film.mkv");
    fs::write(&video, [])?;
    fs::write(root.join("Film 2.mkv"), [])?;
    fs::write(root.join("Film 2.en.ass"), [])?;
    fs::write(root.join("._Film.ass"), [])?;
    let local = root.join("Film.en.ass");
    let nearby = sub.join("Film.en.SSA");
    fs::write(&local, [])?;
    fs::write(&nearby, [])?;
    assert_eq!(
        crate::discovery::nearby(&video),
        [local.clone(), nearby.clone()]
    );
    let backend = Backend::start_in(data.path().into())?;
    let catalog = backend.send(Command::Add(vec![root.into()]))?;
    let folder = catalog.roots[0].id;
    for file in [local, nearby] {
        fs::remove_file(&file)?;
        for _ in 0..2 {
            let checked = backend.send(Command::Rescan(folder))?;
            for edition in checked.items.iter().flat_map(|item| &item.editions) {
                assert_eq!(edition.unavailable, edition.path == video);
            }
        }
        fs::write(file, [])?;
        let reconnected = backend.send(Command::Rescan(folder))?;
        assert!(
            reconnected
                .items
                .iter()
                .flat_map(|item| &item.editions)
                .all(|e| !e.unavailable)
        );
    }
    Ok(())
}

#[test]
fn splitting_a_film_series_survives_a_restart() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    for film in ["Lantern Street (1994)", "Lantern Street 2 (1997)"] {
        fs::write(media.path().join(film).with_extension("mkv"), [])?;
    }
    let grouped = |catalog: &Catalog| catalog.items.iter().filter(|i| i.series.is_some()).count();
    let change = |together| Command::GroupFilms {
        series: "Lantern Street".into(),
        together,
    };
    let backend = Backend::start_in(data.path().into())?;
    let added = backend.send(Command::Add(vec![media.path().into()]))?;
    assert_eq!(grouped(&added), 2);
    assert_eq!(grouped(&backend.send(change(false))?), 0);
    drop(backend);
    let backend = Backend::start_in(data.path().into())?;
    assert_eq!(grouped(&backend.send(Command::List)?), 0);
    assert_eq!(grouped(&backend.send(change(true))?), 2);
    Ok(())
}
