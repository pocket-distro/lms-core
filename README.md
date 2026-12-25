# lms-core

**One speech model and one LLM for every local AI app on your computer.**

Local AI apps are great, but each one downloads and loads its own models. Three
apps can mean three downloads and three models in memory, even when they do the
same job. This project lets apps share one.

> **Status: early experiment, macOS only.** The shared folder, memory limit and
> speech service work in our tests, but no real app uses them yet. Everything
> here may change.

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
| `model-service` | Background service: one memory limit for all apps, and one speech model they share |
| `model-client` | Rust library for apps that use the service |
| `SharedSpeech` | Swift package for apps that use the service, or the model loaded in [Hex](https://github.com/anomalyco/hex) |
| `speech-probe` | Command-line tool to try `SharedSpeech` |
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

You need macOS 14 or later, Rust, CMake, Swift 6 and a speech model that
[transcribe.cpp](https://github.com/handy-computer/transcribe.cpp) can run, as a
GGUF file. Choose the model, then start the service:

```bash
cargo run --release -p model-service -- use model.gguf --language en
cargo run --release -p model-service -- run
```

In another terminal, use it from a Rust app and a Swift app. The recording must
be a 16 kHz mono WAV file for the Rust one.

```bash
cargo run --release -p model-client --example transcribe -- recording.wav
swift run speech-probe --service "$HOME/Library/Application Support/LocalModelService" recording.wav
cargo run --release -p model-service -- status
```

The model loads when an app first needs it, and unloads after five minutes
without use or when another app needs the memory. To change that, edit
`settings.json` in `~/Library/Application Support/LocalModelService`. The service
picks up changes at once.

| Setting | Meaning | If not set |
|---|---|---|
| `memoryLimitBytes` | Memory all shared models may use together | Half of the Mac's memory |
| `idleSeconds` | Unload a model after this long without use | 300 |
| `modelStore` | The shared model folder | `model-store`'s usual folder |

Without `--service`, `speech-probe` uses the model loaded in Hex instead.

## Use shared speech in an app

```swift
import SharedSpeech

let speech = FallbackTranscriber(primary: ServiceTranscriber()) {
    try MyOwnEngine()   // created only if sharing fails
}
let result = try await speech.transcribe(samples, language: nil)   // 16 kHz mono
```

`MyOwnEngine` is your existing engine, wrapped to conform to `SpeechTranscriber`.

In Rust:

```rust
let client = model_client::Client::new("com.example.app");   // lowercase
let result = client.transcribe(&samples, None, Duration::from_secs(60), &cancel)?;
```

An app that loads its own models can still share the memory limit, with
`Client::model`. It says how much memory the model needs and how to load it, and
the service says when to unload it.

**Limits**

- The user starts the service. It doesn't start by itself yet.
- Results are final text only, for ten minutes of sound at most.
- Any program the user runs can connect. The service protects against mistakes
  and other users, not against malicious programs in the user's own account.
- Apps in the macOS App Sandbox can't connect yet.

### With the model in Hex

`HexTranscriber` works while Hex is running with a downloaded model selected.
Call `warmUp()` when the user starts speaking: the first transcription after a
quiet spell is slower. It uses whichever model the user picked in Hex. It never
downloads or switches models, and audio is only sent to `127.0.0.1`.

- Hex takes one clip at a time. Other apps wait their turn, and turns aren't
  shared out evenly.
- Results are final text only. Hex also offers live text, which this package
  doesn't use yet.
- Apps in the macOS App Sandbox can't read Hex's connection file.

## Credits

Speech runs on [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp).
Sharing through Hex uses the local API built by the
[Hex](https://github.com/anomalyco/hex) developers. This project isn't
affiliated with Hex.

## License

[MIT](LICENSE). Models have their own licenses.
