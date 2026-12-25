use super::*;
use std::{os::unix::fs::PermissionsExt, time::Duration};

fn word(start: f64, end: f64, text: &str) -> Word {
    Word {
        start,
        end,
        text: text.into(),
    }
}

#[test]
fn phrases_end_at_sentences_and_pauses() {
    let lines = vec![
        vec![
            word(1.0, 1.2, " Good"),
            word(1.2, 1.6, " evening."),
            word(1.7, 2.0, " Sit"),
            word(2.0, 2.4, " down"),
            word(3.2, 3.6, " please"),
        ],
        // A line of the model always begins another phrase.
        vec![word(3.7, 4.0, " \"No!\""), word(4.0, 4.3, " Never")],
        // The first word stayed behind before a long silence.
        vec![
            word(5.0, 5.2, " When"),
            word(60.0, 60.3, " I"),
            word(60.3, 60.5, " saw"),
        ],
    ];
    let phrases = phrases(lines);
    let found: Vec<_> = phrases.iter().map(|p| (p.start, p.text.as_str())).collect();
    assert_eq!(
        found,
        [
            (1_000, "Good evening."),
            (1_700, "Sit down"),
            (3_200, "please"),
            (3_700, "\"No!\""),
            (4_000, "Never"),
            (59_800, "When I saw"),
        ]
    );
}

#[test]
fn chinese_words_are_split_without_breaking_characters() {
    let bytes = "渡轮".as_bytes();
    assert!(starts_word("晚".as_bytes(), bytes));
    assert!(starts_word(b" late", b" again"));
    assert!(!starts_word(b" la", b"te"));
    assert!(!starts_word("晚".as_bytes(), "。".as_bytes()));
    // The rest of a character that was split between two tokens.
    assert!(!starts_word(&bytes[..2], &bytes[2..]));
}

#[test]
fn times_return_to_their_place_in_the_film() {
    // Ten seconds of speech, a tenth of a second of silence, then more speech.
    let sections = [
        Section {
            start: 30.,
            end: 40.,
            cut: 0.,
        },
        Section {
            start: 95.,
            end: 99.,
            cut: 10.1,
        },
    ];
    let at = |time, end| in_film(&sections, time, end);
    for (time, start, end) in [
        (0., 30., 30.),
        (9.5, 39.5, 39.5),
        (10.02, 40., 40.),
        (10.08, 95., 40.),
        (10.6, 95.5, 95.5),
        (20., 99., 99.),
    ] {
        assert!((at(time, false) - start).abs() < 1e-9, "{time}");
        assert!((at(time, true) - end).abs() < 1e-9, "{time}");
    }
}

#[test]
fn a_sound_is_recognized_once_for_all_test_libraries() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let folder = dir.path().join("speech");
    let sound: Vec<_> = (0..2 * RATE).map(|i| (i as f32 / 50.).sin()).collect();
    let mut other = sound.clone();
    other[RATE + 7] += 0.001;
    let said = |text: &str| {
        let (start, text) = (1_030, text.into());
        vec![Phrase { start, text }]
    };

    // A failure is not kept.
    assert!(kept(&folder, sound.clone(), |_| Err("no memory".into())).is_err());
    let first = kept(&folder, sound.clone(), |_| Ok(said("Hello")))?;
    assert_eq!(first, said("Hello"));
    let again = kept(&folder, sound.clone(), |_| Err("listened again".into()))?;
    assert_eq!(again, said("Hello"));
    assert_eq!(kept(&folder, other, |_| Ok(said("Bye")))?, said("Bye"));

    // A damaged file counts as missing.
    for file in std::fs::read_dir(&folder)? {
        std::fs::write(file?.path(), "[[{")?;
    }
    assert_eq!(kept(&folder, sound, |_| Ok(said("Back")))?, said("Back"));

    // A wrong folder is noticed before listening.
    let file = dir.path().join("file");
    std::fs::write(&file, "")?;
    let mut listened = false;
    let failed = kept(&file, vec![], |_| {
        listened = true;
        Ok(vec![])
    });
    assert!(failed.is_err() && !listened);
    Ok(())
}

/// A stand-in for this program that never touches a model.
fn program(dir: &Path, body: &str) -> std::io::Result<std::path::PathBuf> {
    let path = dir.join("reelign");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    Ok(path)
}

#[tokio::test]
async fn the_speech_process_answers_or_fails_and_ends_with_its_film()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let listen = async |body: &str| {
        let exe = program(dir.path(), body).map_err(|error| error.to_string())?;
        let mut command = Command::new(exe);
        command.arg(dir.path());
        answer(command).await
    };
    let heard = listen(r#"echo '{"Ok":[{"start":1500,"text":"Hello."}]}'"#).await?;
    assert_eq!((heard[0].start, heard[0].text.as_str()), (1_500, "Hello."));
    let reason = listen(r#"echo '{"Err":"No audio."}'"#).await;
    assert_eq!(reason, Err("No audio.".into()));
    assert_eq!(listen("exit 3").await, Err(FAILED.into()));
    assert_eq!(listen("echo '{\"Ok\":['").await, Err(FAILED.into()));

    // Dropping the work ends the process and everything it started.
    let pid = dir.path().join("pid");
    let waiting = listen("sleep 60 & echo $! > \"$1/pid\"; wait");
    assert!(
        tokio::time::timeout(Duration::from_millis(400), waiting)
            .await
            .is_err()
    );
    let sleeper = std::fs::read_to_string(pid)?;
    let stat = Path::new("/proc").join(sleeper.trim()).join("stat");
    if cfg!(target_os = "linux") {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let state = std::fs::read_to_string(stat).unwrap_or_default();
        assert!(state.is_empty() || state.contains(") Z "), "{state}");
    }
    Ok(())
}
