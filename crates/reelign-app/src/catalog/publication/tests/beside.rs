//! The user's own file can have the name a player looks for. The copy then goes beside it.

use super::*;
use crate::{Catalog, Change, Doubt, Outcome, Place, Verdict};
use std::os::unix::fs::PermissionsExt;

impl Fixture {
    /// The film has only this file, under the name a player looks for.
    async fn occupied() -> Result<Self, Error> {
        let mut f = Self::new().await?;
        execute(Command::Forget(f.folder)).await?;
        fs::rename(&f.source, &f.output)?;
        f.source = f.output.clone();
        let catalog = execute(Command::Add(vec![f.root.path().into()])).await?;
        let edition = &catalog.items[0].editions[0];
        (f.edition, f.folder) = (edition.id, edition.root_id);
        Ok(f)
    }

    fn second(&self) -> PathBuf {
        self.video.with_extension("reelign.en.srt")
    }

    async fn result(&self, proposal: Proposal) -> Result<Approval, Error> {
        let fix = Verdict::Fix(Change::Shift(-1000));
        self.verdict(proposal, fix).await
    }

    /// Store the result of a check, including which names are taken.
    async fn verdict(&self, proposal: Proposal, verdict: Verdict) -> Result<Approval, Error> {
        let approval = self.approve(proposal).await?;
        let results = vec![Outcome {
            target: Target::English,
            verdict,
            files: vec![0],
            taken: [false; 2],
            downloaded: false,
            gaps: vec![],
            guess: false,
            untimed: vec![],
            ai: false,
            detail: String::new(),
        }];
        let (root, video) = (self.root.path().into(), self.video.clone());
        let results =
            note_names(self.edition, root, video, results, &mut Videos::default()).await?;
        let results = serde_json::to_string(&results)?;
        let id = self.edition;
        db::query!("UPDATE editions SET results = {results} WHERE id = {id}")
            .update()
            .await?;
        Ok(approval)
    }

    /// Problems left, and where the next copy would go.
    fn state(&self, catalog: &Catalog) -> (usize, Place) {
        let editions = catalog.items.iter().flat_map(|item| &item.editions);
        let edition = editions.into_iter().find(|e| e.id == self.edition);
        let edition = edition.unwrap_or_else(|| panic!("no edition"));
        (edition.problems().count(), edition.place(Target::English))
    }
}

