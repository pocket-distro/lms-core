# lms-core

**One speech model and one LLM for every local AI app on your computer.**

Local AI apps are great, but each one downloads and loads its own models. Three
apps can mean three downloads and three models in memory, even when they do the
same job. This project lets apps share one.

> **Status: early experiment, macOS only.** The shared model folder works, but no
> app uses it yet. Sharing a loaded speech model works only while
> [Hex](https://github.com/anomalyco/hex) is running. Everything here may change.

## How we're building it

We build a small shared service, adapt real open source apps to use it, then
finish the spec, so it describes something that works. See the
[build plan](docs/plan.md). Changes to each app stay small, optional and easy to
offer back to its developers. If sharing isn't available, the app uses its own
model as before.

## What's here

| Part | What it does |
|---|---|
| `model-store` | Rust library and command-line tool for one shared folder of models |
| `SharedSpeech` | Swift package that turns speech into text with a model another app already has loaded |
| `speech-probe` | Command-line tool to try it |
| [`docs/measurements.md`](docs/measurements.md) | What we measured, and how |
| [`docs/model-store-spec-draft.md`](docs/model-store-spec-draft.md) | Draft rules for the shared folder, which `model-store` follows |

## Try the shared folder

You need Rust 1.89 or later. Use `--folder` to try it somewhere temporary.

```bash
cargo run --release -p model-store -- --folder /tmp/models get --app com.example.app --name vad.gguf --sha256 0d871a800c420fdd5d1b17a3aea4296d1c39608f0ff4a9295eb76457eb1c88e6 --size 1241056 https://huggingface.co/handy-computer/silero-vad-v6.2-gguf/resolve/a9b2d61c20ae4ddf3644edb34969e8185a485448/silero-vad-v6.2-F32.gguf
cargo run --release -p model-store -- --folder /tmp/models list
```

A second app that asks for the same file gets the copy that's already there.
Files are only deleted when no app needs them and someone runs `clean --delete`.

## Try shared speech

You need macOS 14 or later, Swift 6, and Hex running with a downloaded model
selected.

```bash
swift run speech-probe recording.wav
```

## Use shared speech in an app

```swift
import SharedSpeech

let speech = FallbackTranscriber(primary: HexTranscriber()) {
    try MyOwnEngine()   // created only if sharing fails
}
let result = try await speech.transcribe(samples, language: nil)   // 16 kHz mono
```

`MyOwnEngine` is your existing engine, wrapped to conform to `SpeechTranscriber`.
Call `HexTranscriber.warmUp()` when the user starts speaking: the first
transcription after a quiet spell is slower.

`HexTranscriber` uses whichever model the user picked in Hex. It never downloads
or switches models, and audio is only sent to `127.0.0.1`.

**Limits**

- Hex takes one clip at a time. Other apps wait their turn, and turns aren't
  shared out evenly.
- Results are final text only. Hex also offers live text, which this package
  doesn't use yet.
- Apps in the macOS App Sandbox can't read Hex's connection file.

## Credits

Speech sharing uses the local API built by the
[Hex](https://github.com/anomalyco/hex) developers. This project isn't
affiliated with Hex.

## License

[MIT](LICENSE). Models have their own licenses.
