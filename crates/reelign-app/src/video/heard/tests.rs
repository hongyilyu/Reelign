use super::*;
use crate::{
    Backend, Command as Request, Target, boot, catalog,
    comparison::FILE_LIMIT,
    video::{probe, subtitles::split},
};
use std::{
    error::Error,
    fs::{self, File, Permissions},
    io,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    time::{Duration, SystemTime},
};

const LINE: &str = "1\n00:00:00,500 --> 00:00:01,500\nHello\n\n";
const TEXT: &str = "1\n00:00:00,500 --> 00:00:01,500\nHello\n
2\n00:00:01,000 --> 00:00:02,000\nLater\n\n";
const LIST: &str = "#tb 0: 1/1000\n0, 0, 500, 0, 200, 0x12345678\n";

fn streams<'a>(
    tracks: impl IntoIterator<Item = (u32, &'a str)>,
) -> serde_json::Result<Vec<Stream>> {
    let tracks = tracks.into_iter().map(|(index, codec)| {
        serde_json::json!({"index": index, "codec_type": "subtitle", "codec_name": codec})
    });
    serde_json::from_value(tracks.collect())
}

/// A film that nobody can read, so everything told about it was known before.
fn unreadable(path: &Path) -> Result<(Video, Heard), Box<dyn Error>> {
    fs::write(path, "not a video")?;
    let tracks = r#"[{"index":1,"codec_type":"audio"},{"index":2,"codec_type":"audio"}]"#;
    let video = Video {
        path: path.to_owned(),
        tracks: serde_json::from_str(tracks)?,
        selected: 0,
        nearby: vec![],
        subtitles: serde_json::from_str(tracks)?,
        matroska: true,
        start_ms: 0,
        duration_ms: None,
    };
    Ok((video, Heard::only(SpeechTrack::new(vec![0.; 100]))))
}

fn known(video: &Video, heard: Heard) -> io::Result<LastHeard> {
    let film = Film::of(video, &fs::metadata(&video.path)?);
    Ok(LastHeard(Arc::new(Mutex::new(Some((film, heard))))))
}

#[tokio::test]
async fn only_the_same_version_of_a_film_is_known() -> Result<(), Box<dyn Error>> {
    type Change = fn(&mut Video) -> io::Result<()>;
    let changes: [(&str, Change); 7] = [
        ("nothing", |_| Ok(())),
        ("track", |video| {
            video.next_track();
            Ok(())
        }),
        ("name", |video| {
            let other = video.path.with_extension("other.mkv");
            fs::hard_link(&video.path, &other)?;
            video.path = other;
            Ok(())
        }),
        ("time", |video| {
            let file = File::open(&video.path)?;
            file.set_modified(file.metadata()?.modified()? + Duration::from_micros(1))
        }),
        ("size", |video| {
            let modified = fs::metadata(&video.path)?.modified()?;
            fs::write(&video.path, "not a video either")?;
            File::open(&video.path)?.set_modified(modified)
        }),
        ("file", |video| {
            let other = video.path.with_extension("new");
            fs::copy(&video.path, &other)?;
            File::open(&other)?.set_modified(fs::metadata(&video.path)?.modified()?)?;
            fs::rename(other, &video.path)
        }),
        // The video was replaced after it was opened, and is now opened again.
        ("subtitles", |video| {
            video.subtitles.reverse();
            Ok(())
        }),
    ];
    let root = tempfile::tempdir()?;
    for (what, change) in changes {
        let root = tempfile::tempdir_in(&root)?;
        let (mut video, heard) = unreadable(&root.path().join("film.mkv"))?;
        let last = known(&video, heard)?;
        change(&mut video)?;
        // Twice, because a film that could not be heard must not be known after that.
        for _ in 0..2 {
            let heard = last.hear(&video, &fs::metadata(&video.path)?).await;
            assert_eq!(heard.is_ok(), what == "nothing", "{what}");
        }
    }
    // Files on two disks can have the same number.
    let (video, _) = unreadable(&root.path().join("film.mkv"))?;
    let disk = |path: &Path| io::Result::Ok(Film::of(&video, &fs::metadata(path)?).id.0);
    assert_ne!(disk(&video.path)?, disk(Path::new("/dev/null"))?);
    Ok(())
}

#[tokio::test]
async fn a_film_that_changes_on_the_way_is_heard_again() -> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let (video, heard) = unreadable(&root.path().join("film.mkv"))?;
    let last = known(&video, heard)?;
    let before = fs::metadata(&video.path)?;
    File::open(&video.path)?.set_modified(before.modified()? + Duration::from_secs(1))?;
    last.hear(&video, &before).await?;
    let after = fs::metadata(&video.path)?;
    assert!(last.hear(&video, &after).await.is_err());
    Ok(())
}

