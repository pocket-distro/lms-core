//! Downloading a file so that an interrupted download can continue.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::time::{Duration, Instant};

use crate::error::At;
use crate::store::remove_if_there;
use crate::{Error, Event};

/// How long a server may send nothing before the download is given up.
const STALLED: Duration = Duration::from_secs(60);

/// Fills `partial` with `size` bytes from `url`, continuing what is already
/// there.
pub fn download(
    url: &str,
    partial: &Path,
    size: u64,
    cancel: &AtomicBool,
    on: &mut dyn FnMut(Event),
) -> Result<(), Error> {
    let uri: ureq::http::Uri = url.parse().map_err(|_| Error::Insecure(url.to_owned()))?;
    let local = matches!(uri.host(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if uri.scheme_str() != Some("https") && !local {
        return Err(Error::Insecure(url.to_owned()));
    }

    let mut have = std::fs::metadata(partial).map_or(0, |m| m.len());
    if have == size && size > 0 {
        return Ok(());
    }
    if have > size || have == 0 {
        remove_if_there(partial)?;
        have = 0;
    }
    enough_space(partial, size - have)?;

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(!local)
        .http_status_as_error(false)
        // A plain local server could otherwise send us to a plain remote one.
        .max_redirects(if local { 0 } else { 10 })
        .timeout_resolve(Some(Duration::from_secs(30)))
        // Ends the reading thread if a server goes quiet after we've left.
        .timeout_recv_body(Some(Duration::from_secs(24 * 60 * 60)))
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(STALLED))
        .build()
        .into();
    let mut request = agent.get(url);
    if have > 0 {
        request = request.header("range", format!("bytes={have}-"));
    }
    let response = call(request, cancel)?;
    match response.status().as_u16() {
        206 if have > 0 && starts_at(&response, have) => {}
        // Nothing usable after what we have: start again.
        206 | 416 if have > 0 => {
            remove_if_there(partial)?;
            return download(url, partial, size, cancel, on);
        }
        200 => {
            remove_if_there(partial)?;
            enough_space(partial, size)?;
            have = 0;
        }
        status => return Err(Error::Http(status)),
    }

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(partial)
        .at(partial)?;
    copy(
        response.into_body().into_reader(),
        &mut file,
        partial,
        have,
        size,
        cancel,
        on,
    )
}

type Request = ureq::RequestBuilder<ureq::typestate::WithoutBody>;

/// Connects on another thread, so cancelling doesn't have to wait for it.
fn call(request: Request, cancel: &AtomicBool) -> Result<ureq::http::Response<ureq::Body>, Error> {
    let (sender, answer) = sync_channel(1);
    std::thread::spawn(move || sender.send(request.call()));
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        match answer.recv_timeout(Duration::from_millis(200)) {
            Ok(result) => return result.map_err(|e| Error::Interrupted(e.to_string())),
            Err(RecvTimeoutError::Timeout) => {}
            Err(e) => return Err(Error::Interrupted(e.to_string())),
        }
    }
}

fn starts_at(response: &ureq::http::Response<ureq::Body>, have: u64) -> bool {
    response
        .headers()
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with(&format!("bytes {have}-")))
}

/// Reads on another thread, so a silent server can't stop us from noticing
/// that the user cancelled.
fn copy(
    mut from: impl Read + Send + 'static,
    to: &mut File,
    path: &Path,
    mut have: u64,
    size: u64,
    cancel: &AtomicBool,
    on: &mut dyn FnMut(Event),
) -> Result<(), Error> {
    let (sender, chunks) = sync_channel::<std::io::Result<Vec<u8>>>(8);
    std::thread::spawn(move || {
        loop {
            let mut chunk = vec![0; 256 * 1024];
            let read = from.read(&mut chunk);
            let done = !matches!(read, Ok(n) if n > 0);
            if sender
                .send(read.map(|n| {
                    chunk.truncate(n);
                    chunk
                }))
                .is_err()
                || done
            {
                return;
            }
        }
    });
    let mut last = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        match chunks.recv_timeout(Duration::from_millis(200)) {
            Ok(Ok(chunk)) if chunk.is_empty() => break,
            Ok(Ok(chunk)) => {
                have += chunk.len() as u64;
                if have > size {
                    remove_if_there(path)?;
                    return Err(Error::WrongSize {
                        expected: size,
                        actual: have,
                    });
                }
                to.write_all(&chunk).at(path)?;
                last = Instant::now();
                on(Event::Downloaded {
                    bytes: have,
                    total: size,
                });
            }
            Ok(Err(error)) => return Err(Error::Interrupted(error.to_string())),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) if last.elapsed() > STALLED => {
                return Err(Error::Interrupted("the server stopped sending".into()));
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    if have < size {
        return Err(Error::Interrupted(format!("got {have} of {size} bytes")));
    }
    Ok(())
}

/// Checks before downloading, so a full disk is reported at once.
pub fn enough_space(file: &Path, needed: u64) -> Result<(), Error> {
    let folder = file.parent().unwrap_or(file);
    let stat = crate::store::statfs(folder)?;
    let free = stat.f_bavail * stat.f_bsize as u64;
    if free < needed {
        Err(Error::NoSpace { needed, free })
    } else {
        Ok(())
    }
}
