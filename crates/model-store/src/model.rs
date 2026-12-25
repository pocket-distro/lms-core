//! Descriptions of models: which files make one up (spec section 5).

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{Digest, Error};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Model {
    pub name: String,
    pub format: String,
    pub files: Vec<ModelFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelFile {
    pub path: String,
    pub sha256: Digest,
    pub size: u64,
}

impl Model {
    /// Checks the file paths, then works out the ID every app would give
    /// this model.
    pub fn id(&self) -> Result<Digest, Error> {
        let invalid = |value: &str| Error::Invalid {
            kind: "model file path",
            value: value.to_owned(),
        };
        if self.files.is_empty() {
            return Err(Error::Invalid {
                kind: "model",
                value: format!("{} has no files", self.name),
            });
        }
        let mut seen: Vec<String> = Vec::new();
        for file in &self.files {
            let part = |p: &str| {
                !matches!(p, "" | "." | "..")
                    && p.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b" .-_".contains(&b))
            };
            if !file.path.split('/').all(part) {
                return Err(invalid(&file.path));
            }
            // Macs usually treat names that differ only in capitals as the same.
            let path = file.path.to_ascii_lowercase();
            let inside =
                |a: &str, b: &str| a.strip_prefix(b).is_some_and(|rest| rest.starts_with('/'));
            if seen
                .iter()
                .any(|s| *s == path || inside(s, &path) || inside(&path, s))
            {
                return Err(invalid(&file.path));
            }
            seen.push(path);
        }
        let mut files: Vec<_> = self.files.iter().collect();
        files.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
        let lines: String = files
            .iter()
            .map(|f| format!("{}  {}\n", f.sha256, f.path))
            .collect();
        Ok(Digest::from_hash(Sha256::digest(lines)))
    }
}
