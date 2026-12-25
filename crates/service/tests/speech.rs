//! Apps sharing one speech model. The engine here is a pretend one; the real
//! one is tested in `engine.rs` and by `tests/real-speech.sh`.

use model_client::{Client, SpeechError, Transcript};
use model_service::{Cancel, Engine, Service, Text, choose_speech_model};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LONG: Duration = Duration::from_secs(20);
static NEVER: AtomicBool = AtomicBool::new(false);
/// First samples that make the pretend engine misbehave.
const HANG: f32 = 0.9;
const PANIC: f32 = 0.8;

#[derive(Default)]
struct Seen {
    loads: AtomicUsize,
    loaded: AtomicUsize,
    /// Length of each clip, in the order they were transcribed.
    clips: Mutex<Vec<usize>>,
    release: AtomicBool,
    cancelled: AtomicUsize,
}

struct Pretend {
    name: String,
    seen: Arc<Seen>,
}

impl Engine for Pretend {
    fn transcribe(
        &mut self,
        audio: &[f32],
        language: Option<&str>,
        cancel: &Cancel,
    ) -> Result<Text, String> {
        self.seen.clips.lock().unwrap().push(audio.len());
        assert!(audio[0] != PANIC, "on purpose");
        while audio[0] == HANG && !self.seen.release.load(SeqCst) {
            if cancel.is_cancelled() {
                self.seen.cancelled.fetch_add(1, SeqCst);
                return Err("cancelled".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if language == Some("xx") {
            return Err("doesn't know xx".into());
        }
        let text = format!("{} heard {}", self.name, audio.len());
        Ok(Text {
            text,
            language: language.map(str::to_owned),
            complete: true,
        })
    }
}

impl Drop for Pretend {
    fn drop(&mut self) {
        self.seen.loaded.fetch_sub(1, SeqCst);
    }
}

struct Fixture {
    service: Option<Service>,
    seen: Arc<Seen>,
    folder: PathBuf,
    dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Service");
    fs::create_dir(&folder).unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    let store = dir.path().join("Store");
    let settings = serde_json::json!({ "memoryLimitBytes": 8_000_000_000u64, "modelStore": store });
    fs::write(folder.join("settings.json"), settings.to_string()).unwrap();
    let seen = Arc::new(Seen::default());
    let mut f = Fixture {
        service: None,
        seen,
        folder,
        dir,
    };
    f.start();
    f
}

impl Fixture {
    fn start(&mut self) {
        let seen = self.seen.clone();
        let load = move |path: &Path| {
            let name = fs::read_to_string(path).map_err(|e| e.to_string())?;
            if name == "broken" {
                return Err("not a speech model".into());
            }
            seen.loads.fetch_add(1, SeqCst);
            seen.loaded.fetch_add(1, SeqCst);
            Ok(Box::new(Pretend {
                name,
                seen: seen.clone(),
            }) as Box<dyn Engine>)
        };
        self.service = Some(Service::start_with_speech(&self.folder, Box::new(load)).unwrap());
    }
    fn choose(&self, name: &str, language: Option<&str>) {
        let file = self.dir.path().join(format!("{name}.gguf"));
        fs::write(&file, name).unwrap();
        choose_speech_model(&self.folder, &file, language).unwrap();
    }
    fn app(&self, name: &str) -> Client {
        Client::with_folder(&format!("com.example.{name}"), &self.folder)
    }
    /// Waits until the service uses this model.
    fn chosen(&self, name: &str) {
        self.choose(name, None);
        let app = self.app("setup");
        wait_until("the model is used", || {
            say(&app, 5).is_ok_and(|t| t.text.starts_with(name))
        });
        self.seen.clips.lock().unwrap().clear();
    }
    fn clips(&self) -> Vec<usize> {
        self.seen.clips.lock().unwrap().clone()
    }
}

fn clip(length: usize, first: f32) -> Vec<f32> {
    let mut audio = vec![0.1; length];
    audio[0] = first;
    audio
}

fn say(app: &Client, length: usize) -> Result<Transcript, SpeechError> {
    app.transcribe(&clip(length, 0.1), None, LONG, &NEVER)
}

fn wait_until(what: &str, mut check: impl FnMut() -> bool) {
    let started = Instant::now();
    while !check() {
        assert!(started.elapsed() < LONG, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn two_apps_get_text_from_one_loaded_model() {
    let f = fixture();
    f.chosen("small");
    std::thread::scope(|s| {
        for name in ["a", "b"] {
            let app = f.app(name);
            s.spawn(move || {
                for length in 1..=30 {
                    assert_eq!(
                        say(&app, length).unwrap().text,
                        format!("small heard {length}")
                    );
                }
            });
        }
    });
    assert_eq!(
        (f.seen.loads.load(SeqCst), f.seen.loaded.load(SeqCst)),
        (1, 1)
    );
}

#[test]
fn apps_take_turns_even_if_one_asks_for_much_more() {
    let f = fixture();
    f.chosen("small");
    std::thread::scope(|s| {
        s.spawn(|| {
            f.app("first")
                .transcribe(&clip(1000, HANG), None, LONG, &NEVER)
        });
        wait_until("the engine is busy", || f.clips() == [1000]);
        for n in 0..4 {
            let app = f.app("greedy");
            s.spawn(move || say(&app, 100 + n).unwrap());
        }
        std::thread::sleep(Duration::from_millis(300));
        let polite = f.app("polite");
        s.spawn(move || say(&polite, 1).unwrap());
        std::thread::sleep(Duration::from_millis(300));
        f.seen.release.store(true, SeqCst);
    });
    let order = f.clips();
    assert_eq!(order.len(), 6);
    assert!(
        order.iter().position(|l| *l == 1).unwrap() <= 2,
        "{order:?}"
    );
}

#[test]
fn the_speech_model_counts_towards_the_limit_and_comes_back_when_needed() {
    let f = fixture();
    f.chosen("small");
    let status = f.app("a").status().unwrap();
    assert_eq!(status.models.len(), 1);
    assert!(status.used > 0);
    let other = f
        .app("other")
        .model("big", status.limit, || Ok::<_, String>(()));
    other
        .with(LONG, |()| assert_eq!(f.seen.loaded.load(SeqCst), 0))
        .unwrap();
    assert_eq!(say(&f.app("a"), 3).unwrap().text, "small heard 3");
    assert!(!other.is_loaded());
}

#[test]
fn cancelling_stops_the_work_and_frees_the_engine_for_others() {
    let f = fixture();
    f.chosen("small");
    let (cancel, cancel_waiting) = (AtomicBool::new(false), AtomicBool::new(false));
    std::thread::scope(|s| {
        let running = s.spawn(|| f.app("a").transcribe(&clip(50, HANG), None, LONG, &cancel));
        wait_until("the engine is busy", || f.clips() == [50]);
        let waiting = s.spawn(|| {
            f.app("a")
                .transcribe(&clip(60, HANG), None, LONG, &cancel_waiting)
        });
        std::thread::sleep(Duration::from_millis(200));
        cancel_waiting.store(true, SeqCst);
        assert_eq!(waiting.join().unwrap(), Err(SpeechError::Cancelled));
        // Give the service time to see that connection close.
        std::thread::sleep(Duration::from_millis(200));
        cancel.store(true, SeqCst);
        assert_eq!(running.join().unwrap(), Err(SpeechError::Cancelled));
    });
    assert_eq!(say(&f.app("b"), 7).unwrap().text, "small heard 7");
    assert_eq!(f.seen.cancelled.load(SeqCst), 1);
    assert_eq!(f.clips(), [50, 7]);
}

#[test]
fn gives_up_when_the_time_is_over() {
    let f = fixture();
    f.chosen("small");
    let started = Instant::now();
    let result = f
        .app("a")
        .transcribe(&clip(50, HANG), None, Duration::from_millis(400), &NEVER);
    assert_eq!(result, Err(SpeechError::TimedOut));
    assert!(started.elapsed() < Duration::from_secs(3));
    wait_until("the work is dropped", || f.seen.cancelled.load(SeqCst) == 1);
}

#[test]
fn the_user_can_change_the_model_and_language_while_it_runs() {
    let f = fixture();
    f.chosen("first");
    f.choose("second", Some("hi"));
    wait_until("the new model is used", || {
        say(&f.app("a"), 3).unwrap().text == "second heard 3"
    });
    assert_eq!(f.seen.loaded.load(SeqCst), 1);
    assert_eq!(say(&f.app("a"), 3).unwrap().language.as_deref(), Some("hi"));
    let own = f
        .app("a")
        .transcribe(&clip(3, 0.1), Some("ta"), LONG, &NEVER)
        .unwrap();
    assert_eq!(own.language.as_deref(), Some("ta"));
    // Other settings survive, and the old model is no longer claimed.
    assert_eq!(f.app("a").status().unwrap().limit, 8_000_000_000);
    let store = model_store::Store::open(&f.dir.path().join("Store")).unwrap();
    assert_eq!(store.unused().unwrap().files.len(), 1);
}

#[test]
fn says_what_is_wrong() {
    let f = fixture();
    let app = f.app("a");
    let why = |result: Result<Transcript, SpeechError>| match result {
        Err(SpeechError::Failed(why)) => why,
        other => panic!("{other:?}"),
    };
    assert!(why(say(&app, 3)).contains("model-service use"));
    f.chosen("small");
    assert!(why(app.transcribe(&clip(3, 0.1), Some("xx"), LONG, &NEVER)).contains("xx"));
    assert!(why(app.transcribe(&[f32::NAN], None, LONG, &NEVER)).contains("sound"));
    assert!(why(app.transcribe(&vec![0.1; 9_600_001], None, LONG, &NEVER)).contains("10 minutes"));
    f.choose("broken", None);
    wait_until("the broken model is tried", || {
        say(&app, 3).is_err_and(|e| e.to_string().contains("not a speech model"))
    });
    f.chosen("small");
}

#[test]
fn a_crash_in_the_engine_fails_one_request_and_the_model_loads_again() {
    let f = fixture();
    f.chosen("small");
    let app = f.app("a");
    assert!(matches!(
        app.transcribe(&clip(3, PANIC), None, LONG, &NEVER),
        Err(SpeechError::Failed(_))
    ));
    assert_eq!(say(&app, 4).unwrap().text, "small heard 4");
    assert_eq!(
        (f.seen.loads.load(SeqCst), f.seen.loaded.load(SeqCst)),
        (2, 1)
    );
}

#[test]
fn a_service_that_stops_ends_its_work_quickly_and_apps_are_told() {
    let mut f = fixture();
    f.chosen("small");
    let app = f.app("a");
    std::thread::scope(|s| {
        let running = s.spawn(|| app.transcribe(&clip(50, HANG), None, LONG, &NEVER));
        wait_until("the engine is busy", || {
            f.seen.clips.lock().unwrap().len() == 1
        });
        let started = Instant::now();
        drop(f.service.take());
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(running.join().unwrap(), Err(SpeechError::Disconnected));
    });
    assert_eq!(f.seen.loaded.load(SeqCst), 0);
    assert_eq!(say(&app, 3), Err(SpeechError::NotRunning));
    f.start();
    assert_eq!(say(&app, 3).unwrap().text, "small heard 3");
}

#[test]
fn an_app_with_too_many_requests_is_told_at_once() {
    let f = fixture();
    f.chosen("small");
    std::thread::scope(|s| {
        let requests: Vec<_> = (0..12)
            .map(|_| s.spawn(|| f.app("a").transcribe(&clip(50, HANG), None, LONG, &NEVER)))
            .collect();
        wait_until("some are refused", || {
            requests.iter().any(|r| r.is_finished())
        });
        f.seen.release.store(true, SeqCst);
        let results: Vec<_> = requests.into_iter().map(|r| r.join().unwrap()).collect();
        assert!(results.iter().filter(|r| r.is_ok()).count() >= 8);
        assert!(
            results
                .iter()
                .any(|r| matches!(r, Err(SpeechError::Failed(why)) if why.contains("waiting")))
        );
    });
}

#[test]
fn choosing_two_models_at_once_leaves_the_used_one_claimed() {
    let f = fixture();
    let store = model_store::Store::open(&f.dir.path().join("Store")).unwrap();
    for _ in 0..15 {
        std::thread::scope(|s| {
            s.spawn(|| f.choose("one", None));
            s.spawn(|| f.choose("two", None));
        });
        let text = fs::read(f.folder.join("settings.json")).unwrap();
        let settings: serde_json::Value = serde_json::from_slice(&text).unwrap();
        let used = settings["speech"]["sha256"].as_str().unwrap();
        let unused = format!("{:?}", store.unused().unwrap());
        assert!(!unused.contains(used), "{used} is in {unused}");
    }
}

#[test]
fn an_app_that_stops_halfway_through_its_sound_is_dropped() {
    use std::io::{Read, Write};
    let f = fixture();
    let mut stream =
        std::os::unix::net::UnixStream::connect(f.folder.join("service.sock")).unwrap();
    let hello = r#"{"type":"hello","version":1,"app":"com.example.slow"}"#;
    let ask = r#"{"type":"transcribe","request":1,"samples":9000000,"language":null}"#;
    write!(stream, "{hello}\n{ask}\nabcd").unwrap();
    stream.set_read_timeout(Some(LONG)).unwrap();
    let mut answer = String::new();
    stream
        .read_to_string(&mut answer)
        .expect("the service still waits");
}
