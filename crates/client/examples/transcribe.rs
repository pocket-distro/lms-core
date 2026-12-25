//! Turns a recording into text with the shared speech model:
//! `cargo run --example transcribe -- FILE.wav [RUNS] [FOLDER]`
//!
//! The recording must be 16 kHz, mono and 16-bit, and `model-service` must be
//! running, in FOLDER if that isn't the usual place.

use model_client::{Client, protocol};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let file = args.first().ok_or("which recording?")?;
    let runs: usize = args.get(1).map_or(Ok(1), |runs| runs.parse())?;
    let folder = args.get(2).map(PathBuf::from);
    let folder = folder
        .or_else(protocol::default_folder)
        .ok_or("which folder?")?;

    let wav = std::fs::read(file)?;
    let data = wav.windows(4).position(|name| name == b"data");
    let sound = &wav[data.ok_or("not a WAV file")? + 8..];
    let audio: Vec<f32> = sound
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
        .collect();

    let client = Client::with_folder("com.example.transcribe", &folder);
    for run in 1..=runs {
        let started = Instant::now();
        let text = client.transcribe(
            &audio,
            None,
            Duration::from_secs(60),
            &AtomicBool::new(false),
        )?;
        println!(
            "run {run}: {} ms: {}",
            started.elapsed().as_millis(),
            text.text
        );
    }
    Ok(())
}