#[test]
fn the_files_have_no_name_once_there_is_sound() -> Result<(), Box<dyn Error>> {
    for sound in [&b"sound"[..], b""] {
        let files = tempfile::tempdir()?;
        let path = files.path().to_owned();
        fs::write(path.join("2"), TEXT)?;
        match started(sound, files) {
            Ok(mut all) => {
                assert!(!path.exists());
                let mut read = vec![];
                all.read_to_end(&mut read)?;
                assert_eq!(read, sound);
            }
            Err(error) => assert!(sound.is_empty() && error == NO_SOUND),
        }
        assert!(!path.exists());
    }
    Ok(())
}

#[tokio::test]
async fn a_track_that_failed_is_tried_again() -> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let (mut video, mut heard) = unreadable(&root.path().join("film.mkv"))?;
    video.subtitles = streams((3..9).map(|index| (index, "subrip")))?;
    video.subtitles.extend(streams([
        (9, "hdmv_pgs_subtitle"),
        (10, "hdmv_pgs_subtitle"),
    ])?);
    let full = vec![b' '; FILE_LIMIT as usize];
    let before = [
        Err("The share went away.".to_owned()),
        Ok(LINE.into()),
        Ok(full.clone()),
        Ok(full.clone()),
        Ok(full.clone()),
        // As if the first track had been readable and left no room for this one.
        Ok(full),
        Ok(LIST.into()),
        Err("The share went away.".to_owned()),
    ];
    heard.tracks = (3..).zip(before.clone()).collect();
    let last = known(&video, heard)?;
    last.hear(&video, &fs::metadata(&video.path)?).await?;
    let heard = last.hear(&video, &fs::metadata(&video.path)?).await?;
    let after: Vec<_> = heard.tracks.into_iter().map(|track| track.1).collect();
    assert!(after[0].is_err() && after[0] != before[0]);
    assert!(after[1..5] == before[1..5]);
    assert!(after[5].is_err());
    assert_eq!(after[6], before[6]);
    assert!(after[7].is_err() && after[7] != before[7]);
    Ok(())
}

/// Add the films of a folder to a new library.
async fn editions(media: &Path) -> Result<Vec<i64>, crate::Error> {
    let library = catalog::execute(Request::Add(vec![media.into()])).await?;
    let editions = library.items.iter().flat_map(|item| &item.editions);
    Ok(editions.map(|edition| edition.id).collect())
}

async fn run(sql: &'static str) -> Result<(), crate::Error> {
    db::connection("sqlite")?.query(sql).statement().await?;
    Ok(())
}

async fn rows() -> Result<Option<i64>, crate::Error> {
    let rows = db::query!("SELECT count(*) FROM heard");
    Ok(rows.scalar::<i64>().await?)
}

/// What the library still knows about a film.
async fn kept(id: i64, video: &Video) -> io::Result<Option<Heard>> {
    let film = Film::of(video, &fs::metadata(&video.path)?);
    Ok(recall(id, &film.key(), video).await)
}

