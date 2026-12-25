# Local Model Store: v0.1, draft 3

**Status:** draft for discussion. The name is a placeholder.

**Platform:** macOS. Linux and Windows need their own rules for locking and deleting files, and are left until someone can test them.

## 1. Purpose

Local AI apps each download models into their own private folder, so one Mac can hold several copies of the same model, both on disk and in memory. This spec lets apps share them in two ways:

| Level | What is shared | What it needs |
|---|---|---|
| **1. Files** | One copy on disk | The shared folder (sections 3 to 8 and 10) |
| **2. Weights in memory** | One copy of the weights, even when several apps have the model loaded | Apps that map the same file, under the conditions in section 9 |

Level 1 works for any model file. Level 2 depends on the engine and format. Apps SHOULD support it wherever those conditions are met.

**Both levels need byte-for-byte identical files.** Two builds of the same model in different formats or quantizations are different files, and nothing is shared between them. Apps gain most when they agree on exact files.

**Not covered:**

- Sharing a running model through a service. This is a separate draft.
- Converting between formats, new model formats, download registries and inference APIs.

MUST, SHOULD and MAY are used as defined in RFC 2119 and RFC 8174.

## 2. Principles

1. **Files are identified by their contents**, never by name.
2. **The store is optional.** An app MUST still work, using its own private folder, when the store is unavailable.
3. **Nothing an app has claimed is deleted** without the user's agreement.
4. **No background process is needed.** Everything works with ordinary files, locks and memory mapping.
5. **Memory counts as much as disk.** Where there is a choice, apps SHOULD pick the option that keeps one copy in memory.

These rules coordinate apps that follow them. They cannot stop an app that does not (section 11).

## 3. Location and setup

The default folder is `~/Library/Application Support/LocalModelStore`.

### 3.1 Moving the store

To use another location, a `location.json` file is placed in the default folder:

```json
{ "root": "/Volumes/Models/LocalModelStore" }
```

- `root` MUST be an absolute path. Only the file in the default folder counts; it is ignored anywhere else.
- Apps MUST read this file when they start, and again each time they take `store.lock`. If the location has changed, they release the lock and start again in the new location.
- A tool that moves a store MUST hold the old `store.lock` until the files are copied and `location.json` is written. It MUST ask the user before deleting the old files.

### 3.2 Requirements

The store MUST be on a local APFS volume and MUST belong to the current user. Its folders MUST be readable and writable only by that user (mode `0700`).

The store is **unavailable** if the location cannot be reached, these requirements are not met, a lock cannot be taken because of an error, or `store.json` names a version the app does not support. An app MUST then use its own private folder, and MUST NOT create a store somewhere else.

### 3.3 Creating the store

If there is no store and no `location.json`, any app that adds models MAY create one:

1. Create the folders in section 4. It is not an error if they already exist.
2. Take `store.lock`.
3. If `store.json` does not exist, write it. If it does, another app finished first, so use it as it is.

If `location.json` exists but its folder does not, apps MUST treat the store as unavailable, since the drive may be unplugged.

## 4. Layout

```text
LocalModelStore/
  store.json                  spec version
  blobs/sha256/<digest>       model files, read-only
  partial/<digest>            unfinished downloads
  models/<model-id>.json      descriptions of models
  claims/<app-id>.json        which files each app needs
  claims-broken/              unreadable claims set aside by the user
  locks/store.lock
  locks/<digest>.lock
```

- `<digest>` is a file's SHA-256 checksum as 64 lowercase hexadecimal characters.
- `store.json` contains `{ "specVersion": "0.1" }`.
- Readers MUST ignore JSON fields they do not recognize.
- JSON files MUST be written while holding `store.lock`, and replaced atomically: write a temporary file in the same folder with a name starting with `.tmp-`, then rename it.
- Apps MUST ignore names starting with `.` in these folders. A cleaner holding `store.lock` MAY delete `.tmp-` files, because nothing can still be writing them.

### 4.1 App IDs

