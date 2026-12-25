//! Lets an app share this computer's memory with other local AI apps.
//!
//! Wrap each model in a [`SharedModel`]. It is loaded when first used, and
//! unloaded when another app needs the memory or after it has been idle for a
//! while. It is never unloaded while in use.

pub mod protocol;
mod speech;

pub use speech::{SpeechError, Transcript};

use protocol::{FromService, Reason, Status, ToService};
use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

/// How long the service may take to answer something that needs no waiting.
const ANSWER: Duration = Duration::from_secs(5);
/// How often to look for a service that went away.
const REJOIN: Duration = Duration::from_secs(1);
/// Longer waits are cut to this, because a time can't be infinitely far away.
const LONGEST_WAIT: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, thiserror::Error)]
pub enum Error<E = std::convert::Infallible> {
    #[error("the shared model service isn't running")]
    NotRunning,
    #[error("the service refused this app: {0}")]
    Rejected(String),
    #[error("the connection to the service was lost")]
    Disconnected,
    #[error("the model needs more than the whole memory limit of {limit} bytes")]
    TooBig { limit: u64 },
    #[error("no memory became free in time; in use by {}", in_use_by.join(", "))]
    Full { in_use_by: Vec<String> },
    #[error("the model didn't load: {0}")]
    Load(E),
}

impl Error {
    fn into_any<E>(self) -> Error<E> {
        match self {
            Error::NotRunning => Error::NotRunning,
            Error::Rejected(reason) => Error::Rejected(reason),
            Error::Disconnected => Error::Disconnected,
            Error::TooBig { limit } => Error::TooBig { limit },
            Error::Full { in_use_by } => Error::Full { in_use_by },
            Error::Load(never) => match never {},
        }
    }
}

/// Everything behind these locks stays valid if a thread panics.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One app's connection to the service. Connects when first needed, and again
/// if the service restarts.
#[derive(Clone)]
pub struct Client(Arc<Inner>);

struct Inner {
    app: String,
    folder: PathBuf,
    connection: Mutex<Option<Arc<Connection>>>,
    slots: Mutex<Vec<Weak<dyn Slot>>>,
}

impl Client {
    /// `app` is the app's bundle identifier, such as `com.example.notes`.
    pub fn new(app: &str) -> Self {
        Self::with_folder(app, &protocol::default_folder().unwrap_or_default())
    }

    /// For a service started with another folder.
    pub fn with_folder(app: &str, folder: &Path) -> Self {
        Self(Arc::new(Inner {
            app: app.into(),
            folder: folder.into(),
            connection: Mutex::default(),
            slots: Mutex::default(),
        }))
    }

    /// The memory limit and which models are loaded.
    pub fn status(&self) -> Result<Status, Error> {
        match self
            .0
            .ask(ANSWER, |request| ToService::Status { request })?
            .1
        {
            FromService::Status { status, .. } => Ok(status),
            _ => Err(Error::Disconnected),
        }
    }

    /// A model that needs about `bytes` of memory. Nothing is loaded yet.
    pub fn model<T: Send + 'static, E: 'static>(
        &self,
        name: &str,
        bytes: u64,
        load: impl Fn() -> Result<T, E> + Send + Sync + 'static,
    ) -> SharedModel<T, E> {
        let shared = Arc::new(Shared {
            client: self.0.clone(),
            name: name.into(),
            bytes,
            load: Box::new(load),
            state: Mutex::new(State {
                value: Value::Empty,
                lease: None,
            }),
            changed: Condvar::new(),
        });
        let slot: Arc<dyn Slot> = shared.clone();
        let mut slots = lock(&self.0.slots);
        slots.retain(|s| s.strong_count() > 0);
        slots.push(Arc::downgrade(&slot));
        SharedModel(shared)
    }
}

struct Connection {
    stream: UnixStream,
    writing: Mutex<()>,
    alive: AtomicBool,
    answers: Mutex<Answers>,
    answered: Condvar,
}

#[derive(Default)]
struct Answers {
    last_request: u64,
    /// `None` until the answer arrives.
    pending: HashMap<u64, Option<FromService>>,
}

