# Development

How to build, test and release Levity. For what the app does, see the [README](../README.md).

## Desktop UI

The first desktop shell is implemented with **Tauri 2, Rust, React, TypeScript, and Vite**. It includes a dark four-panel layout, resizable and dockable Files/Changes panels, saved layout preferences, independent interactive Claude/Codex sessions, a code editor and diff viewer, quick-open, and multiple real PTY terminals. Git supports status, file staging/unstaging, commit, push, and fast-forward pull.

```sh
npm ci
npm run desktop
# Browser-only visual preview (local files and terminals require Tauri):
npm run dev
# Create a local macOS debug app:
npx tauri build --debug --bundles app
```

The local app is generated at `src-tauri/target/debug/bundle/macos/Levity.app`. Open a folder from the top bar using the system's folder browser. Folder switching, terminal closing, and closing a started agent use in-app confirmation dialogs. Hiding a terminal or switching tabs preserves its process.

Files and diffs open in separate document tabs, leaving every agent session intact. Use the file tab’s close button or Cmd+W to close it. The viewer also provides refresh and open-in-external-editor actions. New terminal tabs can be individually closed, including the last one; exited sessions show a Restart button.

Choose **Start Claude Code**, or use **+ → New Claude Code / New Codex** after opening a project. Each tab is a structured chat on top of the official CLI, with your own login, tools and permissions. **Open in terminal** in a chat starts the same CLI interactively in a PTY instead. No model prompt is sent automatically, and agent environments remove the design-listed API-key variables; the shell terminal keeps its normal environment.

When Claude asks a question, shows a plan or needs a permission, a card opens above the message box. Choose an option or type your own answer; a plan can be approved or sent back with feedback.

Agents that Claude starts are listed above the message box with their current activity, tool calls, tokens and time. Each can be stopped on its own. They keep running after the turn ends (the tab dot and the footer show it), and Claude's follow-up appears by itself when they finish.

The app starts with the windows, projects and tabs that were open when it last ran, including unsent messages, the commit message and unsaved file edits. Shells start anew in their folders, agent terminals wait for a click, and attached images are not kept. Without an open project it shows the welcome screen with your recent projects. File changes are picked up by a watcher, with a slow poll as a fallback while the window is visible.

### Measuring memory on macOS

Build a release copy with local sampling enabled. Regular builds omit the recorder.

```sh
npx tauri build --bundles app --features memory-probe --config "{\"productName\":\"Levity Memory\",\"version\":\"0.1.0+memory.$(git rev-parse --short HEAD)\"}"
```

Quit the normal app first. Both builds share settings and conversation files. Open
`src-tauri/target/release/bundle/macos/Levity Memory.app` in Finder. Use the same workspace
and tab counts for comparisons. Switch away for at least three minutes early in the session
and again after several hours. Run `node scripts/memory-report.mjs` to see the first reading,
sampled peak, idle checkpoints and share of idle samples within 200 MB (decimal).

The first sample is about ten seconds after setup, then once a minute. Idle means all windows
have been unfocused for two minutes and the sample shows no active chat turn, background
chat task, recording or loaded voice model. Terminals can still be working. Totals add macOS
physical footprints for Levity and its attributed WebKit services, excluding shell and agent
processes. WebKit attribution uses a private macOS function. Samples without a readable page
process are excluded from totals. Brief peaks between samples can be missed.

The two rotating `memory*.jsonl` files in `~/Library/Logs/dev.levity.desktop/` use about
8 MiB at most. They contain timestamps, session IDs, versions, counts, activity flags and
byte sizes. Nothing is uploaded. Quit the test build to stop recording and delete these files
to clear the history.

### Voice input

`src-tauri/src/voice.rs` records with cpal and transcribes with whisper.cpp, which is compiled into the app and needs CMake. `.cargo/config.toml` keeps that build independent of the computer it runs on. To check the real model, which has to be downloaded in the app first, pass a mono 16-bit WAV file:

```sh
LEVITY_TEST_AUDIO=speech.wav cargo test --manifest-path src-tauri/Cargo.toml real_model -- --nocapture
```

macOS ties the microphone permission to the signature of the app. Levity has no Apple certificate, so macOS can ask again after an update or a new build.

### Linux

