# Levity: design doc

**Status:** draft v1 · **Date:** 2026-11-15 · **Owner:** keraliss

Levity is a lightweight desktop coding harness written in Rust. It runs several Claude Code and Codex agents side by side on **one local folder**. Around the chat it shows the folder's files, the git changes, and a terminal. It's the tool we'll write all our code in from now on.

---

## 1. Why Levity exists

We liked Conductor's layout: chat in the middle, files on one side, changes on the other. We didn't like how it works underneath.

- **It works in copies.** Every Conductor workspace is a new git worktree on its own branch, made from the last pushed commit. Uncommitted work in the real folder is invisible to it. In senpaidub, the Qwen voices, web UI and new tests weren't in the copy, so an agent there would have edited outdated code.
- **Its parallel model is the wrong one for us.** Conductor runs several agents on several separate branches. Our work is usually one connected thing, and what speeds it up is several agents working on the same folder.
- **It's Electron.** It's heavy, and it has its own UI bugs (for example, an expired third-party license warning showing in the chat panel).

Zed was tried and rejected because its UI doesn't fit how we work.

## 2. Goals

1. **Local folder, always.** Agents edit the real files in the folder you opened. No worktrees, no copies, no hidden branches.
2. **Many agents in parallel.** Any number of Claude Code and Codex sessions at once, each in its own tab, all in the same folder.
3. **Subscription billing only.** Claude Code runs on the owner's Claude subscription login and Codex on their ChatGPT login. Levity never asks for, stores or passes an API key.
4. **Four panels, nothing more:** chat, files, changes, terminal.
5. **Lightweight.** See the budgets in §11.
6. **Review and ship from inside the app:** see diffs, stage, commit and push.

## 3. Non-goals (v1)

- Worktrees, branch-per-agent, cloud runs, remote machines.
- A full code editor. Files open read-only (with a button to open them in an external editor); agents and the terminal do the editing.
- LSP, autocomplete, debugger, extensions or a plugin system.
- Its own model integration or an API-key mode. Levity only drives the official CLIs.
- Merging conflicting edits between agents. Levity shows overlaps and leaves the fix to you (§7.5).
- Windows and Linux. macOS first. Tauri makes the others possible later; nothing in the design should block them.

## 4. Layout

```
┌───────────┬───────────────────────────────────────────┬────────────┐
│  FILES    │ [● Claude 1] [○ Claude 2] [● Codex 1]  +  │  CHANGES   │
│           │───────────────────────────────────────────│            │
│ ▾ src     │                                           │ Staged (1) │
│   cli.py  │   chat with the selected agent            │  M cli.py  │
│ ▸ tests   │   (messages, tool calls, approvals)       │ Changes (3)│
│   README  │                                           │  M pipe.py │
│           │                                           │  A qwen.py │
│           │  ┌─────────────────────────────────────┐  │  D old.py  │
│           │  │ message…                     [send] │  │            │
│           │  └─────────────────────────────────────┘  │ [message]  │
│           ├───────────────────────────────────────────┤ [commit]   │
│           │  TERMINAL  [zsh 1] [zsh 2] +              │ [push] ↑2  │
│           │  ~/projects/side projects/senpaidub %     │            │
└───────────┴───────────────────────────────────────────┴────────────┘
 status bar: branch main · 3 agents running · 2 changed by >1 agent
```

- **Middle column:** agent tabs on top, terminal underneath with a draggable split. The terminal can be collapsed.
- **Side panels:** Files and Changes each dock **left or right** (both on one side works too), and each can be resized or hidden. Positions and sizes are remembered per window.
- **Tabs:** a dot shows the agent's state: working, waiting for you, idle, error. `+` opens a menu: *New Claude Code*, *New Codex*.
- **Clicking a file** in Files opens a read-only viewer over the chat area (Esc closes it). Clicking a file in Changes opens its diff the same way.
- **Theme:** dark by default, light available. Follow the system setting.

### Keyboard shortcuts (v1)

