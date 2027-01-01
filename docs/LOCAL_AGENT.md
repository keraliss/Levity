# Native chat + local agent: IPC contract

Levity has three kinds of agent tab:

| Tab kind | What runs | Billing |
|---|---|---|
| **Claude** | official `claude` CLI in an embedded PTY (existing) | Claude subscription |
| **Codex** | official `codex` CLI in an embedded PTY (existing) | ChatGPT subscription |
| **Local** | Levity's own agent loop in Rust, talking to any model server | free (local) or the provider's API key |

The Local agent talks to **Ollama** (native `/api/chat`, so the context length can be set) or any
**OpenAI-compatible** server (LM Studio, llama.cpp `llama-server`, vLLM, OpenRouter, OpenAI…).
It can run as a plain chatbot (tools off) or a coding agent (tools on) in the open folder.

Security is intentionally relaxed for now (personal tool): absolute paths are allowed, the default
approval mode is `auto`. Revisit before any public release.

## Settings

Stored as JSON in the Tauri app data dir (`~/Library/Application Support/dev.levity.desktop/settings.json`).

```ts
type Provider = {
  id: string;            // "ollama", "lmstudio", "llamacpp", or a user uuid
  name: string;          // "Ollama"
  kind: "ollama" | "openai" | "managed"; // ollama = native /api/chat; openai = /chat/completions; managed = Levity-run llama-server (see below)
  baseUrl: string;       // "http://localhost:11434" (ollama) | "http://localhost:1234/v1"
  apiKey?: string;       // write only, empty clears the stored key, absent preserves it
  keyRef?: string;       // opaque keyring reference, or migration-pending
};
type Approval = "auto" | "ask-writes" | "ask-all";
type Settings = {
  providers: Provider[];
  defaultProvider: string;   // provider id
  defaultModel: string;      // "" = first model the provider lists
  approval: Approval;        // default "auto"
  contextLength: number;     // ollama num_ctx, default 32768
  systemPrompt: string;      // extra user instructions appended to the system prompt
  claudePermissionMode: string; // passed to `claude --permission-mode`; default "auto"
  codexApproval: string;     // passed to `codex --ask-for-approval`; default "never"
  codexSandbox: string;      // passed to `codex --sandbox`; default "workspace-write"
};
```

Defaults ship three providers: Ollama `http://localhost:11434` (ollama), LM Studio
`http://localhost:1234/v1` (openai), llama.cpp `http://localhost:8080/v1` (openai).

## Commands (Tauri `invoke`, args are camelCase)

| Command | Args | Returns |
|---|---|---|
| `settings_get` | – | `Settings` |
| `settings_set` | `{ settings: Settings }` | `null` |
| `models_list` | `{ providerId: string }` | `string[]` (Ollama `/api/tags`, OpenAI `/models`) |
| `chat_start` | `{ config: ChatConfig, resume?: string }` | `string` session id (= conversation id). With `resume`, loads that saved conversation. |
| `chat_send` | `{ id, text }` | `null` immediately; the turn runs in the background and streams events |
| `chat_stop` | `{ id }` | `null`; cancels the running turn (kills a running bash tool) |
| `chat_approve` | `{ id, callId, allow: boolean, always?, answers?, message?, mode? }` | `null`; see "v8" for the optional fields |
| `chat_stop_task` | `{ id, taskId }` | `null`; stops one background agent (Claude) |
| `chat_update` | `{ id, config: ChatConfig }` | `null`; switch model/provider/tools/approval mid-conversation |
| `chat_close` | `{ id }` | `null`; stops and drops the live session (conversation stays saved) |
| `chat_history` | – | `ConversationSummary[]`, newest first |
| `chat_load` | `{ id }` | `Conversation` |
| `chat_delete` | `{ id }` | `null` |

```ts
type ChatConfig = { provider: string; model: string; tools: boolean; approval: Approval };
type ConversationSummary = { id: string; title: string; model: string; updatedAt: number /* ms */ };
type Conversation = { id: string; title: string; config: ChatConfig; items: ChatItem[] };
type ChatItem =
  | { type: "user"; text: string }
  | { type: "assistant"; id: string; text: string; thinking?: string }
  | { type: "tool"; callId: string; name: string; args: unknown; summary: string;
      status: "pending" | "running" | "ok" | "error" | "denied"; output?: string }
  | { type: "notice"; level: "info" | "error"; text: string };
```

