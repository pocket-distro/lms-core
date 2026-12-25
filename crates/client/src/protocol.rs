//! What apps and the service say to each other: one JSON object per line,
//! over a Unix socket that only this user can open.

use serde::{Deserialize, Serialize};
use std::io::{self, BufRead};
use std::path::PathBuf;

pub const VERSION: u32 = 1;
/// Longer lines are refused, so a broken app can't fill the memory.
pub const MAX_LINE: u64 = 64 * 1024;
/// Ten minutes of sound. Split anything longer.
pub const MAX_SAMPLES: u64 = 10 * 60 * 16_000;

/// The service's folder, unless the user runs it with another one.
pub fn default_folder() -> Option<PathBuf> {
    Some(std::env::home_dir()?.join("Library/Application Support/LocalModelService"))
}

pub const SOCKET: &str = "service.sock";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ToService {
    /// Always first.
    Hello {
        version: u32,
        app: String,
    },
    /// May I load this model? Answered by `granted` or `refused`.
    Acquire {
        request: u64,
        model: String,
        bytes: u64,
        wait_ms: u64,
    },
    Busy {
        lease: u64,
    },
    Idle {
        lease: u64,
    },
    /// The model is no longer in memory.
    Released {
        lease: u64,
    },
    Status {
        request: u64,
    },
    /// Turn speech into text. Right after this line come `samples` numbers,
    /// each a little-endian 32-bit float: 16 kHz mono sound between -1 and 1.
    /// Closing the connection cancels the request.
    Transcribe {
        request: u64,
        samples: u64,
        /// Such as `hi`. Without one, the user's setting or the model decides.
        language: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum FromService {
    Welcome {
        version: u32,
    },
    /// The service won't talk to this app, and closes the connection.
    Rejected {
        reason: String,
    },
    /// The model counts as busy until the app says `idle`.
    Granted {
        request: u64,
        lease: u64,
    },
    Refused {
        request: u64,
        reason: Reason,
    },
    /// Unload the model and answer `released`, or answer `busy`.
    Unload {
        lease: u64,
    },
    Status {
        request: u64,
        status: Status,
    },
    Transcript {
        request: u64,
        text: String,
        /// What the model heard or was told, if known.
        language: Option<String>,
        /// False if the model stopped before the end of the sound.
        complete: bool,
    },
    /// The speech request didn't work. The reason is for the user.
    Failed {
        request: u64,
        reason: String,
    },
    /// Something a newer service says. Ignore it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "code",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Reason {
    TooBig { limit: u64 },
    Full { in_use_by: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub limit: u64,
    pub used: u64,
    pub models: Vec<LoadedModel>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedModel {
    pub app: String,
    pub model: String,
    pub bytes: u64,
    pub busy: bool,
}

/// A message as it is sent.
pub fn line(message: &impl Serialize) -> Vec<u8> {
    // These types always turn into JSON: no maps with odd keys, no failing parts.
    let mut line = serde_json::to_vec(message).unwrap_or_default();
    line.push(b'\n');
    line
}

/// The next message, or `None` when the other side has closed the connection.
pub fn read<T: serde::de::DeserializeOwned>(reader: &mut impl BufRead) -> io::Result<Option<T>> {
    let mut line = Vec::new();
    io::Read::take(&mut *reader, MAX_LINE).read_until(b'\n', &mut line)?;
    if line.is_empty() {
        return Ok(None);
    }
    if line.pop() != Some(b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "a message is too long or incomplete",
        ));
    }
    serde_json::from_slice(&line)
        .map(Some)
        .map_err(io::Error::from)
}
