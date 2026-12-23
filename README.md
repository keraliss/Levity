# Levity

**Claude Code and Codex, in one folder, without VS Code eating your RAM.**

Levity is a lightweight coding harness for macOS and Linux. Open a project folder and run multiple Claude Code and Codex sessions side by side in it — real PTY terminals, a file tree, a changes panel with git staging and commit, quick-open, and themes — in about **81 MB of RAM**.

I built it because my 16 GB MacBook was swapping. One evening the numbers were: Chrome 6.5 GB, VS Code helpers plus rust-analyzer about 4.2 GB, and the machine 6.7 GB into swap. Levity, doing the agent-harness job I actually needed, was 81 MB total. So now it's my daily driver.

## What it does

- **Multiple agents, one folder.** Independent Claude Code and Codex sessions sharing one real local folder, each running its official CLI on your own subscription — no API keys, no proxying your login through someone else's server.
- **Your keys stay out.** Agent environments have API-key variables scrubbed, so a session can't quietly bill an API key instead of your subscription.
- **Files, changes, git.** File tree and search, a code editor and diff viewer in their own tabs, stage/unstage (whole files or single hunks), branches, commit, push, fast-forward pull — without leaving the window or disturbing a running session.
- **Real terminals.** Multiple PTY terminal tabs that survive tab switches; hiding one doesn't kill its process.
- **A local agent too.** Levity's own agent runs on Ollama or any OpenAI-compatible server (LM Studio, llama.cpp, vLLM, OpenRouter): chat mode, or agent mode that can read, edit, search, run commands and fetch URLs in the open folder, with per-tab approval settings. Your project's `AGENTS.md`/`CLAUDE.md` is picked up automatically.
- **Themes.** Graphite, Aurora, Tokyo, Emerald, Ember, Porcelain — because if you're going to stare at it all day, it should look like yours.
- **Light by design.** Tauri 2 + Rust core + system WebView. No bundled Chromium, no Electron tax.

## Try it

Requirements: macOS or Linux; `claude` and/or `codex` installed and signed in through their own subscription login (for the CLI sessions). For the local agent, any Ollama or OpenAI-compatible server.

```sh
git clone https://github.com/keraliss/Levity
cd Levity
npm ci
npm run desktop
```

## Honest status

Levity is young — first built in December 2026, used daily by its author, still rough in places. The Linux version is new and has not been used on many machines. There is no UI for merge conflicts yet. The local agent's security is relaxed on purpose for now: absolute paths allowed, no sandbox. Issues and PRs welcome; tell me what breaks.

## How it works

Tauri 2 desktop shell, Rust core, React/TypeScript UI. See [DESIGN.md](DESIGN.md) for the design and [docs/LOCAL_AGENT.md](docs/LOCAL_AGENT.md) for the local-agent backend contract.

---

## Desktop UI

The first desktop shell is implemented with **Tauri 2, Rust, React, TypeScript, and Vite**. It includes a dark four-panel layout, resizable and dockable Files/Changes panels, saved layout preferences, independent interactive Claude/Codex sessions, a code editor and diff viewer, quick-open, and multiple real PTY terminals. Git supports status, file staging/unstaging, commit, push, and fast-forward pull.

```sh
npm ci
npm run desktop
# Browser-only visual preview (local files and terminals require Tauri):
npm run dev
# Create an unsigned local macOS debug app:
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

Shortcuts use Ctrl instead of ⌘. In a focused terminal Ctrl with a letter goes to the shell, so add Shift there for Levity's own shortcuts (Ctrl+Shift+P for quick open); Ctrl+J and Ctrl+1 to 9 always work. Ctrl+Shift+C and Ctrl+Shift+V copy and paste in a terminal. Notifications use `notify-send`, and passphrases are asked for with `zenity`, `kdialog` or `ssh-askpass`, whichever is installed.

### Finished work becomes a pull request

Switch on **Open PRs automatically** below the commit box and every agent in that project (Claude, Codex, Antigravity/Gemini and Local) opens a pull request when it finishes a whole piece of work: Levity makes the branch, commits only the files of that work, pushes, and gives you the link. Merge it on GitHub, or tell the agent to merge it. It is off by default and set per project; while it is off, these tools refuse to commit, push or merge anything. Needs the GitHub CLI (`gh auth login`).

### Releases

Merging to `main` does not always make a release. A new version goes out when 5 merged pull requests have changed the app since the last one; documentation, tests and build files do not count. Two ways to release sooner, with everything that is waiting:

- Put the `release` label on a pull request before merging it.
- Start the **Release** workflow by hand on GitHub's Actions page.

The summary of each Release run shows how many changes are waiting. `node scripts/release-plan.mjs` shows the same locally, without looking at labels.

### Go to Definition

In a source file, hold ⌘ or Ctrl and click a symbol, or put the cursor on it and press F12 (Fn+F12 on some Mac keyboards). The toolbar also has a **Go to definition** button. When several declarations match, choose one by file and line. Use the back arrow or Ctrl+Minus on macOS to return to the reference. On other platforms use Alt+Left.

Levity checks the current syntax tree and then searches the open project, including unsaved drafts. The lookup uses language-specific declaration patterns and simple import paths. It can miss symbols generated by macros, external dependencies and methods that require type inference. For common names, it checks up to 60 candidate files from the search results.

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