#[tokio::test]
async fn the_library_knows_a_film_until_it_changes() -> Result<(), Box<dyn Error>> {
    type Change = fn(&mut Video) -> io::Result<()>;
    let changes: [(&str, Change); 7] = [
        ("nothing", |_| Ok(())),
        // The drive was connected again, and everything on it has other numbers.
        ("drive", |video| {
            let other = video.path.with_extension("new");
            fs::copy(&video.path, &other)?;
            File::open(&other)?.set_modified(fs::metadata(&video.path)?.modified()?)?;
            fs::rename(other, &video.path)
        }),
        ("name", |video| {
            let other = video.path.with_extension("other.mkv");
            fs::hard_link(&video.path, &other)?;
            video.path = other;
            Ok(())
        }),
        ("track", |video| {
            video.next_track();
            Ok(())
        }),
        ("time", |video| {
            let file = File::open(&video.path)?;
            file.set_modified(file.metadata()?.modified()? + Duration::from_micros(1))
        }),
        ("size", |video| {
            let modified = fs::metadata(&video.path)?.modified()?;
            fs::write(&video.path, "not a video either")?;
            File::open(&video.path)?.set_modified(modified)
        }),
        ("subtitles", |video| {
            video.subtitles.reverse();
            Ok(())
        }),
    ];
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let path = media.path().join("Film.mkv");
    unreadable(&path)?;
    let app = boot(data.path().into()).await.map_err(crate::Error::from)?;
    app.scope(async || {
        let id = editions(media.path()).await?[0];
        for (what, change) in changes {
            let (mut video, heard) = unreadable(&path)?;
            let before = Film::of(&video, &fs::metadata(&path)?).key();
            keep(id, &before, &video, &heard).await;
            change(&mut video)?;
            let file = fs::metadata(&video.path)?;
            let again = Memory::Edition(id).hear(&video, &file).await;
            assert_eq!(
                again.is_ok(),
                ["nothing", "drive"].contains(&what),
                "{what}"
            );
        }

        // Another way to listen.
        let (video, heard) = unreadable(&path)?;
        let before = Film::of(&video, &fs::metadata(&path)?).key();
        keep(id, &before, &video, &heard).await;
        assert!(kept(id, &video).await?.is_some());
        db::query!("UPDATE heard SET key = replace(key, {VERSION}, 'silero-5')")
            .update()
            .await
            .map_err(crate::Error::from)?;
        assert!(kept(id, &video).await?.is_none());
        // The next one takes its place.
        keep(id, &before, &video, &heard).await;
        assert!(kept(id, &video).await?.is_some());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn only_what_surely_comes_from_the_whole_film_is_kept() -> Result<(), Box<dyn Error>> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let path = media.path().join("Film.mkv");
    let (mut video, mut heard) = unreadable(&path)?;
    let app = boot(data.path().into()).await.map_err(crate::Error::from)?;
    app.scope(async || {
        let id = editions(media.path()).await?[0];
        // The film was replaced while somebody listened to it.
        let before = Film::of(&video, &fs::metadata(&path)?).key();
        File::open(&path)?.set_modified(SystemTime::now() + Duration::from_secs(1))?;
        keep(id, &before, &video, &heard).await;
        assert_eq!(rows().await?, Some(0));
        let now = Film::of(&video, &fs::metadata(&path)?).key();
        keep(id, &now, &video, &heard).await;
        assert_eq!(rows().await?, Some(1));

        // The connection was lost after a minute, and it looked like the end of the file. Only the
        // length of the sound tells, or of the whole file if the container says nothing else.
        heard.voice = Arc::new(SpeechTrack::new(vec![0.; 60_000 / 32]));
        for (stream, tag, file, whole) in [
            (None, None, None, true),
            (None, None, Some(69_000), true),
            (None, None, Some(71_000), false),
            (None, Some("00:01:09.000000000"), Some(3_600_000), true),
            (None, Some("01:01:09.000000000"), Some(69_000), false),
            // FFprobe took the length of the file for a sound that starts late.
            (
                Some("3600.0"),
                Some("00:01:09.000000000"),
                Some(3_600_000),
                true,
            ),
            (Some("71.0"), None, Some(69_000), false),
        ] {
            run("DELETE FROM heard").await?;
            video.tracks[0].duration = stream.map(str::to_owned);
            video.tracks[0].tags.duration = tag.map(str::to_owned);
            video.duration_ms = file;
            keep(id, &now, &video, &heard).await;
            let kept = kept(id, &video).await?.is_some();
            assert_eq!(kept, whole, "{stream:?} {tag:?} {file:?}");
        }
        Ok(())
    })
    .await
}

#[test]
fn what_was_heard_comes_back_bit_by_bit() -> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let (mut video, mut heard) = unreadable(&root.path().join("film.mkv"))?;
    video.subtitles = streams((3..8).map(|index| (index, "subrip")))?;
    let voice: Vec<_> = (0..1000)
        .map(|n| 1. / (n as f32 + 1.))
        .chain([0., 1., f32::MIN_POSITIVE])
        .collect();
    heard.voice = Arc::new(SpeechTrack::new(voice));
    heard.tracks = vec![
        (3, Ok(b"1\n\xff".to_vec())),
        (4, Err("The share went away.".into())),
        (5, Ok(vec![])),
        (6, Ok(LIST.into())),
    ];
    let bits =
        |heard: &Heard| -> Vec<_> { heard.voice.voice().iter().map(|v| v.to_bits()).collect() };
    let mut stored = heard.pack()?;
    let back = Heard::unpack(&stored, &video.subtitles)?;
    assert_eq!(bits(&back), bits(&heard));
    let whole = [(3, &b"1\n\xff"[..]), (5, &[]), (6, LIST.as_bytes())];
    assert!(back.complete().eq(whole));
    assert_eq!(back.tracks.len(), 3);

    // Damaged on the disk.
    stored[200] ^= 1;
    assert!(Heard::unpack(&stored, &video.subtitles).is_err());
    Ok(())
}

#[tokio::test]
async fn what_was_heard_outlives_every_check_but_not_its_edition() -> Result<(), Box<dyn Error>> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let path = media.path().join("Film.mkv");
    let (video, heard) = unreadable(&path)?;
    let app = boot(data.path().into()).await.map_err(crate::Error::from)?;
    app.scope(async || {
        let id = editions(media.path()).await?[0];
        let key = Film::of(&video, &fs::metadata(&path)?).key();
        keep(id, &key, &video, &heard).await;
        let check = Request::Check {
            editions: vec![id],
            recheck: true,
        };
        for request in [
            Request::Targets(vec![Target::French]),
            check,
            Request::Cancel,
        ] {
            catalog::execute(request).await?;
            assert!(kept(id, &video).await?.is_some());
        }
        run("UPDATE preferences SET check_version = 0").await?;
        catalog::refresh_version()
            .await
            .map_err(crate::Error::from)?;
        assert!(kept(id, &video).await?.is_some());

        let root = catalog::execute(Request::List).await?.roots[0].id;
        catalog::execute(Request::Forget(root)).await?;
        catalog::delete_removed()
            .await
            .map_err(crate::Error::from)?;
        assert_eq!(rows().await?, Some(0));
        // A check that was still running has heard the film only now.
        keep(id, &key, &video, &heard).await;
        assert_eq!(rows().await?, Some(0));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_film_that_cannot_be_kept_does_not_stop_a_check() -> Result<(), Box<dyn Error>> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let path = media.path().join("Film.mkv");
    let (video, heard) = unreadable(&path)?;
    let folder = data.path().join("reelign");
    let app = boot(folder.clone()).await.map_err(crate::Error::from)?;
    app.scope(async || {
        let id = editions(media.path()).await?[0];
        let key = Film::of(&video, &fs::metadata(&path)?).key();
        keep(id, &key, &video, &heard).await;
        // Damaged on the disk.
        run("UPDATE heard SET film = substr(film, 1, length(film) / 2)").await?;
        assert!(kept(id, &video).await?.is_none());

        run("CREATE TRIGGER broken BEFORE INSERT ON heard
            BEGIN SELECT RAISE(ABORT, 'broken'); END")
        .await?;
        keep(id, &key, &video, &heard).await;
        assert!(kept(id, &video).await?.is_none());
        run("DROP TRIGGER broken").await?;
        keep(id, &key, &video, &heard).await;
        assert!(kept(id, &video).await?.is_some());

        // The last bytes of a disk are for the results of checks. This one has none left.
        #[cfg(target_os = "linux")]
        {
            run("DELETE FROM heard").await?;
            fs::rename(&folder, data.path().join("elsewhere"))?;
            std::os::unix::fs::symlink("/proc", &folder)?;
            keep(id, &key, &video, &heard).await;
            assert_eq!(rows().await?, Some(0));
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn what_was_heard_in_removed_titles_is_read_before_it_is_deleted_in_parts()
-> Result<(), Box<dyn Error>> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    for film in 0..151 {
        fs::write(media.path().join(format!("Film {film}.mkv")), [])?;
    }
    let app = boot(data.path().into()).await.map_err(crate::Error::from)?;
    app.scope(async || {
        let mut films = editions(media.path()).await?;
        run("UPDATE editions SET unavailable = 1").await?;
        run("INSERT INTO heard SELECT id, '', 'voice' FROM editions").await?;
        let left = films.pop();
        catalog::execute(Request::RemoveUnavailable(films)).await?;
        let (step, mut steps) = tokio::sync::mpsc::unbounded_channel();
        db::listen(move |query| {
            let _ = step.send(match query.sql.split_whitespace().next() {
                Some("SELECT") if query.sql.contains("max(film)") => "read",
                Some("DELETE") if query.sql.contains("heard") => "delete",
                Some("BEGIN") => "lock",
                Some("COMMIT") => "unlock",
                _ => return,
            });
        });
        catalog::delete_removed()
            .await
            .map_err(crate::Error::from)?;
        let taken: Vec<_> = std::iter::from_fn(|| steps.try_recv().ok()).collect();
        assert_eq!(taken, ["read", "lock", "delete", "unlock"].repeat(2));
        let kept = db::query!("SELECT json_group_array(edition_id) FROM heard").scalar::<String>();
        let kept = kept.await.map_err(crate::Error::from)?.unwrap_or_default();
        assert_eq!(
            serde_json::from_str::<Vec<i64>>(&kept)?,
            Vec::from_iter(left)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn titles_are_read_before_their_removal_makes_others_wait() -> Result<(), Box<dyn Error>> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    for film in ["One.mkv", "Two.mkv"] {
        fs::write(media.path().join(film), [])?;
    }
    let app = boot(data.path().into()).await.map_err(crate::Error::from)?;
    app.scope(async || {
        let films = editions(media.path()).await?;
        let root = catalog::execute(Request::List).await?.roots[0].id;
        run("UPDATE editions SET unavailable = 1").await?;
        let texts = "max(previews), max(source_retry), max(speech)";
        let (step, mut steps) = tokio::sync::mpsc::unbounded_channel();
        db::listen(move |query| {
            let _ = step.send(match query.sql.split_whitespace().next() {
                Some("SELECT") if query.sql.contains(texts) => "read",
                Some("DELETE") => "delete",
                _ => return,
            });
        });
        for request in [
            Request::RemoveUnavailable(vec![films[0]]),
            Request::Forget(root),
        ] {
            catalog::execute(request).await?;
            let taken: Vec<_> = std::iter::from_fn(|| steps.try_recv().ok()).collect();
            assert_eq!(taken, ["read", "delete"]);
        }
        Ok(())
    })
    .await
}

/// The user removes one more folder while the voices of the first one are being deleted.
#[tokio::test]
async fn voices_of_titles_removed_in_the_meantime_are_not_deleted_unread()
-> Result<(), Box<dyn Error>> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await.map_err(crate::Error::from)?;
    app.scope(async || {
        for sql in [
            "INSERT INTO heard VALUES (1, '', 'voice'), (2, '', 'voice')",
            "INSERT INTO removed_titles (id) VALUES (2)",
            "CREATE TRIGGER unread BEFORE DELETE ON removed_titles
                WHEN OLD.id = 2 AND NOT EXISTS (SELECT 1 FROM heard WHERE edition_id = 1)
                BEGIN SELECT RAISE(ABORT, 'Nobody has read the voice of title 1.'); END",
        ] {
            run(sql).await?;
        }
        let mut removal = db::begin().await.map_err(crate::Error::from)?;
        db::query!(removal, "INSERT INTO removed_titles (id) VALUES (1)")
            .insert()
            .await
            .map_err(crate::Error::from)?;
        let (step, mut read) = tokio::sync::mpsc::unbounded_channel();
        db::listen(move |query| {
            if query.sql.contains("max(film)") {
                let _ = step.send(());
            }
        });
        let meantime = async {
            read.recv().await;
            removal.commit().await
        };
        tokio::try_join!(catalog::delete_removed(), meantime).map_err(crate::Error::from)?;
        assert_eq!(rows().await?, Some(0));
        Ok(())
    })
    .await
}

/// The app was closed before it got to them, or the user removes them now.
#[tokio::test(flavor = "multi_thread")]
async fn the_app_deletes_what_was_heard_in_removed_titles() -> Result<(), Box<dyn Error>> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await.map_err(crate::Error::from)?;
    let removed = async || {
        run("INSERT INTO heard VALUES (7, '', 'voice')").await?;
        run("INSERT INTO removed_titles VALUES (7)").await
    };
    app.scope(removed).await?;
    let backend = Backend::launch(data.path().into(), Some("no-worker".into()))?;
    backend.execute(Request::List).await?;
    let deleted = async || {
        while app.scope(rows).await? != Some(0) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, crate::Error>(())
    };
    tokio::time::timeout(Duration::from_secs(60), deleted()).await??;
    app.scope(removed).await?;
    tokio::time::timeout(Duration::from_secs(60), deleted()).await??;
    tokio::task::block_in_place(|| drop(backend));
    Ok(())
}

#[test]
fn another_subtitle_does_not_mean_listening_again() -> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let (mut video, heard) = unreadable(&root.path().join("film.mkv"))?;
    let [near, more] = ["film.en.srt", "more.srt"].map(|name| root.path().join(name));
    fs::write(&near, LINE)?;
    fs::write(&more, LINE)?;
    video.nearby = vec![near.clone()];
    let mut backend = Backend::start_in(root.path().join("catalog"))?;
    backend.heard = known(&video, heard)?;
    let rt = &backend.runtime;
    let sync = || rt.block_on(backend.sync_video(video.clone(), vec![near.clone()]));
    let first = Arc::new(sync()?);
    assert_eq!(first.candidates.len(), 1);
    let added = backend.add_subtitles(video.clone(), vec![more], first);
    assert_eq!(rt.block_on(added)?.candidates.len(), 2);
    let searched = rt.block_on(backend.search_sources(video.clone(), None, &[]))?;
    assert_eq!(searched.analysis_error, None);
    assert_eq!(searched.candidates.len(), 1);

    File::open(&video.path)?.set_modified(SystemTime::now())?;
    assert!(sync().is_err());
    Ok(())
}

/// Picture subtitles that appear at even seconds and disappear at odd ones. FFmpeg looks only at the
/// times and sizes. They are decoded long before their time. Zero would mean that nobody knows when.
fn pictures(seconds: impl IntoIterator<Item = u32>) -> Vec<u8> {
    let packet = |(n, second): (u32, u32)| {
        let size = if second.is_multiple_of(2) { 200 } else { 0 };
        [
            b"PG",
            &(second * 90_000).to_be_bytes()[..],
            &(n * 9_000 + 1).min(second * 90_000).to_be_bytes(),
            &[0x80, 0, size],
            &vec![0; size.into()],
        ]
        .concat()
    };
    (0..).zip(seconds).flat_map(packet).collect()
}

/// A minute with four subtitle tracks: text, too much text, pictures, and text that has to be
/// converted. The clock starts at five seconds, as in many recordings.
fn film(root: &Path) -> Result<PathBuf, Box<dyn Error>> {
    fs::write(root.join("text.srt"), TEXT)?;
    let long = "Hello ".repeat(1000);
    let large = (0..2 * FILE_LIMIT as usize / long.len()).map(|n| {
        let (second, part) = (n / 40, n % 40 * 25);
        format!("1\n00:00:{second:02},{part:03} --> 00:00:59,000\n{long}\n\n")
    });
    fs::write(root.join("large.srt"), large.collect::<String>())?;
    fs::write(root.join("pictures.sup"), pictures(0..60))?;
    let film = root.join("Film.mkv");
    let status = Command::new("ffmpeg")
        .current_dir(root)
        .args(["-nostdin", "-v", "error"])
        .args(["-f", "lavfi", "-i", "color=s=16x16:r=1:d=60"])
        .args(["-f", "lavfi", "-i", "anullsrc=r=8000:cl=mono:d=60"])
        .args(["-i", "text.srt", "-i", "large.srt", "-i", "pictures.sup"])
        .args(["-map", "0", "-map", "1", "-map", "2", "-map", "3"])
        .args([
            "-map",
            "4",
            "-map",
            "2",
            "-c:v",
            "mpeg4",
            "-c:a",
            "pcm_s16le",
        ])
        .args(["-c:s", "copy", "-c:s:3", "webvtt", "-output_ts_offset", "5"])
        .arg(&film)
        .status()?;
    assert!(status.success());
    Ok(film)
}

fn has(written: &Track, text: &str) -> bool {
    match &written.1 {
        Ok(bytes) => String::from_utf8_lossy(bytes).replace('\r', "") == text,
        Err(error) => error.contains(text),
    }
}

#[tokio::test]
#[ignore = "requires ffmpeg and ffprobe"]
async fn one_run_gives_the_sound_and_every_track_that_is_only_copied() -> Result<(), Box<dyn Error>>
{
    let root = tempfile::tempdir()?;
    let path = film(root.path())?;
    let mut video = probe(path.clone(), vec![]).await?;
    let alone = subtitles::read(&video, &[], HashMap::new()).await;
    let voice = decode(&video).await?;
    let (heard, copied) = Heard::listen(&video).await?;
    // FFmpeg did not go on with the text that is too large.
    assert!(copied[&3].metadata()?.len() < FILE_LIMIT * 3 / 2);
    let film = fs::read(&path)?;
    fs::remove_file(path)?;
    let tracks = subtitles::read(&video, &[], copied).await;
    assert_eq!(heard.voice.voice(), voice.voice());
    assert_eq!(tracks[..3], alone[..3]);
    assert!(has(&tracks[0], TEXT));
    assert!(has(&tracks[1], "size limit"));
    let times: Vec<_> = (0..30).map(|n| n * 2000).collect();
    assert_eq!(split(&video, tracks.clone()).1[0].starts, times);
    // This one had a run of its own.
    assert!(has(&alone[3], TEXT) && tracks[3].1.is_err());

    // The screen for one video needs no other run either.
    video.subtitles.truncate(3);
    video.path = pipe(root.path(), film)?;
    let (last, file) = (LastHeard::default(), fs::metadata(&video.path)?);
    let heard = tokio::time::timeout(Duration::from_secs(60), last.hear(&video, &file)).await??;
    assert_eq!(heard.tracks, tracks[..3]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires ffmpeg and ffprobe"]
async fn a_broken_track_does_not_cost_the_sound() -> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let path = film(root.path())?;
    let mut video = probe(path.clone(), vec![]).await?;
    let voice = decode(&video).await?;
    // The second line of the text now comes before the first one. Matroska writes the distance to
    // the time of the cluster in two bytes, then one byte with marks, then the text.
    let mut bytes = fs::read(&path)?;
    let text = bytes.windows(5).position(|bytes| bytes == b"Later");
    let time = text.ok_or("no second line")? - 3;
    let distance = i16::from_be_bytes([bytes[time], bytes[time + 1]]) - 900;
    bytes[time..time + 2].copy_from_slice(&distance.to_be_bytes());
    // The same line in the last track is not UTF-8.
    let line = bytes.windows(5).rposition(|bytes| bytes == b"Later");
    bytes[line.ok_or("no second line")?] = 0xff;
    fs::write(&path, bytes)?;
    let (heard, copied) = Heard::listen(&video).await?;
    assert_eq!(heard.voice.voice(), voice.voice());
    let tracks = subtitles::read(&video, &[], copied).await;
    let order = TEXT.replace("00:00:01,000", "00:00:00,100");
    assert!(has(
        &tracks[0],
        &order.replace("00:00:02,000", "00:00:01,100")
    ));
    assert!(has(&tracks[3], "Cannot decode"));
    assert_eq!(split(&video, tracks).1[0].starts.len(), 30);

    // FFmpeg refuses to write this one.
    video.subtitles[0].codec_name = Some("ass".into());
    let (heard, copied) = Heard::listen(&video).await?;
    assert!(copied.is_empty());
    assert_eq!(heard.voice.voice(), voice.voice());
    Ok(())
}

/// A film that can be read only once. Whoever opens it again waits forever.
fn pipe(root: &Path, film: Vec<u8>) -> io::Result<PathBuf> {
    let path = root.join("pipe");
    assert!(Command::new("mkfifo").arg(&path).status()?.success());
    let to = path.clone();
    std::thread::spawn(move || fs::write(to, film));
    Ok(path)
}

#[tokio::test]
#[ignore = "requires ffmpeg and ffprobe"]
async fn a_film_that_cannot_be_read_is_not_tried_twice() -> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("Film.mkv");
    let (mut video, _) = unreadable(&path)?;
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y"])
        .args(["-f", "lavfi", "-i", "color=s=16x16:r=1:d=9"])
        .args(["-f", "lavfi", "-i", "sine=d=9"])
        .args(["-c:v", "mpeg4", "-c:a", "flac"])
        .arg(&path)
        .status()?;
    assert!(status.success());
    // The start of the last piece of sound is damaged.
    let mut film = fs::read(&path)?;
    let last = film.windows(2).rposition(|bytes| bytes == [0xff, 0xf8]);
    film[last.ok_or("no sound")?] = 0;
    video.path = pipe(root.path(), film)?;
    let heard = tokio::time::timeout(Duration::from_secs(60), Heard::listen(&video)).await?;
    assert!(heard.is_err_and(|error| error.contains("Could not decode")));
    Ok(())
}

/// FFmpeg would count from the first sound, or from the first picture if it reads only those.
#[tokio::test]
#[ignore = "requires ffmpeg and ffprobe"]
async fn pictures_of_a_disc_count_from_the_start_of_the_film() -> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    // One picture lies before the start of the film.
    let many = [4, 5, 2].into_iter().chain(6..60);
    fs::write(root.path().join("many.sup"), pictures(many))?;
    fs::write(root.path().join("one.sup"), pictures(10..12))?;
    let path = root.path().join("Film.m2ts");
    let status = Command::new("ffmpeg")
        .current_dir(&root)
        .args(["-nostdin", "-v", "error", "-copyts", "-itsoffset", "3"])
        .args(["-f", "lavfi", "-i", "color=s=16x16:r=1:d=57"])
        .args(["-itsoffset", "3.5"])
        .args(["-f", "lavfi", "-i", "anullsrc=r=48000:cl=mono:d=56"])
        .args(["-i", "many.sup", "-i", "one.sup"])
        .args(["-map", "0", "-map", "1", "-map", "2", "-map", "3"])
        .args(["-c:v", "mpeg4", "-c:a", "mp2", "-c:s", "copy"])
        .args(["-output_ts_offset", "5"])
        .arg(&path)
        .status()?;
    assert!(status.success());
    let mut video = probe(path.clone(), vec![]).await?;
    let (last, file) = (LastHeard::default(), fs::metadata(&path)?);
    let first = last.hear(&video, &file).await?.tracks;
    // One run is enough for all pictures.
    video.path = pipe(root.path(), fs::read(&path)?)?;
    let alone = subtitles::read(&video, &[], HashMap::new());
    let alone = tokio::time::timeout(Duration::from_secs(60), alone).await?;
    for tracks in [first, alone] {
        let (_, guides) = split(&video, tracks);
        let times: Vec<_> = guides.into_iter().map(|guide| guide.starts).collect();
        let many = (0..28).map(|n| n * 2000 + 1000).collect();
        assert_eq!(times, [many, vec![7000]]);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires ffmpeg and ffprobe"]
async fn only_what_failed_is_read_again() -> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let path = film(root.path())?;
    let video = probe(path.clone(), vec![]).await?;
    let last = LastHeard::default();
    let first = last.hear(&video, &fs::metadata(&path)?).await?;
    assert!(has(&first.tracks[0], TEXT) && has(&first.tracks[3], TEXT));
    assert!(has(&first.tracks[1], "size limit") && first.tracks[2].1.is_ok());

    // As if the share had failed for a moment.
    if let Some((_, heard)) = last.0.lock().await.as_mut() {
        for track in &mut heard.tracks {
            track.1 = Err("The share went away.".into());
        }
    }
    let healed = last.hear(&video, &fs::metadata(&path)?).await?;
    assert_eq!(healed.tracks, first.tracks);

    // As if the share were gone, but still knew the size and time of the film.
    fs::set_permissions(&path, Permissions::from_mode(0o000))?;
    let again = last.hear(&video, &fs::metadata(&path)?).await?;
    assert!(Arc::ptr_eq(&first.voice, &again.voice));
    assert!(again.tracks[1].1.is_err() && again.tracks[1] != first.tracks[1]);
    for known in [0, 2, 3] {
        assert_eq!(again.tracks[known], first.tracks[known]);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires ffmpeg and ffprobe"]
async fn the_library_reads_a_film_once() -> Result<(), Box<dyn Error>> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let path = film(media.path())?;
    let app = boot(data.path().into()).await.map_err(crate::Error::from)?;
    app.scope(async || {
        let id = editions(media.path()).await?[0];
        let video = probe(path.clone(), vec![]).await?;
        let file = fs::metadata(&path)?;
        // Nobody can read the film any more as soon as its voice is stored.
        let gone = path.clone();
        db::listen(move |query| {
            if query.sql.contains("INTO heard") {
                let _ = fs::set_permissions(&gone, Permissions::from_mode(0o000));
            }
        });
        let heard = Memory::Edition(id).hear(&video, &file).await?;
        assert!(has(&heard.tracks[0], TEXT) && has(&heard.tracks[1], "size limit"));
        assert!(heard.tracks[2].1.is_ok() && heard.tracks[3].1.is_err());
        let kept = kept(id, &video).await?.ok_or("nothing kept")?;
        assert!(kept.complete().eq(heard.complete()));
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires ffmpeg and ffprobe"]
async fn the_library_hears_a_film_once_and_reads_again_only_what_failed()
-> Result<(), Box<dyn Error>> {
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    let path = film(media.path())?;
    let app = boot(data.path().into()).await.map_err(crate::Error::from)?;
    app.scope(async || {
        let id = editions(media.path()).await?[0];
        run("CREATE TABLE writes (size INTEGER)").await?;
        run("CREATE TRIGGER note AFTER INSERT ON heard
            BEGIN INSERT INTO writes VALUES (length(NEW.film)); END")
        .await?;
        let writes = async || {
            let sizes = db::query!("SELECT json_group_array(size) FROM writes");
            let sizes = sizes.scalar::<String>().await?.unwrap_or_default();
            Ok::<Vec<usize>, crate::Error>(serde_json::from_str(&sizes)?)
        };
        let video = probe(path.clone(), vec![]).await?;
        let file = fs::metadata(&path)?;
        let hear = async || Memory::Edition(id).hear(&video, &file).await;
        let first = hear().await?;
        let failed: Vec<_> = first.tracks.iter().map(|track| track.1.is_err()).collect();
        assert_eq!(failed, [false, true, false, false]);
        // The sound was safe before anybody looked at the subtitles.
        let sizes = writes().await?;
        assert!(sizes.len() == 2 && sizes[0] < sizes[1], "{sizes:?}");

        fs::set_permissions(&path, Permissions::from_mode(0o000))?;
        let again = hear().await?;
        assert_eq!(again.voice.voice(), first.voice.voice());
        assert!(again.complete().eq(first.complete()));
        // There was nothing new to store.
        assert_eq!(writes().await?.len(), 2);

        // As if the app had been closed after the sound. The silence shows that nobody listens.
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        let silence = Heard::only(SpeechTrack::new(vec![0.; first.voice.voice().len()]));
        keep(id, &Film::of(&video, &file).key(), &video, &silence).await;
        let rest = hear().await?;
        assert_eq!(rest.voice.voice(), silence.voice.voice());
        assert_eq!(rest.tracks, first.tracks);
        // The subtitles are known now as well.
        let whole = kept(id, &video).await?.ok_or("nothing kept")?;
        assert!(whole.complete().eq(first.complete()));
        Ok(())
    })
    .await
}
