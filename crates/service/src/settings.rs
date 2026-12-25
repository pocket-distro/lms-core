//! What the user can change, in `settings.json` in the service's folder.

use serde::Deserialize;
use std::io;
use std::path::Path;
use std::time::Duration;

const DEFAULT_IDLE: u64 = 5 * 60;

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
struct File {
    /// Memory all models together may use. Half the computer's, if not set.
    memory_limit_bytes: Option<u64>,
    /// Unload a model after this long without use.
    idle_seconds: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub memory_limit: u64,
    pub idle_after: Duration,
}

impl Settings {
    /// The defaults, if the user hasn't made a file.
    pub fn read(folder: &Path) -> io::Result<Self> {
        let file: File = match std::fs::read(folder.join("settings.json")) {
            Ok(text) => serde_json::from_slice(&text)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => File::default(),
            Err(error) => return Err(error),
        };
        let physical = crate::system::physical_memory();
        Ok(Self {
            memory_limit: file
                .memory_limit_bytes
                .map_or(physical / 2, |limit| limit.min(physical)),
            idle_after: Duration::from_secs(file.idle_seconds.unwrap_or(DEFAULT_IDLE)),
        })
    }
}