| Keys | Action |
|---|---|
| ⌘T | New agent tab (last-used kind) |
| ⌘⇧T | New agent tab, choose kind |
| ⌘1…9 | Switch to agent tab N |
| ⌘W | Close agent tab (asks if the agent is working) |
| ⌘J | Toggle terminal |
| ⌘B / ⌘⇧B | Toggle Files / Changes panel |
| ⌘P | Quick-open file |
| ⌘Enter | Send message |
| Esc | Interrupt the agent (in chat) / close a viewer |
| ⌘⇧C | Focus the commit message box |

## 5. Architecture

**Tauri 2**: a Rust core with a web UI drawn by the system WebView (WKWebView on macOS). The app is small and light on memory, and the web layer makes chat formatting, diffs and syntax highlighting easy.

```
┌──────────────────────── Levity process (Rust, tokio) ─────────────────────────┐
│                                                                               │
│  AgentManager ──spawn──▶ claude -p … (stream-json over stdio)   × N           │
│      │        ──spawn──▶ codex  …   (JSON over stdio)           × M           │
│      │                                                                        │
│  FileService   (ignore + notify)         GitService  (shells out to git)      │
│  PtyService    (portable-pty, $SHELL)     Store       (sessions, settings)    │
│      │                                                                        │
│      └────────── Tauri commands + events (typed, serde) ──────────────────────┤
│                                   ▲                                           │
│                                   ▼                                           │
│  WebView UI: React + TypeScript + Vite, xterm.js, CodeMirror 6 (read-only), markdown    │
└───────────────────────────────────────────────────────────────────────────────┘
```

- **Rust owns all state and all processes.** The UI is a view: it calls commands and listens to events. If the WebView reloads, nothing is lost; the UI asks the core for the current state again.
- **One window = one folder.** Opening another folder opens another window. Each window has its own services.
- **Backend → UI:** events carry typed payloads (`agent://{id}/event`, `fs://changed`, `git://status`, `pty://{id}/data`). Terminal output is batched (every ~16 ms) so a noisy command doesn't flood the IPC.

### Crates

| Need | Crate |
|---|---|
| Async runtime, processes | `tokio` (`process`, `io-util`, `sync`) |
| JSON | `serde`, `serde_json` |
| File tree, ignore rules | `ignore` (same rules as ripgrep) |
| File watching | `notify` + `notify-debouncer-full` |
| Terminal | `portable-pty` |
| App data folders | `directories` |
| Config | `toml` |
| Errors / logging | `anyhow`, `thiserror`, `tracing` |
| IDs | `uuid` |

### Frontend

| Need | Library |
|---|---|
| Framework | React + TypeScript (owner’s preferred stack) |
| Terminal | xterm.js + fit addon |
| File viewer | CodeMirror 6, read-only, languages loaded on demand |
| Diffs | own unified/split renderer over parsed `git diff` hunks, highlighted with the CodeMirror language parsers |
| Markdown in chat | markdown-it, with code blocks highlighted |
| Long chat lists | windowed rendering once a chat passes ~500 items |

## 6. Agents

### 6.1 Common model

Each agent tab is an `AgentSession`:

```rust
struct AgentSession {
    id: Uuid,                // Levity's id
    kind: AgentKind,         // Claude | Codex
    title: String,           // "Claude 1", renamable
    cli_session_id: Option<String>, // the CLI's own id, for resume
    state: AgentState,       // Starting | Idle | Working | WaitingApproval | Error | Exited
    transcript: Vec<ChatItem>,
    touched_files: BTreeSet<PathBuf>,
    child: Option<AgentProcess>,
}
```

Both CLIs are normalised into one `ChatItem` stream so the UI draws them the same way:

- `UserMessage { text }`
- `AssistantText { text, streaming: bool }`
- `Thinking { text }` (collapsed by default)
- `ToolCall { id, name, summary, input }` with a status: running / ok / error. Summaries are written per tool, for example "Edit src/cli.py (+12 −3)", "Bash: pytest -q", "Read pipeline.py".
- `ToolResult { id, output, is_error }` (collapsed, expandable)
- `ApprovalRequest { id, tool, input, options }` → buttons: *Allow once*, *Always allow this* (where the CLI supports it), *Deny*
- `Subagent { id, description, status }`: one line per subagent Claude Code starts, expandable to its tool calls
- `TurnEnd { duration, usage? }`
- `Notice { level, text }` (errors, rate-limit messages, process exits)