An app ID is the app's bundle identifier, or another reverse-domain name its developer controls, **converted to lowercase**. It MUST:

- contain at least two parts separated by single dots
- use only `a` to `z`, `0` to `9` and `-` in each part
- be at most 200 characters long

Apps MUST reject any other ID before using it in a file path. Lowercase matters because macOS usually treats names that differ only in capitals as the same file.

## 5. Model descriptions

A description groups the files that make up one model:

```json
{
  "name": "example-speech-0.6b",
  "version": "3",
  "task": "speech-to-text",
  "format": "onnx",
  "quantization": "int8",
  "license": "CC-BY-4.0",
  "source": "https://example.com/models/example-speech-0.6b",
  "files": [
    {
      "path": "encoder.int8.onnx",
      "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      "size": 652000000
    },
    {
      "path": "vocab.txt",
      "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
      "size": 94000
    }
  ]
}
```

`name`, `format` and `files` are required, and `files` MUST NOT be empty. Other fields are optional.

### 5.1 File paths

Each `path` MUST be relative, and each part between `/` characters MUST:

- use only letters, digits, spaces, `.`, `-` and `_`
- not be empty, `.` or `..`

Ignoring capitals, no two paths in a description may be the same, and no path may be a folder within another. Apps MUST reject descriptions that break these rules.

### 5.2 Model IDs

`<model-id>` depends only on the files, so every app calculates the same ID for the same model:

1. For each file, write one line: the checksum, two spaces, the path, and a newline (`\n`).
2. Sort the lines by path, comparing bytes.
3. The ID is the SHA-256 checksum of the result, as lowercase hexadecimal.

The example above has the ID `bce0e3bd2f1dbbfba12a6b2a4a12d4e801a9ccf46fce9871559c45475abbb5a8`.

If a description with that ID exists, an app MUST leave it unchanged. Apps MUST ignore a description whose files do not match its ID.

Descriptions are written by other apps and are informational. An app MUST NOT use one as proof that a model is genuine or suitable.

## 6. Claims

Each app has one claim file listing every file it needs:

```json
{
  "appId": "com.example.dictation",
  "appName": "Example Dictation",
  "lastSeen": "2026-12-24T10:00:00Z",
  "files": [
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
  ]
}
```

- **Claim before use.** An app MUST have a file in its claim before it opens, downloads or loads that file. This applies to any program that loads models, including one that does so for other apps.
- An app MUST change only its own claim. `appId` MUST match the file name.
- **Each time it starts**, before using the store, an app MUST take `store.lock` and check that its claim is present and complete. If the claim is missing, unreadable or incomplete, the app writes it again. It then checks that its files still exist.
- An app SHOULD update `lastSeen` when it starts, at most once a day.
- A tool that adds files for the user claims them under its own app ID.

## 7. Getting a model

The app starts with the checksums and sizes of the files it needs, normally built into the app or fetched from a source it trusts.

1. **Claim.** Take `store.lock`, add all the checksums to the app's claim, then release the lock. The files are now protected, even before they exist.
2. **Fetch each file**, one at a time. Take `<digest>.lock`, then:
   1. If the blob exists, verify it (section 8) and use it.
   2. Otherwise, download to `partial/<digest>`. The app MAY resume an earlier partial download. If the server sends the whole file instead of the missing part, replace the partial file and do not append to it.
   3. Check the size and checksum of the complete file. If either is wrong, delete it. **If the download had been resumed, try once more from the beginning.** Otherwise, report an error.
   4. Set the file to read-only (mode `0400`), flush it with `F_FULLFSYNC`, then take `store.lock`. If the store has moved (section 3.1), start again in the new location. Otherwise, rename the file to `blobs/sha256/<digest>`, flush the folder with `fsync`, and release `store.lock`.
3. **Describe.** Take `store.lock` and write the model description if there is none.

To import a file that is already on the Mac, copy or clone it to `partial/<digest>` and continue from step 2.3.

An app that waits for a file's lock starts again at step 2.1 once it has it. Because another app may be downloading several gigabytes, it SHOULD show the user that it is waiting and let them cancel.

