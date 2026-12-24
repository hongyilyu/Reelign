use super::*;
use crate::{
    Origin,
    services::{Outcome, Report, Source, Track},
};
use std::os::unix::fs::MetadataExt;

impl Fixture {
    fn download(&self, proposal: Proposal) -> Preview {
        let mut report = Report::default();
        report.record(
            Source::SubDl,
            "en",
            Ok(Outcome::Track(Track {
                id: "734".into(),
                language: "en".into(),
                extension: "srt".into(),
                bilingual: false,
                language_conflict: false,
                text: ORIGINAL.into(),
            })),
        );
        let mut file = self.preview(proposal);
        file.origin = Provenance::checked(Origin::Download(0), "untrusted.en.srt".into(), &report);
        file.source = "SubDL · en #734".into();
        file
    }

    async fn checked_download(&self, proposal: Proposal) -> Result<Approval, Error> {
        self.check(&[self.download(proposal)]).await?[0]
            .approval
            .ok_or(Error::Invalid("Expected a downloadable SRT"))
    }
}

#[tokio::test]
async fn downloaded_srt_survives_restart_but_never_replaces_an_original() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    let f = app
        .scope(async || {
            let f = Fixture::new().await?;
            fs::write(&f.output, "User copy")?;
            f.checked_download(Proposal::Unchanged).await?;
            Ok::<_, Error>(f)
        })
        .await?;
    drop(app);
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let preview = inspect(f.edition).await?.files.remove(0);
        let checked = preview
            .approval
            .ok_or(Error::Invalid("Expected approval"))?;
        let alternate = preview.alternate_path(&f.video, Target::English);
        assert_eq!(alternate, f.video.with_extension("reelign.en.srt"));
        let saved = execute(save(checked)).await?;
        let copy = &saved.items[0].editions[0].publications[0];
        assert_eq!((copy.state, &copy.path), (SaveState::Saved, &alternate));
        assert!(
            publish(
                Fix {
                    save: Save::Alternate,
                    target: Target::French,
                    ..reviewed(checked)
                },
                None
            )
            .await
            .is_err()
        );
        publish(
            Fix {
                save: Save::Alternate,
                target: Target::English,
                ..reviewed(checked)
            },
            None,
        )
        .await?;
        assert_eq!(fs::read_to_string(&alternate)?, ORIGINAL);
        let list = execute(Command::List).await?;
        let original = &list.items[0].editions[0].publications[0];
        let next = f.checked_download(Proposal::Offset).await?;
        assert!(
            publish(
                Fix {
                    save: Save::Alternate,
                    target: Target::English,
                    ..reviewed(next)
                },
                None
            )
            .await
            .is_err()
        );
        publish(
            Fix {
                save: Save::Replace(original.id),
                target: Target::English,
                ..reviewed(next)
            },
            None,
        )
        .await?;
        let list = execute(Command::List).await?;
        let saved = &list.items[0].editions[0].publications[0];
        assert!(saved.has_backup);
        assert_eq!(fs::read_to_string(&alternate)?, RETIMED);
        execute(Command::Undo(vec![saved.id])).await?;
        assert_eq!(fs::read_to_string(&alternate)?, ORIGINAL);
        assert_eq!(fs::read_to_string(&f.output)?, "User copy");
        assert_eq!(fs::read_to_string(&f.source)?, ORIGINAL);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn repeated_fallback_and_explicit_export_share_one_verified_copy_and_undo()
-> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    let (f, approval, export) = app
        .scope(async || {
            let f = Fixture::new().await?;
            let approval = f.checked_download(Proposal::Offset).await?;
            fs::set_permissions(f.root.path(), fs::Permissions::from_mode(0o555))?;
            let first = execute(save(approval)).await?;
            let exported = first.items[0].editions[0].publications[0].clone();
            assert_eq!(exported.state, SaveState::Exported);
            assert!(!exported.needs_refresh && !exported.refreshed);
            assert_eq!(fs::read_to_string(&exported.path)?, RETIMED);
            Ok::<_, Error>((f, approval, exported))
        })
        .await?;
    drop(app);
    let before = export.path.metadata()?;
    for action in [Save::BesideVideo, Save::Alternate, Save::Export] {
        let app = boot(data.path().into()).await?;
        app.scope(async || {
            publish(
                Fix {
                    save: action,
                    target: Target::English,
                    ..reviewed(approval)
                },
                None,
            )
            .await?;
            let list = execute(Command::List).await?;
            assert_eq!(
                list.items[0].editions[0].publications,
                std::slice::from_ref(&export)
            );
            let after = export.path.metadata()?;
            assert_eq!(
                (before.ino(), before.modified()?),
                (after.ino(), after.modified()?)
            );
            Ok::<_, Error>(())
        })
        .await?;
    }
    fs::set_permissions(f.root.path(), fs::Permissions::from_mode(0o700))?;
    assert!(!f.output.exists());
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let undone = execute(Command::Undo(vec![export.id])).await?;
        assert_eq!(
            undone.items[0].editions[0].publications[0].state,
            SaveState::Undone
        );
        assert!(!export.path.exists());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn download_approval_depends_on_content_and_identity_but_survives_source_opt_out()
-> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let id = f.edition;
        let first = f.checked_download(Proposal::Offset).await?;
        let plan = Plan::load(reviewed(first), None).await?;
        let mut intent = plan.intent(Save::BesideVideo, None).await?;
        let mut changed = f.download(Proposal::Offset);
        changed.cues[0].proposed = Some(50..1050);
        let bytes = serde_json::to_vec(&[changed])?;
        db::query!("UPDATE editions SET previews={bytes} WHERE id={id}")
            .update()
            .await?;
        assert!(attempt(&plan, &mut intent).await.is_err());
        assert!(execute(save(first)).await.is_err());
        let fresh = inspect(id).await?.files[0]
            .approval
            .ok_or(Error::Invalid("Expected approval"))?;
        assert!(
            publish(
                Fix {
                    save: Save::Export,
                    target: Target::English,
                    ..reviewed(fresh)
                },
                None
            )
            .await
            .is_err()
        );
        let second = f.checked_download(Proposal::Offset).await?;
        db::query!("UPDATE editions SET season=1, episode=2 WHERE id={id}")
            .update()
            .await?;
        assert!(execute(save(second)).await.is_err());
        db::query!("UPDATE editions SET season=NULL, episode=NULL WHERE id={id}")
            .update()
            .await?;
        fs::write(data.path().join("sources.json"), r#"{"library":false}"#)?;
        execute(save(second)).await?;
        assert_eq!(fs::read_to_string(&f.output)?, RETIMED);
        assert!(!data.path().join("exports").exists());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn alternate_uses_the_checked_folder_and_conflicting_names_export_locally()
-> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let approval = f.approve(Proposal::Offset).await?;
        let copy = f.root.path().join("Subs/Film (2025).reelign.en.srt");
        publish(
            Fix {
                save: Save::Alternate,
                target: Target::English,
                ..reviewed(approval)
            },
            None,
        )
        .await?;
        assert_eq!(fs::read_to_string(&copy)?, RETIMED);
        assert_eq!(fs::read_to_string(&f.source)?, ORIGINAL);
        let checked = f.checked_download(Proposal::Unchanged).await?;
        fs::write(f.video.with_extension("mp4"), "other cut")?;
        let fallback = execute(save(checked)).await?;
        assert_eq!(
            fallback.items[0].editions[0].publications[0].state,
            SaveState::Exported
        );
        assert!(!f.output.exists());
        publish(
            Fix {
                save: Save::Export,
                target: Target::English,
                ..reviewed(checked)
            },
            None,
        )
        .await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn another_video_can_own_the_alternate_in_either_directory() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        for folder in ["", "Subs"] {
            let approval = f.approve(Proposal::Offset).await?;
            let other = f.root.path().join(folder).join("Film (2025).reelign.mkv");
            fs::write(&other, "different video")?;
            let fix = Fix {
                save: Save::Alternate,
                ..reviewed(approval)
            };
            let saved = execute(Command::Publish(vec![fix])).await?;
            let export = &saved.items[0].editions[0].publications[0];
            assert_eq!(export.state, SaveState::Exported);
            assert_eq!(fs::read_to_string(&export.path)?, RETIMED);
            assert!(
                !f.root
                    .path()
                    .join("Subs/Film (2025).reelign.en.srt")
                    .exists()
            );
            assert_eq!(fs::read_to_string(&other)?, "different video");
            assert_eq!(fs::read_to_string(&f.source)?, ORIGINAL);
            execute(Command::Undo(vec![export.id])).await?;
            fs::remove_file(other)?;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_same_stamp_edit_invalidates_the_download_even_after_restart() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    let (f, old) = app
        .scope(async || {
            let f = Fixture::new().await?;
            let approval = f.checked_download(Proposal::Offset).await?;
            Ok::<_, Error>((f, approval))
        })
        .await?;
    let time = f.source.metadata()?.modified()?;
    let original = inputs::current(&f.video)?;
    fs::write(&f.source, ORIGINAL.replace("Keep", "Edit"))?;
    File::open(&f.source)?.set_modified(time)?;
    let edited = inputs::current(&f.video)?;
    assert_eq!(original.stamp, edited.stamp);
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        assert!(execute(save(old)).await.is_err());
        assert!(!f.output.exists());
        let fresh = f.checked_download(Proposal::Offset).await?;
        execute(Command::Check {
            editions: vec![f.edition],
            recheck: true,
        })
        .await?;
        assert!(execute(save(fresh)).await.is_err());
        execute(Command::Cancel).await?;
        assert!(!f.output.exists());
        assert!(!data.path().join("exports").exists());
        Ok(())
    })
    .await
}

