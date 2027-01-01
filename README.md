<p align="center"><img src="src-tauri/icons/128x128@2x.png" width="96" alt=""></p>
<h1 align="center">Levity</h1>
<p align="center"><b>Claude Code, Codex, Gemini and local models, in one folder, without VS Code eating your RAM.</b></p>
<p align="center">
  <a href="https://github.com/keraliss/Levity/releases/latest">Download</a> ·
  <a href="#install">Install</a> ·
  <a href="#keyboard-shortcuts">Shortcuts</a> ·
  <a href="#build-from-source">Build from source</a> ·
  <a href="docs/DEVELOPMENT.md">Development</a>
</p>

![Three agents working in one project: Claude in front with two background agents, Codex and Antigravity in their own tabs, files on the left, changes on the right and a terminal below](docs/images/overview.png)

Levity is a lightweight coding harness for macOS and Linux. Open a project folder and run several coding agents side by side in it, with real PTY terminals, a file tree, a code editor, a changes panel with git, and themes, in about **81 MB of RAM**.

I built it because my 16 GB MacBook was swapping. One evening the numbers were: Chrome 6.5 GB, VS Code helpers plus rust-analyzer about 4.2 GB, and the machine 6.7 GB into swap. Levity, doing the agent-harness job I actually needed, was 81 MB total. So now it's my daily driver.

## What it does

- **Multiple agents, one folder.** Independent Claude Code, Codex and Antigravity (Gemini) sessions sharing one real local folder, each running its official CLI on your own subscription. Claude can also delegate to a separate, optional Codex API helper.
- **Agents that work together.** Hand an answer to another agent with one click, write `@codex` to send a message straight to it, or let one agent ask another by itself.
- **Your keys stay out.** Levity strips inherited API keys. Only the Codex API helper gets the OpenAI key you save for it.
- **Real terminals.** Multiple PTY terminal tabs that survive tab switches; hiding one doesn't kill its process.
- **A local agent too.** Levity's own agent runs on GGUF models through llama.cpp, on Ollama, or on any OpenAI-compatible server. [More below](#local-agent-and-chat).
- **Speak instead of typing.** Click the microphone in the message box, then speak. Text appears at the cursor as you talk. You can correct it while recording. Click the microphone again to finish, then review and send. It runs on your computer with a 190 MB Whisper model that is downloaded only when you ask for it.
- **Light by design.** Tauri 2, a Rust core and the system WebView. No bundled Chromium, no Electron tax.

### Answer without leaving the chat

When Claude asks a question, shows a plan or needs a permission, a card opens above the message box. Pick an option, type your own answer, or send the plan back with feedback.

![A question from Claude with three options and a field for your own answer](docs/images/question.png)

### See what changed, commit what you want

Diffs with the changed words marked, side by side if you like. Stage whole files or single hunks, let an agent review the changes or draft the commit message, then commit, push, pull and switch branches. Pictures open as pictures, in a tab or in their diff. A dot shows which agent touched a file, with a warning when two of them did.

![A diff of a Rust file with buttons to stage each hunk](docs/images/diff.png)

### Resolve merge conflicts

Merge a branch from the branch list, or let Pull offer it when both sides have new commits. Files that changed on both sides are listed on top of the changes: keep your version, theirs, both or your own text at every spot, or hand them to an agent and check its work. Nothing is committed until you finish, and cancelling brings everything back.

### Make it yours

Graphite, Obsidian Aurora, Tokyo Dusk, Emerald Noir, Warm Ember and Porcelain Light, because if you're going to stare at it all day, it should look like yours.

| Obsidian Aurora | Tokyo Dusk | Emerald Noir |
|---|---|---|
| ![Obsidian Aurora theme](docs/images/theme-aurora.png) | ![Tokyo Dusk theme](docs/images/theme-tokyo.png) | ![Emerald Noir theme](docs/images/theme-emerald.png) |

## Install