impl Connection {
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn send(&self, message: &ToService) -> Result<(), Error> {
        let _writing = lock(&self.writing);
        if self.is_alive() && (&self.stream).write_all(&protocol::line(message)).is_ok() {
            return Ok(());
        }
        // Half a line may have been written, so this connection is finished.
        self.close();
        Err(Error::Disconnected)
    }

    fn close(&self) {
        self.alive.store(false, Ordering::SeqCst);
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        // Taking the lock means nobody misses this between checking and waiting.
        let _answers = lock(&self.answers);
        self.answered.notify_all();
    }

    fn ask(
        &self,
        wait: Duration,
        message: impl Fn(u64) -> ToService,
    ) -> Result<FromService, Error> {
        let request = {
            let mut answers = lock(&self.answers);
            answers.last_request += 1;
            let request = answers.last_request;
            answers.pending.insert(request, None);
            request
        };
        let sent = self.send(&message(request));
        let started = Instant::now();
        let mut answers = lock(&self.answers);
        loop {
            if let Some(Some(_)) = answers.pending.get(&request) {
                return answers
                    .pending
                    .remove(&request)
                    .flatten()
                    .ok_or(Error::Disconnected);
            }
            let left = wait.saturating_sub(started.elapsed());
            if sent.is_err() || !self.is_alive() || left.is_zero() {
                answers.pending.remove(&request);
                self.alive.store(false, Ordering::SeqCst);
                drop(answers);
                // An answer that comes too late could grant memory nobody uses.
                self.close();
                return Err(Error::Disconnected);
            }
            answers = self
                .answered
                .wait_timeout(answers, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(connection) = lock(&self.connection).take() {
            connection.close();
        }
    }
}

impl Inner {
    fn connect(self: &Arc<Self>) -> Result<Arc<Connection>, Error> {
        let mut current = lock(&self.connection);
        if let Some(connection) = current.as_ref().filter(|c| c.is_alive()) {
            return Ok(connection.clone());
        }
        let stream = UnixStream::connect(self.folder.join(protocol::SOCKET))
            .map_err(|_| Error::NotRunning)?;
        let lost = |_| Error::Disconnected;
        stream.set_read_timeout(Some(ANSWER)).map_err(lost)?;
        stream.set_write_timeout(Some(ANSWER)).map_err(lost)?;
        let hello = ToService::Hello {
            version: protocol::VERSION,
            app: self.app.clone(),
        };
        // If this fails, the service may still have said why.
        let _ = (&stream).write_all(&protocol::line(&hello));
        let mut reader = BufReader::new(stream.try_clone().map_err(lost)?);
        match protocol::read(&mut reader).map_err(lost)? {
            Some(FromService::Welcome { .. }) => {}
            Some(FromService::Rejected { reason }) => return Err(Error::Rejected(reason)),
            _ => return Err(Error::Disconnected),
        }
        stream.set_read_timeout(None).map_err(lost)?;
        let connection = Arc::new(Connection {
            stream,
            writing: Mutex::new(()),
            alive: AtomicBool::new(true),
            answers: Mutex::default(),
            answered: Condvar::new(),
        });
        *current = Some(connection.clone());
        let (inner, listening) = (Arc::downgrade(self), connection.clone());
        std::thread::spawn(move || {
            listen(&inner, &listening, reader);
            listening.close();
            rejoin(&inner);
        });
        Ok(connection)
    }

    /// Tries once more on a new connection, in case the service restarted.
    fn ask(
        self: &Arc<Self>,
        wait: Duration,
        message: impl Fn(u64) -> ToService,
    ) -> Result<(Arc<Connection>, FromService), Error> {
        let connection = self.connect()?;
        if let Ok(answer) = connection.ask(wait, &message) {
            return Ok((connection, answer));
        }
        let connection = self.connect()?;
        let answer = connection.ask(wait, &message)?;
        Ok((connection, answer))
    }

    fn slots(&self) -> Vec<Arc<dyn Slot>> {
        lock(&self.slots).iter().filter_map(Weak::upgrade).collect()
    }
}

fn listen(inner: &Weak<Inner>, connection: &Arc<Connection>, mut reader: BufReader<UnixStream>) {
    while let Ok(Some(message)) = protocol::read::<FromService>(&mut reader) {
        match message {
            FromService::Granted { request, .. }
            | FromService::Refused { request, .. }
            | FromService::Status { request, .. } => {
                if let Some(answer) = lock(&connection.answers).pending.get_mut(&request) {
                    *answer = Some(message);
                    connection.answered.notify_all();
                }
            }
            FromService::Unload { lease } => {
                let Some(inner) = inner.upgrade() else { return };
                let lease = Lease {
                    id: lease,
                    connection: connection.clone(),
                };
                for slot in inner.slots() {
                    slot.unload(&lease);
                }
            }
            _ => {}
        }
    }
}

/// After the service went away, tells the new one about models still loaded.
fn rejoin(inner: &Weak<Inner>) {
    loop {
        std::thread::sleep(REJOIN);
        let Some(inner) = inner.upgrade() else { return };
        // Not `all`, which would stop at the first model that is in use.
        let left = inner.slots().iter().filter(|s| !s.rejoin()).count();
        if left == 0 {
            return;
        }
    }
}

/// Permission to keep a model loaded. It ends with the connection.
#[derive(Clone)]
struct Lease {
    id: u64,
    connection: Arc<Connection>,
}

impl PartialEq for Lease {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && Arc::ptr_eq(&self.connection, &other.connection)
    }
}

impl Lease {
    fn say(&self, message: fn(u64) -> ToService) -> bool {
        self.connection.send(&message(self.id)).is_ok()
    }
    fn busy(&self) -> bool {
        self.say(|lease| ToService::Busy { lease })
    }
    fn idle(&self) -> bool {
        self.say(|lease| ToService::Idle { lease })
    }
    fn released(&self) -> bool {
        self.say(|lease| ToService::Released { lease })
    }
}

/// A model of any type, as the connection sees it.
trait Slot: Send + Sync {
    fn unload(&self, lease: &Lease);
    /// Whether the service knows about this model, or there is nothing to know.
    fn rejoin(&self) -> bool;
}

/// A model that shares memory with other apps.
pub struct SharedModel<T: Send + 'static, E: 'static>(Arc<Shared<T, E>>);

type Load<T, E> = Box<dyn Fn() -> Result<T, E> + Send + Sync>;

struct Shared<T: Send + 'static, E: 'static> {
    client: Arc<Inner>,
    name: String,
    bytes: u64,
    load: Load<T, E>,
    state: Mutex<State<T>>,
    changed: Condvar,
}

struct State<T> {
    value: Value<T>,
    lease: Option<Lease>,
}

enum Value<T> {
    Empty,
    Idle(T),
    /// Taken out by whoever is using or loading it.
    InUse,
}

impl<T: Send + 'static, E: 'static> SharedModel<T, E> {
    /// Uses the model, loading it first if needed. Waits up to `wait` for
    /// other threads and for memory; loading comes on top of that.
    ///
    /// If the service stops, a loaded model keeps working. Otherwise the error
    /// is [`Error::NotRunning`], and the app decides whether to go on alone.
    pub fn with<R>(&self, wait: Duration, run: impl FnOnce(&mut T) -> R) -> Result<R, Error<E>> {
        let shared = &*self.0;
        let until = Instant::now() + wait.min(LONGEST_WAIT);
        let mut using = shared.take(until)?;
        shared.ensure_loaded(&mut using, until)?;
        let Some(value) = using.value.as_mut() else {
            return Err(Error::Disconnected);
        };
        let result = run(value);
        using.finished = true;
        Ok(result)
    }

