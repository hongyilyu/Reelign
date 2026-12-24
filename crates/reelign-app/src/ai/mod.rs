//! The parts of AI timing that know nothing about the catalog: a speech model on
//! this computer, and OpenAI for matching subtitle lines to the recognized words.

pub(crate) mod luna;
pub(crate) mod model;
pub(crate) mod speech;
#[cfg(test)]
pub(crate) mod stand_in;
#[cfg(test)]
mod trial;

use serde::{Deserialize, Serialize};

/// Words spoken in one go, with their time in the film in milliseconds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Phrase {
    pub start: u32,
    pub text: String,
}

/// Problems that every title shares. Going on would only repeat them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
pub(crate) enum Outage {
    #[error("AI timing needs an OpenAI key. Paste one in Settings, then try again.")]
    NoKey,
    #[error("OpenAI refused this key. Paste another one in Settings, then try again.")]
    Access,
    #[error("This OpenAI key is out of credit. Add credit, then try again.")]
    NoCredit,
    #[error(
        "OpenAI didn’t accept the request. Check your OpenAI account or look for a newer Reelign, then try again."
    )]
    Refused,
    #[error("OpenAI is busy. Try again in a few minutes.")]
    Busy,
    #[error("OpenAI couldn’t be reached. Check your connection, then try again.")]
    Offline,
    #[error(
        "The speech model couldn’t be downloaded. Check the connection and free space, then try again."
    )]
    Model,
}
