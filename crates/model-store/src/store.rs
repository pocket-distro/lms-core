//! The folder itself. Section numbers refer to the spec draft in `docs/`.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions, TryLockError};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::error::At;
use crate::{AppId, Digest, Error, Model, download};

const VERSION: &str = "0.1";
const FOLDERS: [&str; 6] = [
    "blobs/sha256",
    "partial",
    "models",
    "claims",
    "claims-broken",
    "locks",
];

/// The shared folder.
#[derive(Debug)]
pub struct Store {
    root: PathBuf,
    default_folder: PathBuf,
}

/// A file an app needs. Both values must come from somewhere the app trusts.
#[derive(Clone, Debug)]
pub struct Wanted {
    pub sha256: Digest,
    pub size: u64,
}

/// Where to get a file that isn't in the folder yet.
#[derive(Clone, Debug)]
pub enum Source {
    Url(String),
    /// A copy already on this computer. It is left as it is.
    File(PathBuf),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Another app is getting the same file.
    Waiting,
    Downloaded {
        bytes: u64,
        total: u64,
    },
    Checking,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Unused {
    pub sha256: Digest,
    pub bytes: u64,
}

/// Files no app has claimed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cleanup {
    pub files: Vec<Unused>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Version {
    spec_version: String,
}

#[derive(Deserialize)]
struct Location {
    root: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Claim {
    app_id: AppId,
    #[serde(default)]
    app_name: String,
    #[serde(default)]
    last_seen: String,
    files: BTreeSet<Digest>,
}

/// Held while reading claims or changing any JSON file. Released when dropped.
struct StoreLock {
    _file: File,
}

impl Store {
    /// Opens the folder every app shares, creating it if there is none.
    pub fn open_default() -> Result<Self, Error> {
        let home =
            std::env::home_dir().ok_or_else(|| Error::Unavailable("no home folder".into()))?;
        Self::open(&home.join("Library/Application Support/LocalModelStore"))
    }

