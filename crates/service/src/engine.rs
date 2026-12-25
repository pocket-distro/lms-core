//! Runs GGUF speech models with transcribe.cpp.

use std::ops::Range;
use std::path::Path;

use transcribe_cpp::{
    CancelToken, DeviceType, Error, Model, RunOptions, SessionOptions, Transcript,
};

use crate::{Cancel, Engine, Text};

const SAMPLE_RATE: usize = 16_000;
const SAMPLES_PER_MS: usize = SAMPLE_RATE / 1_000;
const MIN_AUDIO_SAMPLES: usize = SAMPLE_RATE / 10;
const SILENCE_PEAK: f32 = 0.001;
const QUIET_SPAN_SAMPLES: usize = 100 * SAMPLES_PER_MS;
const QUIET_SEARCH_SAMPLES: usize = 5 * SAMPLE_RATE;

/// These take no language and hear it themselves, though their files say they
/// can't detect one.
const HEAR_LANGUAGE: [&str; 2] = ["parakeet", "granite"];

pub fn load(path: &Path) -> Result<Box<dyn Engine>, String> {
    let model = Model::load(path).map_err(|err| err.to_string())?;
    let caps = model.capabilities().map_err(|err| err.to_string())?;
    let session_options = model.device().map_or_else(
        |_| SessionOptions::default(),
        |dev| session_options(dev.device_type),
    );
    let hears = caps.supports_language_detect || HEAR_LANGUAGE.contains(&model.arch().as_str());
    Ok(Box::new(TranscribeEngine {
        model,
        session_options,
        languages: caps.languages,
        supports_language_detect: hears,
        max_audio_samples: max_audio_samples(caps.max_audio_ms),
    }))
}

struct TranscribeEngine {
    model: Model,
    session_options: SessionOptions,
    languages: Vec<String>,
    supports_language_detect: bool,
    max_audio_samples: Option<usize>,
}

impl Engine for TranscribeEngine {
    fn transcribe(
        &mut self,
        audio: &[f32],
        language: Option<&str>,
        cancel: &Cancel,
    ) -> Result<Text, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".to_string());
        }
        let chosen_language =
            choose_language(language, &self.languages, self.supports_language_detect)?;

        if is_silent(audio) {
            return Ok(empty_complete_text());
        }

        let token = CancelToken::new();
        let stop = token.clone();
        cancel.on_cancel(move || stop.cancel());

        let options = RunOptions {
            language: chosen_language.clone(),
            ..Default::default()
        };
        let ranges = chunk_ranges(audio, self.max_audio_samples.unwrap_or(audio.len()));

        let mut parts = Vec::new();
        let mut heard_language = None;
        let mut complete = true;

        for range in ranges {
            if cancel.is_cancelled() {
                return Err("cancelled".to_string());
            }
            let pcm = &audio[range];
            if is_silent(pcm) {
                continue;
            }
            let piece = self.run_chunk(pcm, &options, &token)?;
            if cancel.is_cancelled() {
                return Err("cancelled".to_string());
            }
            complete &= piece.complete;
            let trimmed = piece.text.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
                heard_language = heard_language.or(piece.language);
            }
        }

        let text = parts.join(" ");
        let language =
            heard_language.or_else(|| (!text.is_empty()).then_some(chosen_language).flatten());
        Ok(Text {
            text,
            language,
            complete,
        })
    }
}

impl TranscribeEngine {
    fn run_chunk(
        &self,
        pcm: &[f32],
        options: &RunOptions,
        token: &CancelToken,
    ) -> Result<Text, String> {
        // Fresh session per run so retained scheduler scratch is freed right away.
        let mut session = self
            .model
            .session_with(&self.session_options)
            .map_err(|err| err.to_string())?;
        session.set_cancel_token(token);
        match session.run(pcm, options) {
            Ok(transcript) => Ok(Text {
                text: transcript.text,
                language: transcript.language,
                complete: true,
            }),
            // Not silent, so something was said that this model can't hear.
            Err(Error::InputTooShort(_)) => Ok(partial_text(None)),
            Err(
                Error::OutputTruncated { partial, .. } | Error::OutputRepetition { partial, .. },
            ) => Ok(partial_text(partial)),
            Err(Error::Aborted { .. }) => Err("cancelled".to_string()),
            Err(err) => Err(err.to_string()),
        }
    }
}

