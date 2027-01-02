import { useEffect, useSyncExternalStore } from "react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { call, type Folder } from "./ipc";

export type ProviderKind = "ollama" | "openai" | "managed";
export type Provider = {
  id: string;
  name: string;
  kind: ProviderKind;
  baseUrl: string;
  apiKey?: string;
  keyRef?: string;
};
export type Approval = "auto" | "ask-writes" | "ask-all";
export type Settings = {
  teamEnabled?: boolean;
  codexApiKey?: string;
  codexKeyRef?: string;
  saveTokens?: boolean;
  teamTargets?: Record<string, string | null>;
  providers: Provider[];
  defaultProvider: string;
  defaultModel: string;
  approval: Approval;
  contextLength: number;
  modelDirs: string[];
  llamaServerPath: string;
  idleMinutes: number;
  kvCacheType: string;
  systemPrompt: string;
  claudePermissionMode: string;
  claudeDefaultModel?: string;
  codexApproval: string;
  codexSandbox: string;
  codexDefaultModel?: string;
  agyPath?: string;
  agyAutoApprove?: boolean;
  agyDefaultModel?: string;
};
export type LocalModel = {
  path: string;
  name: string;
  sizeBytes: number;
  dir: string;
  /** A matching mmproj projector exists, so the model can see images. */
  vision?: boolean;
};
export type RuntimeStatus = {
  state: "stopped" | "loading" | "ready" | "error";
  model?: string;
  port?: number;
  /** Physical footprint of llama-server (what Activity Monitor shows). */
  memoryBytes?: number;
  /** Size of the model file (+ projector) on disk. */
  modelBytes?: number;
  error?: string;
};
export type ChatAgent = "local" | "claude" | "codex" | "agy";
export type ChatConfig = {
  provider: string;
  model: string;
  tools: boolean;
  approval: Approval;
  agent: ChatAgent;
  think: boolean;
  /** Claude permission mode for this tab; "" = the global setting. */
  permissionMode?: string;
  /** Reasoning effort (Claude/Codex); "" = the model's default. */
  effort?: string;
  /** Codex sandbox for this tab; "" = the global setting. */
  sandbox?: string;
};
/** A model the claude/codex/agy CLI offers (`cli_models`). */
export type CliModel = {
  /** Passed as ChatConfig.model; "" = the CLI default. */
  value: string;
  label: string;
  description?: string;
  /** Supported reasoning efforts; empty = no effort control. */
  efforts: string[];
  defaultEffort?: string;
  /** Context window in tokens, when known. */
  contextWindow?: number;
  /** Resolved model id when `value` is `""` (CLI default), if known. */
  resolvedModel?: string;
};
export type QuotaWindow = {
  label: string;
  usedPercent: number;
  status?: string;
  resetsAt?: string;
};
export type AgentUsage = {
  agent: string;
  windows: QuotaWindow[];
  plan?: string;
  note?: string;
  updatedAt: number;
};
/** Fill in fields older saved conversations may lack. */
export const normalizeConfig = (
  config: Partial<ChatConfig> & { provider: string; model: string },
  agent: ChatAgent = "local",
): ChatConfig => ({
  tools: true,
  approval: "auto",
  ...config,
  agent: config.agent ?? agent,
  think: config.think ?? false,
});
export type ImageAttachment = {
  mime: string;
  /** base64, without the data: prefix */
  data: string;
  name?: string;
};
export const imageUrl = (image: ImageAttachment) =>
  `data:${image.mime};base64,${image.data}`;
export type ConversationSummary = {
  id: string;
  title: string;
  model: string;
  updatedAt: number;
  agent?: ChatAgent;
};
export type ToolStatus = "pending" | "running" | "ok" | "error" | "denied";
export type ChatItem =
  | { type: "user"; text: string; images?: ImageAttachment[] }
  | { type: "assistant"; id: string; text: string; thinking?: string }
  | {
      type: "tool";
      callId: string;
      name: string;
      args: unknown;
      summary: string;
      status: ToolStatus;
      output?: string;
      /** callId of the Task/Agent call when this call ran inside a subagent. */
      parent?: string;
      /** Text the subagent wrote (only on Task/Agent calls). */
      subagentText?: string;
      /** What "always allow" covers, while the call waits for approval. */
      always?: string;
    }
  | {
      type: "notice";
      level: "info" | "error";
      text: string;
      /** The agent started a turn by itself here. */
      wake?: boolean;
    };