The title is the first user message, trimmed to 60 chars.

## Events

One Tauri event, `chat-event`, payload `{ session: string, event: ChatEvent }`:

```ts
type ChatEvent =
  | { type: "state"; state: "idle" | "working" | "waiting" | "error" }
  | { type: "user"; text: string }
  | { type: "assistant_start"; id: string }
  | { type: "delta"; id: string; text: string }          // visible answer text
  | { type: "thinking"; id: string; text: string }       // reasoning text (Ollama `thinking`, OpenAI `reasoning_content`, or <think>…</think>)
  | { type: "assistant_end"; id: string }
  | { type: "tool_call"; callId: string; name: string; args: unknown; summary: string } // status running
  | { type: "approval"; callId: string; name: string; args: unknown; summary: string }  // status pending, waits for chat_approve
  | { type: "tool_result"; callId: string; output: string; status: "ok" | "error" | "denied" }
  | { type: "notice"; level: "info" | "error"; text: string }
  | { type: "turn_end"; promptTokens?: number; completionTokens?: number; ms: number };
```

## Managed local runtime (provider `local`, kind `managed`) — added v2

Goal: pick a model file at the bottom of a Local chat, and Levity starts it automatically. No Ollama,
no server for the user to run, nothing in memory when idle. Levity owns **one** `llama-server`
child process at a time (memory-conservative): loading another model stops the previous one.