    /// Like `open_default`, with another default folder. For tests and tools.
    pub fn open(default_folder: &Path) -> Result<Self, Error> {
        let moved = location(default_folder)?;
        let root = moved.clone().unwrap_or_else(|| default_folder.to_owned());
        if moved.is_some() && !root.is_dir() {
            // Perhaps on an unplugged drive, so don't start a second one.
            return Err(Error::Unavailable(format!("{} is missing", root.display())));
        }
        private_folder(&root)?;
        check_folder(&root)?;
        for folder in FOLDERS {
            let folder = root.join(folder);
            private_folder(&folder)?;
            check_folder(&folder)?;
        }
        let store = Self {
            root,
            default_folder: default_folder.to_owned(),
        };
        let _lock = store.lock()?;
        let path = store.root.join("store.json");
        match read_json::<Version>(&path) {
            Ok(v) if v.spec_version == VERSION => {}
            Ok(v) => {
                return Err(Error::Unavailable(format!(
                    "it uses version {}",
                    v.spec_version
                )));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                write_json(
                    &path,
                    &Version {
                        spec_version: VERSION.into(),
                    },
                )?;
            }
            Err(e) => return Err(Error::Unavailable(format!("store.json: {e}"))),
        }
        drop(_lock);
        Ok(store)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn blob_path(&self, sha256: &Digest) -> PathBuf {
        self.root.join("blobs/sha256").join(sha256.as_str())
    }

    fn partial_path(&self, sha256: &Digest) -> PathBuf {
        self.root.join("partial").join(sha256.as_str())
    }

    // Claims (section 6)

    /// Protects files from cleanup, even before they are downloaded.
    pub fn claim(&self, app: &AppId, name: &str, files: &[Digest]) -> Result<(), Error> {
        let lock = self.lock()?;
        let mut all = self.read_claim(app)?.map(|c| c.files).unwrap_or_default();
        all.extend(files.iter().cloned());
        self.write_claim(&lock, app, name, all)
    }

    /// Sets the whole claim, replacing a missing or damaged one. Apps call
    /// this when they start, with every file they need.
    pub fn replace_claim(&self, app: &AppId, name: &str, files: &[Digest]) -> Result<(), Error> {
        let lock = self.lock()?;
        self.write_claim(&lock, app, name, files.iter().cloned().collect())
    }

    /// Stops protecting files. They stay until someone cleans up.
    pub fn unclaim(&self, app: &AppId, files: &[Digest]) -> Result<(), Error> {
        let lock = self.lock()?;
        let Some(mut claim) = self.read_claim(app)? else {
            return Ok(());
        };
        claim.files.retain(|f| !files.contains(f));
        self.write_claim(&lock, app, &claim.app_name, claim.files)
    }

    pub fn claimed(&self, app: &AppId) -> Result<Vec<Digest>, Error> {
        let _lock = self.lock()?;
        Ok(self
            .read_claim(app)?
            .map(|c| c.files.into_iter().collect())
            .unwrap_or_default())
    }

    fn read_claim(&self, app: &AppId) -> Result<Option<Claim>, Error> {
        let file = format!("{app}.json");
        match read_json::<Claim>(&self.root.join("claims").join(&file)) {
            Ok(claim) if claim.app_id == *app => Ok(Some(claim)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            _ => Err(Error::BrokenClaim(file)),
        }
    }

    fn write_claim(
        &self,
        _: &StoreLock,
        app: &AppId,
        name: &str,
        files: BTreeSet<Digest>,
    ) -> Result<(), Error> {
        let claim = Claim {
            app_id: app.clone(),
            app_name: name.to_owned(),
            last_seen: humantime::format_rfc3339_seconds(SystemTime::now()).to_string(),
            files,
        };
        write_json(
            &self.root.join("claims").join(format!("{app}.json")),
            &claim,
        )
    }

    fn need_claim(&self, app: &AppId, sha256: &Digest) -> Result<(), Error> {
        if self.claimed(app)?.contains(sha256) {
            Ok(())
        } else {
            Err(Error::NotClaimed(app.clone()))
        }
    }

    // Getting files (sections 7 and 8)

    /// Returns a checked file, getting it first if no app has it yet. The app
    /// must have claimed it.
    pub fn get(
        &self,
        app: &AppId,
        wanted: &Wanted,
        source: &Source,
        cancel: &AtomicBool,
        on: &mut dyn FnMut(Event),
    ) -> Result<PathBuf, Error> {
        self.need_claim(app, &wanted.sha256)?;
        let _lock = self.wait_for_file(&wanted.sha256, cancel, on)?;
        let blob = self.blob_path(&wanted.sha256);
        if self.check_blob(wanted, cancel, on)? {
            self.lock()?; // Fails if the folder moved while we were checking.
            return Ok(blob);
        }
        let partial = self.partial_path(&wanted.sha256);
        let mut may_retry = true;
        loop {
            // An unfinished download may be damaged, so if using it gives a
            // wrong file, try once more without it.
            let unfinished = matches!(source, Source::Url(_)) && partial.exists();
            let result = match source {
                Source::Url(url) => download::download(url, &partial, wanted.size, cancel, on),
                Source::File(path) => {
                    remove_if_there(&partial)?;
                    // Shares disk space with the original where the disk can.
                    fs::copy(path, &partial).at(path).map(|_| ())
                }
            };
            match result.and_then(|()| self.keep(wanted, &partial, &blob, cancel, on)) {
                Err(Error::WrongContents(_) | Error::WrongSize { .. })
                    if unfinished && may_retry =>
                {
                    may_retry = false
                }
                result => return result.map(|()| blob),
            }
        }
    }

    /// Whether the file is already here and undamaged. Removes a damaged one.
    fn check_blob(
        &self,
        wanted: &Wanted,
        cancel: &AtomicBool,
        on: &mut dyn FnMut(Event),
    ) -> Result<bool, Error> {
        let path = self.blob_path(&wanted.sha256);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e).at(&path),
        };
        on(Event::Checking);
        if meta.is_file() && meta.uid() == user() && checksum(&path, cancel)? == wanted.sha256 {
            if meta.len() != wanted.size {
                return Err(Error::WrongSize {
                    expected: wanted.size,
                    actual: meta.len(),
                });
            }
            return Ok(true);
        }
        fs::remove_file(&path).at(&path)?;
        Ok(false)
    }