export type Conversation = {
  id: string;
  title: string;
  config: ChatConfig;
  items: ChatItem[];
};
/** "background" is UI-only: the chat is idle but its agents still run. */
export type ChatState = "idle" | "working" | "waiting" | "error" | "background";
/** A subagent or background command, as last reported (`tasks` event). */
export type AgentTask = {
  id: string;
  /** The tool call that started it. */
  callId?: string;
  kind: string;
  title: string;
  agentType?: string;
  /** What it is doing right now. */
  activity?: string;
  toolUses: number;
  tokens: number;
  /** Goes on after the turn that started it. */
  background: boolean;
  status: "running" | "completed" | "failed" | "stopped";
  startedAt: number;
  endedAt?: number;
};
/** A helper of the lead, as last reported (`team` event). */
export type TeamHelper = {
  id: string;
  /** Agent id: claude, codex or agy. */
  helper: string;
  title: string;
  /** What it may change; empty when it only reads. */
  files: string;
  model?: string;
  /** What it did last. */
  activity?: string;
  toolUses: number;
  status: AgentTask["status"];
  canStop: boolean;
  startedAt: number;
  endedAt?: number;
  report?: string;
};
/** The user's reply to a permission prompt, question or plan. */
export type Decision = {
  allow: boolean;
  /** Allow this kind of call until the chat is closed. */
  always?: boolean;
  /** Question text → answer. */
  answers?: Record<string, string>;
  /** Why it was refused, for the agent to act on. */
  message?: string;
  /** Permission mode to continue in (an approved plan). */
  mode?: string;
};
export type ChatEvent =
  | { type: "state"; state: ChatState }
  | { type: "user"; text: string; images?: ImageAttachment[] }
  | { type: "assistant_start"; id: string }
  | { type: "delta"; id: string; text: string }
  | { type: "thinking"; id: string; text: string }
  | { type: "assistant_end"; id: string }
  | {
      type: "tool_call";
      callId: string;
      name: string;
      args: unknown;
      summary: string;
      parent?: string;
    }
  | {
      type: "approval";
      callId: string;
      name: string;
      args: unknown;
      summary: string;
      parent?: string;
      always?: string;
    }
  | {
      type: "tool_result";
      callId: string;
      output: string;
      /** "running": a background agent was started; its result comes later. */
      status: "ok" | "error" | "denied" | "running";
      parent?: string;
    }
  | { type: "subagent_text"; parent: string; text: string }
  | { type: "notice"; level: "info" | "error"; text: string }
  /** The agent started a turn by itself; `text` says why. */
  | { type: "wake"; text: string }
  | { type: "tasks"; tasks: AgentTask[] }
  | { type: "team"; helpers: TeamHelper[] }
  /** The chat got a name. */
  | { type: "title"; title: string }
  /** The agent changed its own permission mode. */
  | { type: "mode"; mode: string }
  /** Transient progress line for the running turn (not stored). */
  | { type: "status"; text: string }
  /** Subscription / account quota update (not stored). */
  | { type: "usage_limit"; usage: AgentUsage }
  | {
      type: "turn_end";
      promptTokens?: number;
      completionTokens?: number;
      ms: number;
      /** Prompt tokens of the last model call. */
      contextTokens?: number;
      contextLimit?: number;
    };
export type ChatEventPayload = { session: string; event: ChatEvent };

export const settingsGet = () => call<Settings>("settings_get");
export const settingsSet = async (settings: Settings) => {
  const result = await call<null>("settings_set", { settings });
  // Notify other project windows without copying credentials into storage.
  localStorage.setItem(SETTINGS_SAVED, String(Date.now()));
  return result;
};
export const modelsList = (providerId: string) =>
  call<string[]>("models_list", { providerId });
export const cliModels = (args: {
  agent: "claude" | "codex" | "agy";
  refresh?: boolean;
}) =>
  call<CliModel[]>("cli_models", {
    agent: args.agent,
    refresh: Boolean(args.refresh),
  });
export const cliUsage = (args: {
  agent: "claude" | "codex" | "agy";
  refresh?: boolean;
}) =>
  call<AgentUsage>("cli_usage", {
    agent: args.agent,
    refresh: Boolean(args.refresh),
  });
export const localModels = () => call<LocalModel[]>("local_models");
export const runtimeStatus = () => call<RuntimeStatus>("runtime_status");
export const runtimeLoad = (model: string) =>
  call<null>("runtime_load", { model });
export const runtimeStop = () => call<null>("runtime_stop");
export type AgentAvailability = {
  id: string;
  name: string;
  available: boolean;
  detail: string;
};
export type McpBridgeInfo = {
  running: boolean;
  url: string;
  agySynced: boolean;
  agents: AgentAvailability[];
};
export const mcpBridgeInfo = () => call<McpBridgeInfo>("mcp_bridge_info");
export const chatStart = (config: ChatConfig, resume?: string) =>
  call<string>("chat_start", { config, resume });
