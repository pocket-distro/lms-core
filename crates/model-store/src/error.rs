use std::path::PathBuf;

use crate::{AppId, Digest};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The app should use its own private folder instead.
    #[error("the shared model folder can't be used: {0}")]
    Unavailable(String),
    #[error("the shared model folder has moved; open it again")]
    Moved,
    #[error("not a valid {kind}: {value:?}")]
    Invalid { kind: &'static str, value: String },
    /// Nothing is deleted while a claim can't be read, because its app may
    /// still need its files.
    #[error("the claim file {0:?} is damaged")]
    BrokenClaim(String),
    #[error("{0} hasn't claimed this file")]
    NotClaimed(AppId),
    #[error("the file doesn't match its checksum {0}")]
    WrongContents(Digest),
    #[error("expected {expected} bytes but got {actual}")]
    WrongSize { expected: u64, actual: u64 },
    #[error("needs {needed} bytes of free space but only {free} are available")]
    NoSpace { needed: u64, free: u64 },
    #[error("only https downloads are allowed: {0}")]
    Insecure(String),
    #[error("the download server answered {0}")]
    Http(u16),
    /// What arrived so far is kept, so trying again continues from there.
    #[error("the download stopped early: {0}")]
    Interrupted(String),
    #[error("cancelled")]
    Cancelled,
    #[error("{0} already exists and isn't a link to a model")]
    InTheWay(PathBuf),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

pub(crate) trait At<T> {
    /// Adds the path to an I/O error, which doesn't say which file failed.
    fn at(self, path: &std::path::Path) -> Result<T, Error>;
}

impl<T> At<T> for std::io::Result<T> {
    fn at(self, path: &std::path::Path) -> Result<T, Error> {
        self.map_err(|source| Error::Io {
            path: path.to_owned(),
            source,
        })
    }
}
