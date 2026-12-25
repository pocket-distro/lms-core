# Build plan

One background service that lets local AI apps share model files, running models
and a single memory limit. We build the service first, then adapt three apps to
use it: Hex, Skyfall and Jan.

## Layout

```text
crates/model-store/     shared model folder: library and command-line tool
crates/memory-broker/   rules for one memory limit for every app
crates/service/         the background service, with speech
crates/client/          Rust client for apps such as Hex and Jan
Sources/SharedSpeech/   Swift client for apps such as Skyfall
docs/                   spec draft, measurements, this plan
```

## Step 1: the service (built, not yet used by a real app)

| Milestone | Done when |
|---|---|
| 1. Shared model folder | Several processes can ask for the same model at once and it is downloaded once. A killed download resumes. Nothing an app has claimed is deleted |
| 2. Memory limit | Two test apps stay under one limit. An idle model is unloaded, a busy one never is |
| 3. Shared speech | Two apps get text from one loaded model, taking fair turns. The user chooses the model |

## Later steps

2. Adapt Hex and Skyfall. Measure disk and memory use before and after.
3. Adapt Jan, and let Hex's meeting notes use the same LLM.
4. Update the spec from what worked, and publish builds and measurements.

## Not built yet

- Starting the service automatically. For now the user starts it.
- Live text while someone is still speaking.
- Access for apps in the macOS App Sandbox.

## Decisions

- **The [spec draft](model-store-spec-draft.md) is the contract for milestone 1.**
  Where the code shows the spec is wrong, we change the spec.
- **Folders of named links belong to each app**, not to the shared folder. Jan
  resolves links to the real file before checking permissions, so a shared links
  folder wouldn't give it access.
- **The user chooses the speech model.** Parakeet doesn't cover Hindi or other
  Indian languages, and neither does Cohere Transcribe 2, so users need others.
- **Speech obeys the same memory limit as everything else.** The service asks
  itself for memory the way any app would.
- **Each speech request has its own connection.** Closing it cancels the request.
- **macOS first.** Linux and Windows need their own locking and deletion rules.