#[tokio::test]
async fn a_taken_name_sends_the_copy_beside_it_and_settles_the_title() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    let (f, id) = app
        .scope(async || {
            let f = Fixture::occupied().await?;
            let approval = f.result(Proposal::Offset).await?;
            let before = execute(Command::List).await?;
            assert_eq!(f.state(&before), (1, Place::Second(f.second())));
            let saved = execute(save(approval)).await?;
            let copy = &saved.items[0].editions[0].publications[0];
            assert_eq!((copy.state, &copy.path), (SaveState::Saved, &f.second()));
            assert_eq!(fs::read_to_string(&copy.path)?, RETIMED);
            assert_eq!(fs::read_to_string(&f.output)?, ORIGINAL);
            assert_eq!(f.state(&saved).0, 0);
            assert_eq!(execute(Command::Rescan(f.folder)).await?, saved);
            // A new check sees the bad file again.
            f.result(Proposal::Offset).await?;
            assert_eq!(f.state(&execute(Command::List).await?).0, 0);
            Ok::<_, Error>((f, copy.id))
        })
        .await?;
    drop(app);
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        assert_eq!(f.state(&execute(Command::List).await?).0, 0);
        let undone = execute(Command::Undo(vec![id])).await?;
        assert_eq!(f.state(&undone), (1, Place::Second(f.second())));
        assert!(!f.second().exists());
        assert_eq!(fs::read_to_string(&f.output)?, ORIGINAL);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_copy_is_exported_if_both_names_are_taken_or_the_folder_is_closed() -> Result<(), Error> {
    for closed in [false, true] {
        let data = tempfile::tempdir()?;
        let app = boot(data.path().into()).await?;
        app.scope(async || {
            let f = Fixture::occupied().await?;
            if closed {
                fs::set_permissions(f.root.path(), fs::Permissions::from_mode(0o555))?;
            } else {
                fs::write(f.second(), "mine too")?;
            }
            let approval = f.result(Proposal::Offset).await?;
            assert_eq!(f.state(&execute(Command::List).await?), (1, Place::Exports));
            let saved = execute(save(approval)).await;
            fs::set_permissions(f.root.path(), fs::Permissions::from_mode(0o700))?;
            let copy = &saved?.items[0].editions[0].publications[0];
            assert_eq!(copy.state, SaveState::Exported);
            assert_eq!(fs::read_to_string(&copy.path)?, RETIMED);
            assert_eq!(fs::read_to_string(&f.output)?, ORIGINAL);
            if !closed {
                assert_eq!(fs::read_to_string(f.second())?, "mine too");
            }
            Ok::<_, Error>(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_second_video_with_the_same_name_is_noticed_before_saving() -> Result<(), Error> {
    for verdict in [
        Verdict::Fix(Change::Shift(-1000)),
        Verdict::Review(Doubt::Choice),
    ] {
        let data = tempfile::tempdir()?;
        let app = boot(data.path().into()).await?;
        app.scope(async || {
            let f = Fixture::new().await?;
            let approval = f.verdict(Proposal::Offset, verdict).await?;
            let own = Place::Usual(f.output.clone());
            assert_eq!(f.state(&execute(Command::List).await?), (1, own.clone()));
            // It can also come back, for example with its drive.
            let twin = f.video.with_extension("mp4");
            for (there, place) in [(true, Place::Exports), (false, own), (true, Place::Exports)] {
                if there {
                    fs::write(&twin, "another cut")?;
                } else {
                    fs::remove_file(&twin)?;
                }
                let catalog = execute(Command::Rescan(f.folder)).await?;
                assert_eq!(f.state(&catalog), (1, place));
                assert_eq!(execute(Command::Rescan(f.folder)).await?, catalog);
            }
            execute(save(approval)).await?;
            assert!(!f.output.exists() && !f.second().exists());
            Ok::<_, Error>(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn titles_in_the_same_folder_can_take_the_names_of_each_other() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let twin = f.video.with_extension("mp4");
        let other = f.video.with_file_name("Other (2025).mkv");
        fs::write(&twin, "another cut")?;
        fs::write(&other, "another film")?;
        execute(Command::Rescan(f.folder)).await?;
        f.result(Proposal::Offset).await?;
        let id = f.edition;
        db::query!(
            "UPDATE editions SET state = 'done',
            results = (SELECT results FROM editions WHERE id = {id})"
        )
        .update()
        .await?;
        let catalog = execute(Command::Rescan(f.folder)).await?;
        let editions = catalog.items.iter().flat_map(|item| &item.editions);
        let places: HashMap<_, _> = editions
            .map(|e| (e.path.clone(), e.place(Target::English)))
            .collect();
        let usual = Place::Usual(other.with_extension("en.srt"));
        let expected = [
            (f.video.clone(), Place::Exports),
            (twin, Place::Exports),
            (other, usual),
        ];
        assert_eq!(places, expected.into());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_video_that_claims_only_the_usual_name_leaves_the_second() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        fs::write(f.video.with_extension("en.mkv"), "another film")?;
        let approval = f.result(Proposal::Offset).await?;
        let place = Place::Second(f.second());
        assert_eq!(f.state(&execute(Command::List).await?), (1, place));
        let saved = execute(save(approval)).await?;
        let copy = &saved.items[0].editions[0].publications[0];
        assert_eq!((copy.state, &copy.path), (SaveState::Saved, &f.second()));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn undo_does_not_bring_back_a_promise_that_a_second_video_broke() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        let saved = execute(save(f.result(Proposal::Offset).await?)).await?;
        let copy = saved.items[0].editions[0].publications[0].id;
        fs::write(f.video.with_extension("mp4"), "another cut")?;
        execute(Command::Rescan(f.folder)).await?;
        let undone = execute(Command::Undo(vec![copy])).await?;
        assert_eq!(f.state(&undone), (1, Place::Exports));
        assert!(!f.output.exists());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_copy_under_the_second_name_is_only_replaced_after_confirmation() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        fs::write(&f.output, "User copy")?;
        let first = execute(save(f.approve(Proposal::Unchanged).await?)).await?;
        let first = first.items[0].editions[0].publications[0].id;
        assert_eq!(fs::read_to_string(f.second())?, ORIGINAL);
        let refused = async |approval| {
            let error = execute(save(approval)).await.err().map(|e| e.to_string());
            error.is_some_and(|e| e.starts_with("A verified copy already exists."))
        };
        assert!(refused(f.approve(Proposal::Offset).await?).await);
        // It stays the copy for this language once the usual name is free.
        fs::remove_file(&f.output)?;
        let next = f.approve(Proposal::Offset).await?;
        assert!(refused(next).await);
        let replace = Fix {
            save: Save::Replace(first),
            ..reviewed(next)
        };
        let replaced = execute(Command::Publish(vec![replace])).await?;
        let second = &replaced.items[0].editions[0].publications[0];
        assert!(second.has_backup);
        assert_eq!(fs::read_to_string(f.second())?, RETIMED);
        execute(Command::Undo(vec![second.id])).await?;
        assert_eq!(fs::read_to_string(f.second())?, ORIGINAL);
        execute(Command::Undo(vec![first])).await?;
        assert!(!f.second().exists() && !f.output.exists());
        assert_eq!(fs::read_to_string(&f.source)?, ORIGINAL);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_file_under_the_subtitle_folder_is_fixed_beside_the_video() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let f = Fixture::new().await?;
        fs::write(&f.output, "User copy")?;
        let saved = execute(save(f.approve(Proposal::Offset).await?)).await?;
        let copy = &saved.items[0].editions[0].publications[0];
        assert_eq!((copy.state, &copy.path), (SaveState::Saved, &f.second()));
        assert_eq!(fs::read_to_string(&f.output)?, "User copy");
        assert_eq!(fs::read_to_string(&f.source)?, ORIGINAL);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn two_targets_that_map_to_zh_get_different_names() -> Result<(), Error> {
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
        // Both use the name `.zh.srt`, so the second copy gets another one.
        let both = execute(choose(Target::Traditional, Save::BesideVideo)).await?;
        let second = &both.items[0].editions[0].publications[0];
        assert_eq!(second.state, SaveState::Saved);
        assert_eq!(second.path, f.video.with_extension("reelign.zh.srt"));
        assert_eq!(fs::read_to_string(&second.path)?, short(RETIMED));
        let exports = execute(choose(Target::Traditional, Save::Export)).await?;
        let local = &exports.items[0].editions[0].publications[0];
        assert_eq!(local.state, SaveState::Exported);
        let name = local.path.file_name().and_then(OsStr::to_str);
        assert!(name.is_some_and(|n| n.starts_with("Film (2025) ") && n.ends_with(".zh.srt")));
        assert_eq!(fs::read_to_string(&local.path)?, short(RETIMED));
        assert_eq!(fs::read_to_string(dest)?, short(RETIMED));
        Ok(())
    })
    .await
}
