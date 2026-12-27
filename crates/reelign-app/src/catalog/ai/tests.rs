use std::{fs, os::unix::fs::PermissionsExt};

use super::*;
use crate::{
    Change, Command, Doubt, Line, Place, Question, Save, SaveState,
    ai::stand_in::{Service, honest, matches, refusal, reply},
    boot,
    catalog::{execute, inputs, inspect, keep_previews},
};

mod chinese;

type Test = Result<(), Box<dyn std::error::Error>>;

/// A library with films whose only subtitles the check could not time.
struct Library {
    data: tempfile::TempDir,
    media: tempfile::TempDir,
    app: Application,
    lane: Arc<Lane>,
    films: Films,
    answered: Option<SecretString>,
}

const FIRST: u32 = 20_000;

fn words(line: u32) -> String {
    format!("Words of line {line}.")
}

/// Thirty lines, each `late` milliseconds behind its words.
fn subtitles(late: u32) -> Vec<Line> {
    (0..30)
        .map(|n| Line {
            original: FIRST + n * 4_000 + late..FIRST + n * 4_000 + late + 1_500,
            proposed: None,
            text: words(n),
        })
        .collect()
}

fn srt(lines: &[Line]) -> String {
    let time = |ms: u32| crate::export::time(ms);
    let entry = |(n, line): (usize, &Line)| {
        let (start, end) = (time(line.original.start), time(line.original.end));
        format!("{}\n{start} --> {end}\n{}\n\n", n + 1, line.text)
    };
    lines.iter().enumerate().map(entry).collect()
}

/// Answers the first small question. Everyone else is told to come back in half a minute.
fn stalled(body: &str) -> Vec<u8> {
    match body.contains("Good morning.") {
        true => honest(body),
        false => refusal("503 Unavailable\r\nRetry-After: 30", "server_is_overloaded"),
    }
}