Get the file for your computer from the [latest release](https://github.com/keraliss/Levity/releases/latest):

| Computer | File |
|---|---|
| Mac with Apple Silicon | `Levity_…_aarch64.dmg` |
| Mac with Intel | `Levity_…_x64.dmg` |
| Debian, Ubuntu | `Levity_…_amd64.deb`, or `…_arm64.deb` for ARM |
| Other Linux | `Levity_…_amd64.AppImage`, or `…_aarch64.AppImage` for ARM |

- **macOS** blocks the first launch, because the app is not notarized by Apple. Try to open it once, then go to **System Settings → Privacy & Security** and click **Open Anyway**.
- **Updates:** an **Update** button appears in the top bar when a new version is out. It shows what is new first, and nothing is downloaded or installed until you choose to. You can skip a version or switch the check off in the settings.
- **AppImage:** make it executable with `chmod +x`, then start it. If it complains about FUSE, start it with `APPIMAGE_EXTRACT_AND_RUN=1` in front.

You also need at least one agent, installed and signed in with its own login:

| Agent | What you need |
|---|---|
| Claude | The [Claude Code](https://code.claude.com/docs) CLI, `claude` |
| Codex | The [Codex](https://github.com/openai/codex) CLI, `codex` |
| Antigravity (Gemini) | The Antigravity CLI, `agy` |
| Local | Nothing to sign in to: [llama.cpp](https://github.com/ggml-org/llama.cpp), [Ollama](https://ollama.com) or any OpenAI-compatible server |

## First steps

1. Open a project folder, or make a new one.
2. Start an agent with **+**. It is a chat on top of the official CLI; **Open in terminal** runs the same CLI in a terminal instead.
3. Write what you want. `@` adds a file, `/` shows the commands, and you can paste images.
4. Keep writing while it works. New messages wait in a queue, and ⌘Enter (Ctrl+Enter on Linux) stops the agent and sends right away.
5. Look at the changes on the right and commit what you like.

Projects open with the tabs and conversations you left. You get a notification when an agent finishes while you are in another window.

## Keyboard shortcuts

| Mac | Linux | |
|---|---|---|
| ⌘K | Ctrl+K | All commands |
| ⌘P | Ctrl+P | Quick open a file |
| ⌘⇧F | Ctrl+Shift+F | Search in the project |
| ⌘T | Ctrl+T | New tab with the same agent |
| ⌘N | Ctrl+N | New local agent |
| ⌘⇧N | Ctrl+Shift+N | New window |
| ⌘1 to ⌘9 | Ctrl+1 to Ctrl+9 | Go to a tab |
| ⌘W | Ctrl+W | Close the tab |
| ⌘L | Ctrl+L | Go to the message box |
| ⌘⇧C | Ctrl+Shift+C | Go to the commit message |
| ⌘⇧A | Ctrl+Shift+A | All running agents |
| ⌘B, ⌘⇧B, ⌘J | Ctrl+B, Ctrl+Shift+B, Ctrl+J | Show or hide files, changes, terminal |
| ⌘⇧M | Ctrl+Shift+M | Focus mode |
| F12 or ⌘-click | F12 or Ctrl-click | Go to definition |

**On Linux**, in a focused terminal Ctrl with a letter goes to the shell, so add Shift there for Levity's own shortcuts (Ctrl+Shift+P for quick open); Ctrl+J and Ctrl+1 to 9 always work. Ctrl+Shift+C and Ctrl+Shift+V copy and paste in a terminal. Notifications use `notify-send`, and passphrases are asked for with `zenity`, `kdialog` or `ssh-askpass`, whichever is installed.

## Privacy

- Levity has no account, no telemetry and no online service of its own.
- What you write goes to the agent you picked, through its own CLI, or to the model server you set up.
- Voice input is turned into text on your computer, and the recording is never saved or sent. Only the speech model is downloaded, from Hugging Face, after you click **Download**. The model uses about 400 MB of memory while loaded and is unloaded after five minutes without use. If the Hark app has already downloaded the same model, Levity uses that file.
- Conversations and settings stay on your computer. Authenticated remote providers require HTTPS. Custom provider keys use macOS Keychain or Linux Secret Service (install `libsecret-tools` and unlock your keyring). Levity migrates existing keys on launch after verifying the keyring copy. If migration fails, the original file remains. Check **Models & agents** for a warning and retry. Older backups and exports may still contain sensitive data.
- Usage history is local and on by default. It records project paths, session identifiers, agents, models, timing, billing type, token counts and available cost estimates. It excludes messages and keys. Provider quota checks can contact the provider through its CLI. Levity checks counters in the matching local Codex session log to separate each request from the thread total. Opening Usage corrects verifiable older counts. Requests without verifiable counts still contribute time and activity. If Codex cannot return limits, Levity looks for quota information in recent local Codex logs.
- **Usage → Privacy & data** lets you stop recording, delete all usage records, view the file location or choose 7, 30 or 90 days instead of keeping history indefinitely. Expiry runs on launch and when history is accessed. Chats and exports are separate. Short retention can reduce monthly budget totals.
- Usage preferences, alert state and manual labels are stored locally in the app. Private CSV uses numbered project and session aliases. Full CSV includes project paths and session IDs. Both contain usage metadata, so check the destination before saving.

## Using two Codex helpers with Claude

Keep Codex signed in to your subscription. In **Models & agents → Team Mode**, enter your OpenAI key under **Codex API key** and save. Levity stores it in Keychain or Secret Service. In a Claude chat, open **Team** and enable **Codex · API** alongside **Codex**. The API helper is disabled by default in every project. Enable it only for trusted projects, since it runs with your key and can incur API charges.

Tell Claude how to divide the work, for example “Use codex for implementation and codex-api for the final review.” Claude decides which tasks match your instructions. Turn off the API helper to prevent API calls on future turns. Standalone Codex tabs keep their existing CLI login.

## Local agent and chat

**New Local agent** (`+` menu, ⌘N) opens Levity's own agent, which runs on any model server: Ollama (native API, so you can set the context length) or anything OpenAI-compatible (LM Studio, llama.cpp `llama-server`, vLLM, OpenRouter). **Chat** mode is a plain chatbot. **Agent** mode can read, write and edit files, search, run shell commands and fetch URLs in the open folder. Approval is `auto` by default and can be changed per tab. Conversations are saved and can be reopened from **Reopen chat…**. Providers, the default model, context length, an extra system prompt and the Claude/Codex permission modes are under the gear → **Models & agents**. The project's `AGENTS.md`/`CLAUDE.md` is added to the agent's system prompt.

```sh
ollama serve              # if not already running
ollama pull qwen3-coder   # or any model with tool calling
```

Claude and Codex tabs still run the official CLIs on your subscriptions. See [docs/LOCAL_AGENT.md](docs/LOCAL_AGENT.md) for the backend contract. Security is relaxed on purpose for now: absolute paths are allowed and there's no sandbox.

## Finished work becomes a pull request

Switch on **Open PRs automatically** below the commit box and every agent in that project (Claude, Codex, Antigravity/Gemini and Local) opens a pull request when it finishes a whole piece of work: Levity makes the branch, commits only the files of that work, pushes, and gives you the link. One topic is one pull request: follow-ups join the one that is already open, and a different topic gets its own. The **Pull requests** tab of the Changes panel shows what is open, whether its checks passed and whether it has conflicts. Merge it there, or tell the agent to. It is off by default and set per project; while it is off, these tools refuse to commit, push or merge anything. Needs the GitHub CLI (`gh auth login`).

## Go to Definition

In a source file, hold ⌘ or Ctrl and click a symbol, or put the cursor on it and press F12 (Fn+F12 on some Mac keyboards). The toolbar also has a **Go to definition** button. When several declarations match, choose one by file and line. Use the back arrow or Ctrl+Minus on macOS to return to the reference. On other platforms use Alt+Left.

Levity checks the current syntax tree and then searches the open project, including unsaved drafts. The lookup uses language-specific declaration patterns and simple import paths. It can miss symbols generated by macros, external dependencies and methods that require type inference. For common names, it checks up to 60 candidate files from the search results.

## Build from source

You need [Node.js](https://nodejs.org) 22, [Rust](https://rustup.rs) and [CMake](https://cmake.org) (`brew install cmake`). On Linux, install the [desktop libraries](docs/DEVELOPMENT.md#linux) first.

```sh
git clone https://github.com/keraliss/Levity
cd Levity
npm ci
npm run desktop
```

`npx tauri build` makes the installable app. [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) has the rest: tests, releases and the protocol tool. [DESIGN.md](DESIGN.md) explains the design, and [docs/LOCAL_AGENT.md](docs/LOCAL_AGENT.md) the backend of the local agent.

## Honest status

Levity is in beta — first built in December 2026, used daily by its author, still rough in places. The Linux version is new and has not been used on many machines. The local agent's security is relaxed on purpose for now: absolute paths allowed, no sandbox. [Issues](https://github.com/keraliss/Levity/issues) and PRs welcome; tell me what breaks.

## License

[MIT](LICENSE)
