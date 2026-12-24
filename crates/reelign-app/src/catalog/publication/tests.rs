mod combined;
mod downloads;
mod encoding;
mod evaluation;
mod plex_refresh;
use crate::export::time;

use super::*;
use crate::{
    Command, EditionState, Line, boot,
    catalog::{execute, inspect},
};
use std::{fs::File, os::unix::fs::PermissionsExt};

const ORIGINAL: &str = "\u{feff}7\r\n00:00:02,000 --> 00:00:03,000\r\n<i>Keep me</i>\r\n你好\r\n";
const RETIMED: &str = "1\n00:00:01,000 --> 00:00:02,000\n<i>Keep me</i>\n你好\n\n";

struct Fixture {
    root: tempfile::TempDir,
    video: PathBuf,
    source: PathBuf,
    output: PathBuf,
    edition: i64,
    folder: i64,
}

impl Fixture {
    async fn new() -> Result<Self, Error> {
        Self::in_root(tempfile::tempdir()?).await
    }

    async fn in_root(root: tempfile::TempDir) -> Result<Self, Error> {
        let video = root.path().join("Film (2025).mkv");
        let source = root.path().join("Subs/Film (2025).en.srt");
        let output = video.with_extension("en.srt");
        fs::create_dir(root.path().join("Subs"))?;
        fs::write(&video, b"video")?;
        fs::write(&source, ORIGINAL)?;
        let catalog = execute(Command::Add(vec![root.path().into()])).await?;
        let item = &catalog.items[0].editions[0];
        Ok(Self {
            root,
            video,
            source,
            output,
            edition: item.id,
            folder: item.root_id,
        })
    }

    fn rename(&mut self, language: &str, bytes: &[u8]) -> io::Result<()> {
        let name = format!("Film (2025).{language}.srt");
        let path = self.source.with_file_name(name);
        fs::rename(&self.source, &path)?;
        fs::write(&path, bytes)?;
        self.source = path;
        Ok(())
    }

    fn preview(&self, proposal: Proposal) -> Preview {
        Preview {
            online: false,
            source: self.source.display().to_string(),
            detail: "fixture".into(),
            proposal,
            origin: self.source.clone().into(),
            approval: None,
            cues: vec![Line {
                original: 2000..3000,
                proposed: Some(
                    if matches!(proposal, Proposal::Unchanged | Proposal::Encoded) {
                        2000..3000
                    } else {
                        1000..2000
                    },
                ),
                text: "<i>Keep me</i>\n你好".into(),
            }],
        }
    }

    async fn check(&self, candidates: &[Preview]) -> Result<Vec<Preview>, Error> {
        let id = self.edition;
        let files = inputs::current(&self.video)?;
        let previews = serde_json::to_vec(candidates)?;
        let mut revision = Revision::capture(self.root.path(), &self.video, &files)?;
        if candidates
            .iter()
            .any(|p| matches!(p.origin, Provenance::Download(_)))
        {
            let lookup = crate::services::Lookup::from_title("Film (2025)", None)
                .ok_or(Error::Invalid("Missing film identity"))?;
            revision.download_digest = Some(download_digest(&lookup, &previews, None)?);
        }
        let revision = serde_json::to_string(&revision)?;
        db::query!("UPDATE editions SET state='done',generation=generation+1,revision={revision},previews={previews} WHERE id={id}")
            .update().await?;
        Ok(inspect(id).await?.files)
    }

    async fn approve(&self, proposal: Proposal) -> Result<Approval, Error> {
        self.check(&[self.preview(proposal)]).await?[0]
            .approval
            .ok_or(Error::Invalid("Expected an actionable preview"))
    }
}

fn reviewed(approval: Approval) -> Fix {
    Fix {
        approval,
        target: Target::English,
        save: Save::BesideVideo,
        shift_ms: 0,
    }
}

fn save(approval: Approval) -> Command {
    Command::Publish(vec![reviewed(approval)])
}