### 7.1 Locks

- Locks are exclusive locks taken with `flock`. Other locking calls, such as `fcntl` record locks, MUST NOT be used in their place, because the two may not block each other.
- Lock files MUST be opened with `O_CLOEXEC`, and MUST NOT be passed to child processes. Otherwise a child can keep a lock after the app has closed it or crashed.
- Lock files MUST NOT be deleted.
- An app holding `store.lock` MUST NOT wait for a `<digest>.lock`. It MAY try to take one without waiting.
- An app SHOULD hold `store.lock` only briefly, and MUST NOT download or calculate checksums of model files while holding it. Moving a store (section 3.1) is the only exception.

## 8. Using a model

- **Verify first.** An app MUST check a blob's size and checksum before using it for the first time.
- **Then check for changes.** The app MAY remember the result in its own folder, with the file's inode number, size, modification time and change time (`ctime`). It MUST verify the file again if any of these differ. This catches ordinary changes, but not a failing disk or malware. Apps SHOULD offer a way to run the full check again.
- A blob MUST be a regular file owned by the current user. Apps MUST NOT follow a symbolic link in place of a blob.
- **If a blob is corrupt**, take its lock, check again, remove it and download a new copy. Apps that already have the old file open keep it until they close it.
- Apps MUST NOT modify a blob, including through a link to it.
- **If an engine needs specific filenames or a folder**, the app creates that folder in its own storage, with symbolic links to the blobs. It SHOULD NOT use hard links, because they keep the disk space in use after cleanup. If the engine cannot follow links, the app MAY use clones or copies, but these lose memory sharing.
- Compiled or device-specific caches MUST stay in the app's own storage.

## 9. Sharing weights in memory

When two apps map the same file, macOS can keep one copy of it in memory for both. **This is an optimization that depends on the engine, not a guarantee.** It works when all of these are true:

1. **Same file.** Both apps map the blob itself or a symbolic link to it. An APFS clone or a copy is a different file, so its memory is not shared, even though a clone takes almost no extra disk space.
2. **Mapped, not read.** The engine maps the file read-only with `mmap`, and does not read it into its own memory.
3. **Used as stored.** The engine uses the weights in the layout they have in the file. Weights that are decompressed, converted, repacked or compiled while loading end up in private memory.
4. **Shared with the GPU without copying.** On Apple silicon, Metal can use mapped memory directly through `makeBuffer(bytesNoCopy:)`. The address and length MUST be aligned to memory pages, so engines usually map the whole file and use offsets within it.

Rules for apps:

- An app SHOULD use an engine and format that meet these conditions, where one suits its needs. Some GGUF engines do. Many Core ML and ONNX setups convert weights while loading, and do not.
- An app MUST NOT tell users that it shares memory unless its developer has measured it (section 9.1).
- **Removable drives:** if a drive is unplugged, an app reading mapped memory from it can crash. An app MUST NOT map weights from a removable or external volume unless it handles that failure. It can read them into its own memory instead, without sharing.

**What is never shared:** each app keeps its own working memory, such as conversation context (the KV cache), and does its own computing.

### 9.1 Measuring it

Load the model in one process, then in a second, and compare total system memory before and after the second starts. Repeat with mapping turned off, or with a separate copy of the file, to check that the test can tell the difference. Appendix A gives an example.

## 10. Removing a model

To stop using a file, an app removes it from its own claim. An app or tool MAY then clean up:

1. Take `store.lock` and hold it for the whole cleanup.
2. Read every claim. **If any claim is unreadable or breaks the rules in section 6, delete nothing** and follow section 10.1.
3. For each blob or partial download that no app claims, try to take its `<digest>.lock` without waiting. If that fails, skip it. Otherwise, delete the file.
4. Delete descriptions that have none of their files left.

Tools SHOULD show the user what will be deleted, and how much space it frees, before deleting it.

### 10.1 Unreadable claims

A damaged claim MUST NOT block cleanup forever, and MUST NOT be ignored either, because its app may still need its files.