// On GPUs only the per-token decoder runs on CPU; extra ggml worker threads stall it.
fn session_options(device_type: DeviceType) -> SessionOptions {
    match device_type {
        DeviceType::Gpu | DeviceType::Igpu => SessionOptions {
            n_threads: 1,
            ..Default::default()
        },
        _ => SessionOptions::default(),
    }
}

fn empty_complete_text() -> Text {
    Text {
        complete: true,
        ..Text::default()
    }
}

fn partial_text(partial: Option<Box<Transcript>>) -> Text {
    match partial {
        Some(transcript) => Text {
            text: transcript.text,
            language: transcript.language,
            complete: false,
        },
        None => Text {
            complete: false,
            ..Text::default()
        },
    }
}

fn max_audio_samples(max_audio_ms: impl TryInto<usize>) -> Option<usize> {
    let ms = max_audio_ms.try_into().ok()?;
    (ms > 0).then(|| ms.checked_mul(SAMPLES_PER_MS)).flatten()
}

fn is_silent(audio: &[f32]) -> bool {
    audio.len() < MIN_AUDIO_SAMPLES || !audio.iter().any(|&sample| sample.abs() >= SILENCE_PEAK)
}

fn normalise_language(raw: &str) -> Option<String> {
    let primary = raw.trim().split(['-', '_']).next().unwrap_or("");
    (!primary.is_empty()).then(|| primary.to_ascii_lowercase())
}

/// The code as the model spells it, or none if the model should listen for it.
fn choose_language(
    requested: Option<&str>,
    model_languages: &[String],
    can_detect: bool,
) -> Result<Option<String>, String> {
    if let Some((raw, code)) = requested.and_then(|raw| Some((raw, normalise_language(raw)?))) {
        if model_languages.is_empty() {
            return Ok(Some(code));
        }
        let same = |known: &&String| {
            known
                .replace('_', "-")
                .eq_ignore_ascii_case(&raw.trim().replace('_', "-"))
        };
        let close = |known: &&String| normalise_language(known).as_ref() == Some(&code);
        let known = model_languages.iter().find(same);
        return match known.or_else(|| model_languages.iter().find(close)) {
            Some(known) => Ok(Some(known.clone())),
            None => Err(format!(
                "the chosen speech model doesn't know the language \"{code}\""
            )),
        };
    }
    match model_languages {
        _ if can_detect => Ok(None),
        [only] => Ok(Some(only.clone())),
        _ => Err("the chosen speech model needs to be told the language".to_string()),
    }
}

fn chunk_ranges(samples: &[f32], max_samples: usize) -> Vec<Range<usize>> {
    let max_samples = max_samples.max(1);
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < samples.len() {
        if samples.len() - start <= max_samples {
            ranges.push(start..samples.len());
            break;
        }
        let cut = start + quiet_cut(&samples[start..], max_samples);
        ranges.push(start..cut);
        start = cut;
    }
    ranges
}

fn quiet_cut(samples: &[f32], max_samples: usize) -> usize {
    let max_samples = max_samples.max(1);
    let search = QUIET_SEARCH_SAMPLES.min(max_samples / 2).max(1);
    let span = QUIET_SPAN_SAMPLES.min(search);
    let start = max_samples - search;
    let cut = start + quietest_span(&samples[start..max_samples], span);
    // What is left must be long enough to be heard.
    cut.min(samples.len().saturating_sub(MIN_AUDIO_SAMPLES))
        .max(1)
}

