//! The background service that lets local AI apps share memory.
//!
//! Apps connect to a Unix socket in a folder only this user can open. The
//! rules for sharing are in `memory-broker`; this crate gives them a clock,
//! connections and settings.

pub mod engine;
mod queue;
mod settings;
mod speech;
mod system;

pub use settings::choose_speech_model;
pub use speech::{Cancel, Engine, Loader, Text};

use memory_broker::{Action, Broker, Refusal, Request};
use model_client::protocol::{self, FromService, LoadedModel, Reason, Status, ToService};
use model_store::AppId;
use settings::Settings;
use speech::{Job, Jobs};
use std::collections::HashMap;
use std::fs::{self, DirBuilder, File, Permissions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(250);
/// An app has this long to introduce itself, or to take in a message.
const PATIENCE: Duration = Duration::from_secs(5);
/// Each takes a file handle, and macOS allows a program 256 by default.
const MOST_CLIENTS: usize = 200;
/// An app that lets this many messages pile up is disconnected.
const MOST_UNSENT: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the service is already running")]
    AlreadyRunning,
    #[error("{0} must belong to you and be closed to other users (chmod 700)")]
    Insecure(PathBuf),
    #[error("{0}: {1}")]
    Io(PathBuf, #[source] io::Error),
}

/// Runs until dropped.
pub struct Service {
    shared: Arc<Shared>,
    socket: PathBuf,
    threads: Vec<JoinHandle<()>>,
    speech: Option<JoinHandle<()>>,
    /// Keeps a second service out of this folder.
    _lock: File,
}

struct Shared {
    stopping: AtomicBool,
    /// Also those that haven't said who they are.
    connections: AtomicUsize,
    jobs: Jobs,
    state: Mutex<State>,
}

struct State {
    broker: Broker,
    clients: HashMap<u64, Connected>,
    last_client: u64,
    speech: Option<settings::Speech>,
}

struct Connected {
    outbox: SyncSender<FromService>,
    /// Shared rather than copied: a background service may only have 256 files open.
    stream: Arc<UnixStream>,
    /// Stops the speech work this app asked for.
    cancel: Cancel,
}

impl Service {
    /// Shares memory only.
    pub fn start(folder: &Path) -> Result<Self, Error> {
        Self::start_with(folder, None)
    }

    /// Shares memory, and one speech model that `load` loads.
    pub fn start_with_speech(folder: &Path, load: Loader) -> Result<Self, Error> {
        Self::start_with(folder, Some(load))
    }

    fn start_with(folder: &Path, load: Option<Loader>) -> Result<Self, Error> {
        let at = |path: &Path| {
            let path = path.to_owned();
            move |error| Error::Io(path, error)
        };
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)
            .map_err(at(folder))?;
        let info = fs::metadata(folder).map_err(at(folder))?;
        if info.uid() != system::this_user() || info.mode() & 0o077 != 0 {
            return Err(Error::Insecure(folder.to_owned()));
        }

        let lock_path = folder.join("service.lock");
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(at(&lock_path))?;
        lock.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => Error::AlreadyRunning,
            fs::TryLockError::Error(error) => Error::Io(lock_path.clone(), error),
        })?;

        let settings_path = folder.join("settings.json");
        let settings = Settings::read(folder).map_err(at(&settings_path))?;

        // We hold the lock, so a socket that is still here is a dead one.
        let socket = folder.join(protocol::SOCKET);
        match fs::remove_file(&socket) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(Error::Io(socket, error));
            }
            _ => {}
        }
        let listener = UnixListener::bind(&socket).map_err(at(&socket))?;
        fs::set_permissions(&socket, Permissions::from_mode(0o600)).map_err(at(&socket))?;

        let broker = Broker::new(settings.memory_limit, settings.idle_after);
        let shared = Arc::new(Shared {
            stopping: AtomicBool::new(false),
            connections: AtomicUsize::new(0),
            jobs: speech::jobs(),
            state: Mutex::new(State {
                broker,
                clients: HashMap::new(),
                last_client: 0,
                speech: settings.speech.clone(),
            }),
        });
        let accepting = shared.clone();
        let ticking = shared.clone();
        let speech = load.map(|load| {
            let (shared, folder) = (shared.clone(), folder.to_owned());
            std::thread::spawn(move || speech::work(&shared, &folder, load))
        });
        if speech.is_none() {
            shared.jobs.close();
        }
        let folder = folder.to_owned();
        let threads = vec![
            std::thread::spawn(move || accept(&accepting, &listener)),
            std::thread::spawn(move || tick(&ticking, &folder, settings)),
        ];
        Ok(Self {
            shared,
            socket,
            threads,
            speech,
            _lock: lock,
        })
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        self.shared.jobs.close();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        let _ = fs::remove_file(&self.socket);
        for (_, client) in self.shared.state().clients.drain() {
            client.cancel.cancel();
            let _ = client.stream.shutdown(Shutdown::Both);
        }
        // Last, because it is an app too: it may be waiting for memory, and
        // losing its connection ends that.
        if let Some(speech) = self.speech.take() {
            let _ = speech.join();
        }
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }
}