#[tokio::test]
async fn reviewed_replacement_restores_exact_backup_and_rescan_is_idempotent() -> Result<(), Error>
{
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let first = f.approve(Proposal::Unchanged).await?;
        let saved = execute(save(first)).await?;
        assert_eq!(saved.items[0].editions[0].state, EditionState::Checked);
        let original = &saved.items[0].editions[0].publications[0];
        assert_eq!(original.state, SaveState::Saved);
        assert_eq!(original.path, f.output);
        assert_eq!(fs::read_to_string(&f.output)?, ORIGINAL);
        assert_eq!(execute(Command::Rescan(f.folder)).await?, saved);
        assert_eq!(execute(save(first)).await?, saved);
        let next = f.approve(Proposal::Offset).await?;
        assert!(execute(save(first)).await.is_err());
        assert!(execute(save(next)).await.is_err());
        assert_eq!(fs::read_to_string(&f.output)?, ORIGINAL);
        let replaced = execute(Command::Publish(vec![Fix {
            approval: next,
            target: Target::English,
            save: Save::Replace(original.id),
            shift_ms: 0,
        }]))
        .await?;
        let new = &replaced.items[0].editions[0].publications[0];
        assert_eq!(fs::read_to_string(&f.output)?, RETIMED);
        let backup = Record::get(new.id).await?.hidden("backup");
        assert_eq!(fs::read_to_string(f.root.path().join(backup))?, ORIGINAL);
        execute(Command::Undo(vec![new.id])).await?;
        assert_eq!(fs::read_to_string(&f.output)?, ORIGINAL);
        execute(Command::Undo(vec![original.id])).await?;
        execute(Command::Undo(vec![original.id])).await?;
        assert!(!f.output.exists());
        assert_eq!(fs::read_to_string(&f.source)?, ORIGINAL);
        assert_eq!(fs::read(&f.video)?, b"video");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn read_only_media_retains_a_verified_local_export() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let approval = f.approve(Proposal::Offset).await?;
        fs::set_permissions(f.root.path(), fs::Permissions::from_mode(0o555))?;
        let result = execute(save(approval)).await?;
        let retry = execute(save(approval)).await;
        fs::set_permissions(f.root.path(), fs::Permissions::from_mode(0o700))?;
        let catalog = retry?;
        assert_eq!(catalog, result);
        let edition = &catalog.items[0].editions[0];
        assert_eq!(edition.state, EditionState::Checked);
        let local = &edition.publications[0];
        assert_eq!(local.state, SaveState::Exported);
        assert!(local.path.starts_with(data.path()));
        assert_eq!(fs::read_to_string(&local.path)?, RETIMED);
        assert!(!f.output.exists());
        let undone = execute(Command::Undo(vec![local.id])).await?;
        assert_eq!(
            undone.items[0].editions[0].publications[0].state,
            SaveState::Undone
        );
        assert!(undone.items[0].editions[0].publications[0].detail.is_none());
        assert!(!local.path.exists());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn stale_jobs_edits_and_disconnected_media_never_authorize_a_write() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let approval = f.approve(Proposal::Offset).await?;
        let offline = data.path().join("offline");
        fs::rename(f.root.path(), &offline)?;
        assert!(execute(save(approval)).await.is_err());
        fs::rename(&offline, f.root.path())?;
        let modified = f.source.metadata()?.modified()?;
        fs::write(&f.source, ORIGINAL.replace("Keep", "Edit"))?;
        File::open(&f.source)?.set_modified(modified)?;
        let error = execute(save(approval)).await.err().map(|e| e.to_string());
        assert!(error.is_some_and(|e| e.starts_with("The files changed since the last check.")));
        fs::write(&f.source, ORIGINAL)?;
        let current = f.approve(Proposal::Offset).await?;
        let plan = Plan::load(reviewed(current), None).await?;
        let mut record = plan.intent(Save::BesideVideo, None).await?;
        execute(Command::Check {
            editions: vec![f.edition],
            recheck: true,
        })
        .await?;
        execute(Command::Cancel).await?;
        assert!(install(&plan, &mut record).await.is_err());
        execute(Command::Recover(record.id)).await?;
        assert!(!f.output.exists());
        assert!(execute(save(current)).await.is_err());
        assert_eq!(fs::read_dir(f.root.path())?.count(), 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn edited_substituted_and_preexisting_outputs_stay_intact() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        fs::write(&f.output, RETIMED)?;
        let approval = f.approve(Proposal::Offset).await?;
        let state = |catalog: &crate::Catalog| catalog.items[0].editions[0].publications[0].state;
        let exported = execute(save(approval)).await?;
        assert_eq!(state(&exported), SaveState::Exported);
        assert_eq!(fs::read_to_string(&f.output)?, RETIMED);
        fs::remove_file(&f.output)?;
        let approval = f.approve(Proposal::Offset).await?;
        std::os::unix::fs::symlink(&f.source, &f.output)?;
        execute(save(approval)).await?;
        assert_eq!(fs::read_to_string(&f.source)?, ORIGINAL);
        fs::remove_file(&f.output)?;
        let saved = execute(save(approval)).await?;
        let id = saved.items[0].editions[0].publications[0].id;
        fs::write(&f.output, "user edit")?;
        assert!(execute(save(approval)).await.is_err());
        let refused = execute(Command::Undo(vec![id])).await;
        assert!(matches!(refused, Err(Error::Invalid(files::CHANGED))));
        let refreshed = execute(Command::List).await?;
        assert_eq!(
            refreshed.items[0].editions[0].publications[0].state,
            SaveState::Unverified
        );
        assert_eq!(fs::read_to_string(&f.output)?, "user edit");
        fs::remove_file(&f.output)?;
        fs::write(&f.output, RETIMED)?;
        assert!(matches!(
            execute(Command::Undo(vec![id])).await,
            Err(Error::Invalid(files::CHANGED))
        ));
        assert_eq!(fs::read_to_string(&f.output)?, RETIMED);
        assert_eq!(fs::read_to_string(&f.source)?, ORIGINAL);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn interrupted_writes_survive_forget_and_do_not_prevent_local_export() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let approval = f.approve(Proposal::Offset).await?;
        let plan = Plan::load(reviewed(approval), None).await?;
        let export = plan.intent(Save::Export, None).await?;
        execute(Command::Recover(export.id)).await?;
        assert_eq!(Record::get(export.id).await?.state, "blocked");
        let record = plan.intent(Save::BesideVideo, None).await?;
        let id = record.id;
        let dir = record.dir()?;
        let identity = dir.stage(&record, &plan.bytes)?;
        db::query!("UPDATE publications SET identity={identity} WHERE id={id}")
            .update()
            .await?;
        dir.move_new(record.hidden("stage").as_ref(), record.name()?)?;
        fs::write(&f.output, "user edit after interruption")?;
        assert!(execute(Command::Forget(f.folder)).await.is_err());
        assert_eq!(Record::get(id).await?.state, "writing");
        execute(Command::Recover(id)).await?;
        assert_eq!(Record::get(id).await?.state, "blocked");
        let catalog = execute(Command::Publish(vec![Fix {
            approval,
            target: Target::English,
            save: Save::Export,
            shift_ms: 0,
        }]))
        .await?;
        let export = &catalog.items[0].editions[0].publications[0];
        assert_eq!(export.state, SaveState::Exported);
        assert_eq!(fs::read_to_string(&export.path)?, RETIMED);
        assert_eq!(
            fs::read_to_string(&f.output)?,
            "user edit after interruption"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn restart_recognizes_its_rename_but_never_adopts_equal_user_bytes() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    let (f, approval, id) = app
        .scope(async || {
            let f = Fixture::new().await?;
            let approval = f.approve(Proposal::Offset).await?;
            let plan = Plan::load(reviewed(approval), None).await?;
            let orphan = plan.intent(Save::BesideVideo, None).await?;
            fs::write(&f.output, RETIMED)?;
            execute(Command::Recover(orphan.id)).await?;
            assert!(execute(Command::Undo(vec![orphan.id])).await.is_err());
            assert_eq!(fs::read_to_string(&f.output)?, RETIMED);
            fs::remove_file(&f.output)?;
            let record = plan.intent(Save::BesideVideo, None).await?;
            let id = record.id;
            let dir = record.dir()?;
            let identity = dir.stage(&record, &plan.bytes)?;
            db::query!("UPDATE publications SET identity={identity} WHERE id={id}")
                .update()
                .await?;
            dir.move_new(record.hidden("stage").as_ref(), record.name()?)?;
            Ok::<_, Error>((f, approval, id))
        })
        .await?;
    drop(app);
    let reboot = boot(data.path().into()).await?;
    reboot
        .scope(async || {
            let catalog = execute(save(approval)).await?;
            let pubs = &catalog.items[0].editions[0].publications;
            assert_eq!(pubs.len(), 1);
            assert_eq!((pubs[0].id, pubs[0].state), (id, SaveState::Saved));
            assert_eq!(fs::read_to_string(&f.output)?, RETIMED);
            execute(Command::Undo(vec![id])).await?;
            assert!(!f.output.exists());
            Ok(())
        })
        .await
}

#[tokio::test]
async fn refresh_failure_retries_only_the_verified_item_after_restart() -> Result<(), Error> {
    use crate::catalog::execute_with;
    use std::{os::unix::fs::MetadataExt, pin::Pin, sync::Mutex};

    struct Server {
        video: PathBuf,
        item: refresh::Item,
        calls: Mutex<Vec<u64>>,
    }
    impl Plex for Server {
        fn verify<'a>(
            &'a self,
            video: &'a Path,
            item: &'a refresh::Item,
        ) -> Pin<Box<dyn Future<Output = Result<(), ()>> + Send + 'a>> {
            Box::pin(async move {
                (video == self.video && *item == self.item)
                    .then_some(())
                    .ok_or(())
            })
        }
        fn refresh(&self, key: u64) -> Pin<Box<dyn Future<Output = Result<(), ()>> + Send + '_>> {
            Box::pin(async move {
                assert!(self.video.with_extension("en.srt").is_file());
                let mut calls = self.calls.lock().map_err(|_| ())?;
                calls.push(key);
                if calls.len() == 1 { Err(()) } else { Ok(()) }
            })
        }
    }
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    let (f, mut server, id) = app
        .scope(async || {
            let f = Fixture::new().await?;
            let approval = f.approve(Proposal::Offset).await?;
            let server = Server {
                video: f.video.clone(),
                item: refresh::Item {
                    server: "local double".into(),
                    remote: "/mapped/Film (2025).mkv".into(),
                    section: 7,
                    id: crate::services::plex::PartId {
                        rating_key: 741,
                        media: 52,
                        part: 95,
                    },
                    series_key: None,
                    edition_title: None,
                    lookup: crate::services::Lookup {
                        title: "Film".into(),
                        year: Some(2025),
                        episode: None,
                    },
                },
                calls: Mutex::default(),
            };
            let edition = f.edition;
            let item = serde_json::to_string(&server.item)?;
            db::query!("UPDATE editions SET plex_edition={item} WHERE id={edition}")
                .update()
                .await?;
            let catalog = execute_with(save(approval), Some(&server)).await?;
            let saved = &catalog.items[0].editions[0].publications[0];
            assert!(saved.needs_refresh);
            assert_eq!(saved.state, SaveState::Saved);
            Ok::<_, Error>((f, server, saved.id))
        })
        .await?;
    let before = f.output.metadata()?;
    drop(app);
    let reboot = boot(data.path().into()).await?;
    reboot
        .scope(async || {
            let verified = server.item.clone();
            for change in 0..7 {
                match change {
                    0 => server.item.id.part += 1,
                    1 => server.item.id.media += 1,
                    2 => server.item.id.rating_key += 1,
                    3 => server.item.server = "unrelated".into(),
                    4 => server.item.section += 1,
                    5 => server.item.lookup.year = Some(2024),
                    _ => server.item.lookup.episode = Some((1, 2)),
                }
                assert!(
                    execute_with(Command::RetryRefresh(id), Some(&server))
                        .await
                        .is_err()
                );
                server.item = verified.clone();
            }
            fs::write(&f.source, ORIGINAL.replace("Keep", "Edit"))?;
            let catalog = execute_with(Command::RetryRefresh(id), Some(&server)).await?;
            assert!(!catalog.items[0].editions[0].publications[0].needs_refresh);
            assert!(
                execute_with(Command::RetryRefresh(id), Some(&server))
                    .await
                    .is_err()
            );
            let after = f.output.metadata()?;
            assert_eq!(
                (before.ino(), before.modified()?),
                (after.ino(), after.modified()?)
            );
            assert_eq!(
                server
                    .calls
                    .into_inner()
                    .map_err(|_| Error::Invalid("Calls"))?,
                [741, 741]
            );
            Ok(())
        })
        .await
}

