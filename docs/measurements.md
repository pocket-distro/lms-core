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
