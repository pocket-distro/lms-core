mod support;

use model_store::*;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use support::*;

struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    store: Store,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap().join("LocalModelStore");
    let store = Store::open(&home).unwrap();
    Fixture {
        _dir: dir,
        home,
        store,
    }
}

fn app(name: &str) -> AppId {
    format!("com.example.{name}").parse().unwrap()
}

fn get(store: &Store, who: &str, bytes: &[u8], source: Source) -> Result<PathBuf, Error> {
    let file = wanted(bytes);
    store.claim(&app(who), who, std::slice::from_ref(&file.sha256))?;
    store.get(
        &app(who),
        &file,
        &source,
        &AtomicBool::new(false),
        &mut |_| {},
    )
}

fn url(server: &Server) -> Source {
    Source::Url(server.url.clone())
}

fn model(files: &[(&str, &[u8])]) -> Model {
    Model {
        name: "test".into(),
        format: "gguf".into(),
        license: None,
        source: None,
        files: files
            .iter()
            .map(|(path, bytes)| ModelFile {
                path: path.to_string(),
                sha256: digest(bytes),
                size: bytes.len() as u64,
            })
            .collect(),
    }
}

// Names

#[test]
fn accepts_only_safe_app_ids_and_checksums() {
    for good in ["com.example.app", "a.b", "io.x-y.z9"] {
        assert!(good.parse::<AppId>().is_ok(), "{good}");
    }
    let long = format!("com.{}", "a".repeat(200));
    for bad in [
        "",
        "app",
        "com..app",
        ".com.app",
        "com.app.",
        "Com.App",
        "com/../x.y",
        "com.a_b",
        "com.a\n",
        &long,
    ] {
        assert!(bad.parse::<AppId>().is_err(), "{bad:?}");
    }
    assert!("a".repeat(64).parse::<Digest>().is_ok());
    for bad in [
        "a".repeat(63),
        "A".repeat(64),
        "g".repeat(64),
        "../".repeat(22),
    ] {
        assert!(bad.parse::<Digest>().is_err(), "{bad}");
    }
}

#[test]
fn gives_the_model_id_in_the_spec() {
    let file = |path: &str, c: &str, size| ModelFile {
        path: path.into(),
        sha256: c.repeat(64).parse().unwrap(),
        size,
    };
    let mut example = model(&[]);
    example.files = vec![
        file("vocab.txt", "b", 94000),
        file("encoder.int8.onnx", "a", 652000000),
    ];
    assert_eq!(
        example.id().unwrap().as_str(),
        "bce0e3bd2f1dbbfba12a6b2a4a12d4e801a9ccf46fce9871559c45475abbb5a8"
    );
}

#[test]
fn rejects_file_paths_that_could_escape_or_collide() {
    for paths in [
        &["../a"][..],
        &["/a"],
        &["a//b"],
        &["a/./b"],
        &[""],
        &["a\nb"],
        &["é"],
        &["a", "A"],
        &["a", "a/b"],
        &["B/c", "b"],
        &[],
    ] {
        let files: Vec<_> = paths.iter().map(|p| (*p, &b"x"[..])).collect();
        assert!(model(&files).id().is_err(), "{paths:?}");
    }
    assert!(
        model(&[("dir/a b-1_2.gguf", b"x"), ("dir/b", b"y")])
            .id()
            .is_ok()
    );
}

// Opening

#[test]
fn creates_a_private_folder_and_opens_it_again() {
    let f = fixture();
    assert_eq!(fs::metadata(&f.home).unwrap().mode() & 0o777, 0o700);
    assert_eq!(
        fs::read_to_string(f.home.join("store.json"))
            .unwrap()
            .split_whitespace()
            .collect::<String>(),
        r#"{"specVersion":"0.1"}"#
    );
    Store::open(&f.home).unwrap();
}

