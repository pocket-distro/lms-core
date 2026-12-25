//! Names that end up in file paths. They are checked once, here, so the rest
//! of the crate can use them safely.

use serde::{Deserialize, Serialize};
use std::fmt;

use crate::Error;

/// A file's SHA-256 checksum, as 64 lowercase hexadecimal characters.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Digest(String);

/// An app's lowercase reverse-domain name, such as `com.example.app`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AppId(String);

impl TryFrom<String> for Digest {
    type Error = Error;
    fn try_from(text: String) -> Result<Self, Error> {
        let ok = text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if ok {
            Ok(Self(text))
        } else {
            Err(Error::Invalid {
                kind: "SHA-256 checksum",
                value: text,
            })
        }
    }
}

impl TryFrom<String> for AppId {
    type Error = Error;
    fn try_from(text: String) -> Result<Self, Error> {
        let part = |p: &str| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        };
        let ok = text.len() <= 200 && text.contains('.') && text.split('.').all(part);
        if ok {
            Ok(Self(text))
        } else {
            Err(Error::Invalid {
                kind: "app ID",
                value: text,
            })
        }
    }
}

impl Digest {
    pub(crate) fn from_hash(hash: impl AsRef<[u8]>) -> Self {
        Self(hash.as_ref().iter().map(|b| format!("{b:02x}")).collect())
    }
}

macro_rules! text {
    ($($name:ident),*) => {$(
        impl $name {
            pub fn as_str(&self) -> &str { &self.0 }
        }
        impl std::str::FromStr for $name {
            type Err = Error;
            fn from_str(text: &str) -> Result<Self, Error> { Self::try_from(text.to_owned()) }
        }
        impl From<$name> for String {
            fn from(value: $name) -> String { value.0 }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.0) }
        }
    )*};
}
text!(Digest, AppId);