    /// Checks a finished download and moves it into place.
    fn keep(
        &self,
        wanted: &Wanted,
        partial: &Path,
        blob: &Path,
        cancel: &AtomicBool,
        on: &mut dyn FnMut(Event),
    ) -> Result<(), Error> {
        on(Event::Checking);
        let actual = fs::metadata(partial).at(partial)?.len();
        let problem = if actual != wanted.size {
            Some(Error::WrongSize {
                expected: wanted.size,
                actual,
            })
        } else if checksum(partial, cancel)? != wanted.sha256 {
            Some(Error::WrongContents(wanted.sha256.clone()))
        } else {
            None
        };
        if let Some(problem) = problem {
            fs::remove_file(partial).at(partial)?;
            return Err(problem);
        }
        fs::set_permissions(partial, Permissions::from_mode(0o400)).at(partial)?;
        // On a Mac this waits for the disk itself (F_FULLFSYNC), so a power
        // cut can't leave a file with the right name and the wrong contents.
        File::open(partial).and_then(|f| f.sync_all()).at(partial)?;
        // If the folder has moved, this is no longer the place for it. Holding
        // the lock stops it from moving until the file is in.
        let _lock = self.lock()?;
        fs::rename(partial, blob).at(blob)?;
        let folder = blob.parent().unwrap_or(blob);
        File::open(folder).and_then(|f| f.sync_all()).at(folder)
    }

    // Descriptions and links (sections 5 and 8)

    /// Records which files make up a model, unless another app already has.
    pub fn describe(&self, model: &Model) -> Result<Digest, Error> {
        let id = model.id()?;
        let _lock = self.lock()?;
        let path = self.root.join("models").join(format!("{id}.json"));
        if !self.described(&path, &id) {
            write_json(&path, model)?;
        }
        Ok(id)
    }

    fn described(&self, path: &Path, id: &Digest) -> bool {
        read_json::<Model>(path).is_ok_and(|m| m.id().is_ok_and(|actual| actual == *id))
    }

    /// Every valid description. They are written by other apps, so they don't
    /// prove that a model is genuine.
    pub fn models(&self) -> Result<Vec<(Digest, Model)>, Error> {
        let lock = self.lock()?;
        self.read_models(&lock)
    }