fn private(path: &Path, text: &str) -> std::io::Result<()> {
    fs::write(path, text)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

impl Library {
    async fn new(service: &Service) -> Result<Self, Box<dyn std::error::Error>> {
        let data = tempfile::tempdir()?;
        let lane = Lane {
            dir: data.path().into(),
            exe: data.path().join("no-speech"),
            openai: Ok(service.url.clone()),
            model: vec![],
        };
        let library = Self {
            media: tempfile::tempdir()?,
            app: boot(data.path().into()).await.map_err(Error::from)?,
            lane: Arc::new(lane),
            films: Films::default(),
            answered: None,
            data,
        };
        library.settings(true, 1)?;
        private(&library.data.path().join("openai.key"), "test-key")?;
        Ok(library)
    }

    fn settings(&self, ai: bool, films: u16) -> std::io::Result<()> {
        let json = format!(r#"{{"ai": {ai}, "ai_films": {films}}}"#);
        private(&self.data.path().join("workflow.json"), &json)
    }

    /// Add a film the check finished without a timing. Its speech is already recognized.
    async fn film(&self, name: &str, late: u32) -> Result<i64, Box<dyn std::error::Error>> {
        let video = self.media.path().join(format!("{name}.mkv"));
        let subtitle = video.with_extension("en.srt");
        let lines = subtitles(late);
        fs::write(&video, name)?;
        fs::write(&subtitle, srt(&lines))?;
        let preview = Preview {
            source: subtitle.display().to_string(),
            online: false,
            detail: "Could not confirm one timing correction from the dialogue.".into(),
            proposal: Proposal::Inspect,
            origin: subtitle.into(),
            approval: None,
            cues: lines,
        };
        let results = vec![Outcome {
            target: Target::English,
            verdict: Verdict::Review(Doubt::Timing),
            files: vec![0],
            taken: [false; 2],
            downloaded: false,
            gaps: vec![],
            guess: false,
            untimed: vec![Untimed {
                file: 0,
                guess: false,
            }],
            ai: false,
            detail: String::new(),
        }];
        let root = self.media.path().to_owned();
        self.app
            .scope(async || {
                execute(Command::Add(vec![root])).await?;
                self.checked(&video, &[preview], &results).await
            })
            .await
            .map_err(Into::into)
    }

    async fn checked(
        &self,
        video: &Path,
        previews: &[Preview],
        results: &[Outcome],
    ) -> Result<i64, Error> {
        use std::os::unix::ffi::OsStrExt;
        let files = inputs::current(video)?;
        let json = serde_json::to_vec(previews)?;
        let mut revision = Revision::capture(self.media.path(), video, &files)?;
        let title = video.file_stem().unwrap_or_default().to_string_lossy();
        let lookup = crate::services::Lookup::from_title(&title, None);
        revision.pin_downloads(previews, &json, lookup.as_ref(), None)?;
        let phrases = (0..30).map(|n| Phrase {
            start: FIRST + n * 4_000,
            text: words(n),
        });
        let phrases = serde_json::to_vec(&phrases.collect::<Vec<_>>())?;
        let mut key = files.video_stamp().to_vec();
        key.extend(speech::VERSION.as_bytes());
        let revision = serde_json::to_string(&revision)?;
        let results = serde_json::to_string(results)?;
        let (path, stamp) = (video.as_os_str().as_bytes(), files.stamp);
        let id = db::query!(
            "UPDATE editions SET state = 'done', generation = generation + 1, results = {results},
            revision = {revision}, fingerprint = {stamp}, ai = 'waiting'
            WHERE path = {path} RETURNING id"
        )
        .update_returning()
        .await?
        .ok_or(Error::Invalid("no such film"))?
        .try_get::<i64>("id")?;
        keep_previews(id, &json).await?;
        db::query!(
            "INSERT OR IGNORE INTO transcripts (edition_id, key, phrases)
            VALUES ({id}, {key}, {phrases})"
        )
        .insert()
        .await?;
        Ok(id)
    }

    /// Let the lane start what it can.
    async fn turn(&mut self) -> Result<(), Error> {
        let (lane, films, answered) = (&self.lane, &mut self.films, &mut self.answered);
        let turns = async || {
            while let Next::Again = lane.turn(&self.app, films, answered).await? {}
            Ok(())
        };
        self.app.scope(turns).await
    }

    /// Let AI timing do everything it can.
    async fn finish(&mut self) -> Result<super::super::Catalog, Box<dyn std::error::Error>> {
        let work = async {
            loop {
                self.turn().await?;
                if self.films.ids.is_empty() {
                    return Ok::<_, Error>(());
                }
                self.films.finished().await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), work).await??;
        Ok(self.send(Command::List).await?)
    }

    async fn send(&self, command: Command) -> super::super::Snapshot {
        self.app.scope(async || execute(command).await).await
    }

    async fn previews(&self, id: i64) -> Result<Vec<Preview>, Error> {
        Ok(self.app.scope(async || inspect(id).await).await?.files)
    }
}

fn edition(catalog: &super::super::Catalog, id: i64) -> &Edition {
    let mut editions = catalog.items.iter().flat_map(|item| &item.editions);
    editions
        .find(|e| e.id == id)
        .unwrap_or_else(|| panic!("no edition {id}"))
}

fn verdict(catalog: &super::super::Catalog, id: i64) -> Verdict {
    edition(catalog, id).results[0].verdict
}

#[tokio::test]
async fn an_accepted_result_is_a_fix_that_saves_like_any_other() -> Test {
    let service = Service::start(|_, body| honest(body)).await?;
    let mut library = Library::new(&service).await?;
    let id = library.film("Night Ferry", 3_000).await?;
    let before = library.send(Command::List).await?;
    let old = edition(&before, id);
    assert_eq!(old.ai, Some(AiTiming::Waiting));
    assert_eq!(old.problems().next(), None);
    assert!(before.active && !before.checking);

    let after = library.finish().await?;
    let new = edition(&after, id);
    assert_eq!(new.results[0].verdict, Verdict::Fix(Change::Matched));
    assert!(new.results[0].ai && new.ai.is_none() && !after.active);
    assert!(new.generation > old.generation);
    // The user's file has the usual name, which the check in this test did not note.
    let second = library.media.path().join("Night Ferry.reelign.en.srt");
    assert_eq!(new.place(Target::English), Place::Second(second));
    let lines = &library.previews(id).await?[0].cues;
    assert!(
        (lines.iter())
            .all(|l| l.proposed == Some(l.original.start - 3_000..l.original.end - 3_000))
    );

    // Neither the title nor the file name is part of any question.
    for (head, body) in service.requests() {
        assert!(!head.contains("ferry") && !body.to_lowercase().contains("ferry"));
    }
    let fix = |edition: &Edition| crate::Fix {
        approval: super::super::Approval {
            index: 0,
            ..edition.approval(0).unwrap_or_else(|| panic!("no approval"))
        },
        target: Target::English,
        save: Save::Export,
        shift_ms: 0,
    };
    assert!(
        library
            .send(Command::Publish(vec![fix(old)]))
            .await
            .is_err()
    );
    let saved = library.send(Command::Publish(vec![fix(new)])).await?;
    let copy = &edition(&saved, id).publications[0];
    assert_eq!(copy.state, SaveState::Exported);
    let expected: Vec<_> = subtitles(0);
    assert_eq!(fs::read_to_string(&copy.path)?, srt(&expected));
    let undone = library.send(Command::Undo(vec![copy.id])).await?;
    assert_eq!(
        edition(&undone, id).publications[0].state,
        SaveState::Undone
    );
    Ok(())
}

#[tokio::test]
async fn a_file_that_already_fits_keeps_its_times() -> Test {
    let service = Service::start(|_, body| honest(body)).await?;
    let mut library = Library::new(&service).await?;
    let id = library.film("Harbor", 500).await?;
    let catalog = library.finish().await?;
    assert_eq!(verdict(&catalog, id), Verdict::InSync);
    let file = &library.previews(id).await?[0];
    assert_eq!(file.proposal, Proposal::InSync);
    assert!(
        file.cues
            .iter()
            .all(|l| l.proposed.as_ref() == Some(&l.original))
    );
    Ok(())
}

#[tokio::test]
async fn an_embedded_track_can_only_turn_out_to_be_fine() -> Test {
    let service = Service::start(|_, body| honest(body)).await?;
    for (late, expected) in [(400, Verdict::InSync), (3_000, Verdict::Missing)] {
        let mut library = Library::new(&service).await?;
        let id = library.film("Harbor", late).await?;
        let mut previews = library.previews(id).await?;
        previews[0].origin = Provenance::Unknown;
        let results = edition(&library.send(Command::List).await?, id)
            .results
            .clone();
        let video = library.media.path().join("Harbor.mkv");
        library
            .app
            .scope(async || library.checked(&video, &previews, &results).await)
            .await?;
        assert_eq!(verdict(&library.finish().await?, id), expected);
    }
    Ok(())
}

#[tokio::test]
async fn nothing_that_fits_is_missing_but_an_unusable_answer_is_a_failure() -> Test {
    let service = Service::start(|_, body| {
        matches(
            crate::ai::stand_in::listed(body, 'L')
                .into_iter()
                .map(|(line, _)| (line, 0)),
        )
    })
    .await?;
    let mut library = Library::new(&service).await?;
    let id = library.film("Second Unit", 3_000).await?;
    let catalog = library.finish().await?;
    let result = &edition(&catalog, id).results[0];
    assert_eq!((result.verdict, result.ai), (Verdict::Missing, true));
    assert_eq!(
        result.detail,
        "AI compared one subtitle with the speech. It can’t be used."
    );

    let service = Service::start(|_, body| match body.contains("Good morning.") {
        true => honest(body),
        false => reply("200 OK", r#"{"status":"incomplete","output":[]}"#),
    })
    .await?;
    let mut library = Library::new(&service).await?;
    let id = library.film("Second Unit", 3_000).await?;
    let catalog = library.finish().await?;
    let film = edition(&catalog, id);
    assert_eq!(film.results[0].verdict, Verdict::Blocked);
    assert_eq!(film.results[0].gaps, [Gap::Ai(UNUSABLE.into())]);
    // Nobody has to read lines that are not there.
    let mut failed = film.clone();
    failed.results[0].guess = true;
    failed.results[0].untimed = vec![Untimed {
        file: 0,
        guess: true,
    }];
    describe(&mut failed, Some("failed".into()), Some(UNUSABLE.into()));
    assert!(!failed.results[0].guess && failed.results[0].files.is_empty());
    // Without AI timing, the title is back to what its check found.
    library.settings(false, 1)?;
    let catalog = library.send(Command::List).await?;
    assert_eq!(verdict(&catalog, id), Verdict::Review(Doubt::Timing));
    // Another subtitle can still be searched for.
    let search = Command::Search(edition(&catalog, id).question(Some(Target::English)));
    assert!(library.send(search).await?.checking);
    Ok(())
}

#[tokio::test]
async fn one_question_finds_an_outage_and_one_more_resumes_every_title() -> Test {
    use std::sync::atomic::{AtomicBool, Ordering};
    let paid = Arc::new(AtomicBool::new(false));
    let credit = paid.clone();
    let service = Service::start(move |_, body| match credit.load(Ordering::SeqCst) {
        true => honest(body),
        false => refusal("429 Too Many", "credit_balance_exhausted"),
    })
    .await?;
    let mut library = Library::new(&service).await?;
    let mut films = vec![];
    for name in ["Harbor", "Night Ferry", "Paper Lanterns"] {
        films.push(library.film(name, 3_000).await?);
    }
    for requests in [1, 2] {
        let catalog = library.finish().await?;
        assert_eq!(service.requests().len(), requests);
        assert_eq!(catalog.ai_stopped, Some(Outage::NoCredit.to_string()));
        assert!(!catalog.active);
        for &id in &films {
            assert_eq!(edition(&catalog, id).ai, Some(AiTiming::Waiting));
            assert_eq!(edition(&catalog, id).problems().count(), 0);
        }
        library.finish().await?;
        assert_eq!(
            service.requests().len(),
            requests,
            "asked again without being told to"
        );
        assert!(library.send(Command::StartAi).await?.active);
    }
    paid.store(true, Ordering::SeqCst);
    let catalog = library.finish().await?;
    assert_eq!(catalog.ai_stopped, None);
    for id in films {
        assert_eq!(verdict(&catalog, id), Verdict::Fix(Change::Matched));
    }

    fs::remove_file(library.data.path().join("openai.key"))?;
    let asked = service.requests().len();
    library.film("Moon", 3_000).await?;
    let catalog = library.finish().await?;
    assert_eq!(catalog.ai_stopped, Some(Outage::NoKey.to_string()));
    assert_eq!(service.requests().len(), asked);
    Ok(())
}

#[tokio::test]
async fn the_speech_model_is_fetched_only_while_it_is_wanted() -> Test {
    use std::sync::atomic::{AtomicBool, Ordering};
    const MODEL: &[u8] = b"a speech model, only shorter";
    let online = Arc::new(AtomicBool::new(false));
    let whole = online.clone();
    let service = Service::start(move |head, body| {
        match (head.starts_with("get"), whole.load(Ordering::SeqCst)) {
            (false, _) => honest(body),
            (true, false) => b"HTTP/1.1 200 OK\r\nContent-Length: 28\r\n\r\na speech".into(),
            (true, true) => reply("200 OK", MODEL),
        }
    })
    .await?;
    let mut library = Library::new(&service).await?;
    let hash = crate::catalog::publication::sha256(MODEL);
    let lane = Arc::get_mut(&mut library.lane).ok_or("the lane is in use")?;
    lane.model.push(model::Source {
        url: service.url.join("/model")?.into(),
        name: "model.bin",
        size: MODEL.len() as u64,
        sha256: hash.iter().map(|byte| format!("{byte:02x}")).collect(),
    });
    let id = library.film("Harbor", 3_000).await?;
    library.settings(false, 1)?;
    library.turn().await?;
    assert_eq!(service.requests().len(), 0);

    library.settings(true, 1)?;
    let app = library.app.clone();
    let pause = app.scope(async || {
        while service.requests().len() < 2 {
            sleep(Duration::from_millis(10)).await;
        }
        execute(Command::Cancel).await
    });
    let (turn, paused) = tokio::join!(library.turn(), pause);
    turn?;
    assert_eq!(edition(&paused?, id).ai, Some(AiTiming::Paused));
    let kinds = |(head, _): &(String, String)| head.starts_with("get");
    let asked: Vec<_> = service.requests().iter().map(kinds).collect();
    assert_eq!(asked, [false, true], "the key first, then the model");

    online.store(true, Ordering::SeqCst);
    let resumed = library.send(Command::Resume).await?;
    assert_eq!(resumed.ai_stopped, None);
    let catalog = library.finish().await?;
    assert_eq!(verdict(&catalog, id), Verdict::Fix(Change::Matched));
    Ok(())
}

#[tokio::test]
async fn looking_for_films_does_not_wait_for_another_program_that_writes() -> Test {
    let service = Service::start(|_, body| honest(body)).await?;
    let mut library = Library::new(&service).await?;
    let app = library.app.clone();
    for on in [false, true] {
        library.settings(on, 1)?;
        app.scope(async || {
            let writing = db::begin().await?;
            library.turn().await?;
            writing.commit().await.map_err(Error::from)
        })
        .await?;
    }
    // Looking reads the whole library, so the next look waits until a film of this lane has ended.
    library.settings(false, 1)?;
    let id = library.film("Harbor", 3_000).await?;
    let state = app.scope(async || {
        db::query!("UPDATE editions SET ai = 'running' WHERE id = {id}")
            .update()
            .await?;
        library.turn().await?;
        let state = db::query!("SELECT ai FROM editions WHERE id = {id}");
        state.scalar::<String>().await.map_err(Error::from)
    });
    assert_eq!(state.await?.as_deref(), Some("running"));
    Ok(())
}

#[tokio::test]
async fn as_many_films_as_allowed_start_once_no_check_waits() -> Test {
    let service = Service::start(|_, body| stalled(body)).await?;
    let mut library = Library::new(&service).await?;
    let mut films = vec![];
    for name in ["Harbor", "Moon", "Night Ferry", "Winter Wiring"] {
        films.push(library.film(name, 3_000).await?);
    }
    let check = Command::Check {
        editions: vec![films[0]],
        recheck: true,
    };
    assert!(library.send(check).await?.checking);
    library.turn().await?;
    assert_eq!(library.films.ids.len(), 0);
    library.send(Command::Cancel).await?;
    library.send(Command::StartAi).await?;
    library.turn().await?;
    assert_eq!(library.films.ids.len(), 1);
    // A higher number counts at once, without waiting for the first film.
    library.settings(true, 2)?;
    library.turn().await?;
    assert_eq!(library.films.ids.len(), 2);
    let catalog = library.send(Command::List).await?;
    let running = |id: &&i64| edition(&catalog, **id).ai == Some(AiTiming::Running);
    assert_eq!(films.iter().filter(running).count(), 2);
    library.settings(true, 1)?;
    library.turn().await?;
    assert_eq!(library.films.ids.len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_film_that_ended_without_a_result_waits_again_and_the_others_go_on() -> Test {
    let service = Service::start(|_, body| stalled(body)).await?;
    let mut library = Library::new(&service).await?;
    library.settings(true, 2)?;
    let ended = library.film("Harbor", 3_000).await?;
    let other = library.film("Moon", 3_000).await?;
    library.turn().await?;
    assert_eq!(library.films.ids.len(), 2);
    let need = |nothing| {
        let languages = Default::default();
        Command::Need(vec![(ended, crate::Needs { nothing, languages })])
    };
    library.send(need(true)).await?;
    tokio::time::timeout(Duration::from_secs(5), library.films.finished()).await?;
    library.turn().await?;
    let catalog = library.send(need(false)).await?;
    assert_eq!(edition(&catalog, ended).ai, Some(AiTiming::Waiting));
    assert_eq!(edition(&catalog, other).ai, Some(AiTiming::Running));
    Ok(())
}

#[tokio::test]
async fn a_film_paused_while_others_are_put_back_stays_paused() -> Test {
    let service = Service::start(|_, body| honest(body)).await?;
    let mut library = Library::new(&service).await?;
    let first = library.film("Harbor", 3_000).await?;
    let second = library.film("Moon", 3_000).await?;
    let app = library.app.clone();
    app.scope(async || {
        db::query!("UPDATE editions SET ai = 'running'")
            .update()
            .await?;
        // The pause comes after the look for ended films, between the two updates.
        db::query!(
            "CREATE TRIGGER pause AFTER UPDATE OF ai ON editions WHEN NEW.ai = 'waiting'
            BEGIN UPDATE editions SET ai = 'paused' WHERE ai = 'running'; END"
        )
        .statement()
        .await?;
        library.films.put_back().await
    })
    .await?;
    let catalog = library.send(Command::List).await?;
    assert_eq!(edition(&catalog, first).ai, Some(AiTiming::Waiting));
    assert_eq!(edition(&catalog, second).ai, Some(AiTiming::Paused));
    Ok(())
}

#[tokio::test]
async fn pausing_or_turning_it_off_drops_the_work_and_keeps_the_place() -> Test {
    let service = Service::start(|_, body| stalled(body)).await?;
    let mut library = Library::new(&service).await?;
    let id = library.film("Harbor", 3_000).await?;
    library.turn().await?;
    let paused = library.send(Command::Cancel).await?;
    assert_eq!(edition(&paused, id).ai, Some(AiTiming::Paused));
    assert!(paused.paused && !paused.active && !paused.wants_speech_model());
    let wait = Duration::from_secs(5);
    tokio::time::timeout(wait, library.films.finished()).await?;
    library.turn().await?;
    assert_eq!(library.films.ids.len(), 0);

    let open = edition(&paused, id).results.clone();
    let next = async |results: &[Outcome]| {
        let next = library.app.scope(async || next_in_line(results).await);
        next.await.map_err(Error::from)
    };
    assert_eq!(next(&open).await?, Some("paused"));
    assert_eq!(next(&[]).await?, None);

    let resumed = library.send(Command::Resume).await?;
    assert_eq!(next(&open).await?, Some("waiting"));
    assert_eq!(edition(&resumed, id).ai, Some(AiTiming::Waiting));
    assert!(resumed.wants_speech_model());
    library.turn().await?;
    assert_eq!(library.films.ids.len(), 1);
    library.settings(false, 1)?;
    tokio::time::timeout(wait, library.films.finished()).await?;
    library.turn().await?;
    let off = library.send(Command::List).await?;
    assert_eq!((edition(&off, id).ai, off.active), (None, false));
    assert_eq!(verdict(&off, id), Verdict::Review(Doubt::Timing));
    library.settings(true, 1)?;
    let on = library.send(Command::StartAi).await?;
    assert_eq!(edition(&on, id).ai, Some(AiTiming::Waiting));
    Ok(())
}

#[tokio::test]
async fn a_settled_language_is_left_alone_until_it_opens_again() -> Test {
    let service = Service::start(|_, body| honest(body)).await?;
    let mut library = Library::new(&service).await?;
    let id = library.film("Harbor", 3_000).await?;
    let question = |target| Question {
        edition: id,
        generation: 1,
        target: Some(target),
    };
    library
        .send(Command::Leave(vec![question(Target::English)]))
        .await?;
    let need = |english| {
        let mut needs = crate::Needs::default();
        needs.languages.insert(Target::French, english);
        Command::Need(vec![(id, needs)])
    };
    // French has the same open question, but the user does not want it.
    let catalog = library.send(need(false)).await?;
    let mut results = edition(&catalog, id).results.clone();
    results.push(Outcome {
        target: Target::French,
        ..results[0].clone()
    });
    let json = serde_json::to_string(&results)?;
    library
        .app
        .scope(async || {
            db::query!("UPDATE editions SET results = {json} WHERE id = {id}")
                .update()
                .await
        })
        .await
        .map_err(Error::from)?;
    let catalog = library.finish().await?;
    assert_eq!(edition(&catalog, id).ai, None);
    assert_eq!(service.requests().len(), 0);

    // English opens again and gets its result. French can still follow.
    library
        .send(Command::Reopen(vec![question(Target::English)]))
        .await?;
    let catalog = library.finish().await?;
    assert_eq!(verdict(&catalog, id), Verdict::Fix(Change::Matched));
    assert_eq!(edition(&catalog, id).ai, None);
    let catalog = library.send(need(true)).await?;
    assert_eq!(edition(&catalog, id).ai, Some(AiTiming::Waiting));
    Ok(())
}

#[tokio::test]
async fn leaving_another_language_as_it_is_outlives_the_result() -> Test {
    let service = Service::start(|_, body| honest(body)).await?;
    let mut library = Library::new(&service).await?;
    let id = library.film("Harbor", 3_000).await?;
    let french = Question {
        edition: id,
        generation: 1,
        target: Some(Target::French),
    };
    library.send(Command::Leave(vec![french])).await?;
    let catalog = library.finish().await?;
    assert_eq!(edition(&catalog, id).left, [Some(Target::French)]);
    Ok(())
}

#[tokio::test]
async fn changed_files_fail_before_anything_is_sent() -> Test {
    let service = Service::start(|_, body| honest(body)).await?;
    let mut library = Library::new(&service).await?;
    let id = library.film("Harbor", 3_000).await?;
    let subtitle = library.media.path().join("Harbor.en.srt");
    fs::write(subtitle, srt(&subtitles(9_000)[..20]))?;
    let catalog = library.finish().await?;
    assert_eq!(
        edition(&catalog, id).results[0].gaps,
        [Gap::Ai(STALE.into())]
    );
    assert_eq!(service.requests().len(), 1);

    // The same goes for lines that changed without a trace in the size and time.
    let mut library = Library::new(&service).await?;
    let id = library.film("Harbor", 3_000).await?;
    let subtitle = library.media.path().join("Harbor.en.srt");
    let time = fs::metadata(&subtitle)?.modified()?;
    fs::write(
        &subtitle,
        fs::read_to_string(&subtitle)?.replace("Words", "Notes"),
    )?;
    fs::File::open(&subtitle)?.set_modified(time)?;
    let catalog = library.finish().await?;
    assert_eq!(
        edition(&catalog, id).results[0].gaps,
        [Gap::Ai(STALE.into())]
    );
    assert_eq!(service.requests().len(), 2);

    // Some drives give their files new inode numbers whenever they are connected.
    let mut library = Library::new(&service).await?;
    let id = library.film("Harbor", 3_000).await?;
    for name in ["Harbor.mkv", "Harbor.en.srt"] {
        let file = library.media.path().join(name);
        let copy = library.media.path().join("copy");
        fs::copy(&file, &copy)?;
        fs::File::open(&copy)?.set_modified(fs::metadata(&file)?.modified()?)?;
        fs::rename(&copy, &file)?;
    }
    let catalog = library.finish().await?;
    assert_eq!(verdict(&catalog, id), Verdict::Fix(Change::Matched));
    Ok(())
}

#[tokio::test]
async fn films_on_a_missing_drive_keep_their_place() -> Test {
    let service = Service::start(|_, body| honest(body)).await?;
    let mut library = Library::new(&service).await?;
    let id = library.film("Harbor", 3_000).await?;
    let moon = library.film("Moon", 3_000).await?;
    let video = library.media.path().join("Harbor.mkv");
    let elsewhere = video.with_extension("elsewhere");
    fs::rename(&video, &elsewhere)?;
    let catalog = library.finish().await?;
    assert_eq!(edition(&catalog, id).ai, Some(AiTiming::Away));
    assert_eq!(verdict(&catalog, moon), Verdict::Fix(Change::Matched));
    assert!(catalog.away && !catalog.active);

    // It goes missing again after it has started.
    fs::rename(&elsewhere, &video)?;
    library.turn().await?;
    assert_eq!(library.films.ids.len(), 1);
    fs::rename(&video, &elsewhere)?;
    let catalog = library.finish().await?;
    assert_eq!(edition(&catalog, id).ai, Some(AiTiming::Away));
    fs::rename(&elsewhere, &video)?;
    let catalog = library.finish().await?;
    assert_eq!(verdict(&catalog, id), Verdict::Fix(Change::Matched));
    Ok(())
}

#[tokio::test]
async fn a_result_that_comes_after_a_scan_missed_the_video_is_not_stored() -> Test {
    let service = Service::start(|_, body| honest(body)).await?;
    let library = Library::new(&service).await?;
    let id = library.film("Harbor", 3_000).await?;
    let video = library.media.path().join("Harbor.mkv");
    let revision = Revision::capture(library.media.path(), &video, &inputs::current(&video)?)?;
    let scan = async || {
        db::query!(
            "UPDATE editions SET ai = 'running', unavailable = 1, revision = NULL WHERE id = {id}"
        )
        .update()
        .await?;
        execute(Command::List).await
    };
    let missed = library.app.scope(scan).await?;
    let film = Film {
        id,
        generation: edition(&missed, id).generation,
        video,
        targets: vec![],
    };
    let texts = || library.app.scope(async || inspect(id).await);
    let before = texts().await?;
    let late = async || store(&film, &[], b"[]", &revision, None).await;
    assert!(library.app.scope(late).await.is_ok());
    assert_eq!(library.send(Command::List).await?, missed);
    assert_eq!(texts().await?, before);
    Ok(())
}

#[tokio::test]
async fn a_film_stops_asking_once_another_was_turned_away() -> Test {
    let service = Service::start(|_, body| match body.contains("L1 | 0:23.0") {
        true => refusal("429 Too Many", "credit_balance_exhausted"),
        false => stalled(body),
    })
    .await?;
    let mut library = Library::new(&service).await?;
    library.settings(true, 2)?;
    let films = [
        library.film("Harbor", 3_000).await?,
        library.film("Moon", 9_000).await?,
    ];
    let catalog = library.finish().await?;
    assert_eq!(catalog.ai_stopped, Some(Outage::NoCredit.to_string()));
    for id in films {
        assert_eq!(edition(&catalog, id).ai, Some(AiTiming::Waiting));
    }
    let asked = service.requests().len();
    assert!(asked <= 3, "asked {asked} times");
    Ok(())
}

#[tokio::test]
async fn a_new_launch_asks_nothing_until_the_user_tries_again() -> Test {
    for outage in [
        Outage::Access,
        Outage::NoCredit,
        Outage::Busy,
        Outage::Offline,
    ] {
        let service = Service::start(|_, body| honest(body)).await?;
        let mut library = Library::new(&service).await?;
        library.film("Harbor", 3_000).await?;
        library.app.scope(async || stop(outage).await).await?;
        let launch = supervise(library.app.clone(), library.lane.clone(), Arc::default());
        assert!(
            tokio::time::timeout(Duration::from_millis(200), launch)
                .await
                .is_err()
        );
        assert_eq!(service.requests().len(), 0, "{outage}");
        let catalog = library.send(Command::List).await?;
        assert_eq!(catalog.ai_stopped, Some(outage.to_string()));

        library.send(Command::StartAi).await?;
        library.turn().await?;
        assert_eq!(service.requests().len(), 1, "{outage}");
    }
    Ok(())
}

#[tokio::test]
async fn a_download_is_retimed_or_copied_with_the_lines_that_were_checked() -> Test {
    use crate::services::{Outcome as Found, Report, Source, Track};
    for (late, change) in [(3_000, Change::Matched), (400, Change::Copy)] {
        let service = Service::start(|_, body| honest(body)).await?;
        let mut library = Library::new(&service).await?;
        let id = library.film("Harbor", 9_000).await?;
        let video = library.media.path().join("Harbor.mkv");
        let text = srt(&subtitles(late));
        let mut report = Report::default();
        let track = Track {
            id: "734".into(),
            language: "en".into(),
            extension: "srt".into(),
            bilingual: false,
            language_conflict: false,
            text: text.clone(),
        };
        report.record(Source::SubDl, "en", Ok(Found::Track(track)));
        // The local file has the wrong words, so the download is next.
        let mut previews = library.previews(id).await?;
        for line in &mut previews[0].cues {
            line.text = "Something else entirely.".into();
        }
        fs::write(video.with_extension("en.srt"), srt(&previews[0].cues))?;
        previews.push(Preview {
            source: "SubDL · en #734".into(),
            origin: Provenance::checked(crate::Origin::Download(0), "x.srt".into(), &report),
            cues: subtitles(late),
            ..previews[0].clone()
        });
        let catalog = library.send(Command::List).await?;
        let mut results = edition(&catalog, id).results.clone();
        results[0].untimed = [0, 1].map(|file| Untimed { file, guess: false }).into();
        results[0].downloaded = true;
        library
            .app
            .scope(async || library.checked(&video, &previews, &results).await)
            .await?;

        let catalog = library.finish().await?;
        let film = edition(&catalog, id);
        let result = &film.results[0];
        assert_eq!(
            (result.verdict, &result.files[..]),
            (Verdict::Fix(change), &[1][..])
        );
        assert!(result.ai && result.downloaded);
        let fix = crate::Fix {
            approval: film.approval(1).ok_or("no approval")?,
            target: Target::English,
            save: Save::Export,
            shift_ms: 0,
        };
        let saved = library.send(Command::Publish(vec![fix])).await?;
        let copy = &edition(&saved, id).publications[0];
        let expected = match change {
            Change::Copy => text,
            _ => srt(&subtitles(0)),
        };
        assert_eq!(fs::read_to_string(&copy.path)?, expected);
    }
    Ok(())
}

#[tokio::test]
async fn a_new_check_only_asks_about_what_changed() -> Test {
    let service = Service::start(|_, body| honest(body)).await?;
    let mut library = Library::new(&service).await?;
    let id = library.film("Harbor", 3_000).await?;
    let video = library.media.path().join("Harbor.mkv");
    let mut previews = library.previews(id).await?;
    let catalog = library.send(Command::List).await?;
    let checked = edition(&catalog, id).results.clone();

    let catalog = library.finish().await?;
    let results = edition(&catalog, id).results.clone();
    let cues = library.previews(id).await?[0].cues.clone();
    assert_eq!(results[0].verdict, Verdict::Fix(Change::Matched));
    let asked = service.requests().len();
    let app = library.app.clone();
    app.scope(async || library.checked(&video, &previews, &checked).await)
        .await?;
    let catalog = library.finish().await?;
    assert_eq!(edition(&catalog, id).results, results);
    assert_eq!(library.previews(id).await?[0].cues, cues);
    assert_eq!(service.requests().len(), asked);

    previews[0].cues[7].text = "Another line.".into();
    fs::write(video.with_extension("en.srt"), srt(&previews[0].cues))?;
    app.scope(async || library.checked(&video, &previews, &checked).await)
        .await?;
    library.finish().await?;
    assert_eq!(service.requests().len(), asked + 1);
    Ok(())
}

#[tokio::test]
async fn only_asking_again_forgets_the_answers() -> Test {
    let service = Service::start(|_, body| honest(body)).await?;
    let mut library = Library::new(&service).await?;
    let id = library.film("Harbor", 3_000).await?;
    let video = library.media.path().join("Harbor.mkv");
    let previews = library.previews(id).await?;
    let catalog = library.send(Command::List).await?;
    let checked = edition(&catalog, id).results.clone();
    let results = edition(&library.finish().await?, id).results.clone();
    let (editions, app) = (vec![id], library.app.clone());
    // The first question tries the key.
    let questions = service.requests().len() - 1;

    let recheck = Command::Check {
        editions: editions.clone(),
        recheck: true,
    };
    for (command, asked) in [(recheck, 0), (Command::AskAgain(editions), questions)] {
        let before = service.requests().len();
        let old = Film {
            id,
            generation: edition(&library.send(Command::List).await?, id).generation,
            video: video.clone(),
            targets: vec![],
        };
        let kept = app
            .scope(async || {
                let row = db::query!("SELECT answers FROM transcripts WHERE edition_id = {id}");
                Ok::<_, Error>(row.scalar::<Vec<u8>>().await?)
            })
            .await?;
        let kept: Answers = serde_json::from_slice(&kept.ok_or("nothing was kept")?)?;
        assert!(library.send(command).await?.checking);
        app.scope(async || {
            // A film that was still running stores its answers too late.
            keep(&old, &kept).await?;
            // The words are kept in any case.
            let words =
                db::query!("SELECT answers IS NOT NULL FROM transcripts WHERE edition_id = {id}");
            assert_eq!(words.scalar::<bool>().await?, Some(asked == 0));
            library.checked(&video, &previews, &checked).await
        })
        .await?;
        let catalog = library.finish().await?;
        assert_eq!(edition(&catalog, id).results, results);
        assert_eq!(service.requests().len(), before + asked);
    }
    Ok(())
}
