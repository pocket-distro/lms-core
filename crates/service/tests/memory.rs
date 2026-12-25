//! Apps sharing one memory limit through a running service.

use model_client::protocol::Status;
use model_client::{Client, Error, SharedModel};
use model_service::Service;
use std::convert::Infallible;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The tests hold both ends, and macOS allows a program 256 files by default.
fn allow_many_handles() {
    let more = libc::rlimit {
        rlim_cur: 2048,
        rlim_max: libc::RLIM_INFINITY,
    };
    // SAFETY: `more` is valid for the whole call.
    let result = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const more) };
    assert_eq!(result, 0);
}

/// Held by tests that open or count many file handles.
static HANDLES: std::sync::Mutex<()> = std::sync::Mutex::new(());
const LONG: Duration = Duration::from_secs(20);

struct Fixture {
    _dir: tempfile::TempDir,
    folder: PathBuf,
    service: Option<Service>,
}

fn fixture(limit: u64, idle_seconds: u64) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Service");
    fs::create_dir(&folder).unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    settings(&folder, limit, idle_seconds);
    let service = Some(Service::start(&folder).unwrap());
    Fixture {
        _dir: dir,
        folder,
        service,
    }
}

fn settings(folder: &Path, limit: u64, idle_seconds: u64) {
    let text = format!(r#"{{"memoryLimitBytes":{limit},"idleSeconds":{idle_seconds}}}"#);
    fs::write(folder.join("settings.new"), text).unwrap();
    fs::rename(folder.join("settings.new"), folder.join("settings.json")).unwrap();
}

/// Pretend weights that count how much is really in memory.
struct Weights {
    bytes: u64,
    total: Arc<AtomicU64>,
}
impl Drop for Weights {
    fn drop(&mut self) {
        self.total.fetch_sub(self.bytes, Ordering::SeqCst);
    }
}

fn model(
    client: &Client,
    bytes: u64,
    total: &Arc<AtomicU64>,
    limit: u64,
) -> SharedModel<Weights, Infallible> {
    let total = total.clone();
    client.model("weights", bytes, move || {
        let now = total.fetch_add(bytes, Ordering::SeqCst) + bytes;
        assert!(now <= limit, "{now} bytes loaded with a limit of {limit}");
        Ok(Weights {
            bytes,
            total: total.clone(),
        })
    })
}

fn app(f: &Fixture, name: &str) -> Client {
    Client::with_folder(&format!("com.example.{name}"), &f.folder)
}

fn wait_until(what: &str, mut check: impl FnMut() -> bool) {
    let started = Instant::now();
    while !check() {
        assert!(started.elapsed() < LONG, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn two_apps_take_turns_when_both_models_do_not_fit() {
    let f = fixture(10, 600);
    let total = Arc::new(AtomicU64::new(0));
    let (a, b) = (
        model(&app(&f, "a"), 6, &total, 10),
        model(&app(&f, "b"), 6, &total, 10),
    );
    for _ in 0..20 {
        a.with(LONG, |w| assert_eq!(w.bytes, 6)).unwrap();
        assert!(a.is_loaded());
        b.with(LONG, |w| assert_eq!(w.bytes, 6)).unwrap();
        assert!(b.is_loaded() && !a.is_loaded());
    }
}

#[test]
fn both_stay_loaded_when_they_fit() {
    let f = fixture(12, 600);
    let total = Arc::new(AtomicU64::new(0));
    let (client, other) = (app(&f, "a"), app(&f, "b"));
    let (a, b) = (model(&client, 6, &total, 12), model(&other, 6, &total, 12));
    a.with(LONG, |_| ()).unwrap();
    b.with(LONG, |_| ()).unwrap();
    assert!(a.is_loaded() && b.is_loaded());
    let status: Status = client.status().unwrap();
    assert_eq!(
        (status.limit, status.used, status.models.len()),
        (12, 12, 2)
    );
    drop(a);
    wait_until("dropping a model frees its memory", || {
        client.status().unwrap().used == 6
    });
}

#[test]
fn a_busy_model_is_left_alone_and_the_other_app_is_told_who_has_the_memory() {
    let f = fixture(10, 600);
    let total = Arc::new(AtomicU64::new(0));
    let (a, b) = (
        model(&app(&f, "a"), 6, &total, 10),
        model(&app(&f, "b"), 6, &total, 10),
    );
    a.with(LONG, |_| {
        let refused = b.with(Duration::from_millis(600), |_| ());
        assert!(
            matches!(&refused, Err(Error::Full { in_use_by }) if in_use_by == &["com.example.a"]),
            "{:?}",
            refused.err()
        );
        assert_eq!(total.load(Ordering::SeqCst), 6);
    })
    .unwrap();
    b.with(LONG, |_| ()).unwrap();
    let huge = model(&app(&f, "c"), 11, &total, 10);
    assert!(matches!(
        huge.with(LONG, |_| ()),
        Err(Error::TooBig { limit: 10 })
    ));
}

#[test]
fn an_idle_model_is_unloaded_and_loads_again_when_needed() {
    let f = fixture(10, 1);
    let total = Arc::new(AtomicU64::new(0));
    let a = model(&app(&f, "a"), 6, &total, 10);
    a.with(LONG, |_| std::thread::sleep(Duration::from_millis(2500)))
        .unwrap();
    assert!(a.is_loaded());
    wait_until("idle model is unloaded", || {
        total.load(Ordering::SeqCst) == 0
    });
    assert!(!a.is_loaded());
    a.with(LONG, |_| ()).unwrap();
}

#[test]
fn a_new_limit_applies_without_restarting() {
    let f = fixture(10, 600);
    let total = Arc::new(AtomicU64::new(0));
    let client = app(&f, "a");
    let a = model(&client, 6, &total, 10);
    a.with(LONG, |_| ()).unwrap();
    settings(&f.folder, 5, 600);
    wait_until("the model is unloaded", || !a.is_loaded());
    // A mistake in the file keeps the last good settings.
    fs::write(f.folder.join("settings.json"), "{").unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(client.status().unwrap().limit, 5);
}

#[test]
fn many_threads_and_apps_never_go_over_the_limit() {
    let f = fixture(10, 600);
    let total = Arc::new(AtomicU64::new(0));
    std::thread::scope(|s| {
        for n in 0..5u64 {
            let shared = Arc::new(model(&app(&f, &format!("a{n}")), 3 + n, &total, 10));
            for _ in 0..2 {
                let shared = shared.clone();
                s.spawn(move || {
                    for _ in 0..40 {
                        shared
                            .with(LONG, |w| {
                                assert_eq!(w.bytes, 3 + n);
                                std::thread::sleep(Duration::from_micros(300))
                            })
                            .unwrap();
                    }
                });
            }
        }
    });
}

#[test]
fn a_failure_while_loading_or_using_a_model_gives_the_memory_back() {
    let f = fixture(10, 600);
    let client = app(&f, "a");
    let broken = client.model("broken", 6, || Err::<(), _>("bad file"));
    assert!(matches!(
        broken.with(LONG, |_| ()),
        Err(Error::Load("bad file"))
    ));
    wait_until("memory is back", || client.status().unwrap().used == 0);
    let total = Arc::new(AtomicU64::new(0));
    let a = model(&client, 6, &total, 10);
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        a.with(LONG, |_| panic!("on purpose"))
    }));
    assert!(panic.is_err());
    assert_eq!(total.load(Ordering::SeqCst), 0);
    wait_until("memory is back", || client.status().unwrap().used == 0);
    a.with(LONG, |_| ()).unwrap();
}

#[test]
fn apps_keep_working_when_the_service_stops_and_rejoin_when_it_returns() {
    let mut f = fixture(10, 600);
    let total = Arc::new(AtomicU64::new(0));
    let client = app(&f, "a");
    let a = model(&client, 6, &total, 10);
    a.with(LONG, |_| ()).unwrap();
    drop(f.service.take());
    a.with(LONG, |_| ()).unwrap();
    assert!(matches!(client.status(), Err(Error::NotRunning)));
    f.service = Some(Service::start(&f.folder).unwrap());
    a.with(LONG, |_| ()).unwrap();
    assert_eq!(client.status().unwrap().used, 6);
    assert_eq!(total.load(Ordering::SeqCst), 6);
}

#[test]
fn a_restarted_service_learns_about_idle_models_without_being_asked() {
    let mut f = fixture(10, 600);
    let total = Arc::new(AtomicU64::new(0));
    let client = app(&f, "a");
    let a = model(&client, 6, &total, 10);
    a.with(LONG, |_| ()).unwrap();
    drop(f.service.take());
    f.service = Some(Service::start(&f.folder).unwrap());
    let other = app(&f, "b");
    wait_until("the model is counted again", || {
        other.status().unwrap().used == 6
    });
    assert_eq!(total.load(Ordering::SeqCst), 6);
    // With a limit that no longer has room, it is unloaded instead.
    drop(f.service.take());
    settings(&f.folder, 5, 600);
    f.service = Some(Service::start(&f.folder).unwrap());
    wait_until("the model is unloaded", || {
        total.load(Ordering::SeqCst) == 0
    });
}

#[test]
fn a_model_in_use_during_a_restart_is_counted_again_afterwards() {
    let mut f = fixture(10, 600);
    let total = Arc::new(AtomicU64::new(0));
    let a = model(&app(&f, "a"), 6, &total, 10);
    a.with(LONG, |_| {
        drop(f.service.take());
        f.service = Some(Service::start(&f.folder).unwrap());
        // Long enough for the client to look for the new service while busy.
        std::thread::sleep(Duration::from_millis(1500));
    })
    .unwrap();
    let other = app(&f, "b");
    wait_until("the model is counted again", || {
        other.status().unwrap().used == 6
    });
}

#[test]
fn waiting_without_a_limit_is_allowed() {
    let f = fixture(10, 600);
    let total = Arc::new(AtomicU64::new(0));
    let a = model(&app(&f, "a"), 6, &total, 10);
    a.with(Duration::MAX, |_| ()).unwrap();
}

#[test]
fn a_misspelled_setting_is_reported() {
    let f = fixture(10, 600);
    let other = f._dir.path().join("Other");
    fs::create_dir(&other).unwrap();
    fs::set_permissions(&other, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(other.join("settings.json"), r#"{"memory_limit":5}"#).unwrap();
    let error = Service::start(&other).err().unwrap().to_string();
    assert!(error.contains("settings.json"), "{error}");
}

#[test]
fn many_connected_apps_use_few_file_handles() {
    let _alone = HANDLES.lock();
    allow_many_handles();
    let f = fixture(10, 600);
    let open = || fs::read_dir("/dev/fd").unwrap().count();
    let before = open();
    let clients: Vec<_> = (0..80).map(|n| app(&f, &format!("a{n}"))).collect();
    clients.iter().for_each(|c| assert!(c.status().is_ok()));
    // Two on this side (the client reads and writes), one in the service. Other
    // tests run in this process too, so leave them some room.
    let each = (open().saturating_sub(before)) / clients.len();
    assert!(each <= 3, "{each} handles for each app");
}

#[test]
fn a_folder_open_to_other_users_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        Service::start(dir.path()),
        Err(model_service::Error::Insecure(_))
    ));
}