    fn read_models(&self, _: &StoreLock) -> Result<Vec<(Digest, Model)>, Error> {
        let mut found = Vec::new();
        for name in names(&self.root.join("models"))? {
            let Some(id) = name
                .strip_suffix(".json")
                .and_then(|n| n.parse::<Digest>().ok())
            else {
                continue;
            };
            if let Ok(model) = read_json::<Model>(&self.root.join("models").join(&name))
                && model.id().is_ok_and(|actual| actual == id)
            {
                found.push((id, model));
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(found)
    }

    /// Fills one of the app's own folders with links to a model's files under
    /// their real names, for engines that need them. `get` the files first.
    pub fn link(&self, app: &AppId, model: &Model, folder: &Path) -> Result<(), Error> {
        model.id()?;
        for file in &model.files {
            self.need_claim(app, &file.sha256)?;
            let link = folder.join(&file.path);
            let parent = link.parent().unwrap_or(folder);
            fs::create_dir_all(parent).at(parent)?;
            let blob = self.blob_path(&file.sha256);
            match fs::symlink_metadata(&link) {
                Ok(m) if !m.is_symlink() => return Err(Error::InTheWay(link)),
                Ok(_) if fs::read_link(&link).at(&link)? == blob => continue,
                Ok(_) => fs::remove_file(&link).at(&link)?,
                Err(_) => {}
            }
            symlink(&blob, &link).at(&link)?;
        }
        Ok(())
    }

    // Cleaning up (section 10)

    /// What `clean` would delete, so a tool can ask first.
    pub fn unused(&self) -> Result<Cleanup, Error> {
        self.sweep(false)
    }

    /// Deletes files that no app has claimed.
    pub fn clean(&self) -> Result<Cleanup, Error> {
        self.sweep(true)
    }

    fn sweep(&self, delete: bool) -> Result<Cleanup, Error> {
        // Held throughout, so no app can claim a file while it is deleted.
        let lock = self.lock()?;
        let mut claimed = BTreeSet::new();
        for name in names(&self.root.join("claims"))? {
            let app = name
                .strip_suffix(".json")
                .and_then(|n| n.parse::<AppId>().ok());
            let claim = app.map(|app| self.read_claim(&app)).transpose()?.flatten();
            claimed.extend(claim.ok_or(Error::BrokenClaim(name))?.files);
        }

        let mut found = Cleanup::default();
        for folder in ["blobs/sha256", "partial"] {
            for name in names(&self.root.join(folder))? {
                let Ok(sha256) = name.parse::<Digest>() else {
                    continue;
                };
                if claimed.contains(&sha256) {
                    continue;
                }
                // An app that is still busy with the file keeps it.
                let Some(_busy) = self.try_file_lock(&sha256)? else {
                    continue;
                };
                let path = self.root.join(folder).join(&name);
                let bytes = fs::symlink_metadata(&path).at(&path)?.len();
                if delete {
                    fs::remove_file(&path).at(&path)?;
                }
                found.files.push(Unused { sha256, bytes });
            }
        }
        if delete {
            for (id, model) in self.read_models(&lock)? {
                if !model
                    .files
                    .iter()
                    .any(|f| self.blob_path(&f.sha256).exists())
                {
                    let path = self.root.join("models").join(format!("{id}.json"));
                    fs::remove_file(&path).at(&path)?;
                }
            }
            for folder in ["", "claims", "models"] {
                self.remove_temporary(&self.root.join(folder))?;
            }
        }
        Ok(found)
    }

    /// Only safe with the store lock, when nothing can still be writing them.
    fn remove_temporary(&self, folder: &Path) -> Result<(), Error> {
        for entry in fs::read_dir(folder).at(folder)? {
            let path = entry.at(folder)?.path();
            if path
                .file_name()
                .is_some_and(|n| n.as_bytes().starts_with(b".tmp-"))
            {
                fs::remove_file(&path).at(&path)?;
            }
        }
        Ok(())
    }

    // Locks (section 7.1). Never wait for a file's lock while holding the
    // store's: two apps doing that could wait for each other forever. The
    // other way round is fine, and `keep` does it.

    fn lock(&self) -> Result<StoreLock, Error> {
        let path = self.root.join("locks/store.lock");
        let file = lock_file(&path)?;
        file.lock().at(&path)?;
        let now = location(&self.default_folder)?.unwrap_or_else(|| self.default_folder.clone());
        if now != self.root {
            Err(Error::Moved)
        } else {
            Ok(StoreLock { _file: file })
        }
    }

    fn try_file_lock(&self, sha256: &Digest) -> Result<Option<File>, Error> {
        let path = self.root.join("locks").join(format!("{sha256}.lock"));
        let file = lock_file(&path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e).at(&path),
        }
    }

    fn wait_for_file(
        &self,
        sha256: &Digest,
        cancel: &AtomicBool,
        on: &mut dyn FnMut(Event),
    ) -> Result<File, Error> {
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            if let Some(lock) = self.try_file_lock(sha256)? {
                return Ok(lock);
            }
            on(Event::Waiting);
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

/// Where the default folder says the store has moved to, if it has.
fn location(default_folder: &Path) -> Result<Option<PathBuf>, Error> {
    match read_json::<Location>(&default_folder.join("location.json")) {
        Ok(l) if l.root.is_absolute() => Ok(Some(l.root)),
        Ok(_) => Err(Error::Unavailable("location.json needs a full path".into())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::Unavailable(format!("location.json: {e}"))),
    }
}

/// Creates a folder only this user can open. Fine if it already exists.
fn private_folder(path: &Path) -> Result<(), Error> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|e| Error::Unavailable(format!("{}: {e}", path.display())))
}

/// Also run on the folders inside, which could be links to somewhere else.
fn check_folder(root: &Path) -> Result<(), Error> {
    let bad = |why: &str| Err(Error::Unavailable(format!("{} {why}", root.display())));
    let meta = fs::symlink_metadata(root).at(root)?;
    if !meta.is_dir() {
        return bad("isn't a folder");
    }
    if meta.uid() != user() {
        return bad("belongs to another user");
    }
    if meta.mode() & 0o077 != 0 {
        return bad("can be opened by other users");
    }
    let stat = statfs(root)?;
    let kind: Vec<u8> = stat
        .f_fstypename
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| *c as u8)
        .collect();
    if kind != b"apfs" || stat.f_flags & libc::MNT_LOCAL as u32 == 0 {
        return bad("isn't on a local APFS disk");
    }
    Ok(())
}

pub(crate) fn statfs(path: &Path) -> Result<libc::statfs, Error> {
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| Error::Unavailable("its path contains a zero byte".into()))?;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: `name` ends in a zero byte and `stat` is large enough. All-zero
    // bytes are a valid `statfs`, so reading it is sound either way.
    let (result, stat) = unsafe {
        (
            libc::statfs(name.as_ptr(), stat.as_mut_ptr()),
            stat.assume_init(),
        )
    };
    if result == 0 {
        Ok(stat)
    } else {
        Err(std::io::Error::last_os_error()).at(path)
    }
}

fn user() -> u32 {
    // SAFETY: takes nothing and can't fail.
    unsafe { libc::geteuid() }
}

/// Rust opens files with O_CLOEXEC, so programs we start can't keep a lock.
fn lock_file(path: &Path) -> Result<File, Error> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .at(path)
}

