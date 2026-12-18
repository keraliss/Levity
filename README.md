# Levity

**Claude Code and Codex, in one folder, without VS Code eating your RAM.**

Levity is a lightweight macOS coding harness. Open a project folder and run multiple Claude Code and Codex sessions side by side in it — real PTY terminals, a file tree, a changes panel with git staging and commit, quick-open, and themes — in about **81 MB of RAM**.

I built it because my 16 GB MacBook was swapping. One evening the numbers were: Chrome 6.5 GB, VS Code helpers plus rust-analyzer about 4.2 GB, and the machine 6.7 GB into swap. Levity, doing the agent-harness job I actually needed, was 81 MB total. So now it's my daily driver.

## What it does

- **Multiple agents, one folder.** Independent Claude Code and Codex sessions sharing one real local folder, each running its official CLI on your own subscription — no API keys, no proxying your login through someone else's server.
- **Your keys stay out.** Agent environments have API-key variables scrubbed, so a session can't quietly bill an API key instead of your subscription.
- **Files, changes, git.** File tree and search, read-only file/diff viewer in its own tabs, stage/unstage, commit, push, fast-forward pull — without leaving the window or disturbing a running session.
- **Real terminals.** Multiple PTY terminal tabs that survive tab switches; hiding one doesn't kill its process.
- **A local agent too.** Levity's own agent runs on Ollama or any OpenAI-compatible server (LM Studio, llama.cpp, vLLM, OpenRouter): chat mode, or agent mode that can read, edit, search, run commands and fetch URLs in the open folder, with per-tab approval settings. Your project's `AGENTS.md`/`CLAUDE.md` is picked up automatically.
- **Themes.** Graphite, Aurora, Tokyo, Emerald, Ember, Porcelain — because if you're going to stare at it all day, it should look like yours.
- **Light by design.** Tauri 2 + Rust core + system WebView. No bundled Chromium, no Electron tax.

## Try it

Requirements: macOS; `claude` and/or `codex` installed and signed in through their own subscription login (for the CLI sessions). For the local agent, any Ollama or OpenAI-compatible server.

```sh
git clone https://github.com/keraliss/Levity
cd Levity
npm ci
npm run desktop
```

## Honest status

Levity is young — first built in December 2026, used daily by its author, still rough in places. Sessions don't restore after the app exits (CLI-owned history/resume still works inside each CLI). Git hunk staging, branch switching and a conflicts UI aren't there yet. The local agent's security is relaxed on purpose for now: absolute paths allowed, no sandbox. Issues and PRs welcome; tell me what breaks.

## How it works

Tauri 2 desktop shell, Rust core, React/TypeScript UI. See [DESIGN.md](DESIGN.md) for the design and [docs/LOCAL_AGENT.md](docs/LOCAL_AGENT.md) for the local-agent backend contract.

---

## Desktop UI

The first desktop shell is implemented with **Tauri 2, Rust, React, TypeScript, and Vite**. It includes a dark four-panel layout, resizable and dockable Files/Changes panels, saved layout preferences, independent interactive Claude/Codex sessions, a read-only text/diff viewer, quick-open, and multiple real PTY terminals. Git supports status, file staging/unstaging, commit, push, and fast-forward pull.

```sh
npm ci
npm run desktop
# Browser-only visual preview (local files and terminals require Tauri):
npm run dev
# Create an unsigned local macOS debug app:
npx tauri build --debug --bundles app
```

The local app is generated at `src-tauri/target/debug/bundle/macos/Levity.app`. Open a folder from the top bar using the native macOS folder browser. Folder switching, terminal closing, and closing a started agent use in-app confirmation dialogs. Hiding a terminal or switching tabs preserves its process.

Files and diffs open in separate document tabs, leaving every agent session intact. Use the file tab’s close button or Cmd+W to close it. The viewer also provides refresh and open-in-external-editor actions. New terminal tabs can be individually closed, including the last one; exited sessions show a Restart button.

Choose **Start Claude Code**, or use **+ → New Claude Code / New Codex** after opening a project. Each agent runs its official interactive CLI in a dedicated PTY in the same project folder. Type and send messages in that CLI, with its own tools, permissions, slash commands, and login flow. Claude starts in `manual` permission mode. Codex starts with the `workspace-write` sandbox and `on-request` approvals in its own process (`--no-daemon`), verified against the installed `0.169.0-alpha.11.1` help. No model prompt is sent automatically. Agent environments remove the design-listed API-key variables; the shell terminal keeps its normal environment. CLI discovery checks PATH and common local installation paths, including the installed Codex VS Code extension on macOS.

The separate, structured chat renderer from the design is still pending; this build uses the working interactive CLIs instead. Sessions survive tab switches but are not restored after the app exits; CLI-owned history/resume remains available within each CLI. This is not completion of every M1–M4 requirement. Files and git status refresh every 2.5 seconds, with manual refresh controls as well. The viewer is plain read-only text, not CodeMirror yet. Git hunk staging, branch switching, conflicts UI, untracked all-added diffs, filesystem watching, and production performance validation remain. Quick-open currently uses a case-insensitive substring search over up to 10,000 files. Layout preferences are stored in the WebView; open tabs and sessions are not persisted.

## Local agent and chat

**New Local agent** (`+` menu, ⌘N) opens Levity's own agent, which runs on any model server: Ollama (native API, so you can set the context length) or anything OpenAI-compatible (LM Studio, llama.cpp `llama-server`, vLLM, OpenRouter). **Chat** mode is a plain chatbot. **Agent** mode can read, write and edit files, search, run shell commands and fetch URLs in the open folder. Approval is `auto` by default and can be changed per tab. Conversations are saved and can be reopened from **Reopen chat…**. Providers, the default model, context length, an extra system prompt and the Claude/Codex permission modes are under the gear → **Models & agents**. The project's `AGENTS.md`/`CLAUDE.md` is added to the agent's system prompt.

```sh
ollama serve              # if not already running
ollama pull qwen3-coder   # or any model with tool calling
```

Claude and Codex tabs still run the official CLIs on your subscriptions. See [docs/LOCAL_AGENT.md](docs/LOCAL_AGENT.md) for the backend contract. Security is relaxed on purpose for now: absolute paths are allowed and there's no sandbox.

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

See [docs/M0.md](docs/M0.md) for verified facts and the remaining protocol work.

## Usability checks

`npm test` includes mocked-IPC regressions for native-picker invocation and cancellation, independent file tabs, preserving agent sessions, terminal input/close/restart, and staging/unstaging/commit/sync controls. Rust tests exercise a real PTY and a disposable git repository. The native macOS build was also checked for folder selection, terminal close, file tabs, and Claude startup; no model prompt was sent during that check.
