use super::*;
use encoding_rs::{BIG5, Encoding, GBK, UTF_16LE};

const TEXT: &str = "你說什麼？我們還沒準備好，\n他們都在外面等你。";

impl Fixture {
    async fn encoded(
        &mut self,
        encoding: &'static Encoding,
        proposal: Proposal,
    ) -> Result<Approval, Error> {
        let text = format!("7\r\n00:00:02,000 --> 00:00:03,000\r\n{TEXT}\r\n");
        let bytes = if encoding == UTF_16LE {
            let marked = format!("\u{feff}{text}");
            marked.encode_utf16().flat_map(u16::to_le_bytes).collect()
        } else {
            encoding.encode(&text).0.into_owned()
        };
        self.rename("zh", &bytes)?;
        execute(Command::Targets(vec![
            Target::Simplified,
            Target::Traditional,
        ]))
        .await?;
        let mut preview = self.preview(proposal);
        preview.cues[0].text = TEXT.into();
        self.check(&[preview]).await?[0]
            .approval
            .ok_or(Error::Invalid("Expected an actionable preview"))
    }
}

fn chosen(approval: Approval, target: Target, shift_ms: i64) -> Command {
    Command::Publish(vec![Fix {
        target,
        shift_ms,
        ..reviewed(approval)
    }])
}

#[tokio::test]
async fn a_saved_copy_is_utf8_and_leaves_the_older_file_alone() -> Result<(), Error> {
    for encoding in [GBK, BIG5, UTF_16LE] {
        for (proposal, shift, times, number) in [
            (Proposal::Encoded, 0, "00:00:02,000 --> 00:00:03,000", "7"),
            (Proposal::Encoded, 500, "00:00:02,500 --> 00:00:03,500", "1"),
            (Proposal::Offset, 0, "00:00:01,000 --> 00:00:02,000", "1"),
        ] {
            let data = tempfile::tempdir()?;
            let app = boot(data.path().into()).await?;
            app.scope(async || {
                let mut f = Fixture::new().await?;
                let approval = f.encoded(encoding, proposal).await?;
                let original = fs::read(&f.source)?;
                let saved = execute(chosen(approval, Target::Traditional, shift)).await?;
                let copy = &saved.items[0].editions[0].publications[0];
                assert_eq!(copy.path, f.video.with_extension("zh.srt"));
                let text = fs::read_to_string(&copy.path)?.replace('\r', "");
                let text = text.trim_start_matches('\u{feff}').trim_end();
                assert_eq!(text, format!("{number}\n{times}\n{TEXT}"));
                assert_eq!(fs::read(&f.source)?, original);
                execute(Command::Undo(vec![copy.id])).await?;
                assert!(!copy.path.exists());
                assert_eq!(fs::read(&f.source)?, original);
                Ok::<_, Error>(())
            })
            .await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn an_older_file_that_changed_or_says_something_else_is_not_saved() -> Result<(), Error> {
    let data = tempfile::tempdir()?;
    let app = boot(data.path().into()).await?;
    app.scope(async || {
        let mut f = Fixture::new().await?;
        let approval = f.encoded(BIG5, Proposal::Offset).await?;
        // The name says only Chinese. The text is Traditional.
        assert!(
            execute(chosen(approval, Target::Simplified, 0))
                .await
                .is_err()
        );
        let edited = TEXT.replace("他們", "我們");
        let text = format!("7\r\n00:00:02,000 --> 00:00:03,000\r\n{edited}\r\n");
        fs::write(&f.source, BIG5.encode(&text).0)?;
        assert!(
            execute(chosen(approval, Target::Traditional, 0))
                .await
                .is_err()
        );
        assert!(!f.video.with_extension("zh.srt").exists());
        Ok(())
    })
    .await
}
