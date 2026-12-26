//! The spoken test video. Building it takes longer than most of the tests that use it.

use std::{
    env,
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
};

use sha2::{Digest, Sha256};

/// Nobody writes in here. Tests that run at the same time wait for one build.
static BUILT: LazyLock<Result<PathBuf, String>> =
    LazyLock::new(|| build().map_err(|error| format!("Cannot build the spoken video: {error}")));

/// Put a copy of everything `dialogue.py` makes into `root`, for the test to change as it likes.
pub(crate) fn copy_into(root: &Path) -> Result<(), Box<dyn Error>> {
    for file in fs::read_dir(BUILT.as_ref().map_err(String::as_str)?)? {
        let file = file?;
        fs::copy(file.path(), root.join(file.file_name()))?;
    }
    Ok(())
}

fn build() -> Result<PathBuf, Box<dyn Error>> {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/dialogue.py");
    let mut hash = Sha256::new_with_prefix(fs::read(script)?);
    for (tool, version) in [("ffmpeg", "-version"), ("espeak-ng", "--version")] {
        let output = Command::new(tool).arg(version).output();
        hash.update(output.map_err(|error| format!("{tool}: {error}"))?.stdout);
    }
    let name: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();

    // Cargo marks its target folder with this file. One made by hand may not have it.
    let exe = env::current_exe()?;
    let target = exe
        .ancestors()
        .find(|dir| dir.join("CACHEDIR.TAG").is_file())
        .or(exe.parent())
        .ok_or("no target folder")?;
    let shared = target.join("spoken-video");
    let built = shared.join(name);
    if !built.is_dir() {
        fs::create_dir_all(&shared)?;
        let unfinished = tempfile::tempdir_in(&shared)?;
        let status = Command::new("python3")
            .arg(script)
            .current_dir(&unfinished)
            .status()?;
        if !status.success() {
            return Err(format!("dialogue.py: {status}").into());
        }
        // Another test run can finish first. Its video is as good as this one.
        if let Err(error) = fs::rename(&unfinished, &built)
            && !built.is_dir()
        {
            return Err(error.into());
        }
    }
    Ok(built)
}