- The app that owns the claim repairs it the next time it starts (section 6).
- Until then, a tool SHOULD tell the user which app's claim is damaged, and offer to set it aside. If the user agrees, the tool takes `store.lock` and moves the claim to `claims-broken/`. Cleanup can then run.

### 10.2 Claims from deleted apps

Mac apps are usually deleted without running an uninstaller, which leaves their claims behind. A tool MAY list claims with an old `lastSeen` date and offer to remove them, but MUST ask the user first. If the app is still in use, it restores its claim the next time it starts, and downloads any files that were removed.

## 11. Security and privacy

- **The store does not protect against malware.** Any program running as the user can change it, and can disguise the change. Checksums from a trusted source protect against damaged and substituted files at the time they are checked.
- **Some formats can run code when loaded**, including Python pickle files. Apps SHOULD prefer formats that hold only data, and MUST NOT load a code-capable file just because it is in the store.
- **Names in the store are untrusted.** Apps MUST check app IDs, checksums and paths against the rules in sections 4 and 5 before using them.
- **Claims reveal which AI apps a user has**, to every app that can read the store. Apps MUST NOT send the contents of the store off the device without consent. Giving a sandboxed app access to the store also gives it this information.
- **Private models stay private.** Apps MUST NOT add a user's own or fine-tuned models without asking.
- **Licenses still apply.** Finding a file in the store does not mean the user has accepted its license.

## 12. Working with existing tools

- **Hugging Face cache:** apps MAY import a file whose checksum matches, as a clone where possible. They MUST NOT link to it, because that cache can be cleared separately. Apps that load the store's copy can share memory with each other, but not with a program that loads Hugging Face's own copy.
- **[ModelPack](https://github.com/modelpack/model-spec):** descriptions can be generated from ModelPack metadata. Checksums of its `.raw` layers can be reused directly, because the layer is the file itself. Checksums of its `.tar` layers cannot, because they cover the archive.
- **Ollama, LM Studio and others:** apps MUST NOT modify another tool's private storage.

## 13. Conformance

Every participating app follows sections 3, 4, 6, 8 and 11. In addition:

- A **writer**, which adds models, follows sections 5 and 7.
- A **cleaner** follows section 10.
- A **memory-sharing app** follows section 9.

## 14. Open questions

1. **Sandboxed Mac apps** cannot reach this folder by default. Is asking the user to select it once good enough, given what it reveals (section 11)?
2. **Fine-tuned models:** should descriptions say which base model an adapter needs?
3. **Similar models:** should an app be able to ask for "any int8 build of this model", or only exact files?
4. **Governance:** which neutral group should own the spec, and under what license?

## Appendix A: Measurements

These are examples from one computer, not promises: a 16 GB Apple M5 running macOS 27.2.1. Figures are the change in total system memory when a second process loaded the same model, taken from `vm_stat` (anonymous, file-backed, wired and compressed pages).

**A 1 GB file of random data, opened by two test programs:**

| Second process opens | Extra memory, CPU | Extra memory, GPU (Metal) |
|---|---|---|
| The same file, mapped | 0.02 to 0.08 GB | 0.03 GB |
| An APFS clone, mapped | 1.0 to 1.1 GB | about 1 GB |
| A separate copy, mapped | 1.0 GB | 1.0 GB |

**Qwen3 4B, a 2.3 GB GGUF file, on the GPU with a 2,048-token context:**

| Setup | Result |
|---|---|
| Two llama.cpp servers, weights mapped | The second added 0.5 to 0.6 GB |
| Ollama 0.35.0, then a separate llama.cpp server, same file | The second added 0.5 GB |
| Two llama.cpp servers, mapping turned off | Each process held 3.1 to 3.4 GB of its own (`footprint`), compared with 0.4 GB when mapped |

The remaining 0.5 GB or so is the second process's own working memory. Ollama uses llama.cpp internally, so these results cover two apps but only one engine. Two different engines sharing one file have not been tested.