export const chatSend = (
  id: string,
  text: string,
  images?: ImageAttachment[],
  cwd?: string,
  team?: import("./chat/teamPolicy").Choice,
) =>
  call<null>("chat_send", {
    ...(team ? { team } : {}),
    id,
    text,
    ...(images?.length ? { images } : {}),
    ...(cwd !== undefined ? { cwd } : {}),
  });
export const chatStop = (id: string) => call<null>("chat_stop", { id });
export const chatApprove = (id: string, callId: string, decision: Decision) =>
  call<null>("chat_approve", { id, callId, ...decision });
/** Stop one subagent, background task or helper. */
export const chatStopTask = (id: string, taskId: string) =>
  call<null>("chat_stop_task", { id, taskId });
export const chatUpdate = (id: string, config: ChatConfig) =>
  call<null>("chat_update", { id, config });
export const chatClose = (id: string) => call<null>("chat_close", { id });
export const chatHistory = () => call<ConversationSummary[]>("chat_history");
export const chatLoad = (id: string) => call<Conversation>("chat_load", { id });
/** Opens a saved chat and returns it; the `id` of the result is the session id. */
export const chatResume = (id: string) =>
  call<Conversation>("chat_resume", { id });
/** The name then stays: no model changes it any more. */
export const chatRename = (id: string, title: string) =>
  call<null>("chat_rename", { id, title });
export const chatDelete = (id: string) => call<null>("chat_delete", { id });
export const chatCompact = (id: string, cwd?: string) =>
  call<null>("chat_compact", cwd !== undefined ? { id, cwd } : { id });
/** Drop the transcript from the user item at `index` on (local agents). */
export const chatRewind = (id: string, index: number) =>
  call<null>("chat_rewind", { id, index });

export type RecentFolder = { name: string; path: string; openedAt: number };
export const recentFolders = () => call<RecentFolder[]>("recent_folders");
export const workspaceStateGet = (path: string) =>
  call<unknown>("workspace_state_get", { path });
export const workspaceStateSet = (path: string, state: unknown) =>
  call<null>("workspace_state_set", { path, state });
/** What this window had open when the app was last used. */
export type WindowSession = {
  projects: Folder[];
  /** Saved project folders that are gone. */
  missing: string[];
  ui: unknown;
};
export const windowSession = () => call<WindowSession>("window_session");
export const windowSessionSet = (projects: string[], ui: unknown) =>
  call<null>("window_session_set", { projects, ui });
/** The user kept the window open, which ends a quit. */
export const windowCloseCancelled = () => call<null>("window_close_cancelled");
export const openUrl = (url: string) => call<null>("open_url", { url });
export const notify = (title: string, body: string) =>
  call<null>("notify", { title, body });
export type FsChanged = { paths: string[]; git: boolean };
export function onFsChanged(
  handler: (change: FsChanged) => void,
): Promise<UnlistenFn> {
  return listen<FsChanged>("fs-changed", ({ payload }) => handler(payload));
}

export type DiffLine = {
  kind: "context" | "add" | "del";
  text: string;
  oldNo?: number;
  newNo?: number;
};
export type DiffHunk = {
  header: string;
  oldStart: number;
  oldLines: number;
  newStart: number;
  newLines: number;
  lines: DiffLine[];
};
export type FileDiff = {
  path: string;
  status: "modified" | "added" | "deleted" | "renamed" | "untracked" | "binary";
  oldPath?: string;
  hunks: DiffHunk[];
};
export const gitFileDiff = (
  path: string,
  staged: boolean,
  projectPath?: string,
) =>
  call<FileDiff>("git_file_diff", {
    path,
    staged,
    ...(projectPath ? { projectPath } : {}),
  });
export const gitStageHunk = (
  path: string,
  hunkIndex: number,
  staged: boolean,
  projectPath?: string,
) =>
  call<null>("git_stage_hunk", {
    path,
    hunkIndex,
    staged,
    ...(projectPath ? { projectPath } : {}),
  });
export type BranchList = { current: string; branches: string[] };
export const gitBranches = (projectPath?: string) =>
  call<BranchList>("git_branches", projectPath ? { projectPath } : undefined);
export const gitCheckout = (
  branch: string,
  create = false,
  projectPath?: string,
) =>
  call<string>("git_checkout", {
    branch,
    create,
    ...(projectPath ? { projectPath } : {}),
  });
