//! Turns speech into text for every app with one model, chosen by the user.

use crate::Shared;
use crate::queue::FairQueue;
use crate::settings::Speech;
use model_client::protocol::FromService;
use model_client::{Client, SharedModel};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// The speech model takes up memory like any app's model, under this name.
const APP: &str = "model-service.speech";
/// How many requests one app may have waiting.
const MOST_WAITING: usize = 8;
const LOOK: Duration = Duration::from_millis(250);
/// How long a request waits for other apps to give up memory.
const WAIT_FOR_MEMORY: Duration = Duration::from_secs(30);

/// Lets another thread stop a transcription.
#[derive(Clone, Default)]
pub struct Cancel(Arc<Mutex<Stop>>);

#[derive(Default)]
struct Stop {
    cancelled: bool,
    tell: Option<Box<dyn Fn() + Send>>,
}

impl Cancel {
    fn stop(&self) -> std::sync::MutexGuard<'_, Stop> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn cancel(&self) {
        let mut stop = self.stop();
        stop.cancelled = true;
        let tell = stop.tell.take();
        // Without the lock, because `tell` may look at this too.
        drop(stop);
        if let Some(tell) = tell {
            tell();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.stop().cancelled
    }

    /// Calls `tell` once when cancelled, or now if that already happened.
    /// Replaces the previous one.
    pub fn on_cancel(&self, tell: impl Fn() + Send + 'static) {
        let mut stop = self.stop();
        if stop.cancelled {
            drop(stop);
            tell();
        } else {
            stop.tell = Some(Box::new(tell));
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Text {
    pub text: String,
    /// What the model heard or was told, if known.
    pub language: Option<String>,
    /// False if the model stopped before the end of the sound.
    pub complete: bool,
}

/// A loaded speech model.
pub trait Engine: Send {
    /// `audio` is 16 kHz mono. The error is shown to the user.
    fn transcribe(
        &mut self,
        audio: &[f32],
        language: Option<&str>,
        cancel: &Cancel,
    ) -> Result<Text, String>;
}

/// Loads a model file. The error is shown to the user.
pub type Loader = Box<dyn Fn(&Path) -> Result<Box<dyn Engine>, String> + Send + Sync>;

pub(crate) struct Job {
    pub client: u64,
    pub request: u64,
    pub audio: Vec<f32>,
    pub language: Option<String>,
    pub cancel: Cancel,
}

pub(crate) type Jobs = FairQueue<Job>;

pub(crate) fn jobs() -> Jobs {
    FairQueue::new(MOST_WAITING)
}

type Model = SharedModel<Box<dyn Engine>, String>;

/// Does one request after another until the service stops.
pub(crate) fn work(shared: &Shared, folder: &Path, load: Loader) {
    let client = Client::with_folder(APP, folder);
    let load = Arc::new(load);
    let mut current: Option<(Speech, Model)> = None;
    while !shared.is_stopping() {
        let job = shared.jobs.pop(LOOK);
        // After waiting for a job, so that it gets the newest choice.
        let chosen = shared.state().speech.clone();
        if current.as_ref().map(|(speech, _)| speech) != chosen.as_ref() {
            // Unloads the old model before the new one needs room.
            drop(current.take());
            current = chosen.map(|speech| {
                let model = model(&client, &speech, &load);
                (speech, model)
            });
        }
        let Some(job) = job else { continue };
        if job.cancel.is_cancelled() {
            continue;
        }
        let Job {
            client, request, ..
        } = job;
        let result = match &current {
            Some((speech, model)) => run(model, speech, &job),
            None => {
                Err("No speech model is chosen yet. Choose one with: model-service use FILE".into())
            }
        };
        let answer = match result {
            Ok(Text {
                text,
                language,
                complete,
            }) => FromService::Transcript {
                request,
                text,
                language,
                complete,
            },
            Err(reason) => FromService::Failed { request, reason },
        };
        shared.state().send(client, answer);
    }
}

fn model(client: &Client, speech: &Speech, load: &Arc<Loader>) -> Model {
    let (file, load) = (speech.file.clone(), load.clone());
    client.model(&speech.name, memory_for(speech.size), move || load(&file))
}

/// The weights, plus working memory that grows with them.
fn memory_for(file_size: u64) -> u64 {
    file_size + file_size / 4
}

fn run(model: &Model, speech: &Speech, job: &Job) -> Result<Text, String> {
    let language = job.language.as_deref().or(speech.language.as_deref());
    let work = || {
        model.with(WAIT_FOR_MEMORY, |engine| {
            engine.transcribe(&job.audio, language, &job.cancel)
        })
    };
    // After a crash the model is unloaded, so the next request starts afresh.
    match catch_unwind(AssertUnwindSafe(work)) {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err("The speech model crashed. Try again.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    #[test]
    fn cancelling_calls_back_once_and_the_callback_may_look() {
        let (cancel, calls) = (Cancel::default(), Arc::new(AtomicUsize::new(0)));
        let (inside, counted) = (cancel.clone(), calls.clone());
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            cancel.on_cancel(move || {
                assert!(inside.is_cancelled());
                counted.fetch_add(1, SeqCst);
            });
            cancel.cancel();
            cancel.cancel();
            done.send(()).unwrap();
        });
        finished
            .recv_timeout(Duration::from_secs(5))
            .expect("it hangs");
        assert_eq!(calls.load(SeqCst), 1);
    }
}
