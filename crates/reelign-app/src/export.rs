//! A user-requested copy only. Never open an existing file for writing.

use std::{
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use crate::{Alignment, Assessment, Backend, Cue};
use tempfile::Builder;

/// Which timing the user chose to export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyKind {
    /// Use an accepted shift or speed correction.
    Synced,
    /// Use the section adjustments shown in the review inspector.
    Reviewed,
}

impl Assessment {
    /// Export mode for this preview. Reviewed adjustments still need validation.
    pub fn copy_kind(&self) -> Option<CopyKind> {
        if self.script.is_some() {
            return None;
        }
        if self.review.is_some() {
            return Some(CopyKind::Reviewed);
        }
        (self.disputed_boundary().is_none()
            && matches!(
                self.alignment(),
                Alignment::Offset(_) | Alignment::Drift { .. }
            ))
        .then_some(CopyKind::Synced)
    }
}

impl Backend {
    /// Save the chosen preview as a new UTF-8 SRT. Existing paths are refused.
    pub fn save_copy(
        &self,
        assessment: &Assessment,
        mut path: PathBuf,
        kind: CopyKind,
    ) -> impl Future<Output = Result<PathBuf, String>> + use<> {
        let styled = assessment.script.is_some();
        let available = assessment.copy_kind();
        let alignment = assessment.alignment();
        let cues = assessment.cues.clone();
        let review = assessment.review.clone();
        let runtime = self.runtime.handle().clone();
        async move {
            if styled {
                return Err("ASS/SSA is read-only. Saving as SRT would discard styling.".into());
            }
            if available != Some(kind) {
                return Err("Choose the export shown in the timing preview.".into());
            }
            if path.extension().is_none() {
                path.set_extension("srt");
            }
            if !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("srt"))
            {
                return Err("Choose a filename ending in .srt.".into());
            }
            runtime
                .spawn_blocking(move || {
                    let result = if kind == CopyKind::Reviewed {
                        let draft = review.ok_or("There is no timing adjustment to review.")?;
                        draft.validate(&cues)?;
                        write_srt(&path, &cues, |i, _| draft.preview(&cues, i))
                    } else {
                        save(&path, &cues, alignment)
                    };
                    result.map_err(|err| match err.kind() {
                        io::ErrorKind::AlreadyExists => {
                            "That name is already in use. Choose a new filename.".to_owned()
                        }
                        _ => format!("Cannot save a subtitle copy ({err})."),
                    })?;
                    Ok(path)
                })
                .await
                .map_err(|e| e.to_string())?
        }
    }
}

pub(crate) fn time(ms: u32) -> String {
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn save(path: &Path, cues: &[Cue], alignment: Alignment) -> io::Result<()> {
    if !matches!(alignment, Alignment::Offset(_) | Alignment::Drift { .. }) {
        return Err(io::Error::other("there is no correction to save"));
    }
    write_srt(path, cues, |_, cue| {
        Some(alignment.map_ms(cue.timing.start)?..alignment.map_ms(cue.timing.end)?)
    })
}

fn write_srt(
    path: &Path,
    cues: &[Cue],
    timing: impl Fn(usize, &Cue) -> Option<std::ops::Range<u32>>,
) -> io::Result<()> {
    if cues.is_empty() {
        return Err(io::Error::other("no subtitle lines to save"));
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("no destination folder"))?;
    // Use normal file creation permissions (subject to umask) for shared libraries.
    let mut output = Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o666))
        .tempfile_in(parent)?;
    {
        let mut writer = io::BufWriter::new(&mut output);
        for (index, cue) in cues.iter().enumerate() {
            let std::ops::Range { start, end } =
                timing(index, cue).ok_or_else(|| io::Error::other("time out of range"))?;
            if end <= start {
                return Err(io::Error::other("empty subtitle interval"));
            }
            writeln!(
                writer,
                "{}\n{} --> {}\n{}\n",
                index + 1,
                time(start),
                time(end),
                cue.text
            )?;
        }
        writer.flush()?;
    }
    output.as_file().sync_all()?;
    output.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_text_and_original_and_refuses_existing_files() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let original = folder.path().join("original.srt");
        let copy = folder.path().join("synced.srt");
        let text = "1\n00:00:02,300 --> 00:00:04,200\n<i>Hello</i>\n你好\n";
        std::fs::write(&original, text)?;
        let cues = reelign_core::parse_srt(text).map_err(io::Error::other)?;
        let shift = Alignment::Offset(-1200);
        assert!(
            matches!(save(&original, &cues, shift), Err(err) if err.kind()==io::ErrorKind::AlreadyExists)
        );
        assert_eq!(std::fs::read_to_string(&original)?, text);
        assert!(
            save(
                &copy,
                &cues,
                Alignment::Review(crate::ReviewReason::SpeechMismatch)
            )
            .is_err()
        );
        assert!(save(&copy, &cues, Alignment::Offset(-5000)).is_err());
        assert!(!copy.exists());
        save(&copy, &cues, shift)?;
        assert_eq!(
            std::fs::metadata(&copy)?.permissions().mode() & 0o777,
            std::fs::metadata(&original)?.permissions().mode() & 0o777
        );
        let result =
            reelign_core::parse_srt(&std::fs::read_to_string(&copy)?).map_err(io::Error::other)?;
        assert_eq!(result[0].timing, 1100..3000);
        assert_eq!(result[0].text, cues[0].text);
        assert_eq!(std::fs::read_dir(folder.path())?.count(), 2);
        Ok(())
    }
}