- `ProviderKind` gains `"managed"`. A built-in provider `{ id: "local", name: "Local models",
  kind: "managed", baseUrl: "" }` is always present (injected on load if missing, can't be deleted)
  and is the **default provider**. Ollama / LM Studio / llama.cpp-server presets stay as optional
  providers.
- Its "models" are GGUF files discovered on disk. Model id = **absolute file path**; display name =
  file stem. Skip `mmproj*` files and non-first shards (`-00002-of-00003.gguf` etc.). Search
  `Settings.modelDirs` recursively (follow the HF cache's `snapshots/*` symlinks; max depth ~6).
- New settings fields (all `#[serde(default)]`):
  - `modelDirs: string[]` default `["~/models", "~/.cache/huggingface/hub", "~/.lmstudio/models", "~/Library/Application Support/LM Studio/models"]`
  - `llamaServerPath: string` default `""` = auto-discover (`/opt/homebrew/bin`, `/usr/local/bin`, PATH)
  - `idleMinutes: number` default `10` (0 = never unload)
  - `kvCacheType: string` default `"q8_0"` (`f16` | `q8_0` | `q4_0`)
  - `contextLength` (existing) is also passed as `-c`.
- Spawn: `llama-server -m <path> -c <contextLength> -ngl 99 --jinja -ctk <kv> -ctv <kv> --host 127.0.0.1 --port <free port>`
  (+ `--mmproj <file>` if an `mmproj*.gguf` sits in the same folder — optional, skip if unsure).
  Wait for `GET /health` 200 (timeout 180 s). Chat requests then use the OpenAI-compatible client
  against `http://127.0.0.1:<port>/v1`. Requests mark activity; an idle watcher stops the process
  after `idleMinutes`. Killed on app exit, on `runtime_stop`, and when another model loads. If the
  process dies, status becomes `error` with the last ~20 lines of its stderr.
- In a turn with the `local` provider, the loop calls `ensure(model)` before each model call (loads
  if needed, which emits runtime status; the chat shows a "Loading model…" state).
- Missing binary error: "llama-server not found — install it with `brew install llama.cpp` or set its path in Settings".

| Command | Args | Returns |
|---|---|---|
| `local_models` | – | `LocalModel[]` sorted by name |
| `runtime_status` | – | `RuntimeStatus` |
| `runtime_load` | `{ model: string }` (path) | `null` immediately; loading happens in the background, progress via events |
| `runtime_stop` | – | `null` |

`models_list({providerId: "local"})` returns the same paths as `local_models`.

```ts
type LocalModel = { path: string; name: string; sizeBytes: number; dir: string };
type RuntimeStatus = {
  state: "stopped" | "loading" | "ready" | "error";
  model?: string;          // path
  port?: number;
  memoryBytes?: number;    // RSS of llama-server, when running
  error?: string;
};
```

Event `runtime-status` with payload `RuntimeStatus`, emitted on every state change.

## Agent tools (when `tools` is on)

Paths are relative to the open folder (absolute and `~` also accepted). Without an open folder the
working directory is `$HOME`.

| Tool | Args | Notes |
|---|---|---|
| `read_file` | `path, offset?, limit?` | numbered lines, default first 2000 lines |
| `write_file` | `path, content` | creates parent dirs |
| `edit_file` | `path, old_string, new_string, replace_all?` | exact match; error if missing or ambiguous |
| `list_dir` | `path?` | respects .gitignore |
| `glob` | `pattern` | e.g. `src/**/*.rs`, respects .gitignore |
| `grep` | `pattern, path?, glob?` | ripgrep if installed, else `grep -rnE` |
| `bash` | `command, timeout?` | `$SHELL -lc` in the folder, default 120 s, max 600 s, output truncated |
| `fetch_url` | `url` | GET, text truncated to 50 KB |

Approval: `auto` runs everything; `ask-writes` asks before `write_file`, `edit_file`, `bash`;
`ask-all` asks before every tool. A turn is capped at 60 model calls.

The system prompt contains: agent instructions, OS, date, working directory, git branch, the
project's `AGENTS.md` / `CLAUDE.md` (first 20 KB), and `Settings.systemPrompt`.

## v3: native chat for Claude/Codex, images, thinking toggle, memory, diffs

### One chat UI for every agent
`ChatConfig` gains `agent: "local" | "claude" | "codex"` (default `"local"`) and `think: boolean`
(default `false`). All three agents go through the same `chat_*` commands, `chat-event` stream,
`ChatItem` transcript, history and persistence. The PTY/terminal mode for Claude/Codex stays
available as an explicit "Open in terminal" action, but the default tab UI is the native chat.

- **claude**: one long-lived `claude -p --input-format stream-json --output-format stream-json
  --include-partial-messages --verbose --permission-mode <settings.claudePermissionMode>
  [--model <config.model>] [--resume <cliSessionId>]` per session, cwd = workspace, env scrubbed.
  User turns are written as stream-json lines (text + image content blocks). Map assistant
  text/thinking deltas, `tool_use` → `tool_call` (summary per tool: Read/Edit/Write/Bash/Grep/Glob/
  Task…), `tool_result` → `tool_result`, `result` → `turn_end` (usage, duration, cost if present).
  Approvals: use `--permission-prompts` host/stdio mode if the installed CLI (2.1.325) supports a
  control-protocol round trip (verify with a real run in a throwaway dir); map it to `approval`
  events + `chat_approve`. If it can't be verified, rely on the permission mode and surface
  denials as tool errors. Persist the CLI session id in the conversation for resume.
  `chat_stop` = protocol interrupt if supported, else SIGINT, then kill after 3 s.
  `config.model` for claude: "" (CLI default) | "opus" | "sonnet" | "haiku" | full id.
- **codex**: per turn `codex exec --json --skip-git-repo-check -s <codexSandbox> [-m model]
  [-i image…] <prompt>`; follow-ups via `codex exec resume <threadId> --json …`. (Use
  `app-server` instead only if simpler and verified.) Map its JSONL events to the same ChatEvents.
  Approval: `-c approval_policy=<codexApproval>`-equivalent; non-interactive is acceptable.
- `models_list` gains pseudo provider ids `"claude"` → `["", "opus", "sonnet", "haiku"]` and
  `"codex"` → `[""]` plus anything the CLI can list cheaply.

### Images
`chat_send { id, text, images?: { mime: string; data: string /* base64, no data: prefix */; name?: string }[] }`.
`ChatItem` user gains `images?: { mime; data; name? }[]` (stored in the conversation JSON).
- local/openai/managed: OpenAI multimodal content parts (`{type:"image_url", image_url:{url:"data:<mime>;base64,<data>"}}`).
  Ollama native: `images: [base64]` on the message.
- managed runtime: pass `--mmproj <file>` when a matching projector exists: an `mmproj*.gguf` in the
  same folder whose name (minus `mmproj-` prefix and precision/quant suffix like `-BF16`, `-F16`,
  `-Q8_0`) is a prefix of the model's stem, or the only mmproj in that folder. `LocalModel` gains
  `vision: boolean`. Sending images to a model without vision → error notice, no crash.
- claude: base64 image content blocks. codex: write images to a temp dir and pass `-i`.

### Thinking toggle
`think` false → llama-server/OpenAI request gets `chat_template_kwargs: {enable_thinking: false}`
(harmless if ignored); Ollama gets `think: false`. True → enabled. Claude/Codex ignore it.

### Memory reporting
`RuntimeStatus` gains `modelBytes` (file size, + mmproj size). `memoryBytes` = the process's
physical footprint (`proc_pid_rusage` `ri_phys_footprint`, what Activity Monitor shows) instead of
RSS, which on macOS misses mmapped/Metal weight memory.

### Git
- `git_status` lists individual untracked files (`-uall`) so no directory entries appear.
  When the open folder is a subfolder of a repository, only changes inside it are listed, with paths
  relative to it, and the other git commands stay inside it too. `commit` fails if files outside it are
  staged.
- New `git_file_diff { path, staged }` → `{ path, status: "modified"|"added"|"deleted"|"renamed"|"untracked"|"binary", oldPath?, hunks: { header, oldStart, oldLines, newStart, newLines, lines: { kind: "context"|"add"|"del", text, oldNo?: number, newNo?: number }[] }[] }`.
  Untracked = everything added; binary = no hunks.
- `read_file` on a directory returns a clear "That is a folder" error instead of `os error 21`.

## v4: subagents, context management, workspace state, watcher, small commands

### Subagent activity (Claude)
Claude stream-json messages carry `parent_tool_use_id`. Tool calls/results made inside a subagent
are emitted with `parent: <callId of the Task/Agent tool call>` on `tool_call`, `approval` and
`tool_result` events and stored as `parent` on the `tool` ChatItem. Subagent assistant text is not
shown as main-chat text; instead emit `{ type: "subagent_text"; parent: string; text: string }`
(append-only, stored as `subagentText` on the parent tool item). The Task/Agent call itself keeps its
normal row; its summary is the subagent's description (e.g. `Explore: find the config loader`), and
its `args` include `subagent_type`/`description`/`prompt` as sent.

### Context usage and compaction (local / openai / managed / ollama)
- `turn_end` gains `contextTokens?: number` (prompt tokens of the last model call) and
  `contextLimit?: number` (managed: `contextLength`; ollama: `contextLength`; others: omitted).
  Claude/Codex: fill from their usage when available.
- Auto-compaction: before a model call, if the estimated prompt size (last `contextTokens`, or
  chars/3.5) exceeds 75 % of the limit, summarize everything except the system prompt and the last
  ~4 exchanges into one concise "conversation summary" message using the same model (no tools), keep
  tool-call/result pairs valid, emit `notice` info "Compacted earlier conversation to save context",
  and persist. If summarizing fails, drop the oldest tool outputs instead.
- Claude and Codex summarize by themselves, but late (near 365k and 244k tokens). With `saveTokens`
  (default on), Levity has Claude do it at about 200k (`CLAUDE_CODE_AUTO_COMPACT_WINDOW`) and Codex at
  150k (`model_auto_compact_token_limit`), unless the user has set these limits in the CLI's own config.
  A Claude chat above 100k also gets `/compact` after 50 idle minutes, once per break and not while
  background agents run: its prompt cache lasts an hour, and after that the whole history is paid for
  again. Not with an API key, whose cache lasts minutes.
- `chat_compact { id }` forces it. Claude: send `/compact` as a user message. Codex: unsupported → error.
- `chat_rewind { id, index }`: local-family agents only. Truncates the transcript and model history to
  just before the user ChatItem at `index` (UI then calls `chat_send` with edited text). Claude/Codex
  → error "Edit isn't supported for this agent yet".

### Workspace state and recents
- `workspace_state_get { path }` → `unknown | null`; `workspace_state_set { path, state: unknown }`.
  Stored at `<app_data>/workspaces/<sha256(path) first 16 hex>.json`. Opaque to the backend (the UI
  stores open tabs + their conversation ids and unsent messages, active tab, open viewers with unsaved
  edits, the number of shells, open folders of the file tree).
- `recent_folders` → `{ name: string; path: string; openedAt: number }[]` (max 12, newest first),
  updated by `open_path` and on startup with an initial folder.

### File watching
When a folder is open, watch it recursively (`notify` + debouncer, 200 ms), ignoring `.git/objects`,
`node_modules`, `target`, `.venv*`. Emit `fs-changed` `{ paths: string[] /* relative */, git: boolean }`
(`git` true if anything under `.git/` other than objects changed, e.g. index/HEAD). Restart on folder
switch; stop on window close.

### Small commands
- `open_url { url }`: http/https/mailto only → `/usr/bin/open`.
- `notify { title, body }`: system notification, via `osascript -e 'display notification … with title …'` on macOS and `notify-send` on Linux
  (escape quotes). Fire-and-forget.

## v5: exact models, effort, live mode switching, progress while working, network diagnosis

### Per-tab Claude/Codex options (`ChatConfig`)
`ChatConfig` gains (all `#[serde(default)]`, `""` = use the global setting / CLI default):
- `permissionMode: string`: Claude permission mode for this tab (`manual|acceptEdits|dontAsk|plan|auto|bypassPermissions`).
  `""` → `settings.claudePermissionMode`. New Claude tabs are created with the current settings value.
- `effort: string`: reasoning effort. Claude → `--effort <level>`; Codex → `-c model_reasoning_effort="<level>"`.
  Local agents ignore it.
- `sandbox: string`: Codex sandbox for this tab; `""` → `settings.codexSandbox`.

**Live switching (Claude).** Verified on CLI 2.1.325: while a `claude -p --input-format stream-json`
process runs, these control requests succeed immediately, even mid-turn:
`{"type":"control_request","request_id":"…","request":{"subtype":"set_permission_mode","mode":"plan"}}` →
`control_response` success `{mode}`, and `{"subtype":"set_model","model":"claude-haiku-5-5"}` → success `{model}`
(`"default"` resets to the CLI default). So a change of `permissionMode` or `model` must NOT restart
the process: `chat_update` applies it to the live process right away (also during a running turn),
and at turn start any difference between the process's current mode/model and the config is synced
the same way. Only `effort` (no verified control request) is part of the process key, i.e. a change
restarts the process with `--resume` at the next turn. Control responses must be ignored by the mapper.

### Exact model list: `cli_models { agent: "claude" | "codex" }` → `CliModel[]`
```ts
type CliModel = { value: string; label: string; description?: string; efforts: string[]; defaultEffort?: string };
```
- claude: the `initialize` control response contains `response.models[]` with
  `{ value, resolvedModel, displayName, description, supportsEffort, supportedEffortLevels[] }`
  (e.g. `default`→Opus 5.5, `opus`, `sonnet`, `fable`, `haiku`, then exact ids like `claude-fable-5-1`,
  `claude-opus-5`, `claude-haiku-4-5-20251001`). Map `value` (`"default"` → `""`), `label` =
  `displayName` + (if `resolvedModel` differs from `value` and value isn't "default": ` (resolvedModel)`), efforts = `supportedEffortLevels` or `[]`.
  Get it by spawning `claude -p --input-format stream-json --output-format stream-json --verbose` in
  `$HOME`, writing `initialize`, reading until the `control_response` for it (timeout 20 s), then kill.
  Cache the result in memory for the app's lifetime (a `refresh: bool` arg bypasses the cache). On
  failure fall back to `["", "opus", "sonnet", "haiku", "fable"]` with empty efforts.
- codex: `codex debug models` JSON `models[]` with `{ slug, display_name, description, visibility,
  default_reasoning_level, supported_reasoning_levels[{effort}] }`; skip `visibility == "hide"`; first
  entry `{ value: "", label: "Default" }`. `models_list("claude"|"codex")` keeps working (values only).

### Live progress: `status` event
New `ChatEvent` `{ type: "status"; text: string }`: a transient one-line status for the running turn
(not stored in the transcript). The UI shows the latest status beside "Working…" plus an elapsed
timer, and clears it on the next delta/thinking/tool_call/assistant_start/turn_end.
- Claude: `{"type":"system","subtype":"api_retry", attempt, max_retries, retry_delay_ms, error_status?, error?}`
  (fields parsed defensively; `error` may be a string or an object with `message`) →
  `status` "Retrying API request (attempt 3/10): <error>". Also any `system` subtype `status` with a
  `status` string (e.g. "compacting") → `status`.
- Codex: `error` events whose message starts with `Reconnecting` or `Falling back` → `status` instead
  of a stored notice (other `error` messages stay notices).
- Local: "Loading model…" is already covered by runtime state; while waiting for the first token of a
  model call emit nothing new.

### Network diagnosis
At the start of every Claude/Codex turn, resolve the API host from the Levity process
(`api.anthropic.com:443` / `chatgpt.com:443`, `tokio::net::lookup_host`, 4 s timeout) in parallel
with the turn. If it fails, emit an `error` notice once per session:
"Levity can't reach the network (DNS lookup for <host> failed). A per-app firewall such as TripMode,
Little Snitch or LuLu may be blocking Levity and the CLIs it starts — allow Levity there."
Also, when a turn ends with an error containing `ENOTFOUND`, `Could not resolve`, `getaddrinfo`,
`routing discovery timed out` or `Can't reach the API`, append that same hint to the error text.

## v7: multiple windows and scratch space

Each window has its own workspace (VS Code style). Backend state is keyed by window label
(`main` for the first window, `w2`, `w3`, ... for others): one root folder, one folder watcher and
its own terminals per window. Commands that use the root (`workspace`, `open_path`, `pick_folder`,
`list_files`, `read_file`, `open_in_editor`, `git_*`, `terminal_open`, `chat_send`, `chat_compact`)
act on the calling window. `fs-changed`, `pty-data` and `pty-exit` are delivered only to the owning
window. Window titles are `Levity — <folder>`.

Commands:

- `window_open { path? }` → label. If `path` is already open in a window, that window is focused
  and its label returned; otherwise a new window is created from the `tauri.conf.json` window
  config with its root (and watcher, recents entry) set to `path`. Without a path it opens an empty
  window showing the welcome screen.
- `windows_list` → `{ label, name, path | null, focused }[]`.
- `window_focus { label }`.
- `scratch_folder` → creates if missing and returns `~/Levity Scratch`, a plain folder (no `git
  init`) for research and documents that are not tied to a project.

- `window_session` → `{ projects: { name, path }[], active, missing: string[], ui }`: what this window
  has open; after a start, what was restored. `missing` are saved folders that could not be opened.
- `window_session_set { projects: string[], ui }`: the project tabs in order, and an opaque value (the
  UI keeps the commit message and focus mode there).
- `window_close_cancelled`: the user kept the window, which ends a running quit.

The open windows are kept in `<app_data>/session.json` with their projects, position and size, and
are created again at the next start. Closing a window removes it, except for the last one and while
quitting. A startup folder argument opens in addition to them.

When a window is destroyed its terminals are killed and its root and watcher dropped. Chat sessions
are app-wide; the UI closes its own on window close (after confirming if an agent turn is running,
via `onCloseRequested`). The last window closing, or app exit, shuts down all chats and the managed
runtime. Capabilities apply to all windows (`"windows": ["*"]`). The native menu gets File → New
Window (Cmd+Shift+N), which does the same as `window_open` without a path.

UI: the folder dropdown lists open windows (current one checked; click to focus), New window,
Open folder in new window, Scratch space (opens here if this window has no folder, otherwise in a
new window) and recents (Cmd-click opens in a new window). The welcome screen has a Scratch space
button. Cmd+Shift+N opens a new window. Saved workspace tabs (`workspace_state_get/set`) are keyed
by folder path, so each window restores its own.

## v8: questions, plans and background agents (Claude)

### One reader for the Claude process
The Claude process is read all the time, not only during a turn. `drive_claude` reads it during a
turn and `watch_claude` between turns; exactly one of them owns it at any moment. This matters
because background agents keep reporting after the turn that started them has ended, and the CLI
then starts a turn by itself to act on their results. Those turns are shown as they happen.

### Events
- `{ type: "tasks"; tasks: AgentTask[] }`: the full list of agents and background commands, sent on
  every change. `AgentTask` is defined in `ui/chatApi.ts` (status, current activity, tool calls,
  tokens, start and end time, and the `callId` of the tool row it belongs to).
- `{ type: "wake"; text: string }`: Claude started a turn by itself. Stored as a `notice` item with
  `wake: true` and drawn as a divider.
- `{ type: "mode"; mode: string }`: the permission mode changed, for example after a plan was approved.
- `approval` has an optional `always: string`, the label of the "always allow" choice.

While the turn is over but agents still run, the UI reports the tab state `background`. It is a UI
state only; the backend `state` event is unchanged.

### Answering
`AskUserQuestion`, `ExitPlanMode` and ordinary permission requests all arrive as `approval`, also
from background agents between turns. `chat_approve` takes:
- `answers`: question text to answer; labels of a multi-select are joined with ", ".
- `message`: with `allow: false`, what Claude should do instead (for example plan feedback).
- `always`: also accept the CLI's suggested rule, for this session only.
- `mode`: the permission mode to continue in after approving a plan.

### Stopping
`chat_stop` interrupts the turn and every background agent; `chat_stop_task` stops one. Closing a
chat or quitting ends the CLI process group, so no agent is left running.

## v9: finished work becomes a pull request

Off by default. The user switches it on per project with **Open PRs automatically** below the commit
box (`auto_pr_get { projectPath? }` → `boolean`, `auto_pr_set { projectPath?, on }` → `boolean`). The
switch is `levity.autoPr` in the repository's own git config: it stays on this machine and is never
committed. While it is off, `open_pr` and `merge_pr` refuse to do anything, and agents are told to
leave their work uncommitted.

Where it is on, every agent gets the guidelines in `src-tauri/src/pull_request.rs`: when a whole piece
of work is done it calls `open_pr`, unasked, with a title and description in the given form. If the
switch changes during a conversation, the next message tells the agent.

| Agent | How it gets the guidelines |
|---|---|
| Claude | `--append-system-prompt` |
| Codex | `-c developer_instructions=…` |
| Antigravity | in front of the first message of a conversation |
| Local | system prompt |

Conversations that started before this get them in front of the next message. **Open in terminal** passes the same options to Claude and Codex.

### Tools
Levity runs git and `gh` itself, because agents may not be able to: the Codex sandbox blocks writes
to `.git`. The tools are on the MCP bridge and in the Local agent.

- `open_pr { title, body, files, branch?, pull_request?, separate_from?, cwd? }` commits exactly `files`. The commit message is the title; the body goes into the pull request. On the
  default branch, or when the pull request of the current branch is merged or closed, it starts a new
  branch. Otherwise it adds to the open pull request and to its description. It pushes to `origin` and opens the pull request
  there; for a fork that is the fork, never its parent.
- One topic is one pull request. The test is whether the user would merge or reject the two together. If at
  least half of `files` are in the pull request of the current branch, the work continues it. Otherwise,
  while the user has pull requests open, `open_pr` commits nothing and lists them with the files in
  common, and the agent decides without asking the user:
  - `pull_request` adds the work to one of them. The folder moves to its branch and takes the uncommitted
    changes along, or nothing changes if they do not fit there.
  - `separate_from` is for a different topic and names every open pull request, so that none is overlooked.
    The new branch starts from the default branch. Work that needs unmerged code of another pull request
    waits until that is merged.
- No commit is in two open pull requests of the user.
- `merge_pr { number?, ignore_checks?, cwd? }` merges when the user asks. It refuses drafts, conflicts
  and failing or running checks, then brings the folder back to the main branch if it is clean.

### Pull requests in the window
The **Pull requests** tab of the Changes panel lists the open pull requests of `origin` with their checks,
conflicts, description and files. It works whether or not the switch for agents is on.

- `pr_list { projectPath? }` → `{ unavailable, canMerge, prs }`. `unavailable` says why GitHub has nothing to
  show (no `origin`, no `gh`). Each entry has `checks { total, failed, running }`. The window asks again when
  it gets the focus, every minute, and every 20 seconds while checks run.
- `pr_merge { projectPath?, number, ignoreChecks }` follows the rules of `merge_pr`. The user confirms first.
- **Ask agent** starts a message about the pull request; **Switch** checks out its branch.

### Limits
- Without push access, without `origin`, or offline, the work is committed on a local branch and the
  agent says so.
- In a repository the user does not administer, the pull request is a draft.
- Titles over 72 characters, empty or very long descriptions, and lines or commits that credit an AI
  tool are refused or removed.
- Files that hold secrets by name (`.env`, private keys, macaroons) and added lines that look like a
  token or private key are refused.
- Delegated agents (`ask_agent`) cannot use these tools; the agent that asked them ships the work.

With a team, `ask_agent` with `allow_edits` and `files` starts a helper that writes in the background,
and `wait_agents` returns the reports. Levity gives a file to one writer at a time.
- If a turn still leaves 3 or more changed files uncommitted, the chat shows a reminder.
