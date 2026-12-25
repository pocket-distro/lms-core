//! Separate programs using one folder, as real apps would.
mod support;

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use support::*;

fn get(home: &Path, app: &str, url: &str, bytes: &[u8]) -> Child {
    Command::new(env!("CARGO_BIN_EXE_model-store"))
        .args([
            "--folder",
            home.to_str().unwrap(),
            "get",
            "--app",
            app,
            "--name",
            "model.gguf",
        ])
        .args([
            "--sha256",
            digest(bytes).as_str(),
            "--size",
            &bytes.len().to_string(),
            url,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
fn six_programs_asking_at_once_download_it_once() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("LocalModelStore");
    let bytes = body(1_000_000);
    let server = Server::start(
        bytes.clone(),
        Behaviour {
            pause: Duration::from_millis(20),
            ..Default::default()
        },
    );
    // None of them finds a folder yet, so they also race to create it.
    let programs: Vec<_> = (0..6)
        .map(|n| get(&home, &format!("com.example.app{n}"), &server.url, &bytes))
        .collect();
    for program in programs {
        let output = program.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read(String::from_utf8(output.stdout).unwrap().trim()).unwrap(),
            bytes
        );
    }
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn a_killed_download_is_continued_by_another_program() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("LocalModelStore");
    let bytes = body(3_000_000);
    let server = Server::start(
        bytes.clone(),
        Behaviour {
            pause: Duration::from_millis(20),
            ..Default::default()
        },
    );
    let mut first = get(&home, "com.example.first", &server.url, &bytes);
    let partial = home.join("partial").join(digest(&bytes).as_str());
    let started = Instant::now();
    while std::fs::metadata(&partial).map_or(0, |m| m.len()) < 300_000 {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "download never started"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    first.kill().unwrap();
    first.wait().unwrap();
    let output = get(&home, "com.example.second", &server.url, &bytes)
        .wait_with_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read(String::from_utf8(output.stdout).unwrap().trim()).unwrap(),
        bytes
    );
    assert!(server.requests()[1].unwrap() >= 300_000);
}
