//! Speech recognition runs in a process of its own. Stopping it is then always
//! possible, and a crash or a lack of memory cannot take the desktop down.

use std::{ffi::OsString, path::Path, process::ExitCode, process::Stdio};

use tokio::{io::AsyncReadExt, process::Command};
use whisper_rs::{
    DtwMode, DtwModelPreset, DtwParameters, FullParams, SamplingStrategy, WhisperContext,
    WhisperContextParameters, WhisperVadParams,
};

use super::{Phrase, model};
use crate::{
    Video,
    catalog::{WorkerGroup, end_with_desktop},
    video,
    voice::{self, RATE},
};

pub(crate) const COMMAND: &str = "speech:text";
/// Change this with the model or with anything below that affects the phrases.
pub(crate) const VERSION: &str = "large-v3-turbo-q5_0.1";

const FAILED: &str = "Speech recognition stopped early. It needs about 2 GB of free memory. Close other apps, then check again.";

/// Two threads of one core slow each other down, and more than twelve hardly help one film.
fn threads(films: usize) -> usize {
    let available = std::thread::available_parallelism().map_or(8, usize::from);
    (available / 2 / films.max(1)).clamp(1, 12)
}

/// The phrases spoken in the selected audio stream, in order. `films` counts those being
/// recognized at the same time, which share the processor.
pub(crate) async fn recognize(
    exe: &Path,
    models: &Path,
    video: &Video,
    films: usize,
) -> Result<Vec<Phrase>, String> {
    let mut command = Command::new(exe);
    command
        .args([COMMAND, &threads(films).to_string()])
        .arg(video.stream().to_string())
        .args([models, video.path()]);
    answer(command).await
}

async fn answer(mut command: Command) -> Result<Vec<Phrase>, String> {
    command.stdout(Stdio::piped()).stderr(Stdio::null());
    let failed = |_| FAILED.to_owned();
    let mut child = WorkerGroup::spawn(command).map_err(failed)?;
    let mut output = vec![];
    if let Some(mut stdout) = child.stdout() {
        stdout.read_to_end(&mut output).await.map_err(failed)?;
    }
    let status = child.wait().await.map_err(failed)?;
    if !status.success() {
        return Err(FAILED.into());
    }
    serde_json::from_slice::<Result<_, _>>(&output).map_err(|_| FAILED.to_owned())?
}

