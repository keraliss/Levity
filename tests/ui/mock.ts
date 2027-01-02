import type { Page } from "@playwright/test";
/** Tests use the keys of a Mac on every system, unless they ask for another platform. */
export async function mockDesktop(
  page: Page,
  initiallyOpen = true,
  platform = "MacIntel",
) {
  await page.addInitScript(
    ({ initiallyOpen, platform }) => {
      Object.defineProperty(navigator, "platform", { get: () => platform });
      const w = window as any;
      const callbacks = new Map<number, (event: any) => void>();
      const listeners = new Map<number, { event: string; handler: number }>();
      let sequence = 1;
      let session = 0;
      let staged = false;
      const calls: { command: string; args: any }[] = [];
      const emit = (event: string, payload: any) => {
        for (const [id, listener] of listeners) {
          if (listener.event === event)
            callbacks.get(listener.handler)?.({ event, id, payload });
        }
      };
      const settings: any = {
        providers: [
          { id: "local", name: "Local models", kind: "managed", baseUrl: "" },
          {
            id: "ollama",
            name: "Ollama",
            kind: "ollama",
            baseUrl: "http://localhost:11434",
          },
          {
            id: "lmstudio",
            name: "LM Studio",
            kind: "openai",
            baseUrl: "http://localhost:1234/v1",
          },
        ],
        defaultProvider: "local",
        defaultModel: "",
        approval: "auto",
        contextLength: 32768,
        modelDirs: ["~/models"],
        llamaServerPath: "",
        idleMinutes: 10,
        kvCacheType: "q8_0",
        systemPrompt: "",
        claudePermissionMode: "auto",
        claudeDefaultModel: "",
        codexApproval: "never",
        codexSandbox: "workspace-write",
        codexDefaultModel: "",
        agyPath: "",
        agyAutoApprove: true,
        agyDefaultModel: "",
      };
      const GB = 1024 ** 3;
      const localModels = [
        {
          path: "/models/Qwen3.5-9B-Uncensored.gguf",
          name: "Qwen3.5-9B-Uncensored",
          sizeBytes: 5.9 * GB,
          dir: "/models",
          vision: true,
        },
        {
          path: "/models/Llama-3.2-3B.gguf",
          name: "Llama-3.2-3B",
          sizeBytes: 2 * GB,
          dir: "/models/small",
          vision: false,
        },
      ];
      let runtime: any = { state: "stopped" };
      const setRuntime = (next: any) => {
        runtime = next;
        emit("runtime-status", next);
      };
      let chats = 0;
      let timers: number[] = [];
      let pendingApproval: (() => void) | null = null;
      const history: any[] = [
        {
          id: "old-1",
          title: "Earlier chat about Rust",
          model: "qwen3-coder:30b",
          updatedAt: Date.now() - 3600_000,
          agent: "local",
        },
      ];
      const agents = new Map<string, string>();
      // A Claude-style turn: thinking, text, grouped tool calls, an edit.
      const claudeScript = (session: string, text: string) => {
        const send = (event: any) => emit("chat-event", { session, event });
        const at = (ms: number, fn: () => void) =>
          timers.push(window.setTimeout(fn, ms));
        const id = `c${Date.now()}`;
        send({ type: "state", state: "working" });
        send({ type: "user", text });
        send({ type: "assistant_start", id: `${id}a` });
        at(10, () =>
          send({
            type: "thinking",
            id: `${id}a`,
            text: "The user wants the helper fixed. Read it first.",
          }),
        );
        at(30, () =>
          send({
            type: "delta",
            id: `${id}a`,
            text: "I'll look at the helper first.",
          }),
        );
        at(50, () => {
          send({ type: "assistant_end", id: `${id}a` });
          send({
            type: "tool_call",
            callId: `${id}t1`,
            name: "Read",
            args: { file_path: "/tmp/sample/src/main.rs" },
            summary: "src/main.rs",
          });
          send({
            type: "tool_result",
            callId: `${id}t1`,
            output: '1\tfn main() {\n2\t    println!("hi");\n3\t}',
            status: "ok",
          });
          send({
            type: "tool_call",
            callId: `${id}t2`,
            name: "Edit",
            args: {
              file_path: "/tmp/sample/src/main.rs",
              old_string: 'fn main() {\n    println!("hi");\n}',
              new_string:
                'fn main() {\n    let name = "levity";\n    println!("hi {name}");\n}',
            },
            summary: "src/main.rs",
          });
          send({
            type: "tool_result",
            callId: `${id}t2`,
            output: "ok",
            status: "ok",
          });
          send({
            type: "tool_call",
            callId: `${id}t3`,
            name: "Bash",
            args: { command: "cargo test" },
            summary: "cargo test",
          });
        });
        at(90, () => {
          send({
            type: "tool_result",
            callId: `${id}t3`,
            output: "running 3 tests\ntest result: ok. 3 passed; 0 failed",
            status: "ok",
          });
          send({ type: "assistant_start", id: `${id}b` });
          send({
            type: "delta",
            id: `${id}b`,
            text: 'Fixed. The greeting now uses a variable:\n\n```rust\nlet name = "levity";\nprintln!("hi {name}");\n```\n\nAll **3 tests** pass.',
          });
          send({ type: "assistant_end", id: `${id}b` });
          send({
            type: "turn_end",
            promptTokens: 18200,
            completionTokens: 640,
            ms: 14300,
          });
          send({ type: "state", state: "idle" });
        });
      };
      // A Claude turn that runs an Explore subagent with nested tool calls.
      const subagentScript = (session: string, text: string) => {
        const send = (event: any) => emit("chat-event", { session, event });
        const at = (ms: number, fn: () => void) =>
          timers.push(window.setTimeout(fn, ms));
        const task = "task1";
        send({ type: "state", state: "working" });
        send({ type: "user", text });
        send({ type: "assistant_start", id: "s1" });
        send({
          type: "delta",
          id: "s1",
          text: "I'll have a subagent look around.",
        });
        send({ type: "assistant_end", id: "s1" });
        send({
          type: "tool_call",
          callId: task,
          name: "Task",
          args: {
            subagent_type: "Explore",
            description: "find the config loader",
            prompt: "Find where the config is loaded.",
          },
          summary: "Explore: find the config loader",
        });
        at(20, () => {
          send({
            type: "tool_call",
            callId: "sub1",
            name: "Grep",
            args: { pattern: "load_config" },
            summary: "load_config",
            parent: task,
          });
          send({
            type: "tool_result",
            callId: "sub1",
            output: "src/config.rs:12: pub fn load_config()",
            status: "ok",
            parent: task,
          });
          send({
            type: "subagent_text",
            parent: task,
            text: "Found `load_config` in **src/config.rs**. ",
          });
          send({
            type: "tool_call",
            callId: "sub2",
            name: "Read",
            args: { file_path: "/tmp/sample/src/config.rs" },
            summary: "src/config.rs",
            parent: task,
          });
          send({
            type: "tool_result",
            callId: "sub2",
            output: "1\tpub fn load_config() {}",
            status: "ok",
            parent: task,
          });
        });
        const end = () => {
          send({
            type: "subagent_text",
            parent: task,
            text: "It reads `levity.toml` from the folder.",
          });
          send({
            type: "tool_result",
            callId: task,
            output: "The config loader is src/config.rs.",
            status: "ok",
          });
          send({ type: "assistant_start", id: "s2" });
          send({
            type: "delta",
            id: "s2",
            text: "The config is loaded in `src/config.rs`.",
          });
          send({ type: "assistant_end", id: "s2" });
          send({
            type: "turn_end",
            ms: 4200,
            contextTokens: 52000,
            contextLimit: 200000,
          });
          send({ type: "state", state: "idle" });
        };
        if (text.includes("background")) {
          at(40, () =>
            send({
              type: "tool_result",
              callId: task,
              output:
                "Running in the background… you'll be told when it's done.",
              status: "ok",
            }),
          );
          at(400, () =>
            send({
              type: "tool_result",
              callId: task,
              output: "Background report: config is in src/config.rs.",
              status: "ok",
            }),
          );
          at(600, () => {
            send({ type: "turn_end", ms: 600 });
            send({ type: "state", state: "idle" });
          });
        } else if (text.includes("approve")) {
          at(40, () => {
            send({
              type: "approval",
              callId: "sub3",
              name: "Bash",
              args: { command: "cat levity.toml" },
              summary: "cat levity.toml",
              parent: task,
            });
            send({ type: "state", state: "waiting" });
            const finish = () => {
              send({ type: "state", state: "working" });
              send({
                type: "tool_result",
                callId: "sub3",
                output: "model = 'qwen'",
                status: "ok",
                parent: task,
              });
              end();
            };
            pendingApproval = finish;
            w.__test.finishApproval = finish;
          });
        } else at(60, end);
      };
      // Writes one file and ends: `touch <path>`.
      const touchScript = (session: string, text: string, agent: string) => {
        const send = (event: any) => emit("chat-event", { session, event });
        const path = text.slice("touch ".length).trim();
        const claude = agent !== "local";
        send({ type: "state", state: "working" });
        send({ type: "user", text });
        send({
          type: "tool_call",
          callId: `w-${session}`,
          name: claude ? "Edit" : "edit_file",
          args: claude
            ? {
                file_path: `/tmp/sample/${path}`,
                old_string: "a",
                new_string: "b",
              }
            : { path, old_string: "a", new_string: "b" },
          summary: path,
        });
        send({
          type: "tool_result",
          callId: `w-${session}`,
          output: "ok",
          status: "ok",
        });
        send({ type: "turn_end", ms: 100 });
        send({ type: "state", state: "idle" });
      };
      // A Claude turn stuck retrying: only `status` events until the test
      // emits more through __test.send.
      const stuckScript = (session: string, text: string) => {
        const send = (event: any) => emit("chat-event", { session, event });
        w.__test.send = send;
        send({ type: "state", state: "working" });
        send({ type: "user", text });
        send({
          type: "status",
          text: "Retrying API request (attempt 3/10): getaddrinfo ENOTFOUND api.anthropic.com",
        });
      };
      const cliModels: Record<string, any[]> = {
        claude: [
          {
            value: "",
            label: "Default (Opus 5.5)",
            description: "Opus 5.5 for complex work",
            efforts: ["low", "medium", "high", "xhigh"],
            defaultEffort: "high",
          },
          {
            value: "opus",
            label: "Opus (claude-opus-5-5)",
            efforts: ["low", "medium", "high", "xhigh"],
          },
          {
            value: "sonnet",
            label: "Sonnet (claude-sonnet-5)",
            efforts: ["low", "medium", "high"],
          },
          { value: "haiku", label: "Haiku (claude-haiku-5-5)", efforts: [] },
          {
            value: "claude-fable-5-1",
            label: "Fable 5.1",
            description: "Exact model id",
            efforts: ["low", "high"],
          },
        ],
        codex: [
          { value: "", label: "Default", efforts: [] },
          {
            value: "gpt-5-codex",
            label: "GPT-5 Codex",
            efforts: ["low", "medium", "high"],
            defaultEffort: "medium",
          },
        ],
      };
      const script = (session: string, text: string) => {
        const send = (event: any) => emit("chat-event", { session, event });
        const at = (ms: number, fn: () => void) =>
          timers.push(window.setTimeout(fn, ms));
        send({ type: "state", state: "working" });
        send({ type: "user", text });
        send({ type: "assistant_start", id: "a1" });
        if (text.includes("long")) {
          send({ type: "delta", id: "a1", text: "Working on it" });
          return;
        }
        at(10, () =>
          send({ type: "thinking", id: "a1", text: "Plan the reply." }),
        );
        const chunks = [
          "Here is **bold** and `code`:\n\n",
          "```ts\nconst x = 1;\n```\n\n",
          "- item one\n- item two\n\n",
          "| a | b |\n|---|---|\n| 1 | 2 |\n\n",
          "See [the docs](https://example.com/docs).\n",
        ];
        chunks.forEach((chunk, i) =>
          at(30 + i * 20, () => send({ type: "delta", id: "a1", text: chunk })),
        );
        at(130, () => {
          send({ type: "assistant_end", id: "a1" });
          send({
            type: "tool_call",
            callId: "c1",
            name: "read_file",
            args: { path: "alpha.ts" },
            summary: "read alpha.ts",
          });
          send({
            type: "tool_result",
            callId: "c1",
            output: "1\texport const value = 1;",
            status: "ok",
          });
          send({
            type: "approval",
            callId: "c2",
            name: "bash",
            args: { command: "npm test" },
            summary: "npm test",
          });
          send({ type: "state", state: "waiting" });
          pendingApproval = () => finish(true);
        });
        const finish = (allow: boolean) => {
          send({ type: "state", state: "working" });
          send({
            type: "tool_result",
            callId: "c2",
            output: allow ? "all tests passed" : "denied by user",
            status: allow ? "ok" : "denied",
          });
          send({ type: "assistant_start", id: "a2" });
          send({ type: "delta", id: "a2", text: "Done." });
          send({ type: "assistant_end", id: "a2" });
          send({
            type: "turn_end",
            promptTokens: 1200,
            completionTokens: 300,
            ms: 2500,
            contextTokens: w.__test.contextTokens,
            contextLimit: 32768,
          });
          send({ type: "state", state: "idle" });
        };
        w.__test.finishApproval = finish;
      };
      w.__test = {
        calls,
        emit,
        failPick: false,
        modelsFail: false,
        settings,
        history,
        localModels,
        noLocalModels: false,
        untracked: false,
        diffFails: false,
        gitStatusError: "" as string,
        remoteInfo: {
          remotes: [{ name: "origin", url: "https://github.com/u/sample.git" }],
          hasUpstream: true,
          hasCommits: true,
        } as any,
        ghStatus: {
          installed: true,
          authenticated: true,
          user: "octocat",
        } as any,
        contextTokens: 1500,
        cliModelsFail: false,
        send: null as any,
        workspaceState: null as any,
        saved: {} as Record<string, any>,
        windows: [
          { label: "main", name: "sample", path: "/tmp/sample", focused: true },
          { label: "w2", name: "portal", path: "/tmp/portal", focused: false },
        ],
        windows: [
          { label: "main", name: "sample", path: "/tmp/sample", focused: true },
          { label: "w2", name: "portal", path: "/tmp/portal", focused: false },
        ],
        recent: [
          { name: "sample", path: "/tmp/sample", openedAt: Date.now() },
          { name: "wallet", path: "/tmp/wallet", openedAt: Date.now() - 1000 },
          {
            name: "coinswap",
            path: "/tmp/coinswap",
            openedAt: Date.now() - 2000,
          },
        ],
      };
      w.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
        unregisterListener: (_event: string, id: number) =>
          listeners.delete(id),
      };
      w.__TAURI_INTERNALS__ = {
        metadata: {
          currentWindow: { label: "main" },
          currentWebview: { windowLabel: "main", label: "main" },
        },
        metadata: {
          currentWindow: { label: "main" },
          currentWebview: { windowLabel: "main", label: "main" },
        },
        transformCallback: (callback: any) => {
          const id = sequence++;
          callbacks.set(id, callback);
          return id;
        },
        unregisterCallback: (id: number) => callbacks.delete(id),
        invoke: async (command: string, args: any = {}) => {
          calls.push({ command, args });
          if (command === "workspace")
            return initiallyOpen
              ? { name: "sample", path: "/tmp/sample" }
              : null;
          if (command === "window_session")
            return (
              w.__test.session ?? {
                projects: initiallyOpen
                  ? [{ name: "sample", path: "/tmp/sample" }]
                  : [],
                active: initiallyOpen ? "/tmp/sample" : null,
                missing: [],
                ui: null,
              }
            );
          if (command === "window_session_set") {
            w.__test.savedSession = args;
            return null;
          }
          if (
            command === "window_close_cancelled" ||
            command === "plugin:window|destroy"
          )
            return null;
          if (command === "pick_folder") {
            if (w.__test.failPick) throw new Error("Picker unavailable");
            return w.__test.pickFolderResult ?? "/tmp/sample";
          }
          if (command === "open_path")
            return {
              name: String(args.path).split("/").pop(),
              path: args.path,
            };
          if (command === "windows_list") return w.__test.windows;
          if (command === "window_open") return "w2";
          if (command === "window_focus") return null;
          if (command === "scratch_folder") return "/tmp/Levity Scratch";
          if (command === "create_project")
            return `${String(args.parent || "/tmp").replace(/\/$/, "")}/${args.name}`;
          if (command === "windows_list") return w.__test.windows;
          if (command === "window_open") return "w2";
          if (command === "window_focus") return null;
          if (command === "scratch_folder") return "/tmp/Levity Scratch";
          if (command === "create_project")
            return `${String(args.parent || "/tmp").replace(/\/$/, "")}/${args.name}`;
          if (command === "recent_folders") return w.__test.recent;
          if (command === "workspace_state_get")
            return w.__test.saved[args.path] ?? w.__test.workspaceState;
          if (command === "workspace_state_set") {
            w.__test.saved[args.path] = args.state;
            return null;
          }
          if (
            command === "open_url" ||
            command === "notify" ||
            command === "chat_compact" ||
            command === "chat_rewind" ||
            command === "close_project_path" ||
            command === "cancel_search"
          )
            return null;
          if (command === "list_files") {
            if (w.__test.onListFiles) return await w.__test.onListFiles(args);
            return args.path === "src"
              ? [
                  {
                    name: "config.rs",
                    path: "src/config.rs",
                    directory: false,
                  },
                  { name: "main.rs", path: "src/main.rs", directory: false },
                ]
              : args.path
                ? []
                : [
                    { name: "src", path: "src", directory: true },
                    { name: "alpha.ts", path: "alpha.ts", directory: false },
                    { name: "beta.ts", path: "beta.ts", directory: false },
                  ];
          }
          if (command === "read_file") {
            if (w.__test.onReadFile) return await w.__test.onReadFile(args);
            return `// ${args.path}\nexport const value = 1;`;
          }
          if (command === "write_file") {
            if (w.__test.onWriteFile) return await w.__test.onWriteFile(args);
            return null;
          }
          if (command === "search_files") {
            const rows = (await w.__test.onSearchFiles?.(args)) ?? [];
            return {
              matches: rows.map((row: any) => ({
                column: 0,
                highlights: [],
                ...row,
              })),
              truncated: false,
            };
          }
          if (command === "git_status") {
            if (w.__test.onGitStatus) return await w.__test.onGitStatus(args);
            if (w.__test.gitStatusError)
              throw new Error(w.__test.gitStatusError);
            return `## main\0${staged ? "M " : " M"} alpha.ts\0${
              w.__test.tor ? " M tor.sh\0" : ""
            }${w.__test.untracked ? "?? new.ts\0" : ""}`;
          }
          if (command === "git_merge_state") return w.__test.merge ?? null;
          if (command === "update_check") {
            if (w.__test.updateFails) throw new Error(w.__test.updateFails);
            return w.__test.update ?? null;
          }
          if (command === "git_remote_info") return w.__test.remoteInfo;
          if (command === "auto_pr_get")
            return (w.__test.autoPr ??= {})[args.projectPath] ?? false;
          if (command === "auto_pr_set")
            return ((w.__test.autoPr ??= {})[args.projectPath] = args.on);
          if (command === "pr_list") {
            if (w.__test.prError) throw new Error(w.__test.prError);
            return (
              w.__test.prs ?? { unavailable: null, canMerge: true, prs: [] }
            );
          }
          if (command === "pr_merge") {
            const pr = w.__test.prs.prs.find(
              (p: any) => p.number === args.number,
            );
            w.__test.prs.prs = w.__test.prs.prs.filter((p: any) => p !== pr);
            return `Merged ${pr.url}\nThe folder is on main, up to date.`;
          }
          if (command === "gh_status") return w.__test.ghStatus;
          if (command === "git_publish_github") {
            const url = `https://github.com/${w.__test.ghStatus?.user ?? "user"}/${args.name}`;
            w.__test.gitStatusError = "";
            w.__test.remoteInfo = {
              remotes: [{ name: "origin", url: `${url}.git` }],
              hasUpstream: Boolean(args.push),
              hasCommits: Boolean(w.__test.remoteInfo?.hasCommits),
            };
            return url;
          }
          if (command === "git_add_remote") {
            const name = args.name || "origin";
            w.__test.gitStatusError = "";
            w.__test.remoteInfo = {
              remotes: [{ name, url: args.url }],
              hasUpstream: Boolean(args.push),
              hasCommits: Boolean(w.__test.remoteInfo?.hasCommits),
            };
            return args.url;
          }
          if (command === "git_file_diff") {
            if (w.__test.diffFails) throw new Error("git exploded");
            if (args.path === "new.ts")
              return {
                path: "new.ts",
                status: "untracked",
                hunks: [
                  {
                    header: "@@ -0,0 +1,3 @@",
                    oldStart: 0,
                    oldLines: 0,
                    newStart: 1,
                    newLines: 3,
                    lines: [
                      {
                        kind: "add",
                        text: "export function hello() {",
                        newNo: 1,
                      },
                      { kind: "add", text: '  return "hi";', newNo: 2 },
                      { kind: "add", text: "}", newNo: 3 },
                    ],
                  },
                ],
              };
            if (args.path === "tor.sh")
              return {
                path: "tor.sh",
                status: "modified",
                hunks: [
                  {
                    header: "@@ -1,2 +1,2 @@",
                    oldStart: 1,
                    oldLines: 2,
                    newStart: 1,
                    newLines: 2,
                    lines: [
                      { kind: "context", text: "set -e", oldNo: 1, newNo: 1 },
                      {
                        kind: "del",
                        text: "url=https://dist.torproject.org/torbrowser/$TOR_BROWSER_VERSION/$archive",
                        oldNo: 2,
                      },
                      {
                        kind: "add",
                        text: "url=https://archive.torproject.org/tor-package-archive/torbrowser/$TOR_BROWSER_VERSION/$archive",
                        newNo: 2,
                      },
                    ],
                  },
                ],
              };
            return {
              path: args.path,
              status: "modified",
              hunks: [
                {
                  header: "@@ -1,4 +1,5 @@ export const value",
                  oldStart: 1,
                  oldLines: 4,
                  newStart: 1,
                  newLines: 5,
                  lines: [
                    {
                      kind: "context",
                      text: "// alpha.ts",
                      oldNo: 1,
                      newNo: 1,
                    },
                    { kind: "del", text: "export const value = 1;", oldNo: 2 },
                    { kind: "add", text: "export const value = 2;", newNo: 2 },
                    { kind: "add", text: "export const other = 3;", newNo: 3 },
                    { kind: "context", text: "", oldNo: 3, newNo: 4 },
                    {
                      kind: "context",
                      text: "export default value;",
                      oldNo: 4,
                      newNo: 5,
                    },
                  ],
                },
              ],
            };
          }
          if (command === "git_diff") return "@@ -1 +1 @@\n-old\n+new";
          if (command === "git_action") {
            if (w.__test.onGitAction) return await w.__test.onGitAction(args);
            if (args.action === "stage") staged = true;
            if (args.action === "unstage") staged = false;
            return "";
          }
          if (command === "terminal_open") return ++session;
          if (command === "terminal_write") {
            emit("pty-data", {
              id: args.id,
              data: Array.from(new TextEncoder().encode(args.data)),
            });
            return null;
          }
          if (
            command === "terminal_resize" ||
            command === "terminal_close" ||
            command === "open_in_editor"
          )
            return null;
          if (command === "plugin:event|listen") {
            if (w.__test.onListen) await w.__test.onListen(args);
            const id = sequence++;
            listeners.set(id, { event: args.event, handler: args.handler });
            return id;
          }
          if (command === "plugin:event|unlisten") {
            listeners.delete(args.eventId);
            return null;
          }
          if (command === "settings_get")
            return JSON.parse(JSON.stringify(w.__test.settings));
          if (command === "settings_set") {
            w.__test.settings = args.settings;
            return null;
          }
          if (command === "models_list") {
            if (args.providerId === "claude")
              return ["", "opus", "sonnet", "haiku"];
            if (args.providerId === "codex") return ["", "gpt-5-codex"];
            if (w.__test.modelsFail) throw new Error("connection refused");
            return ["qwen3-coder:30b", "llama3.2"];
          }
          if (command === "cli_models") {
            if (w.__test.cliModelsFail) throw new Error("claude not found");
            return cliModels[args.agent] ?? [];
          }
          if (command === "usage_menu") return null;
          if (command === "export_usage") return true;
          if (command === "usage_privacy") {
            if (args.clear) w.__test.usageHistory = [];
            if (args.next) w.__test.policy = args.next;
            return {
              enabled: true,
              days: 0,
              location: "/demo/usage.jsonl",
              ...w.__test.policy,
            };
          }
          if (command === "usage_history") return w.__test.usageHistory ?? [];
          if (command === "usage_prices") return w.__test.usagePrices ?? null;
          if (command === "cli_usage") {
            return (
              w.__test.cliUsage?.[args.agent] ?? {
                agent: args.agent,
                windows: [
                  {
                    label: "5h",
                    usedPercent: 42,
                    status: "allowed",
                    resetsAt: new Date(Date.now() + 3600000).toISOString(),
                  },
                ],
                plan: "pro",
                updatedAt: Date.now(),
              }
            );
          }
          if (command === "local_models")
            return w.__test.noLocalModels ? [] : localModels;
          if (command === "runtime_status") return runtime;
          if (command === "mcp_bridge_info")
            return {
              running: true,
              url: "http://127.0.0.1:43210/mcp",
              agySynced: true,
              agents: [
                {
                  id: "claude",
                  name: "Claude Code",
                  available: true,
                  detail: "/usr/local/bin/claude",
                },
                {
                  id: "agy",
                  name: "Antigravity",
                  available: true,
                  detail: "/usr/local/bin/agy",
                },
                {
                  id: "codex",
                  name: "Codex",
                  available: false,
                  detail: "not found",
                },
              ],
            };
          if (command === "runtime_load") {
            const size =
              localModels.find((m) => m.path === args.model)?.sizeBytes ?? GB;
            setRuntime({
              state: "loading",
              model: args.model,
              modelBytes: size,
            });
            window.setTimeout(
              () =>
                setRuntime({
                  state: "ready",
                  model: args.model,
                  port: 8123,
                  memoryBytes: 5.9 * GB,
                  modelBytes: size,
                }),
              // Long enough for a slow computer to see "Loading…".
              1500,
            );
            return null;
          }
          if (command === "runtime_stop") {
            setRuntime({ state: "stopped" });
            return null;
          }
          if (command === "chat_start") {
            const id = args.resume ?? `chat-${++chats}`;
            agents.set(id, args.config?.agent ?? "local");
            return id;
          }
          if (command === "chat_send") {
            const session = args.id;
            const agent = agents.get(session) ?? "local";
            const run = String(args.text).startsWith("touch ")
              ? (s: string, t: string) => touchScript(s, t, agent)
              : agent !== "local" && String(args.text).includes("stuck")
                ? stuckScript
                : agent !== "local" && String(args.text).includes("subagent")
                  ? subagentScript
                  : agent === "local"
                    ? script
                    : claudeScript;
            window.setTimeout(() => run(session, args.text), 0);
            return null;
          }
          if (command === "chat_approve") {
            const done = pendingApproval;
            pendingApproval = null;
            if (done) w.__test.finishApproval(args.allow);
            return null;
          }
          if (command === "chat_stop") {
            timers.forEach((t) => window.clearTimeout(t));
            timers = [];
            const event = (e: any) =>
              emit("chat-event", { session: args.id, event: e });
            event({ type: "assistant_end", id: "a1" });
            event({ type: "turn_end", ms: 800 });
            event({ type: "state", state: "idle" });
            return null;
          }
          if (command === "chat_history") return w.__test.history;
          if (command === "chat_load" || command === "chat_resume") {
            const agent =
              w.__test.history.find((row: any) => row.id === args.id)?.agent ??
              "local";
            if (command === "chat_resume") agents.set(args.id, agent);
            return {
              id: args.id,
              title: "Earlier chat about Rust",
              config: {
                agent,
                provider: "ollama",
                model: "qwen3-coder:30b",
                tools: false,
                approval: "auto",
              },
              items: [
                { type: "user", text: "How do lifetimes work?" },
                {
                  type: "assistant",
                  id: "h1",
                  text: "Lifetimes describe **how long** references live.",
                },
              ],
            };
          }
          if (command === "chat_rename") {
            emit("chat-event", {
              session: args.id,
              event: { type: "title", title: args.title },
            });
            return null;
          }
          if (command === "chat_delete") {
            w.__test.history = w.__test.history.filter(
              (c: any) => c.id !== args.id,
            );
            return null;
          }
          if (
            command === "chat_update" ||
            command === "chat_close" ||
            command === "chat_stop_task"
          )
            return null;
          throw new Error(`Unmocked command ${command}`);
        },
      };
    },
    { initiallyOpen, platform },
  );
}
export async function calls(page: Page, command: string) {
  return page.evaluate(
    (command) =>
      (window as any).__test.calls.filter(
        (call: any) => call.command === command,
      ),
    command,
  );
}

/** Open every collapsed "Worked for …" section of finished turns. */
export async function expandWork(page: import("@playwright/test").Page) {
  const heads = page.locator('.work-head[aria-expanded="false"]');
  while (await heads.count()) await heads.first().click();
}
