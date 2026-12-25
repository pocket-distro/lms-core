# Measurements

## Speech sharing through Hex, 25 December 2026

Mac with 16 GB of memory, macOS 27.2.1, Hex `0.0.0-dev-2393`, Cohere Transcribe 2
(2.4 GB download). The clip is 4.7 seconds of one synthetic English sentence, so
this says nothing about accuracy on real voices.

| Test | Result |
|---|---|
| First transcription after a quiet spell | about 700 ms |
| Once warm | about 160 ms |
| Memory used by the app asking | 7 MB |
| Three apps at once, 10 clips each, 4 rounds | 120 of 120 correct |
| Longest wait with three apps at once | 2.2 s |

The app asking loads no model, which is where the saving comes from. We haven't
yet measured the saving in a real app.

## What we learned

- **Busy replies can get lost.** Hex refuses a clip before reading it when it is
  busy, so the app may see a dropped connection instead of `queue-full`. The
  client retries both until its timeout.
- **Turns aren't fair.** Waiting apps retry at random, so one can wait much longer
  than another. A shared queue would fix this.
- **There's no direct way to ask which model is loaded.** The client asks for a
  live stream in a language that doesn't exist, and Hex's refusal names the
  loaded model. A proper route in Hex would be better.

## Repeat it

```bash
swift build
for i in 1 2 3; do .build/debug/speech-probe clip.wav 10 & done; wait
```

## Shared model folder, 25 December 2026

Same Mac, release build.

| Test | Result |
|---|---|
| Import Hex's 2.4 GB speech model | 0.9 s, about 1 MB of extra disk space |
| Second app asks for the same model | 0.8 s, all of it checking the file |
| Continue a half-finished download from Hugging Face | Correct file |
| Six programs ask for one file at once | One download |
| Kill a download, then ask from another program | Continues where it stopped |

The import takes almost no space because macOS lets the copy share the
original's disk space. That needs both to be on the same disk.

Not tested yet: a real app, an external drive, a power cut.

## Shared speech service, 25 December 2026

Same Mac, release build. A Rust program and a Swift program each send the
4.7-second clip 20 times, at the same moment, to one service.

| Test | Parakeet Unified (0.7 GB) | Cohere Transcribe 2 (2.4 GB) |
|---|---|---|
| Correct answers | 40 of 40 | 40 of 40 |
| Loaded copies of the model | 1 | 1 |
| One request, nobody else asking | about 70 ms | about 160 ms |
| Median with both programs asking | 135 ms | 303 ms |
| Longest wait with both asking | 140 ms | 308 ms |
| First request, including loading | 0.3 s | 0.3 to 0.7 s |
| First request after idle unloading | 0.1 s | 0.2 to 0.3 s |

- The very first Parakeet request on this Mac took 4.8 s, and 0.3 s in a later run
  of the service. We think macOS was preparing the GPU code, but didn't check.
- The Swift program used 4 MB of memory.
- **We can't show yet how much memory this saves.** The service counts a model as
  its file size plus a quarter, which is an estimate. macOS reported only about
  160 MB for the service, because its figure leaves out model files the engine
  maps from disk.
- After unloading, the service still held about 90 MB.
- **Cohere Transcribe 2 refuses Hindi.** Its file lists 14 languages: Arabic,
  Chinese, Dutch, English, French, German, Greek, Italian, Japanese, Korean,
  Polish, Portuguese, Spanish and Vietnamese.

Not tested yet: a real app, real voices, any Indian language, running for days.
