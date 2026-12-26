//! The voice detector that comes with Reelign. It needs no download and no account.

use std::io::Write;

use whisper_rs::{WhisperVadContext, WhisperVadContextParams};

/// [Silero VAD](https://github.com/snakers4/silero-vad) 6.2, converted for whisper.cpp.
pub(crate) const MODEL: &[u8] = include_bytes!("../models/ggml-silero-v6.2.0.bin");

/// Samples of mono sound in a second.
pub(crate) const RATE: usize = 16_000;

pub(crate) fn detector(threads: i32) -> Result<WhisperVadContext, String> {
    // The library reports every step on standard error otherwise.
    whisper_rs::install_logging_hooks();
    let mut settings = WhisperVadContextParams::new();
    settings.set_n_threads(threads);
    let load = || {
        // It only reads models from files.
        let mut file = tempfile::NamedTempFile::new()?;
        file.write_all(MODEL)?;
        let path = file.path().to_string_lossy();
        WhisperVadContext::new(&path, settings).map_err(std::io::Error::other)
    };
    load().map_err(|error| format!("Cannot start speech detection ({error})."))
}