impl State {
    fn send(&mut self, client: u64, message: FromService) {
        if let Some(connected) = self.clients.get(&client)
            && connected.outbox.try_send(message).is_err()
        {
            // It isn't reading. Its own thread notices and cleans up.
            let _ = connected.stream.shutdown(Shutdown::Both);
        }
    }

    fn carry_out(&mut self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Grant {
                    client,
                    request,
                    lease,
                } => {
                    self.send(client, FromService::Granted { request, lease });
                }
                Action::Refuse {
                    client,
                    request,
                    why,
                } => {
                    let reason = match why {
                        Refusal::TooBig { limit } => Reason::TooBig { limit },
                        Refusal::Full { in_use_by } => Reason::Full { in_use_by },
                    };
                    self.send(client, FromService::Refused { request, reason });
                }
                Action::Unload { client, lease } => {
                    self.send(client, FromService::Unload { lease })
                }
            }
        }
    }

    fn status(&self) -> Status {
        let models = self.broker.loaded().into_iter().map(|m| LoadedModel {
            app: m.app,
            model: m.model,
            bytes: m.bytes,
            busy: m.busy,
        });
        Status {
            limit: self.broker.limit(),
            used: self.broker.used(),
            models: models.collect(),
        }
    }
}

fn tick(shared: &Shared, folder: &Path, mut settings: Settings) {
    let mut complained = false;
    while !shared.is_stopping() {
        std::thread::sleep(TICK);
        let new = Settings::read(folder);
        let mut state = shared.state();
        let now = Instant::now();
        match new {
            Ok(new) => {
                complained = false;
                if new != settings {
                    let actions = state
                        .broker
                        .configure(now, new.memory_limit, new.idle_after);
                    state.carry_out(actions);
                    state.speech.clone_from(&new.speech);
                    settings = new;
                }
            }
            Err(error) if !complained => {
                complained = true;
                eprintln!("settings.json: {error}. Keeping the previous settings.");
            }
            Err(_) => {}
        }
        let actions = state.broker.tick(now, system::memory_pressure());
        state.carry_out(actions);
    }
}