export type MergeKind = "merge" | "rebase" | "cherry-pick" | "revert" | "other";
export type MergeState = {
  kind: MergeKind;
  /** The branch or commit that is merged in. */
  other: string | null;
  conflicts: { path: string; code: string }[];
  /** Conflicts in the repository outside the open folder. */
  outside: number;
};
export type ConflictFile = {
  path: string;
  code: string;
  /** Null when the file is not text, or is gone. */
  text: string | null;
  hasOurs: boolean;
  hasTheirs: boolean;
};
const inProject = (projectPath?: string) =>
  projectPath ? { projectPath } : {};
/** The merge, rebase or other unfinished work in the project, if any. */
export const gitMergeState = (projectPath?: string) =>
  call<MergeState | null>("git_merge_state", inProject(projectPath));
export const gitConflictFile = (path: string, projectPath?: string) =>
  call<ConflictFile>("git_conflict_file", { path, ...inProject(projectPath) });
export const gitConflictResolve = (args: {
  path: string;
  how: "ours" | "theirs" | "text";
  text?: string;
  baseSha256?: string;
  projectPath?: string;
}) => call<null>("git_conflict_resolve", args);
/** Merges a branch, or without one the new commits of the remote branch. */
export const gitMergeStart = (branch?: string, projectPath?: string) =>
  call<{ conflicts: boolean; message: string }>("git_merge_start", {
    ...(branch ? { branch } : {}),
    ...inProject(projectPath),
  });
export const gitMergeFinish = (projectPath?: string) =>
  call<string>("git_merge_finish", inProject(projectPath));
export const gitMergeAbort = (projectPath?: string) =>
  call<string>("git_merge_abort", inProject(projectPath));
export type RemoteEntry = { name: string; url: string };
export type GitRemoteInfo = {
  remotes: RemoteEntry[];
  hasUpstream: boolean;
  hasCommits: boolean;
};
export type GhStatus = {
  installed: boolean;
  authenticated: boolean;
  user?: string;
};
export const gitRemoteInfo = (projectPath?: string) =>
  call<GitRemoteInfo>(
    "git_remote_info",
    projectPath ? { projectPath } : undefined,
  );
export const ghStatus = () => call<GhStatus>("gh_status");
export const gitPublishGithub = (args: {
  name: string;
  visibility: "private" | "public";
  description?: string;
  push?: boolean;
}) => call<string>("git_publish_github", args);
export const gitAddRemote = (args: {
  url: string;
  name?: string;
  push?: boolean;
}) => call<string>("git_add_remote", args);

/** Subscribe to every chat-event. Resolves to an unsubscribe function. */
export function onChatEvent(
  handler: (payload: ChatEventPayload) => void,
): Promise<UnlistenFn> {
  return listen<ChatEventPayload>("chat-event", ({ payload }) =>
    handler(payload),
  );
}

export const SETTINGS_SAVED = "levity-settings-saved";

export function onRuntimeStatus(
  handler: (status: RuntimeStatus) => void,
): Promise<UnlistenFn> {
  return listen<RuntimeStatus>("runtime-status", ({ payload }) =>
    handler(payload),
  );
}

export const formatGb = (bytes: number) =>
  `${(bytes / 1024 ** 3).toFixed(1)} GB`;

// One runtime status shared by every panel and the footer.
let runtime: RuntimeStatus = { state: "stopped" };
const watchers = new Set<() => void>();
let runtimeEventSeq = 0;
const publish = (status: RuntimeStatus) => {
  runtimeEventSeq++;
  runtime = status;
  watchers.forEach((w) => w());
};
let unlistenRuntime: (() => void) | null = null;
let subscribers = 0;
let runtimeGen = 0;

/** Live status of the managed local runtime, shared across the app. */
export function useRuntime(): RuntimeStatus {
  useEffect(() => {
    subscribers++;
    if (subscribers === 1) {
      const gen = ++runtimeGen;
      const startSeq = runtimeEventSeq;
      void onRuntimeStatus((status) => {
        if (gen !== runtimeGen) return;
        publish(status);
      })
        .then((fn) => {
          if (subscribers === 0 || gen !== runtimeGen) fn();
          else {
            unlistenRuntime?.();
            unlistenRuntime = fn;
          }
        })
        .catch(() => {});
      runtimeStatus()
        .then((s) => {
          if (gen !== runtimeGen || runtimeEventSeq !== startSeq) return;
          publish(s);
        })
        .catch(() => {});
    }
    return () => {
      subscribers--;
      if (subscribers === 0) {
        runtimeGen++;
        unlistenRuntime?.();
        unlistenRuntime = null;
      }
    };
  }, []);
  return useSyncExternalStore(
    (cb) => {
      watchers.add(cb);
      return () => watchers.delete(cb);
    },
    () => runtime,
  );
}
