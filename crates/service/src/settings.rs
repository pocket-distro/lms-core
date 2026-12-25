//! What the user can change, in `settings.json` in the service's folder.

use model_store::{AppId, Digest, Event, Model, ModelFile, Source, Store, Wanted};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use std::fs::{self, DirBuilder, File};
use std::io::{self, Read};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const FILE: &str = "settings.json";
const DEFAULT_IDLE: u64 = 5 * 60;
/// Keeps the chosen model in the shared folder.
const APP: &str = "model-service.speech";

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
struct Written {
    /// Memory all models together may use. Half the computer's, if not set.
    memory_limit_bytes: Option<u64>,
    /// Unload a model after this long without use.
    idle_seconds: Option<u64>,
    /// The shared model folder, if not the usual one.
    model_store: Option<PathBuf>,
    speech: Option<WrittenSpeech>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WrittenSpeech {
    name: String,
    sha256: Digest,
    size: u64,
    /// Used when an app doesn't say which language it wants.
    language: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub memory_limit: u64,
    pub idle_after: Duration,
    pub speech: Option<Speech>,
}

/// The speech model the user chose.
#[derive(Clone, Debug, PartialEq)]
pub struct Speech {
    pub name: String,
    pub file: PathBuf,
    pub size: u64,
    pub language: Option<String>,
}

impl Settings {
    /// The defaults, if the user hasn't made a file.
    pub fn read(folder: &Path) -> io::Result<Self> {
        let written: Written = match fs::read(folder.join(FILE)) {
            Ok(text) => serde_json::from_slice(&text)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Written::default(),
            Err(error) => return Err(error),
        };
        let speech = match written.speech {
            Some(speech) => {
                let store = store(written.model_store.as_deref()).map_err(io::Error::other)?;
                Some(Speech {
                    name: speech.name,
                    file: store.blob_path(&speech.sha256),
                    size: speech.size,
                    language: speech.language,
                })
            }
            None => None,
        };
        let physical = crate::system::physical_memory();
        Ok(Self {
            memory_limit: written
                .memory_limit_bytes
                .map_or(physical / 2, |limit| limit.min(physical)),
            idle_after: Duration::from_secs(written.idle_seconds.unwrap_or(DEFAULT_IDLE)),
            speech,
        })
    }
}

fn store(folder: Option<&Path>) -> Result<Store, model_store::Error> {
    match folder {
        Some(folder) => Store::open(folder),
        None => Store::open_default(),
    }
}

/// Puts a model file into the shared folder and uses it for speech from now
/// on, also in a service that is already running. The file itself stays.
pub fn choose_speech_model(
    folder: &Path,
    file: &Path,
    language: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    // One at a time, or the claim could end up on a model nobody uses.
    let one_at_a_time = File::create(folder.join("settings.lock"))?;
    one_at_a_time.lock()?;

    let path = folder.join(FILE);
    let mut settings: serde_json::Map<String, serde_json::Value> = match fs::read(&path) {
        Ok(text) => serde_json::from_slice(&text)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => serde_json::Map::new(),
        Err(error) => return Err(error.into()),
    };
    let store = store(
        settings
            .get("modelStore")
            .and_then(|v| v.as_str())
            .map(Path::new),
    )?;
    let name = file
        .file_name()
        .ok_or("that is not a file")?
        .to_string_lossy()
        .into_owned();

    let mut contents = File::open(file)?;
    let size = contents.metadata()?.len();
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        match contents.read(&mut buffer)? {
            0 => break,
            length => hash.update(&buffer[..length]),
        }
    }
    let sha256: Digest = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()
        .parse()?;

    let app: AppId = APP.parse()?;
    store.claim(&app, "Speech in every app", std::slice::from_ref(&sha256))?;
    let wanted = Wanted {
        sha256: sha256.clone(),
        size,
    };
    let quiet = &mut |_: Event| {};
    store.get(
        &app,
        &wanted,
        &Source::File(file.into()),
        &AtomicBool::new(false),
        quiet,
    )?;
    store.describe(&Model {
        name: name.clone(),
        format: "gguf".into(),
        files: vec![ModelFile {
            path: name.clone(),
            sha256: sha256.clone(),
            size,
        }],
        license: None,
        source: None,
    })?;

    let speech = serde_json::json!({
        "name": name, "sha256": sha256.as_str(), "size": size, "language": language,
    });
    settings.insert("speech".into(), speech);
    let new = folder.join("settings.json.new");
    fs::write(&new, serde_json::to_vec_pretty(&settings)?)?;
    fs::rename(&new, &path)?;
    // Only now, so a failure on the way leaves the old model usable.
    store.replace_claim(&app, "Speech in every app", &[sha256])?;
    Ok(())
}