    pub fn is_loaded(&self) -> bool {
        !matches!(lock(&self.0.state).value, Value::Empty)
    }
}

/// Holds the model while it is in use, and puts it back afterwards. After a
/// panic or an error the model is unloaded instead.
struct Using<'a, T: Send + 'static, E: 'static> {
    shared: &'a Shared<T, E>,
    value: Option<T>,
    lease: Option<Lease>,
    finished: bool,
}

impl<T: Send + 'static, E: 'static> Using<'_, T, E> {
    /// Frees the memory first, and only then says so.
    fn discard(&mut self) {
        self.value = None;
        if let Some(lease) = self.lease.take() {
            lease.released();
        }
    }
}

impl<T: Send + 'static, E: 'static> Drop for Using<'_, T, E> {
    fn drop(&mut self) {
        if !self.finished {
            self.discard();
        }
        let mut state = lock(&self.shared.state);
        state.lease = self.lease.take();
        state.value = self.value.take().map_or(Value::Empty, Value::Idle);
        // Said under the lock, so a request to unload always sees the truth.
        if let Some(lease) = &state.lease {
            lease.idle();
        }
        self.shared.changed.notify_one();
    }
}

impl<T: Send + 'static, E: 'static> Shared<T, E> {
    fn take(&self, until: Instant) -> Result<Using<'_, T, E>, Error<E>> {
        let mut state = lock(&self.state);
        while matches!(state.value, Value::InUse) {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::Full {
                    in_use_by: vec![self.client.app.clone()],
                });
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        Ok(self.start_using(&mut state))
    }

    fn start_using(&self, state: &mut State<T>) -> Using<'_, T, E> {
        let value = match std::mem::replace(&mut state.value, Value::InUse) {
            Value::Idle(value) => Some(value),
            _ => None,
        };
        // The lease stays in the state too, to answer requests to unload.
        Using {
            shared: self,
            value,
            lease: state.lease.clone(),
            finished: false,
        }
    }

    /// Asks a restarted service for room for a model that is still loaded, and
    /// unloads it if there is none. False if there is no service.
    fn renew(&self, using: &mut Using<'_, T, E>) -> bool {
        using.lease = None;
        match self.acquire(Duration::ZERO) {
            Ok(lease) => self.hold(using, lease),
            Err(Error::NotRunning | Error::Disconnected) => return false,
            Err(_) => using.discard(),
        }
        true
    }

    fn ensure_loaded(&self, using: &mut Using<'_, T, E>, until: Instant) -> Result<(), Error<E>> {
        if using.value.is_some() {
            if using.lease.as_ref().is_some_and(Lease::busy) {
                return Ok(());
            }
            self.renew(using);
            if using.value.is_some() {
                return Ok(());
            }
        }
        let lease = self
            .acquire(until.saturating_duration_since(Instant::now()))
            .map_err(Error::into_any)?;
        self.hold(using, lease);
        using.value = Some((self.load)().map_err(Error::Load)?);
        Ok(())
    }

    fn hold(&self, using: &mut Using<'_, T, E>, lease: Lease) {
        lock(&self.state).lease = Some(lease.clone());
        using.lease = Some(lease);
    }

    fn acquire(&self, wait: Duration) -> Result<Lease, Error> {
        let wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
        let (connection, answer) =
            self.client
                .ask(wait.saturating_add(ANSWER), |request| ToService::Acquire {
                    request,
                    model: self.name.clone(),
                    bytes: self.bytes,
                    wait_ms,
                })?;
        match answer {
            FromService::Granted { lease, .. } => Ok(Lease {
                id: lease,
                connection,
            }),
            FromService::Refused {
                reason: Reason::TooBig { limit },
                ..
            } => Err(Error::TooBig { limit }),
            FromService::Refused {
                reason: Reason::Full { in_use_by },
                ..
            } => Err(Error::Full { in_use_by }),
            _ => Err(Error::Disconnected),
        }
    }
}

impl<T: Send + 'static, E: 'static> Slot for Shared<T, E> {
    fn unload(&self, lease: &Lease) {
        let mut state = lock(&self.state);
        if state.lease.as_ref() != Some(lease) {
            return;
        }
        if matches!(state.value, Value::InUse) {
            lease.busy();
            return;
        }
        let using = self.start_using(&mut state);
        // Freeing a big model takes a while, so others mustn't wait for the lock.
        drop(state);
        drop(using);
    }

    fn rejoin(&self) -> bool {
        let mut state = lock(&self.state);
        match (&state.value, &state.lease) {
            (Value::Empty, _) => return true,
            (_, Some(lease)) if lease.connection.is_alive() => return true,
            (Value::InUse, _) => return false,
            _ => {}
        }
        let mut using = self.start_using(&mut state);
        drop(state);
        let known = self.renew(&mut using);
        using.finished = using.value.is_some();
        known
    }
}

impl<T: Send + 'static, E: 'static> Drop for Shared<T, E> {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        state.value = Value::Empty;
        if let Some(lease) = state.lease.take() {
            lease.released();
        }
    }
}