#[test]
fn a_shorter_video_stem_can_claim_a_dotted_edition_but_not_a_partial_word() -> Result<(), Error> {
    let root = tempfile::tempdir()?;
    fs::write(root.path().join("Film.mkv"), "theatrical")?;
    for (name, ambiguous) in [("Film.Extended.mp4", true), ("Filmed.mp4", false)] {
        let video = root.path().join(name);
        fs::write(&video, "edition")?;
        let output = Target::English.sidecar_path(&video);
        assert_eq!(
            files::check_video_name(root.path(), &video, &output).is_err(),
            ambiguous
        );
        assert!(!output.exists());
    }
    Ok(())
}

#[test]
fn competing_video_uses_discovery_rules_in_both_folders() -> Result<(), Error> {
    for (name, other) in [
        ("Film_EN", "Film"),
        ("Film-en", "Film"),
        ("Film SDH", "Film"),
        ("Été", "été"),
        ("Harbor.S01E02.1080p", "Harbor.S01E02.720p"),
    ] {
        let root = tempfile::tempdir()?;
        let subs = root.path().join("Subs");
        fs::create_dir(&subs)?;
        let video = root.path().join(format!("{name}.mkv"));
        fs::write(&video, "video")?;
        let primary = Target::English.sidecar_path(&video);
        let alternate = subs.join(format!("{name}.reelign.en.srt"));
        for folder in [root.path(), &subs] {
            let competing = folder.join(format!("{other}.mp4"));
            fs::write(&competing, "another film")?;
            assert_eq!(
                files::check_video_name(root.path(), &video, &primary).is_err(),
                folder == root.path(),
                "{name}"
            );
            assert!(
                files::check_video_name(root.path(), &video, &alternate).is_err(),
                "{name}"
            );
            assert!(!primary.exists() && !alternate.exists());
            fs::remove_file(competing)?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_disputed_download_needs_an_individual_current_export_decision() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        f.check(&[f.download(Proposal::Conflict(1))]).await?;
        let inspection = inspect(f.edition).await?;
        assert!(inspection.files[0].approval.is_none());
        let approval = inspection
            .timing_review(0)
            .ok_or(Error::Invalid("missing review"))?;
        let export = Fix {
            save: Save::Export,
            ..reviewed(approval)
        };
        for denied in [
            reviewed(approval),
            Fix {
                save: Save::Alternate,
                ..export
            },
            Fix {
                save: Save::Replace(1),
                ..export
            },
            Fix {
                shift_ms: 10,
                ..export
            },
            Fix {
                target: Target::French,
                ..export
            },
            Fix {
                approval: Approval {
                    reviewed_line: None,
                    ..approval
                },
                ..export
            },
        ] {
            assert!(execute(Command::Publish(vec![denied])).await.is_err());
        }
        assert!(
            execute(Command::Publish(vec![export, export]))
                .await
                .is_err()
        );
        let after = execute(Command::Publish(vec![export])).await?;
        let saved = &after.items[0].editions[0].publications;
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].state, SaveState::Exported);
        assert!(!saved[0].needs_refresh && !f.output.exists());
        assert_eq!(fs::read_to_string(&saved[0].path)?, RETIMED);
        execute(Command::Undo(vec![saved[0].id])).await?;
        assert!(!saved[0].path.exists());
        f.check(&[f.download(Proposal::Conflict(1))]).await?;
        assert!(execute(Command::Publish(vec![export])).await.is_err());
        assert_eq!(fs::read_to_string(&f.source)?, ORIGINAL);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_video_above_the_subtitle_folder_can_claim_the_output() -> Result<(), Error> {
    for name in ["sUBs", "Subtitles"] {
        let data = tempfile::tempdir()?;
        let app = boot(data.path().into()).await?;
        app.scope(async || {
            let root = tempfile::tempdir()?;
            let subs = root.path().join(name);
            fs::create_dir(&subs)?;
            let video = subs.join("Film (2025).mkv");
            fs::write(&video, "selected video")?;
            let catalog = execute(Command::Add(vec![root.path().into()])).await?;
            let edition = &catalog.items[0].editions[0];
            let other = root.path().join("Film (2025).mp4");
            let f = Fixture {
                root,
                output: video.with_extension("en.srt"),
                source: subs.join("unused.srt"),
                video,
                edition: edition.id,
                folder: edition.root_id,
            };
            for save in [Save::BesideVideo, Save::Alternate] {
                let approval = f.checked_download(Proposal::Offset).await?;
                fs::write(&other, "other video")?;
                let result = execute(Command::Publish(vec![Fix {
                    save,
                    ..reviewed(approval)
                }]))
                .await?;
                let copy = &result.items[0].editions[0].publications[0];
                assert_eq!(copy.state, SaveState::Exported);
                assert_eq!(fs::read_to_string(&copy.path)?, RETIMED);
                assert_eq!(fs::read_dir(&subs)?.count(), 1);
                assert_eq!(fs::read_to_string(&other)?, "other video");
                execute(Command::Undo(vec![copy.id])).await?;
                fs::remove_file(&other)?;
            }
            let approval = f.checked_download(Proposal::Offset).await?;
            execute(save(approval)).await?;
            assert_eq!(fs::read_to_string(f.output)?, RETIMED);
            Ok::<_, Error>(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_subtitle_folder_as_library_root_requires_local_export() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let root = tempfile::Builder::new()
            .prefix("Subs")
            .rand_bytes(0)
            .tempdir_in(outside.path())?;
        let f = Fixture::in_root(root).await?;
        for save in [Save::BesideVideo, Save::Alternate] {
            let approval = f.checked_download(Proposal::Offset).await?;
            let saved = execute(Command::Publish(vec![Fix {
                save,
                ..reviewed(approval)
            }]))
            .await?;
            let copy = &saved.items[0].editions[0].publications[0];
            assert_eq!(copy.state, SaveState::Exported);
            assert_eq!(fs::read_to_string(&copy.path)?, RETIMED);
            assert_eq!(fs::read_dir(f.root.path())?.count(), 2);
            assert_eq!(fs::read_to_string(&f.source)?, ORIGINAL);
            execute(Command::Undo(vec![copy.id])).await?;
        }
        Ok(())
    })
    .await
}
