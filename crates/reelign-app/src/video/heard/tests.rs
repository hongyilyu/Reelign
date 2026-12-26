use super::*;
use crate::{
    Backend, Command as Request, Target, boot, catalog, comparison::FILE_LIMIT, review::Guide,
    video::probe,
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
        start_ms: 0,
        duration_ms: None,
    };
    let heard = Heard {
        voice: Arc::new(SpeechTrack::new(vec![0.; 100])),
        embedded: Embedded::default(),
    };
    Ok((video, heard))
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

#[tokio::test]
async fn a_track_that_failed_is_tried_again() -> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let (mut video, mut heard) = unreadable(&root.path().join("film.mkv"))?;
    let track =
        |index| format!(r#"{{"index":{index},"codec_type":"subtitle","codec_name":"subrip"}}"#);
    let tracks: Vec<_> = (3..9).map(track).collect();
    video.subtitles = serde_json::from_str(&format!("[{}]", tracks.join(",")))?;
    let full = vec![b' '; FILE_LIMIT as usize];
    let before = [
        Err("The share went away.".to_owned()),
        Ok(LINE.into()),
        Ok(full.clone()),
        Ok(full.clone()),
        Ok(full.clone()),
        // As if the first track had been readable and left no room for this one.
        Ok(full),
    ];
    let files = (3..).zip(before.clone());
    heard.embedded = Embedded {
        files: files.map(|(n, text)| (n, PathBuf::new(), text)).collect(),
        guides: vec![Guide {
            label: String::new(),
            starts: vec![500],
            ends: None,
        }],
    };
    let last = known(&video, heard)?;
    last.hear(&video, &fs::metadata(&video.path)?).await?;
    let heard = last.hear(&video, &fs::metadata(&video.path)?).await?;
    // Nobody knows whether some of these were missing.
    assert!(heard.embedded.guides.is_empty());
    let after: Vec<_> = heard
        .embedded
        .files
        .into_iter()
        .map(|file| file.2)
        .collect();
    assert!(after[0].is_err() && after[0] != before[0]);
    assert!(after[1..5] == before[1..5]);
    assert!(after[5].is_err());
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
    let tracks: Vec<_> = (3..7)
        .map(|index| format!(r#"{{"index":{index},"codec_type":"subtitle"}}"#))
        .collect();
    video.subtitles = serde_json::from_str(&format!("[{}]", tracks.join(",")))?;
    let voice: Vec<_> = (0..1000)
        .map(|n| 1. / (n as f32 + 1.))
        .chain([0., 1., f32::MIN_POSITIVE])
        .collect();
    heard.voice = Arc::new(SpeechTrack::new(voice));
    heard.embedded = Embedded {
        files: vec![
            (3, "film.eng.track-3.srt".into(), Ok(b"1\n\xff".to_vec())),
            (
                4,
                "film.und.track-4.srt".into(),
                Err("The share went away.".into()),
            ),
            (5, "film.und.track-5.ass".into(), Ok(vec![])),
        ],
        guides: vec![Guide {
            label: "Embedded subtitles · fra".into(),
            starts: vec![1, 700_000],
            ends: None,
        }],
    };
    let bits =
        |heard: &Heard| -> Vec<_> { heard.voice.voice().iter().map(|v| v.to_bits()).collect() };
    let mut stored = heard.pack()?;
    let back = Heard::unpack(&stored, &video.subtitles)?;
    assert_eq!(bits(&back), bits(&heard));
    assert!(
        back.embedded
            .complete()
            .eq([(3, &b"1\n\xff"[..]), (5, &[])])
    );
    assert_eq!(back.embedded.files.len(), 2);
    // Nobody knows whether some of these were missing.
    assert!(back.embedded.guides.is_empty());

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

/// Picture subtitles every other second. FFprobe looks only at the times and sizes.
fn pictures() -> Vec<u8> {
    let packet = |second: u32| {
        let size = if second.is_multiple_of(2) { 200 } else { 0 };
        let time = (second * 90_000).to_be_bytes();
        [
            b"PG",
            &time[..],
            &[0, 0, 0, 0, 0x80, 0, size],
            &vec![0; size.into()],
        ]
        .concat()
    };
    (0..60).flat_map(packet).collect()
}

/// A minute with text, a text track that is too large and picture subtitles.
fn film(root: &Path) -> Result<PathBuf, Box<dyn Error>> {
    fs::write(root.join("text.srt"), LINE)?;
    let long = "Hello ".repeat(1000);
    let large = (0..FILE_LIMIT as usize / long.len()).map(|n| {
        let (second, tenth) = (n / 20, n % 20 * 5);
        format!("1\n00:00:{second:02},{tenth:02}0 --> 00:00:59,000\n{long}\n\n")
    });
    fs::write(root.join("large.srt"), large.collect::<String>())?;
    fs::write(root.join("pictures.sup"), pictures())?;
    let film = root.join("Film.mkv");
    let status = Command::new("ffmpeg")
        .current_dir(root)
        .args(["-nostdin", "-v", "error"])
        .args(["-f", "lavfi", "-i", "color=s=16x16:r=1:d=60"])
        .args(["-f", "lavfi", "-i", "anullsrc=r=8000:cl=mono:d=60"])
        .args(["-i", "text.srt", "-i", "large.srt", "-i", "pictures.sup"])
        .args([
            "-map", "0", "-map", "1", "-map", "2", "-map", "3", "-map", "4",
        ])
        .args(["-c:v", "mpeg4", "-c:a", "pcm_s16le", "-c:s", "copy"])
        .arg(&film)
        .status()?;
    assert!(status.success());
    Ok(film)
}

#[tokio::test]
#[ignore = "requires ffmpeg and ffprobe"]
async fn only_what_failed_is_read_again() -> Result<(), Box<dyn Error>> {
    let root = tempfile::tempdir()?;
    let path = film(root.path())?;
    let video = probe(path.clone(), vec![]).await?;
    let last = LastHeard::default();
    let first = last.hear(&video, &fs::metadata(&path)?).await?;
    let [text, large] = first.embedded.files.as_slice() else {
        panic!("expected two text tracks")
    };
    assert!(text.2.is_ok());
    assert!(
        large
            .2
            .as_ref()
            .is_err_and(|error| error.contains("size limit"))
    );
    assert_eq!(first.embedded.guides[0].starts.len(), 30);

    // As if the share had failed for a moment.
    if let Some((_, heard)) = last.0.lock().await.as_mut() {
        heard.embedded.files[0].2 = Err("The share went away.".into());
        heard.embedded.guides[0].starts.truncate(15);
    }
    let healed = last.hear(&video, &fs::metadata(&path)?).await?;
    assert_eq!(healed.embedded.guides[0].starts.len(), 30);

    // As if the share were gone, but still knew the size and time of the film.
    fs::set_permissions(&path, Permissions::from_mode(0o000))?;
    let again = last.hear(&video, &fs::metadata(&path)?).await?;
    assert!(Arc::ptr_eq(&first.voice, &again.voice));
    assert_eq!(again.embedded.files[0], *text);
    assert!(again.embedded.files[1].2.is_err() && again.embedded.files[1] != *large);
    assert!(again.embedded.guides.is_empty());
    Ok(())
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
        assert!(first.embedded.files[0].2.is_ok() && first.embedded.files[1].2.is_err());
        // The sound was safe before anybody looked at the subtitles.
        let sizes = writes().await?;
        assert!(sizes.len() == 2 && sizes[0] < sizes[1], "{sizes:?}");

        fs::set_permissions(&path, Permissions::from_mode(0o000))?;
        let again = hear().await?;
        assert_eq!(again.voice.voice(), first.voice.voice());
        assert_eq!(again.embedded.files[0], first.embedded.files[0]);
        assert!(again.embedded.files[1].2.is_err());
        // There was nothing new to store.
        assert_eq!(writes().await?.len(), 2);

        // As if the app had been closed after the sound. The silence shows that nobody listens.
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        let silence = Heard {
            voice: Arc::new(SpeechTrack::new(vec![0.; first.voice.voice().len()])),
            embedded: Embedded::default(),
        };
        keep(id, &Film::of(&video, &file).key(), &video, &silence).await;
        let rest = hear().await?;
        assert_eq!(rest.voice.voice(), silence.voice.voice());
        assert_eq!(rest.embedded.files, first.embedded.files);
        assert_eq!(
            rest.embedded.guides[0].starts,
            first.embedded.guides[0].starts
        );
        // The texts are known now as well.
        let whole = kept(id, &video).await?.ok_or("nothing kept")?.embedded;
        assert!(whole.complete().eq(first.embedded.complete()));
        Ok(())
    })
    .await
}
