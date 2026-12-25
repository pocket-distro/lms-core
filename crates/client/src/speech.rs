//! Speech to text with the model the user chose for every app.

use crate::Client;
use crate::protocol::{self, FromService, ToService};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How often to look whether the app cancelled.
const LOOK: Duration = Duration::from_millis(50);
/// How much sound to send between looks: 64 KB.
const PIECE: usize = 16 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct Transcript {
    pub text: String,
    /// What the model heard or was told, if known.
    pub language: Option<String>,
    /// False if the model stopped before the end of the sound.
    pub complete: bool,
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum SpeechError {
    #[error("the shared model service isn't running")]
    NotRunning,
    #[error("the service refused this app: {0}")]
    Rejected(String),
    #[error("the connection to the service was lost")]
    Disconnected,
    /// The reason is written for the user.
    #[error("{0}")]
    Failed(String),
    #[error("the service took too long")]
    TimedOut,
    #[error("cancelled")]
    Cancelled,
}

impl Client {
    /// Turns 16 kHz mono sound between -1 and 1 into text, ten minutes at most.
    ///
    /// Without a `language`, the user's setting or the model decides. Setting
    /// `cancel` from another thread stops the work soon after.
    pub fn transcribe(
        &self,
        audio: &[f32],
        language: Option<&str>,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Transcript, SpeechError> {
        // Each request has its own connection, because closing it is what
        // cancels, and sound would hold up the messages about memory.
        let stream = UnixStream::connect(self.0.folder.join(protocol::SOCKET))
            .map_err(|_| SpeechError::NotRunning)?;
        let call = Call {
            reader: BufReader::new(&stream),
            started: Instant::now(),
            timeout,
            cancel,
        };
        let result = call.run(&self.0.app, audio, language);
        // The service sees this even if a copy of the handle is still open.
        let _ = stream.shutdown(std::net::Shutdown::Both);
        result
    }
}

struct Call<'a> {
    reader: BufReader<&'a UnixStream>,
    started: Instant,
    timeout: Duration,
    cancel: &'a AtomicBool,
}

impl Call<'_> {
    fn run(
        mut self,
        app: &str,
        audio: &[f32],
        language: Option<&str>,
    ) -> Result<Transcript, SpeechError> {
        let lost = |_| SpeechError::Disconnected;
        self.reader
            .get_ref()
            .set_read_timeout(Some(LOOK))
            .map_err(lost)?;
        self.reader
            .get_ref()
            .set_write_timeout(Some(LOOK))
            .map_err(lost)?;
        let hello = ToService::Hello {
            version: protocol::VERSION,
            app: app.into(),
        };
        // If this fails, the service may still have said why.
        let sent = self.send(&protocol::line(&hello));
        match self.receive()? {
            FromService::Welcome { .. } => sent?,
            FromService::Rejected { reason } => return Err(SpeechError::Rejected(reason)),
            _ => return Err(SpeechError::Disconnected),
        }

        self.send(&protocol::line(&ToService::Transcribe {
            request: 1,
            samples: audio.len() as u64,
            language: language.map(str::to_owned),
        }))?;
        for piece in audio.chunks(PIECE) {
            let bytes: Vec<u8> = piece
                .iter()
                .flat_map(|sample| sample.to_le_bytes())
                .collect();
            self.send(&bytes)?;
        }
        loop {
            match self.receive()? {
                FromService::Transcript {
                    text,
                    language,
                    complete,
                    ..
                } => {
                    return Ok(Transcript {
                        text,
                        language,
                        complete,
                    });
                }
                FromService::Failed { reason, .. } => return Err(SpeechError::Failed(reason)),
                _ => {}
            }
        }
    }

    /// Whether to go on after a short wait.
    fn check(&self, error: &io::Error) -> Result<(), SpeechError> {
        use io::ErrorKind::{Interrupted, TimedOut, WouldBlock};
        if self.cancel.load(Ordering::SeqCst) {
            Err(SpeechError::Cancelled)
        } else if self.started.elapsed() >= self.timeout {
            Err(SpeechError::TimedOut)
        } else if matches!(error.kind(), Interrupted | TimedOut | WouldBlock) {
            Ok(())
        } else {
            Err(SpeechError::Disconnected)
        }
    }

    fn send(&self, mut bytes: &[u8]) -> Result<(), SpeechError> {
        let mut stream = *self.reader.get_ref();
        while !bytes.is_empty() {
            match stream.write(bytes) {
                Ok(0) => return Err(SpeechError::Disconnected),
                Ok(written) => bytes = &bytes[written..],
                Err(error) => self.check(&error)?,
            }
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<FromService, SpeechError> {
        let mut line = Vec::new();
        loop {
            // After an error, what was read so far stays in `line`.
            match self.reader.read_until(b'\n', &mut line) {
                Ok(_) if line.ends_with(b"\n") => {
                    return serde_json::from_slice(&line).map_err(|_| SpeechError::Disconnected);
                }
                Ok(_) => return Err(SpeechError::Disconnected),
                Err(error) => self.check(&error)?,
            }
        }
    }
}
