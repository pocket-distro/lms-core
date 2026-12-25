//! A small download server that can misbehave on purpose.
#![allow(dead_code)]

use model_store::{Digest, Wanted};
use sha2::{Digest as _, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Default)]
pub struct Behaviour {
    pub ignore_ranges: bool,
    /// Close the connection after this many bytes, for the first request only.
    pub drop_first_after: Option<usize>,
    /// Wait this long after every 64 KiB.
    pub pause: Duration,
    pub status: Option<u16>,
    /// Send this many bytes too many, for the first request only.
    pub extra_first: usize,
    pub redirect: Option<String>,
    /// Wait this long before answering at all.
    pub silence: Duration,
}

pub struct Server {
    pub url: String,
    ranges: Arc<Mutex<Vec<Option<usize>>>>,
}

impl Server {
    pub fn start(body: Vec<u8>, how: Behaviour) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/model.gguf", listener.local_addr().unwrap());
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let seen = ranges.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, body, how, seen) =
                    (stream.unwrap(), body.clone(), how.clone(), seen.clone());
                std::thread::spawn(move || {
                    let mut start = None;
                    for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                        let line = line.unwrap_or_default().to_lowercase();
                        if line.is_empty() {
                            break;
                        }
                        if let Some(range) = line.strip_prefix("range: bytes=") {
                            start = range.trim_end_matches('-').parse::<usize>().ok();
                        }
                    }
                    let first = {
                        let mut s = seen.lock().unwrap();
                        s.push(start);
                        s.len() == 1
                    };
                    std::thread::sleep(how.silence);
                    if let Some(to) = &how.redirect {
                        let _ = stream.write_all(
                            format!(
                                "HTTP/1.1 302 Found\r\nlocation: {to}\r\ncontent-length: 0\r\n\r\n"
                            )
                            .as_bytes(),
                        );
                        return;
                    }
                    let mut body = body;
                    if first {
                        body.extend(vec![0; how.extra_first])
                    }
                    let start = if how.ignore_ranges { None } else { start };
                    let part = &body[start.unwrap_or(0)..];
                    let head = match (how.status, start) {
                        (Some(status), _) => {
                            format!("HTTP/1.1 {status} No\r\ncontent-length: 0\r\n\r\n")
                        }
                        (_, Some(s)) => format!(
                            "HTTP/1.1 206 Partial\r\ncontent-range: bytes {s}-{}/{}\r\ncontent-length: {}\r\n\r\n",
                            body.len() - 1,
                            body.len(),
                            part.len()
                        ),
                        _ => format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", part.len()),
                    };
                    let _ = stream.write_all(head.as_bytes());
                    if how.status.is_some() {
                        return;
                    }
                    let limit = how.drop_first_after.filter(|_| first).unwrap_or(part.len());
                    for chunk in part[..limit.min(part.len())].chunks(65536) {
                        if stream.write_all(chunk).is_err() {
                            return;
                        }
                        std::thread::sleep(how.pause);
                    }
                });
            }
        });
        Self { url, ranges }
    }

    /// Where each request asked to start from.
    pub fn requests(&self) -> Vec<Option<usize>> {
        self.ranges.lock().unwrap().clone()
    }
}

pub fn body(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 + i / 251) as u8).collect()
}

pub fn digest(bytes: &[u8]) -> Digest {
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    hex.parse().unwrap()
}

pub fn wanted(bytes: &[u8]) -> Wanted {
    Wanted {
        sha256: digest(bytes),
        size: bytes.len() as u64,
    }
}