#[test]
fn only_one_service_runs_and_only_this_user_can_reach_it() {
    let f = fixture(10, 600);
    assert!(matches!(
        Service::start(&f.folder),
        Err(model_service::Error::AlreadyRunning)
    ));
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        (mode(&f.folder), mode(&f.folder.join("service.sock"))),
        (0o700, 0o600)
    );
}

#[test]
fn nonsense_from_one_app_does_not_disturb_the_others() {
    let f = fixture(10, 600);
    let connect = || UnixStream::connect(f.folder.join("service.sock")).unwrap();
    let hello = |app: &str, version: u32| {
        format!("{{\"type\":\"hello\",\"version\":{version},\"app\":\"{app}\"}}\n")
    };
    let answer = |text: &[u8]| {
        let mut stream = connect();
        stream.set_read_timeout(Some(LONG)).unwrap();
        let _ = stream.write_all(text);
        let mut line = String::new();
        let _ = BufReader::new(&stream).read_line(&mut line);
        line
    };
    assert!(answer(hello("com.example.x", 1).as_bytes()).contains("welcome"));
    assert!(answer(hello("com.example.x", 99).as_bytes()).contains("rejected"));
    assert!(answer(hello("../x", 1).as_bytes()).contains("rejected"));
    assert!(answer(b"\xff\xfe\n").contains("rejected"));
    assert!(answer(b"{\"type\":\"idle\",\"lease\":1}\n").contains("rejected"));
    assert!(answer(&vec![b'a'; 200_000]).contains("rejected"));
    // After hello, nonsense ends the connection.
    let mut stream = connect();
    stream.set_read_timeout(Some(LONG)).unwrap();
    stream
        .write_all(hello("com.example.x", 1).as_bytes())
        .unwrap();
    stream.write_all(b"nonsense\n").unwrap();
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).unwrap();
    assert_eq!(app(&f, "fine").status().unwrap().used, 0);
}