fn quietest_span(samples: &[f32], span: usize) -> usize {
    if samples.is_empty() {
        return 0;
    }
    let span = span.clamp(1, samples.len());
    // Beyond 1 is a fault, and a huge number would swallow the others.
    let sample_energy = |sample: f32| f64::from(sample.clamp(-1.0, 1.0)).powi(2);
    let mut energy: f64 = samples[..span].iter().copied().map(sample_energy).sum();
    let mut quietest = energy;
    let mut quietest_start = 0;
    for next in 1..=samples.len() - span {
        energy += sample_energy(samples[next + span - 1]) - sample_energy(samples[next - 1]);
        // Ties keep the latest span.
        if energy <= quietest {
            quietest = energy;
            quietest_start = next;
        }
    }
    quietest_start + span / 2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn langs(codes: &[&str]) -> Vec<String> {
        codes.iter().map(|code| (*code).to_string()).collect()
    }

    #[test]
    fn normalises_language_codes() {
        assert_eq!(normalise_language("en-US").as_deref(), Some("en"));
        assert_eq!(normalise_language("en_GB").as_deref(), Some("en"));
        assert_eq!(normalise_language("EN").as_deref(), Some("en"));
        assert_eq!(normalise_language("  fr-CA ").as_deref(), Some("fr"));
        assert_eq!(normalise_language("   "), None);
    }

    #[test]
    fn chooses_language() {
        let two = langs(&["en", "fr"]);
        let one = langs(&["en"]);
        let none = Vec::new();

        assert_eq!(
            choose_language(Some("en-US"), &two, true),
            Ok(Some("en".into()))
        );
        let err = choose_language(Some("ja"), &two, true).unwrap_err();
        assert!(err.contains("ja"));
        assert_eq!(
            choose_language(Some("EN"), &none, false),
            Ok(Some("en".into()))
        );
        assert_eq!(choose_language(None, &two, true), Ok(None));
        assert_eq!(choose_language(None, &one, false), Ok(Some("en".into())));
        assert!(choose_language(None, &two, false).is_err());
        assert!(choose_language(None, &none, false).is_err());
    }

    #[test]
    fn detects_short_and_silent_audio() {
        assert!(is_silent(&vec![0.5; MIN_AUDIO_SAMPLES - 1]));
        assert!(is_silent(&vec![0.0009; MIN_AUDIO_SAMPLES]));
        assert!(is_silent(&vec![-0.0009; MIN_AUDIO_SAMPLES]));
        assert!(is_silent(&vec![f32::NAN; MIN_AUDIO_SAMPLES]));

        let mut loud = vec![0.0; MIN_AUDIO_SAMPLES];
        loud[10] = -0.001;
        assert!(!is_silent(&loud));
    }

    #[test]
    fn cuts_at_quietest_span_in_last_five_seconds() {
        let max_samples = 12 * SAMPLE_RATE;
        let mut samples = vec![0.5; max_samples + 2 * SAMPLE_RATE];
        let valley_start = max_samples - 3 * SAMPLE_RATE;
        samples[valley_start..valley_start + QUIET_SPAN_SAMPLES].fill(0.0);

        let ranges = chunk_ranges(&samples, max_samples);
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0].start, 0);
        assert_eq!(ranges[0].end, valley_start + QUIET_SPAN_SAMPLES / 2);
        assert_eq!(ranges[1], ranges[0].end..samples.len());
        assert!(ranges.iter().all(|range| range.len() <= max_samples));

        let tie_samples = vec![0.0; max_samples + SAMPLE_RATE];
        let tie_ranges = chunk_ranges(&tie_samples, max_samples);
        assert_eq!(tie_ranges[0].end, max_samples - QUIET_SPAN_SAMPLES / 2);
    }

    #[test]
    fn keeps_the_models_own_language_codes() {
        let chinese = langs(&["zh-CN", "zh-TW"]);
        let choose = |code, known: &[String]| choose_language(code, known, false).unwrap();
        assert_eq!(choose(Some("zh_tw"), &chinese).as_deref(), Some("zh-TW"));
        assert_eq!(choose(Some("zh"), &chinese).as_deref(), Some("zh-CN"));
        assert_eq!(choose(None, &langs(&["en-US"])).as_deref(), Some("en-US"));
    }

    #[test]
    fn the_last_piece_is_long_enough_to_be_heard() {
        let max = 12 * SAMPLE_RATE;
        let ranges = chunk_ranges(&vec![0.5; max + 100], max);
        assert!(
            ranges.iter().all(|r| r.len() >= MIN_AUDIO_SAMPLES),
            "{ranges:?}"
        );
    }

    #[test]
    fn one_wild_sample_does_not_hide_loud_speech() {
        let mut audio = vec![0.002; QUIET_SEARCH_SAMPLES];
        audio[78_000] = 1e9;
        audio[78_001..].fill(0.5);
        assert!(quietest_span(&audio, QUIET_SPAN_SAMPLES) < 78_000);
    }
}
