use super::*;
use crate::{Backend, comparison::FILE_LIMIT, review::Guide, video::probe};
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