### 6.2 Claude Code adapter

Levity starts the user's installed `claude` (found on `PATH`, overridable in settings) in the folder:

```
claude -p \
  --input-format stream-json \
  --output-format stream-json \
  --include-partial-messages \
  --verbose \
  --permission-prompts host \
  --permission-mode <from tab settings> \
  [--resume <cli_session_id>] [--model <alias>]
```

- **One long-lived process per tab.** User messages are written to stdin as stream-json lines. Responses arrive on stdout as JSON lines: an `init` message (with the CLI's session id), assistant/user messages with content blocks (text, thinking, tool_use, tool_result), partial chunks for live typing, and a final `result` per turn.
- **Approvals:** with `--permission-prompts host`, Claude Code asks the host (Levity) over the same stdio channel before running a tool that needs permission. Levity shows an `ApprovalRequest` and writes the answer back. If the window is closed or the tab is gone, the answer is *deny*.
- **Permission mode** is chosen per tab from a small menu: *Ask* (default), *Accept edits*, *Plan*, *Auto*. *Bypass* is hidden behind a confirm and is never the default.
- **Interrupt** (Esc / stop button) sends the CLI's interrupt request over stdin. If the process doesn't stop within 3 s, Levity sends SIGINT, then SIGKILL.
- **Resume:** the CLI's session id is saved, so reopening the app restores the tab and continues with `--resume`.
- **Slash commands and skills** are typed as normal messages and passed through. Claude Code handles them.
- **Subagents:** tool calls that start a subagent are grouped under a `Subagent` item, so a fan-out shows as a tidy list, not 200 tool calls.

> **Must be verified in Milestone 0.** The flags above were checked against `claude --help` for v2.1.325 on 2026-11-15. The exact JSON message shapes, the host-permission request/response format and the interrupt message are **not** confirmed. M0 records real transcripts and writes the adapter against those. The adapter tolerates unknown fields and message types: it logs them and shows them as a `Notice` instead of crashing.

### 6.3 Codex adapter

Codex isn't installed yet (`npm i -g @openai/codex`; ask the owner first). It signs in with the ChatGPT account (`codex login`).

Codex has two ways to drive it from another program:

1. **`codex exec --json`**: one process per turn, events as JSON lines, follow-up turns via `codex exec resume <session id>`. Simple, but there's no interactive approval: you choose a sandbox/approval policy up front.
2. **`codex app-server`**: a long-lived JSON-RPC process (what Codex's own editor extensions use). It has threads, streaming events, interrupts and approval requests.

**Plan: use `app-server` if M0 shows it's stable enough, otherwise `exec --json`** with the policy set per tab (*Read-only*, *Edit in folder*, *Full access* behind a confirm). Either way, it's normalised into the same `ChatItem` stream.

> **Must be verified in M0:** the current command names, flags and event shapes for the installed Codex version.

### 6.4 Billing guard (subscription only)

This is a hard requirement.

- When starting `claude`, Levity **removes `ANTHROPIC_API_KEY` and `ANTHROPIC_AUTH_TOKEN`** from the child's environment. When starting `codex`, it removes `OPENAI_API_KEY`. The user's normal login is then the only way the CLI can authenticate.
- On first run (and from a "Check login" button), Levity runs the CLI's own status/login check and shows *Signed in with subscription* or *Not signed in → run `claude` in the terminal to log in*. Levity never reads token files itself.
- The scrub list is in settings, so it can be extended if the CLIs add new variables.
- Levity never shows, logs or stores tokens. Debug transcripts (§10) redact anything that looks like a key.

### 6.5 Many agents on one folder

Agents share the folder, so they can step on each other. Levity doesn't prevent this. It makes it visible:

- **Who touched what:** each session's `touched_files` set is filled from its successful edit/write tool calls (Claude: Edit/Write/MultiEdit/NotebookEdit `file_path`; Codex: file-change events). Bash commands can also change files; those changes still show in git, just without an owner.
- **Changes panel badges:** each changed file shows small coloured dots for the agents that touched it. A file touched by 2+ agents gets a ⚠ and is counted in the status bar.
- **Live warning:** when an agent edits a file another *working* agent edited in its current turn, both tabs get a `Notice`.
- **Recommended practice** (in the README): split work by file or area, or let one Claude session fan out its own subagents, which already coordinate.

No limit on the number of tabs. Each Claude process uses roughly 100–300 MB, and the subscription's usage limits apply across all of them. The status bar shows how many are running.

## 7. Files panel

- A tree of the opened folder, built lazily (a directory is read when expanded) using `ignore`, so `.gitignore`, `.ignore` and global git excludes are respected. A toggle shows ignored files.
- `.git`, `node_modules`, `target` and `.venv*` are always hidden from the tree unless "show ignored" is on.
- Changes on disk refresh the tree, debounced to 150 ms, with only the changed directories re-read.
- Git status colours on names (modified, added, untracked, deleted), shared with the Changes panel.
- Context menu: *Open in viewer*, *Open in editor* (`$VISUAL`/`$EDITOR` or the system default), *Reveal in Finder*, *Copy path*, *Copy relative path*, *Mention in chat* (inserts `@path` into the current agent's message box).
- ⌘P quick-open: fuzzy search over the non-ignored file list.
- The viewer is CodeMirror 6, read-only, with syntax highlighting. Files over 2 MB or binary files show a placeholder. Pictures up to 25 MB open as pictures with zoom, SVG files also as text.

## 8. Changes panel (git)

Levity calls the `git` command (not libgit2). That keeps behaviour identical to the terminal, and `push` uses the user's existing credentials, SSH keys and hooks.

- **Status:** `git status --porcelain=v2 --branch -z`, refreshed on file-watch events (debounced) and after every git action. It shows the branch, upstream, ahead/behind count, staged and unstaged sections, and conflicts.
- **Diff:** `git diff --no-color --no-ext-diff [-- path]` (and `--cached` for staged), parsed into hunks. Unified view by default, split view as a toggle. Untracked files show as all-added.
- **Actions:** stage/unstage a file or a hunk, discard changes to a file (with a confirm, since it can't be undone), commit (message box; ⌘Enter commits), amend (checkbox), push, pull (`--ff-only` by default), and switching branches from a simple branch list.
- **Conflicts:** a merge, rebase, cherry-pick or revert that stopped shows on top of the list with its files, *Finish* and *Cancel*. A file opens in a conflict view: yours, theirs, both or your own text at every spot, one whole version for binary and deleted files, or *Ask agent*. Merges start from the branch list, or from Pull when both sides have new commits. Files with conflict markers cannot be staged or committed.
- **No repo:** if the folder isn't a git repo, the panel offers *Initialise repository*.
- **Errors** from git (failing hooks, rejected push, auth) are shown in full in a panel, never swallowed. For anything unusual (starting a rebase, interactive commands) the answer is the terminal.
- **Ask an agent:** a button in the diff view sends "Review these changes" with the diff to the current agent tab, and the commit box has a *Draft message* button that asks the current agent for a commit message.

## 9. Terminal

- Real PTYs via `portable-pty`, running the user's `$SHELL` as a login shell in the folder, with their normal environment (unlike agents, the terminal is **not** scrubbed; it's the user's own shell).
- Several terminal tabs. xterm.js with the fit addon, 10,000 lines of scrollback, clickable links, and file paths that open in the viewer on ⌘-click.
- Resize events go to the PTY. Output is batched to the UI every ~16 ms.
- Closing a terminal with a running process asks first.

## 10. Persistence and settings

Stored in `~/Library/Application Support/levity/`:

- `settings.toml`: global settings (theme, CLI paths, default permission mode, environment scrub list, font size, panel defaults).
- `workspaces/<hash of folder path>/state.json`: open tabs, their CLI session ids, titles, panel layout, and a cached transcript for instant display on reopen.
- `logs/`: rotating app logs. With *Debug: record agent traffic* on, raw JSON lines per session go here, redacted. This is how protocol changes get diagnosed.

An optional `.levity.toml` in a project can set per-project defaults (for example, default permission mode, extra hidden paths, or commands shown as one-click buttons in the terminal bar). It's read but never written by Levity.

Recent folders are listed on the welcome screen. `levity .` from a terminal opens the current folder (a small CLI shim installed from the app menu).

## 11. Performance budgets

| Measure | Target |
|---|---|
| App bundle | < 20 MB |
| Cold start to usable window | < 1 s |
| Memory, idle with one folder open (excluding agent processes) | < 150 MB |
| Typing latency in chat box and terminal | no visible lag; < 16 ms per frame |
| Chat with 5,000 items | scrolls smoothly (windowed rendering) |
| File tree for a 50,000-file repo | first level < 200 ms; never blocks the UI |
| Git status refresh | < 100 ms on senpaidub-sized repos |

Agent CLI processes are outside Levity's budget, but the status bar shows their combined memory so it's visible.

## 12. Security

- Tauri capabilities are kept minimal: the UI can only call Levity's own commands. No general shell or filesystem access from the WebView. No remote content is loaded.
- Strict CSP: no `eval`, no remote scripts. Markdown from agents is rendered with raw HTML disabled.
- File access is limited to the opened folder (plus the app's own data folder). Paths from the UI are canonicalised and checked to stay inside the folder.
- Agent approvals default to *ask*. "Always allow" choices are passed to the CLI's own permission system, not kept in a separate Levity list.
- No telemetry. No network calls from Levity itself, apart from an optional update check that is off by default.

## 13. Error handling

- **CLI not found:** the tab shows how to install it, with the exact command.
- **CLI exits or crashes:** the tab shows the exit code and the last stderr lines, and offers *Restart* (resuming the same CLI session).
- **Unknown JSON** from a CLI: logged and shown as a small notice; the session keeps going.
- **Rate or usage limit reached:** shown clearly in the tab (the CLI reports it), not hidden as a generic error.
- **Git failures:** full output shown (§8).
- **Folder deleted or moved while open:** the window shows a banner and stops watchers; agents are stopped.

## 14. Repository layout

```
levity/
├── DESIGN.md                 (this file)
├── README.md
├── src-tauri/
│   ├── Cargo.toml
│   ├── tauri.conf.json
│   ├── capabilities/
│   └── src/
│       ├── main.rs
│       ├── commands.rs       Tauri commands (thin)
│       ├── agents/
│       │   ├── mod.rs        AgentManager, AgentSession, ChatItem
│       │   ├── claude.rs     Claude Code adapter
│       │   ├── codex.rs      Codex adapter
│       │   └── env.rs        environment scrub, CLI discovery
│       ├── files.rs          tree, watcher, quick-open index
│       ├── git.rs            status/diff parsing, actions
│       ├── pty.rs            terminals
│       ├── store.rs          settings + workspace state
│       └── paths.rs          path safety checks
├── ui/                       React UI
│   ├── main.tsx
│   ├── lib/
│   │   ├── panels/           Files, Changes, Terminal, Chat
│   │   ├── chat/             ChatItem renderers
│   │   ├── diff/             diff parser view + renderer
│   │   └── ipc.ts            typed command/event wrappers
│   └── styles/
└── tests/
    └── fixtures/             recorded CLI transcripts, sample repos
```

## 15. Testing

- **Adapters:** recorded JSON-line transcripts from real `claude` and `codex` runs (made in M0, keys redacted) are replayed through the adapters in unit tests, and the resulting `ChatItem` lists are snapshot-tested. A tiny fake CLI binary (`tests/fake-agent`) plays a transcript over stdio for process-level tests: start, send, approve, interrupt, crash, resume.
- **Git:** tests make throwaway repos in a temp dir, run actions, and check `git` output. Porcelain-v2 and diff parsing have their own unit tests, including renames, binary files, conflicts and non-UTF-8 paths.
- **Files:** temp folders with `.gitignore` rules; watcher tests with debounced batches.
- **Env scrub:** a test spawns a fake agent and asserts the API-key variables are absent.
- **UI:** Playwright smoke tests against the Vite dev server with a mocked IPC layer: panels dock left/right, tabs open and close, approvals render and answer.
- **Checks to pass before every commit:** `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`, and the frontend's type-check, lint and tests.

## 16. Milestones

Each milestone ends with something the owner can open and use.

| # | Milestone | Done when |
|---|---|---|
| **M0** | **Protocol spike** (no UI) | Small Rust programs drive `claude` and `codex`: send a message, stream the reply, answer a permission request, interrupt, resume. Real transcripts are saved as fixtures. Open questions in §6.2/§6.3 are answered and this doc is updated. |
| **M1** | Window + layout + terminal | App opens a folder; three-column layout with docking left/right, resize, hide; terminal tabs work. |
| **M2** | Files + Changes | File tree with ignore rules and live refresh; viewer; ⌘P; git status, diffs, stage, commit, push, pull. |
| **M3** | Claude Code tabs | Multiple Claude tabs in parallel; streaming chat; tool calls; approvals; interrupt; resume after restart; billing guard; subagents grouped. **From here, Levity is usable for daily work.** |
| **M4** | Codex tabs | Same as M3 for Codex. |
| **M5** | Multi-agent visibility + polish | Touched-files badges and overlap warnings; status bar; shortcuts; settings screen; `levity .` shim; performance budgets checked. |
| **M6** | Release v0.1 | Signed/notarised macOS build, README with a GIF, public GitHub repo. Owner's call on timing. |

## 17. Risks

| Risk | Impact | Mitigation |
|---|---|---|
| The CLIs change their JSON protocols | Chat breaks after an update | Tolerant parsers; recorded fixtures; debug traffic logs; show the CLI version in the tab; pin a "known good" version in the README. |
| Subscription rules for third-party front ends | Could block release, or change how login works | Levity only runs the official CLIs with the user's own login and never handles tokens. **Read Anthropic's and OpenAI's current terms before the public release.** |
| Two agents edit the same file | Lost or mixed edits | Visibility (§6.5) and working practice; git shows everything; commit often. |
| Many agent processes on a 16 GB Mac | Memory pressure, especially next to senpaidub GPU jobs | Show process memory in the status bar; warn above a configurable total. |
| WebView differences across OSes | Bugs on Linux/Windows later | macOS first; keep to standard web APIs. |
| Feature creep into an IDE | Loses the "lightweight" point | §3 non-goals; new features must fit one of the four panels. |

## 18. Open questions

1. **Name check:** "levity" is free on crates.io. Check GitHub org, domain, and existing dev tools named Levity before the public release.
2. **Codex mode:** `app-server` or `exec --json`? Decided in M0.
3. **Read-only viewer or small editor?** v1 is read-only. Revisit after a few weeks of use.
4. **Many windows or tabs of folders?** v1 is one folder per window.
5. **License:** match senpaidub's, or choose another. Owner's call.

## Implementation notes (2026-11-15)

M0 is underway; see [docs/M0.md](docs/M0.md). The Rust JSON-lines harness is runnable, with environment-scrub and path-safety tests. A real Codex app-server initialize response is recorded as a structural fixture. Codex is already installed locally (`0.169.0-alpha.11.1`); the installation assumption in §6.3 is outdated. Claude `2.1.325` uses `manual` for the default Ask permission mode. Full turns, approvals, interrupt and resume are still unverified; M0 is not complete.


### UI implementation update

The owner selected React + TypeScript + Vite with the Tauri/Rust backend. The initial dark desktop shell is implemented in `ui/` and `src-tauri/`, alongside the existing Rust protocol harness in `src/`. See README for launch commands, implemented functionality, and the remaining M1/M2 work. Agent tabs now host the official interactive Claude/Codex CLIs over PTYs so the application can be tested and used while the structured protocol adapters are developed. Files and diffs open in independent document tabs. The native folder picker and in-app session-close confirmations are wired. Full structured chat rendering, automatic CLI session restore, and touched-file attribution remain pending.
