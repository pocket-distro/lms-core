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