/// The other side of [`recognize`]. Writes the phrases, or why there are none, to standard output.
pub(crate) fn run(mut args: impl Iterator<Item = OsString>) -> Result<ExitCode, crate::Error> {
    end_with_desktop()?;
    // Everything else on this computer comes first, including library checks.
    let _ = rustix::process::nice(19);
    let mut number = || args.next()?.to_str()?.parse::<u32>().ok();
    let (threads, stream) = (number(), number());
    let (Some(threads), Some(stream), Some(models), Some(path)) =
        (threads, stream, args.next(), args.next())
    else {
        return Ok(ExitCode::FAILURE);
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let phrases = runtime
        .block_on(video::samples(path.into(), stream))
        .and_then(|audio| {
            let listen = |audio| {
                let words = listen(models.as_ref(), threads as i32, audio).map(phrases);
                words.map_err(|error| format!("Cannot recognize the speech ({error})."))
            };
            #[cfg(debug_assertions)]
            if let Some(folder) = std::env::var_os("REELIGN_SPEECH") {
                return kept(folder.as_ref(), audio, listen);
            }
            listen(audio)
        });
    serde_json::to_writer(std::io::stdout(), &phrases)?;
    Ok(ExitCode::SUCCESS)
}

/// Tests of the app use the same few films in one new library after another. In a development
/// build, `REELIGN_SPEECH` names a folder that keeps the phrases of each sound between libraries.
/// It doesn't keep words, because their times can change in the last digit on the way through JSON,
/// and that can split them into other phrases.
#[cfg(any(test, debug_assertions))]
fn kept(
    folder: &Path,
    audio: Vec<f32>,
    listen: impl FnOnce(Vec<f32>) -> Result<Vec<Phrase>, String>,
) -> Result<Vec<Phrase>, String> {
    use sha2::{Digest, Sha256};

    let mut hash = Sha256::new();
    // Everything that decides the phrases, so that a change to any of it listens again.
    hash.update(include_str!("speech.rs"));
    hash.update(include_str!("../voice.rs"));
    hash.update(voice::MODEL);
    hash.update(include_str!("../../Cargo.toml"));
    hash.update(include_str!("../../../../Cargo.lock"));
    for source in model::sources() {
        hash.update(source.sha256);
    }
    for sample in &audio {
        hash.update(sample.to_le_bytes());
    }
    let name: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let path = folder.join(name + ".json");
    if let Some(kept) = (std::fs::read(&path).ok()).and_then(|k| serde_json::from_slice(&k).ok()) {
        return Ok(kept);
    }
    let failed = |error| format!("Cannot write to REELIGN_SPEECH ({error}).");
    // Notice a wrong folder before listening for minutes.
    std::fs::create_dir_all(folder).map_err(failed)?;
    let phrases = listen(audio)?;
    let save = || {
        // Several films can finish at once, and nobody may read half a file.
        let file = tempfile::NamedTempFile::new_in(folder)?;
        serde_json::to_writer(&file, &phrases)?;
        file.persist(&path).map_err(|error| error.error)
    };
    save().map_err(failed)?;
    Ok(phrases)
}

/// A recognized word with its start and end in seconds.
#[derive(Clone, Debug)]
struct Word {
    start: f64,
    end: f64,
    text: String,
}

/// A stretch with speech and where it went once the silence around it was cut out.
struct Section {
    start: f64,
    end: f64,
    cut: f64,
}

/// Words by the sentence or line the model put them in.
fn listen(models: &Path, threads: i32, audio: Vec<f32>) -> Result<Vec<Vec<Word>>, String> {
    let model = |name| models.join(name).to_string_lossy().into_owned();
    let error = |error: whisper_rs::WhisperError| error.to_string();
    let mut voice = voice::detector(threads)?;
    let mut settings = WhisperVadParams::new();
    // Cutting only long silences keeps sentences whole, which helps both words and times.
    settings.set_min_silence_duration(2_000);
    settings.set_speech_pad(400);
    settings.set_samples_overlap(0.);
    let found = voice.segments_from_samples(settings, &audio);
    let mut sections: Vec<Section> = vec![];
    let mut speech: Vec<f32> = vec![];
    for part in found.map_err(error)? {
        let sample = |hundredths: f32| (hundredths as usize * RATE / 100).min(audio.len());
        let (from, to) = (sample(part.start), sample(part.end));
        if !sections.is_empty() {
            speech.resize(speech.len() + RATE / 10, 0.);
        }
        sections.push(Section {
            start: from as f64 / RATE as f64,
            end: to as f64 / RATE as f64,
            cut: speech.len() as f64 / RATE as f64,
        });
        speech.extend_from_slice(&audio[from..to]);
    }
    drop((audio, voice));
    if speech.is_empty() {
        return Ok(vec![]);
    }

    let mut settings = WhisperContextParameters::default();
    settings.flash_attn(false).dtw_parameters(DtwParameters {
        mode: DtwMode::ModelPreset {
            model_preset: DtwModelPreset::LargeV3Turbo,
        },
        ..DtwParameters::default()
    });
    let context = WhisperContext::new_with_params(model(model::WORDS), settings).map_err(error)?;
    let mut state = context.create_state().map_err(error)?;
    let mut settings = FullParams::new(SamplingStrategy::Greedy { best_of: 5 });
    settings.set_n_threads(threads);
    settings.set_language(Some("auto"));
    settings.set_n_max_text_ctx(0);
    settings.set_suppress_nst(true);
    state.full(settings, &speech).map_err(error)?;

    let special = context.token_eot();
    let mut lines = vec![];
    for segment in state.as_iter() {
        let mut line: Vec<(Word, Vec<u8>)> = vec![];
        for token in (0..segment.n_tokens()).filter_map(|i| segment.get_token(i)) {
            let bytes = token.to_bytes().map_err(error)?;
            let aligned = token.token_data().t_dtw;
            if token.token_id() >= special || bytes.is_empty() || aligned < 0 {
                continue;
            }
            // The model aligns the end of each token, typically this long after its start.
            let end = aligned as f64 / 100.;
            let start = end - 0.17;
            match line.last_mut() {
                Some((word, text)) if !starts_word(text, bytes) => {
                    text.extend_from_slice(bytes);
                    word.end = end;
                }
                _ => line.push((
                    Word {
                        start,
                        end,
                        text: String::new(),
                    },
                    bytes.to_vec(),
                )),
            }
        }
        lines.push(
            line.into_iter()
                .map(|(word, text)| {
                    let start = in_film(&sections, word.start, false);
                    Word {
                        start,
                        end: in_film(&sections, word.end, true).max(start),
                        text: String::from_utf8_lossy(&text).into_owned(),
                    }
                })
                .filter(|word| word.text.contains(char::is_alphanumeric))
                .collect::<Vec<_>>(),
        );
    }
    lines.retain(|line| !line.is_empty());
    Ok(lines)
}

/// Whether a token begins another word. A character can be split between tokens.
fn starts_word(before: &[u8], token: &[u8]) -> bool {
    let first = String::from_utf8_lossy(token).chars().next();
    str::from_utf8(before).is_ok()
        && first.is_some_and(|c| {
            // Chinese, Japanese and Thai do not put spaces between words.
            c == ' '
                || matches!(c, '\u{e00}'..='\u{e7f}' | '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}')
        })
}

/// Put a time in the shortened audio back where it belongs in the film.
fn in_film(sections: &[Section], time: f64, end: bool) -> f64 {
    let at = sections.partition_point(|section| section.cut <= time + 1e-6);
    let at = at.saturating_sub(1);
    let section = &sections[at];
    let into = (time - section.cut).max(0.);
    let length = section.end - section.start;
    match sections.get(at + 1) {
        // In the short pause between two sections.
        Some(next) if into > length && !end && into - length >= 0.05 => next.start,
        _ => section.start + into.min(length),
    }
}

/// Split at pauses and at the ends of sentences.
fn phrases(lines: Vec<Vec<Word>>) -> Vec<Phrase> {
    const PAUSE: f64 = 0.6;
    let ends = |word: &Word| {
        let text = word.text.trim_end_matches(['\'', '"', ')', ']']);
        text.ends_with(['.', '?', '!', '。', '？', '！', '…'])
    };
    let mut phrases: Vec<Phrase> = vec![];
    for mut line in lines {
        // The first word can be left behind on the far side of a cut silence.
        if let [first, second, ..] = &mut line[..]
            && second.start - first.end > PAUSE
            && !ends(first)
            && !first.text.ends_with(',')
        {
            first.start = second.start - (first.end - first.start).min(0.3);
            first.end = second.start;
        }
        let mut last: Option<&Word> = None;
        for word in &line {
            match phrases.last_mut() {
                Some(phrase) if last.is_some_and(|w| word.start - w.end <= PAUSE && !ends(w)) => {
                    phrase.text.push_str(&word.text);
                }
                _ => phrases.push(Phrase {
                    start: (word.start * 1_000.).round().max(0.) as u32,
                    text: word.text.clone(),
                }),
            }
            last = Some(word);
        }
    }
    for phrase in &mut phrases {
        phrase.text = phrase.text.trim().to_owned();
    }
    // Recognition can step back a little between lines, but matching looks phrases up by time.
    phrases.sort_by_key(|phrase| phrase.start);
    phrases
}

#[cfg(test)]
mod tests;