`npx tauri build` makes an AppImage and a `.deb` in `src-tauri/target/release/bundle`. Building needs the WebKitGTK libraries (Ubuntu 22.04 or later, or the same packages of your distribution):

```sh
sudo apt install build-essential libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev libxdo-dev libssl-dev libasound2-dev cmake patchelf
```

### Releases

Merging to `main` does not always make a release. Every merged pull request adds points, and a new version goes out at **5 points**. The label of the pull request decides how many it adds:

| Label | Points |
|---|---|
| Only documentation, tests or build files (no label needed) | 0 |
| `internal`: nothing a user notices, such as refactoring | 0 |
| No label: small improvement | 1 |
| `bug`: normal bug fix | 2 |
| `performance`: faster or lighter | 2 |
| `enhancement`: new feature | 3 |
| `major`: important improvement | 4 |
| `critical`: serious bug or security fix | 5, released right away |
| `release` | Released right away |

- With several labels, the highest one counts.
- A normal release comes at least 48 hours after the last one.
- A change that users notice waits at most 14 days, even with fewer than 5 points.
- `critical`, `release` and starting the **Release** workflow by hand on the Actions page skip the 48 hours and take everything that is waiting along.
- `critical` and `release` publish a version, so only the maintainer decides to add them.

A label added after merging counts from the next run. The workflow runs after every merge and once a day, and its summary shows the points so far. `node scripts/release-plan.mjs` shows them locally, without looking at labels.

### Updates in the app

The app reads `latest.json` of the newest release when it starts and every six hours, unless that is switched off in the settings. A newer version only shows a button; downloading starts when the user chooses **Update and restart** in the window that says what is new.

- `scripts/release-notes.mjs` writes what is new from the titles and labels of the merged pull requests, for the release page and for the app, so write titles that make sense to users.
- Updates are signed with a key that belongs to the maintainer and is stored in the repository secrets `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. `src-tauri/tauri.conf.json` holds the public half. Installed apps refuse anything signed with another key, so a lost key means that everyone has to download the app again.
- Local builds need no key: only the release workflow sets `createUpdaterArtifacts`. A developer build does not update itself.

### README pictures

The pictures in the README come from the real interface with a made-up project. Take them again after a visible change:

```sh
LEVITY_README=docs/images npx playwright test readme_shots
```

## Protocol harness

The separate M0 Rust protocol harness remains available. It launches the installed official CLIs in the selected folder, removes API-key environment variables, accepts explicit JSON messages, and emits redacted protocol structure. It never automatically approves a tool request or sends a model prompt.

Requirements: Rust with Cargo; `claude` and/or `codex` on PATH, already signed in through their own subscription login.

```sh
# No model turn: check Codex's initialize/initialized handshake.
cargo run -- probe codex .

# Interactive JSON-lines transport (type /quit to stop).
cargo run -- drive claude .
cargo run -- drive codex .
```

`drive codex` initializes the connection first. Subsequent input is passed directly to the CLI protocol. `drive claude` accepts stream-json messages, for example:

```json
{"type":"user","message":{"role":"user","content":"Reply with hello. Do not use tools."}}
```

Sending a message can use your subscription quota. The harness does not verify subscription status yet. Environment scrubbing implements the design's baseline guard, but does not override provider routing or credential helpers in the CLI's own settings.

Output preserves JSON structure but replaces free-form strings, including response text, paths, and session identifiers, with `<redacted>`. This is intentionally a protocol inspection tool, not a usable chat client. Stderr is discarded in this first spike to avoid accidentally recording sensitive diagnostics. Malformed JSON currently ends the harness with an error. EOF or `/quit` kills and reaps the child; graceful protocol interrupt is not implemented yet.

## Validation

```sh
cargo fmt --check
cargo clippy -- -D warnings
cargo test
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo clippy --manifest-path src-tauri/Cargo.toml -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
npm run build
npm run lint
npm test
```

See [M0.md](M0.md) for verified facts and the remaining protocol work.

## Usability checks

`npm test` includes mocked-IPC regressions for native-picker invocation and cancellation, independent file tabs, preserving agent sessions, terminal input/close/restart, and staging/unstaging/commit/sync controls. Rust tests exercise a real PTY and a disposable git repository. The native macOS build was also checked for folder selection, terminal close, file tabs, and Claude startup; no model prompt was sent during that check.
