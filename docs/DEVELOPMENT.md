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

The app starts on the welcome screen with your recent projects; opening one restores its tabs and conversations. File changes are picked up by a watcher, with a slow poll as a fallback while the window is visible.

### Linux

`npx tauri build` makes an AppImage and a `.deb` in `src-tauri/target/release/bundle`. Building needs the WebKitGTK libraries (Ubuntu 22.04 or later, or the same packages of your distribution):

```sh
sudo apt install build-essential libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev libxdo-dev libssl-dev patchelf
```

### Releases

Merging to `main` does not always make a release. A new version goes out when 5 merged pull requests have changed the app since the last one; documentation, tests and build files do not count. Two ways to release sooner, with everything that is waiting:

- Put the `release` label on a pull request before merging it.
- Start the **Release** workflow by hand on GitHub's Actions page.

The summary of each Release run shows how many changes are waiting. `node scripts/release-plan.mjs` shows the same locally, without looking at labels.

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