#[tokio::test]
async fn interruption_after_backup_or_halfway_through_undo_restores_the_prior_version()
-> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    let (f, id, replace) = app
        .scope(async || {
            let f = Fixture::new().await?;
            let catalog = execute(save(f.approve(Proposal::Unchanged).await?)).await?;
            let old = Record::get(catalog.items[0].editions[0].publications[0].id).await?;
            let approval = f.approve(Proposal::Offset).await?;
            let plan = Plan::load(reviewed(approval), None).await?;
            let save = Save::Replace(old.id);
            let record = plan.intent(save, None).await?;
            let dir = record.dir()?;
            let identity = dir.stage(&record, &plan.bytes)?;
            let id = record.id;
            db::query!("UPDATE publications SET identity={identity} WHERE id={id}")
                .update()
                .await?;
            dir.move_owned(&old, old.name()?, record.hidden("backup").as_ref())?;
            assert!(!f.output.exists());
            Ok::<_, Error>((
                f,
                id,
                Command::Publish(vec![Fix {
                    approval,
                    target: Target::English,
                    save,
                    shift_ms: 0,
                }]),
            ))
        })
        .await?;
    drop(app);
    let reboot = boot(data.path().into()).await?;
    let new_id = reboot
        .scope(async || {
            let pending = Record::get(id).await?;
            let previous = pending
                .previous
                .ok_or(Error::Invalid("Missing previous version"))?;
            assert!(execute(Command::Undo(vec![previous])).await.is_err());
            assert_eq!(Record::get(previous).await?.state, "saved");
            assert_eq!(Record::get(id).await?.state, "writing");
            execute(Command::Recover(id)).await?;
            assert_eq!(fs::read_to_string(&f.output)?, ORIGINAL);
            let saved = execute(replace).await?;
            let new_id = saved.items[0].editions[0].publications[0].id;
            assert_eq!(fs::read_to_string(&f.output)?, RETIMED);
            let record = Record::get(new_id).await?;
            db::query!("UPDATE publications SET state='undoing' WHERE id={new_id}")
                .update()
                .await?;
            record
                .dir()?
                .move_owned(&record, record.name()?, record.hidden("undo").as_ref())?;
            Ok::<_, Error>(new_id)
        })
        .await?;
    drop(reboot);
    let booted = boot(data.path().into()).await?;
    booted
        .scope(async || {
            execute(Command::Recover(new_id)).await?;
            assert_eq!(fs::read_to_string(&f.output)?, ORIGINAL);
            assert_eq!(fs::read_dir(f.root.path())?.count(), 3);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn racing_destination_and_tampered_stage_never_replace_another_file() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let plan = Plan::load(reviewed(f.approve(Proposal::Offset).await?), None).await?;
        let mut record = plan.intent(Save::BesideVideo, None).await?;
        let dir = record.dir()?;
        record.identity = Some(dir.stage(&record, &plan.bytes)?);
        let temp = record.hidden("stage");
        fs::write(&f.output, "created during stage")?;
        let err = dir
            .move_owned(&record, temp.as_ref(), record.name()?)
            .err()
            .ok_or(Error::Invalid("Allowed competing writer"))?;
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&f.output)?, "created during stage");
        fs::remove_file(&f.output)?;
        fs::write(f.root.path().join(&temp), "wrong staged bytes")?;
        assert!(
            dir.move_owned(&record, temp.as_ref(), record.name()?)
                .is_err()
        );
        assert!(!f.output.exists());
        assert_eq!(fs::read_to_string(&f.source)?, ORIGINAL);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn two_targets_that_map_to_zh_require_a_separate_export() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let mut f = Fixture::new().await?;
        // Two characters could be Simplified or Traditional.
        let short = |text: &str| {
            text.replace("<i>Keep me</i>\r\n", "")
                .replace("<i>Keep me</i>\n", "")
        };
        f.rename("zh", short(ORIGINAL).as_bytes())?;
        execute(Command::Targets(vec![
            Target::Simplified,
            Target::Traditional,
        ]))
        .await?;
        let mut preview = f.preview(Proposal::Offset);
        preview.cues[0].text = "你好".into();
        let approval = f.check(&[preview]).await?[0].approval;
        let approval = approval.ok_or(Error::Invalid("Expected an actionable preview"))?;
        let choose = |target, save| {
            Command::Publish(vec![Fix {
                approval,
                target,
                save,
                shift_ms: 0,
            }])
        };
        execute(choose(Target::Simplified, Save::BesideVideo)).await?;
        let dest = f.video.with_extension("zh.srt");
        // Both use the name `.zh.srt`, so the second copy goes to the exports folder.
        let exports = execute(choose(Target::Traditional, Save::BesideVideo)).await?;
        let local = &exports.items[0].editions[0].publications[0];
        assert_eq!(local.state, SaveState::Exported);
        assert_ne!(local.path, dest);
        let name = local.path.file_name().and_then(OsStr::to_str);
        assert!(name.is_some_and(|n| n.starts_with("Film (2025) ") && n.ends_with(".zh.srt")));
        assert_eq!(fs::read_to_string(&local.path)?, short(RETIMED));
        assert_eq!(fs::read_to_string(dest)?, short(RETIMED));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn deleted_copies_can_be_recreated_or_undone_without_losing_a_backup() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let first = f.approve(Proposal::Unchanged).await?;
        let saved = execute(save(first)).await?;
        let id = saved.items[0].editions[0].publications[0].id;
        fs::remove_file(&f.output)?;
        let recreated = execute(Command::Publish(vec![Fix {
            approval: first,
            target: Target::English,
            save: Save::Replace(id),
            shift_ms: 0,
        }]))
        .await?;
        let recreated = recreated.items[0].editions[0].publications[0].id;
        assert_ne!(id, recreated);
        assert_eq!(fs::read_to_string(&f.output)?, ORIGINAL);
        let next = f.approve(Proposal::Offset).await?;
        let replacement = execute(Command::Publish(vec![Fix {
            approval: next,
            target: Target::English,
            save: Save::Replace(recreated),
            shift_ms: 0,
        }]))
        .await?;
        let replacement = replacement.items[0].editions[0].publications[0].id;
        fs::remove_file(&f.output)?;
        assert!(execute(save(next)).await.is_err());
        execute(Command::Undo(vec![replacement])).await?;
        assert_eq!(fs::read_to_string(&f.output)?, ORIGINAL);
        fs::remove_file(&f.output)?;
        execute(Command::Undo(vec![recreated])).await?;
        assert!(!f.output.exists());
        execute(save(next)).await?;
        assert_eq!(fs::read_to_string(&f.output)?, RETIMED);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_adjusted_save_moves_every_line_and_rejects_times_before_the_start() -> Result<(), Error>
{
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let approval = f.approve(Proposal::Unchanged).await?;
        let adjust = |shift_ms| {
            Command::Publish(vec![Fix {
                shift_ms,
                ..reviewed(approval)
            }])
        };
        assert!(execute(adjust(-2_001)).await.is_err());
        assert!(!f.output.exists());
        execute(adjust(-1_000)).await?;
        assert_eq!(fs::read_to_string(&f.output)?, RETIMED);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_copy_deleted_outside_the_app_reopens_its_title_on_the_next_scan() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        execute(save(f.approve(Proposal::Offset).await?)).await?;
        let state = async || {
            let catalog = execute(Command::Rescan(f.folder)).await?;
            Ok::<_, Error>(catalog.items[0].editions[0].publications[0].state)
        };
        assert_eq!(state().await?, SaveState::Saved);
        fs::remove_file(&f.output)?;
        assert_eq!(state().await?, SaveState::Undone);

        let approval = f.approve(Proposal::Offset).await?;
        let export = Fix {
            save: Save::Export,
            ..reviewed(approval)
        };
        let exported = execute(Command::Publish(vec![export])).await?;
        fs::remove_file(&exported.items[0].editions[0].publications[0].path)?;
        assert_eq!(state().await?, SaveState::Undone);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_scan_during_an_interrupted_replacement_keeps_the_backup_recoverable() -> Result<(), Error>
{
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let saved = execute(save(f.approve(Proposal::Unchanged).await?)).await?;
        let old = saved.items[0].editions[0].publications[0].id;
        let next = Fix {
            save: Save::Replace(old),
            ..reviewed(f.approve(Proposal::Offset).await?)
        };
        // Stop right after the old copy moved out of the way.
        let plan = Plan::load(next, None).await?;
        let record = plan.intent(next.save, None).await?;
        let backup = record.hidden("backup");
        let name = f.output.file_name().ok_or(Error::Invalid("no name"))?;
        record
            .dir()?
            .move_owned(&Record::get(old).await?, name, backup.as_ref())?;
        execute(Command::Rescan(f.folder)).await?;
        execute(Command::Recover(record.id)).await?;
        assert_eq!(fs::read_to_string(&f.output)?, ORIGINAL);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_failed_save_leaves_the_rest_of_the_batch_in_place() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let good = f.approve(Proposal::Offset).await?;
        let stale = Approval {
            generation: good.generation - 1,
            ..good
        };
        let batch = Command::Publish(vec![reviewed(stale), reviewed(good)]);
        let error = execute(batch).await.err().map(|e| e.to_string());
        assert!(error.is_some_and(|e| e.starts_with("1 of 2 failed.")));
        assert_eq!(fs::read_to_string(&f.output)?, RETIMED);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_result_left_as_is_stays_settled_until_the_next_check() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let id = f.edition;
        let missing = serde_json::to_string(&[crate::Outcome {
            target: Target::English,
            verdict: crate::Verdict::Missing,
            files: vec![],
            name_taken: false,
            downloaded: false,
            gaps: vec![],
            guess: false,
            untimed: vec![],
            ai: false,
            detail: String::new(),
        }])?;
        f.approve(Proposal::Offset).await?;
        db::query!("UPDATE editions SET results = {missing} WHERE id = {id}")
            .update()
            .await?;
        let open = async |command| {
            let catalog = execute(command).await?;
            Ok::<_, Error>(catalog.items[0].editions[0].problems().count())
        };
        let catalog = execute(Command::List).await?;
        let question = catalog.items[0].editions[0].question(Some(Target::English));
        assert_eq!(open(Command::List).await?, 1);
        assert_eq!(open(Command::Leave(vec![question])).await?, 0);
        assert_eq!(open(Command::Reopen(vec![question])).await?, 1);
        execute(Command::Leave(vec![question])).await?;
        f.approve(Proposal::Offset).await?;
        assert_eq!(open(Command::List).await?, 1);
        // The old answer can neither settle nor reopen the new check.
        assert_eq!(open(Command::Leave(vec![question])).await?, 1);
        let current =
            execute(Command::List).await?.items[0].editions[0].question(Some(Target::English));
        assert_eq!(open(Command::Leave(vec![current])).await?, 0);
        assert_eq!(open(Command::Reopen(vec![question])).await?, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_saved_copy_the_user_edited_can_be_left_as_it_is() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let approval = f.approve(Proposal::Offset).await?;
        let saved = execute(save(approval)).await?;
        let id = saved.items[0].editions[0].publications[0].id;
        fs::write(&f.output, "my own words")?;
        assert!(execute(Command::Undo(vec![id])).await.is_err());
        let edition = execute(Command::List).await?.items[0].editions[0].clone();
        assert_eq!(
            edition.problems().next(),
            Some(crate::Problem::Unconfirmed(id))
        );
        let left = execute(Command::Leave(vec![edition.question(None)])).await?;
        assert_eq!(left.items[0].editions[0].problems().count(), 0);
        assert_eq!(fs::read_to_string(&f.output)?, "my own words");
        // An interrupted save still needs a look.
        db::query!("UPDATE publications SET state = 'writing' WHERE id = {id}")
            .update()
            .await?;
        let edition = execute(Command::List).await?.items[0].editions[0].clone();
        assert_eq!(edition.problems().count(), 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_answer_about_needing_subtitles_outlives_the_check() -> Result<(), Error> {
    use Target::{English, French, Japanese};
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let id = f.edition;
        let need = |nothing, languages: &[(Target, bool)]| {
            let languages = languages.iter().copied().collect();
            Command::Need(vec![(id, crate::Needs { nothing, languages })])
        };
        // Problems left, and whether the file is skipped.
        let run = async |command| {
            let edition = execute(command).await?.items[0].editions[0].clone();
            Ok::<_, Error>((edition.problems().count(), edition.skipped))
        };
        let missing = async |targets: &[Target]| {
            let outcome = |&target: &Target| crate::Outcome {
                target,
                verdict: crate::Verdict::Missing,
                files: vec![],
                name_taken: false,
                downloaded: false,
                gaps: vec![],
                guess: false,
                untimed: vec![],
                ai: false,
                detail: String::new(),
            };
            let results = targets.iter().map(outcome).collect::<Vec<_>>();
            let results = serde_json::to_string(&results)?;
            f.approve(Proposal::Offset).await?;
            db::query!("UPDATE editions SET results = {results} WHERE id = {id}")
                .update()
                .await?;
            Ok::<_, Error>(())
        };
        missing(&[English]).await?;
        assert_eq!(run(Command::List).await?, (1, false));
        for answer in [need(true, &[]), need(false, &[(English, false)])] {
            assert_eq!(run(answer).await?, (0, true));
            missing(&[English]).await?;
            assert_eq!(run(Command::List).await?, (0, true));
        }
        // The video still lacks subtitles after a yes.
        assert_eq!(run(need(false, &[(English, true)])).await?, (1, false));
        let stored = execute(Command::List).await?.items[0].editions[0]
            .needs
            .clone();
        assert_eq!(stored.languages, [(English, true)].into());

        // A no covers its own language, whatever is requested later.
        execute(Command::Targets(vec![English, French])).await?;
        missing(&[English, French]).await?;
        assert_eq!(run(need(false, &[(French, false)])).await?, (1, false));
        let both = need(false, &[(English, false), (French, false)]);
        assert_eq!(run(both).await?, (0, true));
        assert_eq!(run(Command::Targets(vec![French])).await?, (0, true));
        assert!(!run(Command::Targets(vec![French, Japanese])).await?.1);
        assert!(run(need(true, &[])).await?.1);
        Ok(())
    })
    .await
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn mount_ids_fence_new_writes_but_do_not_prevent_owned_file_recovery() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let approval = f.approve(Proposal::Offset).await?;
        let plan = Plan::load(reviewed(approval), None).await?;
        let saved = execute(save(approval)).await?;
        let id = saved.items[0].editions[0].publications[0].id;
        let edition = f.edition;
        let mut stale = serde_json::to_value(&plan.revision)?;
        stale["mount"] = 0.into();
        let revision = stale.to_string();
        db::query!("UPDATE publications SET state='writing', revision={revision} WHERE id={id}")
            .update()
            .await?;
        db::query!("UPDATE editions SET revision={revision} WHERE id={edition}")
            .update()
            .await?;
        assert!(Plan::load(reviewed(approval), None).await.is_err());
        execute(Command::Recover(id)).await?;
        stale["folder"] = serde_json::json!([0, 0]);
        let other = stale.to_string();
        db::query!("UPDATE publications SET revision={other} WHERE id={id}")
            .update()
            .await?;
        assert!(execute(Command::Undo(vec![id])).await.is_err());
        assert_eq!(fs::read_to_string(&f.output)?, RETIMED);
        db::query!("UPDATE publications SET revision={revision} WHERE id={id}")
            .update()
            .await?;
        execute(Command::Undo(vec![id])).await?;
        assert!(!f.output.exists());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn deleted_exports_can_be_recreated_under_a_symlinked_profile() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let folder = data.path().join("actual");
    let link = data.path().join("alias");
    fs::create_dir(&folder)?;
    std::os::unix::fs::symlink(&folder, &link)?;
    let app = boot(link).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let approval = f.approve(Proposal::Offset).await?;
        let export = || {
            Command::Publish(vec![Fix {
                approval,
                target: Target::English,
                save: Save::Export,
                shift_ms: 0,
            }])
        };
        let catalog = execute(export()).await?;
        let first = &catalog.items[0].editions[0].publications[0];
        assert!(first.path.starts_with(&folder));
        fs::remove_file(&first.path)?;
        let catalog = execute(export()).await?;
        let next = &catalog.items[0].editions[0].publications[0];
        assert_ne!(next.path, first.path);
        assert_eq!(fs::read_to_string(&next.path)?, RETIMED);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_inspector_can_warn_about_source_names_and_unconfirmed_languages() -> Result<(), Error>
{
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let mut file = f.preview(Proposal::Offset);
        let languages = file.languages(&f.video, &[Target::English, Target::French]);
        assert_eq!(languages, [(Target::English, true)]);
        assert!(!file.occupies_destination(&f.video, Target::English));
        file.origin = f.output.clone().into();
        assert!(file.occupies_destination(&f.video, Target::English));
        assert!(!file.occupies_destination(&f.video, Target::French));
        Ok(())
    })
    .await
}