#[test]
fn refuses_a_folder_other_users_can_read_or_a_newer_version() {
    let f = fixture();
    fs::set_permissions(&f.home, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(Store::open(&f.home), Err(Error::Unavailable(_))));
    fs::set_permissions(&f.home, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(f.home.join("store.json"), r#"{"specVersion":"9.0"}"#).unwrap();
    assert!(matches!(Store::open(&f.home), Err(Error::Unavailable(_))));
}

#[test]
fn follows_a_moved_store_but_never_recreates_one_on_an_unplugged_drive() {
    let f = fixture();
    let elsewhere = f.home.with_file_name("Elsewhere");
    let point = |root: &Path| {
        fs::write(
            f.home.join("location.json"),
            format!(r#"{{"root":{root:?}}}"#),
        )
        .unwrap()
    };
    point(&elsewhere);
    assert!(matches!(Store::open(&f.home), Err(Error::Unavailable(_))));
    assert!(!elsewhere.exists());
    // Apps already running notice too.
    assert!(matches!(
        f.store.claim(&app("a"), "a", &[]),
        Err(Error::Moved)
    ));
    Store::open(&elsewhere).unwrap();
    assert_eq!(Store::open(&f.home).unwrap().root(), elsewhere);
    point(Path::new("relative"));
    assert!(matches!(Store::open(&f.home), Err(Error::Unavailable(_))));
}

// Claims

#[test]
fn adds_to_and_removes_from_only_its_own_claim() {
    let f = fixture();
    let (x, y) = (digest(b"x"), digest(b"y"));
    f.store
        .claim(&app("a"), "A", std::slice::from_ref(&x))
        .unwrap();
    f.store
        .claim(&app("a"), "A", &[y.clone(), x.clone()])
        .unwrap();
    f.store
        .claim(&app("b"), "B", std::slice::from_ref(&x))
        .unwrap();
    f.store
        .unclaim(&app("a"), std::slice::from_ref(&x))
        .unwrap();
    assert_eq!(f.store.claimed(&app("a")).unwrap(), [y]);
    assert_eq!(f.store.claimed(&app("b")).unwrap(), [x]);
}

#[test]
fn a_damaged_claim_stops_cleanup_until_its_app_repairs_it() {
    let f = fixture();
    get(&f.store, "a", b"kept", Source::File(sample(&f, b"kept"))).unwrap();
    let claim = f.home.join("claims/com.example.a.json");
    for damaged in [
        "{",
        r#"{"appId":"com.example.other","files":[]}"#,
        r#"{"appId":"com.example.a","files":["../x"]}"#,
    ] {
        fs::write(&claim, damaged).unwrap();
        assert!(
            matches!(f.store.clean(), Err(Error::BrokenClaim(_))),
            "{damaged}"
        );
        assert!(matches!(
            f.store.claim(&app("a"), "a", &[]),
            Err(Error::BrokenClaim(_))
        ));
    }
    assert!(f.store.blob_path(&digest(b"kept")).exists());
    f.store
        .replace_claim(&app("a"), "a", &[digest(b"kept")])
        .unwrap();
    assert_eq!(f.store.clean().unwrap(), Cleanup::default());
}

fn sample(f: &Fixture, bytes: &[u8]) -> PathBuf {
    let path = f.home.with_file_name("sample");
    fs::write(&path, bytes).unwrap();
    path
}

// Getting files

#[test]
fn downloads_once_for_two_apps_and_stores_it_read_only() {
    let f = fixture();
    let bytes = body(300_000);
    let server = Server::start(bytes.clone(), Behaviour::default());
    let first = get(&f.store, "a", &bytes, url(&server)).unwrap();
    let second = get(&f.store, "b", &bytes, url(&server)).unwrap();
    assert_eq!(first, second);
    assert_eq!(fs::read(&first).unwrap(), bytes);
    assert_eq!(fs::metadata(&first).unwrap().mode() & 0o777, 0o400);
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn will_not_get_a_file_the_app_has_not_claimed() {
    let f = fixture();
    let result = f.store.get(
        &app("a"),
        &wanted(b"x"),
        &Source::File("/nowhere".into()),
        &AtomicBool::new(false),
        &mut |_| {},
    );
    assert!(matches!(result, Err(Error::NotClaimed(_))));
}

#[test]
fn continues_an_interrupted_download() {
    let f = fixture();
    let bytes = body(300_000);
    let server = Server::start(
        bytes.clone(),
        Behaviour {
            drop_first_after: Some(131_072),
            ..Default::default()
        },
    );
    assert!(matches!(
        get(&f.store, "a", &bytes, url(&server)),
        Err(Error::Interrupted(_))
    ));
    let path = get(&f.store, "a", &bytes, url(&server)).unwrap();
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert_eq!(server.requests(), [None, Some(131_072)]);
}

#[test]
fn starts_over_when_the_server_cannot_continue() {
    let f = fixture();
    let bytes = body(300_000);
    let server = Server::start(
        bytes.clone(),
        Behaviour {
            ignore_ranges: true,
            drop_first_after: Some(131_072),
            ..Default::default()
        },
    );
    let _ = get(&f.store, "a", &bytes, url(&server));
    assert_eq!(
        fs::read(get(&f.store, "a", &bytes, url(&server)).unwrap()).unwrap(),
        bytes
    );
}

#[test]
fn starts_over_when_the_unfinished_part_was_damaged() {
    let f = fixture();
    let bytes = body(300_000);
    fs::write(
        f.home.join("partial").join(digest(&bytes).as_str()),
        vec![7; 1000],
    )
    .unwrap();
    let server = Server::start(bytes.clone(), Behaviour::default());
    assert_eq!(
        fs::read(get(&f.store, "a", &bytes, url(&server)).unwrap()).unwrap(),
        bytes
    );
    assert_eq!(server.requests(), [Some(1000), None]);
}

#[test]
fn rejects_the_wrong_file_and_keeps_nothing() {
    let f = fixture();
    let bytes = body(1000);
    let mut wrong = bytes.clone();
    wrong[500] ^= 1;
    let server = Server::start(wrong, Behaviour::default());
    assert!(matches!(
        get(&f.store, "a", &bytes, url(&server)),
        Err(Error::WrongContents(_))
    ));
    let longer = Server::start(body(2000), Behaviour::default());
    assert!(matches!(
        get(&f.store, "a", &bytes, url(&longer)),
        Err(Error::WrongSize { .. })
    ));
    assert_eq!(fs::read_dir(f.home.join("partial")).unwrap().count(), 0);
    assert_eq!(
        fs::read_dir(f.home.join("blobs/sha256")).unwrap().count(),
        0
    );
}

#[test]
fn reports_server_errors_and_refuses_unencrypted_downloads() {
    let f = fixture();
    let server = Server::start(
        vec![],
        Behaviour {
            status: Some(404),
            ..Default::default()
        },
    );
    assert!(matches!(
        get(&f.store, "a", b"x", url(&server)),
        Err(Error::Http(404))
    ));
    assert!(matches!(
        get(
            &f.store,
            "a",
            b"x",
            Source::Url("http://example.com/x".into())
        ),
        Err(Error::Insecure(_))
    ));
    assert!(matches!(
        get(
            &f.store,
            "a",
            b"x",
            Source::Url("http://127.0.0.1.example.com/x".into())
        ),
        Err(Error::Insecure(_))
    ));
}

#[test]
fn replaces_a_damaged_or_linked_file() {
    let f = fixture();
    let bytes = body(1000);
    let source = Source::File(sample(&f, &bytes));
    let path = get(&f.store, "a", &bytes, source.clone()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&path, "damaged").unwrap();
    get(&f.store, "a", &bytes, source.clone()).unwrap();
    assert_eq!(fs::read(&path).unwrap(), bytes);
    fs::remove_file(&path).unwrap();
    symlink(f.home.with_file_name("sample"), &path).unwrap();
    get(&f.store, "a", &bytes, source).unwrap();
    assert!(fs::symlink_metadata(&path).unwrap().is_file());
    // The file it linked to is untouched.
    assert_eq!(fs::read(f.home.with_file_name("sample")).unwrap(), bytes);
}

#[test]
fn a_wrong_size_from_one_app_does_not_delete_a_good_file() {
    let f = fixture();
    let source = Source::File(sample(&f, b"good"));
    let path = get(&f.store, "a", b"good", source.clone()).unwrap();
    let wrong = Wanted {
        size: 99,
        ..wanted(b"good")
    };
    let result = f.store.get(
        &app("a"),
        &wrong,
        &source,
        &AtomicBool::new(false),
        &mut |_| {},
    );
    assert!(matches!(result, Err(Error::WrongSize { .. })));
    assert!(path.exists());
}

#[test]
fn stops_when_cancelled_and_can_continue_later() {
    let f = fixture();
    let bytes = body(2_000_000);
    let slow = Server::start(
        bytes.clone(),
        Behaviour {
            pause: std::time::Duration::from_millis(20),
            ..Default::default()
        },
    );
    let (file, cancel) = (wanted(&bytes), AtomicBool::new(false));
    f.store
        .claim(&app("a"), "a", std::slice::from_ref(&file.sha256))
        .unwrap();
    let result = f
        .store
        .get(&app("a"), &file, &url(&slow), &cancel, &mut |event| {
            if matches!(event, Event::Downloaded { bytes, .. } if bytes > 200_000) {
                cancel.store(true, Ordering::Relaxed)
            }
        });
    assert!(matches!(result, Err(Error::Cancelled)));
    get(&f.store, "a", &bytes, url(&slow)).unwrap();
    assert!(slow.requests()[1].unwrap() > 200_000);
}

#[test]
fn says_when_the_disk_is_too_full() {
    let f = fixture();
    let huge = Wanted {
        sha256: digest(b"x"),
        size: 1 << 60,
    };
    f.store
        .claim(&app("a"), "a", std::slice::from_ref(&huge.sha256))
        .unwrap();
    let server = Server::start(vec![], Behaviour::default());
    let result = f.store.get(
        &app("a"),
        &huge,
        &url(&server),
        &AtomicBool::new(false),
        &mut |_| {},
    );
    assert!(matches!(result, Err(Error::NoSpace { .. })));
    assert!(server.requests().is_empty());
}

// Descriptions and links

#[test]
fn keeps_the_first_description_and_ignores_ones_that_do_not_match() {
    let f = fixture();
    let first = model(&[("a.gguf", b"x")]);
    let id = f.store.describe(&first).unwrap();
    let renamed = Model {
        name: "renamed".into(),
        ..first.clone()
    };
    assert_eq!(f.store.describe(&renamed).unwrap(), id);
    fs::write(
        f.home.join(format!("models/{}.json", "c".repeat(64))),
        serde_json::to_string(&renamed).unwrap(),
    )
    .unwrap();
    fs::write(f.home.join("models/notes.txt"), "hello").unwrap();
    assert_eq!(f.store.models().unwrap(), [(id, first)]);
}

#[test]
fn links_a_model_under_its_real_file_names() {
    let f = fixture();
    let bytes = b"weights";
    let blob = get(&f.store, "a", bytes, Source::File(sample(&f, bytes))).unwrap();
    let folder = f.home.with_file_name("app-models");
    let model = model(&[("sub/model.gguf", bytes)]);
    f.store.link(&app("a"), &model, &folder).unwrap();
    f.store.link(&app("a"), &model, &folder).unwrap();
    let named = folder.join("sub/model.gguf");
    // The same file, so apps that map it share one copy in memory.
    assert_eq!(
        fs::metadata(&named).unwrap().ino(),
        fs::metadata(&blob).unwrap().ino()
    );
    assert!(matches!(
        f.store.link(&app("b"), &model, &folder),
        Err(Error::NotClaimed(_))
    ));
    fs::remove_file(&named).unwrap();
    fs::write(&named, "the app's own file").unwrap();
    assert!(matches!(
        f.store.link(&app("a"), &model, &folder),
        Err(Error::InTheWay(_))
    ));
    assert_eq!(fs::read_to_string(&named).unwrap(), "the app's own file");
}

// Cleaning up

#[test]
fn deletes_only_what_no_app_has_claimed() {
    let f = fixture();
    for bytes in [b"one", b"two"] {
        get(&f.store, "a", bytes, Source::File(sample(&f, bytes))).unwrap();
    }
    get(&f.store, "b", b"one", Source::File(sample(&f, b"one"))).unwrap();
    f.store.describe(&model(&[("two.gguf", b"two")])).unwrap();
    let mixed = f
        .store
        .describe(&model(&[("one.gguf", b"one"), ("two.gguf", b"two")]))
        .unwrap();
    f.store
        .unclaim(&app("a"), &[digest(b"one"), digest(b"two")])
        .unwrap();
    let expected = Cleanup {
        files: vec![Unused {
            sha256: digest(b"two"),
            bytes: 3,
        }],
    };
    assert_eq!(f.store.unused().unwrap(), expected);
    assert!(f.store.blob_path(&digest(b"two")).exists());
    assert_eq!(f.store.clean().unwrap(), expected);
    assert!(!f.store.blob_path(&digest(b"two")).exists());
    assert!(f.store.blob_path(&digest(b"one")).exists());
    assert_eq!(
        f.store
            .models()
            .unwrap()
            .into_iter()
            .map(|m| m.0)
            .collect::<Vec<_>>(),
        [mixed]
    );
}

#[test]
fn cleaning_skips_a_file_in_use_and_removes_leftover_temporary_files() {
    let f = fixture();
    let bytes = b"busy";
    let path = get(&f.store, "a", bytes, Source::File(sample(&f, bytes))).unwrap();
    f.store.unclaim(&app("a"), &[digest(bytes)]).unwrap();
    fs::write(f.home.join("claims/.tmp-1"), "").unwrap();
    let lock = fs::File::open(f.home.join(format!("locks/{}.lock", digest(bytes)))).unwrap();
    lock.lock().unwrap();
    assert_eq!(f.store.clean().unwrap(), Cleanup::default());
    assert!(path.exists() && !f.home.join("claims/.tmp-1").exists());
}

// Found in review

#[test]
fn a_download_does_not_finish_in_a_folder_that_has_moved() {
    let f = fixture();
    let bytes = body(300_000);
    let server = Server::start(bytes.clone(), Behaviour::default());
    let new = f.home.with_file_name("New");
    Store::open(&new).unwrap();
    let file = wanted(&bytes);
    f.store
        .claim(&app("a"), "a", std::slice::from_ref(&file.sha256))
        .unwrap();
    let result = f.store.get(
        &app("a"),
        &file,
        &url(&server),
        &AtomicBool::new(false),
        &mut |_| {
            fs::write(
                f.home.join("location.json"),
                format!(r#"{{"root":{new:?}}}"#),
            )
            .unwrap();
        },
    );
    assert!(matches!(result, Err(Error::Moved)), "{result:?}");
    assert!(!f.store.blob_path(&file.sha256).exists());
    assert!(matches!(f.store.models(), Err(Error::Moved)));
}

#[test]
fn refuses_a_store_whose_folders_lead_elsewhere() {
    let f = fixture();
    let elsewhere = f.home.with_file_name("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::remove_dir(f.home.join("partial")).unwrap();
    symlink(&elsewhere, f.home.join("partial")).unwrap();
    assert!(matches!(Store::open(&f.home), Err(Error::Unavailable(_))));
}

#[test]
fn starts_over_when_a_continued_download_is_too_long() {
    let f = fixture();
    let bytes = body(300_000);
    fs::write(
        f.home.join("partial").join(digest(&bytes).as_str()),
        &bytes[..1000],
    )
    .unwrap();
    let server = Server::start(
        bytes.clone(),
        Behaviour {
            extra_first: 10,
            ..Default::default()
        },
    );
    assert_eq!(
        fs::read(get(&f.store, "a", &bytes, url(&server)).unwrap()).unwrap(),
        bytes
    );
}

#[test]
fn recovers_from_a_read_only_leftover() {
    let f = fixture();
    let partial = f.home.join("partial").join(digest(b"").as_str());
    fs::write(&partial, "").unwrap();
    fs::set_permissions(&partial, fs::Permissions::from_mode(0o400)).unwrap();
    let server = Server::start(vec![], Behaviour::default());
    get(&f.store, "a", b"", url(&server)).unwrap();
}

#[test]
fn an_unencrypted_local_server_cannot_send_us_elsewhere() {
    let f = fixture();
    let other = Server::start(b"x".to_vec(), Behaviour::default());
    let server = Server::start(
        vec![],
        Behaviour {
            redirect: Some(other.url.clone()),
            ..Default::default()
        },
    );
    assert!(matches!(
        get(&f.store, "a", b"x", url(&server)),
        Err(Error::Http(302))
    ));
    assert!(other.requests().is_empty());
}

#[test]
fn can_be_cancelled_while_the_server_is_silent() {
    let f = fixture();
    let server = Server::start(
        b"x".to_vec(),
        Behaviour {
            silence: std::time::Duration::from_secs(5),
            ..Default::default()
        },
    );
    f.store.claim(&app("a"), "a", &[digest(b"x")]).unwrap();
    let cancel = AtomicBool::new(false);
    let started = std::time::Instant::now();
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(200));
            cancel.store(true, Ordering::Relaxed)
        });
        let result = f.store.get(
            &app("a"),
            &wanted(b"x"),
            &url(&server),
            &cancel,
            &mut |_| {},
        );
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    });
    assert!(started.elapsed().as_secs() < 2);
}

#[test]
fn keeps_lock_files_and_ignores_fields_it_does_not_know() {
    let f = fixture();
    get(&f.store, "a", b"x", Source::File(sample(&f, b"x"))).unwrap();
    f.store.unclaim(&app("a"), &[digest(b"x")]).unwrap();
    fs::write(
        f.home.join("claims/com.example.b.json"),
        r#"{"appId":"com.example.b","files":[],"new":1}"#,
    )
    .unwrap();
    let lock = f.home.join(format!("locks/{}.lock", digest(b"x")));
    let before = fs::metadata(&lock).unwrap().ino();
    assert_eq!(f.store.clean().unwrap().files.len(), 1);
    assert_eq!(fs::metadata(&lock).unwrap().ino(), before);
}