/// Not a test itself: the program that `a_crashed_app_frees_its_memory` kills.
#[test]
#[ignore]
fn helper_app() {
    let folder = PathBuf::from(std::env::var_os("HELPER_FOLDER").unwrap());
    let client = Client::with_folder("com.example.helper", &folder);
    let model = client.model("weights", 8, || Ok::<_, Infallible>(()));
    model
        .with(LONG, |()| {
            println!("READY");
            std::thread::sleep(Duration::from_secs(60))
        })
        .unwrap();
}

#[test]
fn a_crashed_app_frees_its_memory() {
    let f = fixture(10, 600);
    let mut helper = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "helper_app", "--nocapture"])
        .env("HELPER_FOLDER", &f.folder)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(helper.stdout.take().unwrap()).lines();
    assert!(lines.any(|l| l.unwrap().contains("READY")));
    let total = Arc::new(AtomicU64::new(0));
    let a = model(&app(&f, "a"), 8, &total, 10);
    assert!(matches!(
        a.with(Duration::from_millis(300), |_| ()),
        Err(Error::Full { .. })
    ));
    helper.kill().unwrap();
    helper.wait().unwrap();
    a.with(LONG, |_| ()).unwrap();
}

#[test]
fn silent_connections_cannot_use_up_every_file_handle() {
    let _alone = HANDLES.lock();
    allow_many_handles();
    let f = fixture(10, 600);
    let silent: Vec<_> = (0..260)
        .map(|_| {
            // Refused for a moment while many others wait to be let in.
            loop {
                if let Ok(stream) = UnixStream::connect(f.folder.join("service.sock")) {
                    break stream;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        })
        .collect();
    // It was turned away if there is something to read, or it is closed.
    wait_until("some are turned away", || {
        silent.iter().any(|mut stream| {
            stream.set_nonblocking(true).unwrap();
            stream.read(&mut [0; 200]).is_ok()
        })
    });
    drop(silent);
    wait_until("apps can connect again", || app(&f, "a").status().is_ok());
}