fn accept(shared: &Arc<Shared>, listener: &UnixListener) {
    while !shared.is_stopping() {
        if !system::wait_for_connection(listener, TICK) {
            continue;
        }
        let Ok((stream, _)) = listener.accept() else {
            // Most likely too many open files. Don't spin until that passes.
            std::thread::sleep(TICK);
            continue;
        };
        if shared.connections.fetch_add(1, Ordering::SeqCst) >= MOST_CLIENTS {
            shared.connections.fetch_sub(1, Ordering::SeqCst);
            reject(&stream, "too many apps are connected".into());
            continue;
        }
        let serving = shared.clone();
        let started = std::thread::Builder::new().spawn(move || {
            serve(&serving, stream);
            serving.connections.fetch_sub(1, Ordering::SeqCst);
        });
        if started.is_err() {
            shared.connections.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Talks to one app until it leaves.
fn serve(shared: &Shared, stream: UnixStream) {
    let stream = Arc::new(stream);
    let mut reader = BufReader::new(&*stream);
    let app = match introduce(&stream, &mut reader) {
        Ok(introduced) => introduced,
        Err(reason) => return reject(&stream, reason),
    };
    let (outbox, messages) = sync_channel(MOST_UNSENT);
    let cancel = Cancel::default();
    let client = {
        let mut state = shared.state();
        // Checked under the lock, so stopping can't miss a new client.
        if shared.is_stopping() {
            return;
        }
        state.last_client += 1;
        let client = state.last_client;
        state.clients.insert(
            client,
            Connected {
                outbox,
                stream: stream.clone(),
                cancel: cancel.clone(),
            },
        );
        state.send(
            client,
            FromService::Welcome {
                version: protocol::VERSION,
            },
        );
        client
    };
    let writing = stream.clone();
    let writer = std::thread::spawn(move || write(&writing, &messages));

    while let Ok(Some(message)) = protocol::read::<ToService>(&mut reader) {
        // Before the lock, because reading the sound takes a while.
        if let ToService::Transcribe {
            request,
            samples,
            language,
        } = message
        {
            // Sound is sent in one go, so a long pause means it won't come.
            let _ = stream.set_read_timeout(Some(PATIENCE));
            let Ok(audio) = read_sound(&mut reader, samples) else {
                break;
            };
            let _ = stream.set_read_timeout(None);
            let refused = match audio {
                Ok(audio) => {
                    let job = Job {
                        client,
                        request,
                        audio,
                        language,
                        cancel: cancel.clone(),
                    };
                    let pushed = shared.jobs.push(app.as_str(), client, job);
                    pushed
                        .err()
                        .map(|_| "This app already has too many requests waiting.")
                }
                Err(reason) => Some(reason),
            };
            if let Some(reason) = refused {
                let reason = reason.into();
                shared
                    .state()
                    .send(client, FromService::Failed { request, reason });
            }
            continue;
        }
        let now = Instant::now();
        let mut state = shared.state();
        let actions = match message {
            ToService::Hello { .. } | ToService::Transcribe { .. } => break,
            ToService::Acquire {
                request,
                model,
                bytes,
                wait_ms,
            } => state.broker.acquire(
                now,
                Request {
                    client,
                    id: request,
                    app: app.to_string(),
                    // Only shown to the user, so a very long name can be cut.
                    model: model.chars().take(200).collect(),
                    bytes,
                    wait: Duration::from_millis(wait_ms),
                },
            ),
            ToService::Busy { lease } => state.broker.busy(now, client, lease),
            ToService::Idle { lease } => state.broker.idle(now, client, lease),
            ToService::Released { lease } => state.broker.released(now, client, lease),
            ToService::Status { request } => {
                let status = state.status();
                state.send(client, FromService::Status { request, status });
                continue;
            }
        };
        state.carry_out(actions);
    }

    let _ = stream.shutdown(Shutdown::Both);
    cancel.cancel();
    shared.jobs.remove_client(client);
    {
        let mut state = shared.state();
        // Dropping the outbox ends the writer.
        state.clients.remove(&client);
        let actions = state.broker.disconnected(Instant::now(), client);
        state.carry_out(actions);
    }
    let _ = writer.join();
}

fn introduce(stream: &UnixStream, reader: &mut impl BufRead) -> Result<AppId, String> {
    let failed = |error: io::Error| error.to_string();
    if system::user_of(stream).map_err(failed)? != system::this_user() {
        return Err("this service belongs to another user".into());
    }
    stream.set_read_timeout(Some(PATIENCE)).map_err(failed)?;
    stream.set_write_timeout(Some(PATIENCE)).map_err(failed)?;
    match protocol::read(reader) {
        Ok(Some(ToService::Hello {
            version: protocol::VERSION,
            app,
        })) => {
            let app = app.parse().map_err(|error| format!("{error}"))?;
            stream.set_read_timeout(None).map_err(failed)?;
            Ok(app)
        }
        Ok(Some(ToService::Hello { version, .. })) => Err(format!(
            "this service speaks version {}, not {version}",
            protocol::VERSION
        )),
        Ok(_) => Err("the first message must be hello".into()),
        Err(error) => Err(failed(error)),
    }
}

fn reject(mut stream: &UnixStream, reason: String) {
    let _ = stream.write_all(&protocol::line(&FromService::Rejected { reason }));
}

fn write(mut stream: &UnixStream, messages: &Receiver<FromService>) {
    for message in messages {
        if stream.write_all(&protocol::line(&message)).is_err() {
            // Ends the thread that reads from this app too.
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
    }
}

/// Reads all of it even if it is no use, because the next message comes after
/// it. The outer error means the connection is lost.
fn read_sound(
    reader: &mut impl BufRead,
    samples: u64,
) -> io::Result<Result<Vec<f32>, &'static str>> {
    let length = samples.checked_mul(4).ok_or(io::ErrorKind::InvalidData)?;
    let mut bytes = Vec::new();
    let mut sound = reader.take(length);
    if samples > protocol::MAX_SAMPLES {
        io::copy(&mut sound, &mut io::sink())?;
        return Ok(Err(
            "That is more than 10 minutes of sound. Send it in parts.",
        ));
    }
    sound.read_to_end(&mut bytes)?;
    if bytes.len() as u64 != length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let (numbers, _) = bytes.as_chunks::<4>();
    let audio: Vec<f32> = numbers.iter().map(|n| f32::from_le_bytes(*n)).collect();
    if audio.iter().any(|sample| !sample.is_finite()) {
        return Ok(Err("That is not sound: some samples are not numbers."));
    }
    Ok(Ok(audio))
}