/// File names in a folder, without hidden ones.
fn names(folder: &Path) -> Result<Vec<String>, Error> {
    let mut names = Vec::new();
    for entry in fs::read_dir(folder).at(folder)? {
        let name = entry.at(folder)?.file_name().to_string_lossy().into_owned();
        if !name.starts_with('.') {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> std::io::Result<T> {
    let mut text = String::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?
        .read_to_string(&mut text)?;
    serde_json::from_str(&text).map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e))
}

/// Replaces a JSON file in one step, so nobody can read half of it. Needs the
/// store lock.
fn write_json(path: &Path, value: &impl Serialize) -> Result<(), Error> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let temporary = path.with_file_name(format!(".tmp-{}-{count}", std::process::id()));
    let mut text = serde_json::to_vec_pretty(value).map_err(|e| Error::Io {
        path: path.to_owned(),
        source: e.into(),
    })?;
    text.push(b'\n');
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)
        .at(&temporary)?;
    file.write_all(&text)
        .and_then(|()| file.sync_all())
        .at(&temporary)?;
    fs::rename(&temporary, path).at(path)?;
    let folder = path.parent().unwrap_or(path);
    File::open(folder).and_then(|f| f.sync_all()).at(folder)
}

pub(crate) fn remove_if_there(path: &Path) -> Result<(), Error> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e).at(path),
        _ => Ok(()),
    }
}

fn checksum(path: &Path, cancel: &AtomicBool) -> Result<Digest, Error> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .at(path)?;
    let (mut hash, mut buffer) = (Sha256::new(), vec![0; 1 << 20]);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        match file.read(&mut buffer).at(path)? {
            0 => return Ok(Digest::from_hash(hash.finalize())),
            n => hash.update(&buffer[..n]),
        }
    }
}
