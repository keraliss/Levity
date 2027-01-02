import {
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  type ComponentProps,
  memo,
  useMemo,
  useReducer,
  useRef,
  useState,
  type Ref,
} from "react";
import {
  ArrowDown,
  ArrowUp,
  Brain,
  Clock,
  File as FileIcon,
  FolderInput,
  History,
  Paperclip,
  Pencil,
  Square,
  Star,
  TerminalSquare,
  TriangleAlert,
  X,
} from "lucide-react";
import {
  chatApprove,
  chatClose,
  chatCompact,
  chatRewind,
  notify,
  chatResume,
  chatSend,
  chatStart,
  chatStop,
  chatStopTask,
  chatUpdate,
  cliModels,
  cliUsage,
  localModels,
  modelsList,
  normalizeConfig,
  onChatEvent,
  runtimeLoad,
  runtimeStop,
  useRuntime,
  settingsGet,
  SETTINGS_SAVED,
  type AgentTask,
  type AgentUsage,
  type Approval,
  type ChatAgent,
  type ChatConfig,
  type ChatEvent,
  type ChatState,
  type CliModel,
  type Decision,
  type ImageAttachment,
  type Provider,
  type Settings,
  settingsSet,
  type ToolStatus,
} from "../chatApi";
import type { Entry, Folder } from "../ipc";
import { shortcut } from "../keys";
import { folderFiles, fuzzyFilter } from "../files";
import { ModelPicker, type Catalog } from "./ModelPicker";
import {
  Lightbox,
  Thumbs,
  toolLabel,
  type ToolItem,
  type UiItem,
} from "./Message";
import {
  ComposerMenu,
  ContextMeter,
  UsageMeter,
  type MenuItem,
} from "./ComposerMenu";
import { imageFiles, toAttachment } from "./images";
import { Activity } from "./Activity";
import {
  ApprovalCard,
  isPlan,
  isQuestion,
  PlanCard,
  QuestionCard,
  questionsOf,
} from "./Prompt";
import { Transcript } from "./Transcript";
import { pageStart, startsTurn } from "./pages";
import { followTeam, helpersWorking, type TeamView } from "../teamView";
import { Team, useTeam } from "./Team";
import type { Choice } from "./teamPolicy";
import { handoff } from "../context";
import type { SessionNote } from "../sessions";
import { VoiceInput, type Phase } from "./Voice";
import "./chat.css";

export type ChatHandle = {
  insert: (text: string) => void;
  send: (text: string) => void;
  focus: () => void;
};

export const agentNames: Record<ChatAgent, string> = {
  local: "Local",
  claude: "Claude",
  codex: "Codex",
  agy: "Antigravity",
};

const AGENT_MENTIONS: {
  handle: string;
  agent: ChatAgent;
  label: string;
  detail: string;
}[] = [
  {
    handle: "antigravity",
    agent: "agy",
    label: "@antigravity",
    detail: "Route prompt to Antigravity",
  },
  {
    handle: "claude",
    agent: "claude",
    label: "@claude",
    detail: "Route prompt to Claude Code",
  },
  {
    handle: "codex",
    agent: "codex",
    label: "@codex",
    detail: "Route prompt to Codex",
  },
  {
    handle: "local",
    agent: "local",
    label: "@local",
    detail: "Route prompt to Local agent",
  },
];

function parseAgentRoute(
  text: string,
  current: ChatAgent,
): { target: ChatAgent; prompt: string } | null {
  const m = /^@(claude|antigravity|agy|codex|local)\s+([\s\S]+)$/i.exec(
    text.trim(),
  );
  if (!m) return null;
  const raw = m[1].toLowerCase();
  const target: ChatAgent =
    raw === "antigravity" || raw === "agy" ? "agy" : (raw as ChatAgent);
  const prompt = m[2].trim();
  if (!prompt || target === current) return null;
  return { target, prompt };
}

function formatStats(stats: {
  prompt?: number;
  completion?: number;
  ms: number;
}) {
  const tokens = (stats.prompt ?? 0) + (stats.completion ?? 0);
  const t = tokens >= 1000 ? `${(tokens / 1000).toFixed(1)}k` : String(tokens);
  const seconds =
    stats.ms >= 60_000
      ? `${Math.floor(stats.ms / 60_000)}m ${Math.round((stats.ms % 60_000) / 1000)}s`
      : `${(stats.ms / 1000).toFixed(1)}s`;
  return `${seconds}${tokens ? ` · ${t} tokens` : ""}`;
}

type Model = { items: UiItem[]; echo: string | null };
type Action =
  | { type: "event"; event: ChatEvent }
  | { type: "reset"; items: UiItem[] }
  | { type: "local_user"; text: string; images?: ImageAttachment[] }
  | { type: "local_notice"; level: "info" | "error"; text: string }
  | { type: "local_tool"; callId: string; status: ToolStatus }
  /** The message was not accepted: take it back out of the transcript. */
  | { type: "unsend"; text: string }
  | { type: "truncate"; at: number };

/** Index where the current turn starts (ids may repeat across turns). */
const turnStart = (items: UiItem[]) => {
  for (let i = items.length - 1; i >= 0; i--)
    if (startsTurn(items[i])) return i;
  return 0;
};
function patch(
  items: UiItem[],
  match: (item: UiItem) => boolean,
  update: (item: UiItem) => UiItem,
  create: () => UiItem,
) {
  let at = turnStart(items);
  while (at < items.length && !match(items[at])) at++;
  if (at === items.length) return [...items, create()];
  const next = items.slice();
  next[at] = update(items[at]);
  return next;
}
const isAssistant = (id: string) => (item: UiItem) =>
  item.type === "assistant" && item.id === id;
const isTool = (callId: string) => (item: UiItem) =>
  item.type === "tool" && item.callId === callId;

function reduce(state: Model, action: Action): Model {
  switch (action.type) {
    case "reset":
      return { items: action.items, echo: null };
    case "local_user":
      return {
        items: [
          ...state.items,
          { type: "user", text: action.text, images: action.images },
        ],
        echo: action.text,
      };
    case "local_notice":
      return {
        ...state,
        items: [
          ...state.items,
          {
            type: "notice",
            level: action.level,
            text: action.text,
            local: true,
          },
        ],
      };
    case "unsend": {
      for (let i = state.items.length - 1; i >= 0; i--) {
        const item = state.items[i];
        if (item.type === "user" && item.text === action.text)
          return {
            items: state.items.filter((_, j) => j !== i),
            echo: null,
          };
      }
      return { ...state, echo: null };
    }
    case "truncate":
      return { items: state.items.slice(0, action.at), echo: null };
    case "local_tool":
      return {
        ...state,
        items: state.items.map((item) =>
          item.type === "tool" && item.callId === action.callId
            ? { ...item, status: action.status }
            : item,
        ),
      };
  }
  const e = action.event;
  switch (e.type) {
    case "user":
      if (state.echo !== null && state.echo === e.text)
        return { ...state, echo: null };
      return {
        ...state,
        items: [
          ...state.items,
          { type: "user", text: e.text, images: e.images },
        ],
      };
    case "assistant_start":
      return {
        ...state,
        items: patch(
          state.items,
          isAssistant(e.id),
          (i) => ({ ...i, streaming: true }),
          () => ({
            type: "assistant",
            id: e.id,
            text: "",
            thinking: "",
            streaming: true,
          }),
        ),
      };
    case "delta":
    case "thinking": {
      const field = e.type === "delta" ? "text" : "thinking";
      return {
        ...state,
        items: patch(
          state.items,
          isAssistant(e.id),
          (i) =>
            i.type === "assistant"
              ? { ...i, [field]: (i[field] ?? "") + e.text, streaming: true }
              : i,
          () => ({
            type: "assistant",
            id: e.id,
            text: field === "text" ? e.text : "",
            thinking: field === "thinking" ? e.text : "",
            streaming: true,
          }),
        ),
      };
    }
    case "assistant_end":
      return {
        ...state,
        items: state.items.map((i) =>
          i.type === "assistant" && i.id === e.id
            ? { ...i, streaming: false }
            : i,
        ),
      };
    case "tool_call":
    case "approval": {
      const status: ToolStatus = e.type === "approval" ? "pending" : "running";
      return {
        ...state,
        items: patch(
          state.items,
          isTool(e.callId),
          // An answered question comes back with the answers in its args.
          (i) =>
            ({
              ...i,
              status,
              args: e.args,
              always: e.type === "approval" ? e.always : undefined,
            }) as UiItem,
          () => ({
            type: "tool",
            callId: e.callId,
            name: e.name,
            args: e.args,
            summary: e.summary,
            status,
            ...(e.parent ? { parent: e.parent } : {}),
            ...(e.type === "approval" && e.always ? { always: e.always } : {}),
          }),
        ),
      };
    }
    case "wake":
      return {
        ...state,
        items: [
          ...state.items,
          { type: "notice", level: "info", text: e.text, wake: true },
        ],
      };
    case "subagent_text":
      return {
        ...state,
        items: state.items.map((i) =>
          i.type === "tool" && i.callId === e.parent
            ? { ...i, subagentText: (i.subagentText ?? "") + e.text }
            : i,
        ),
      };
    case "tool_result": {
      // Background subagents report twice for one callId: a placeholder,
      // then the real result (possibly after a later turn started).
      const placeholder =
        (e.status === "ok" || e.status === "running") &&
        /running in the background/i.test(e.output);
      let at = -1;
      for (let i = state.items.length - 1; i >= 0; i--)
        if (isTool(e.callId)(state.items[i])) {
          at = i;
          break;
        }
      if (at >= 0) {
        const items = state.items.slice();
        items[at] = {
          ...items[at],
          status: e.status,
          output: e.output,
          background: placeholder,
        } as UiItem;
        return { ...state, items };
      }
      return {
        ...state,
        items: patch(
          state.items,
          isTool(e.callId),
          (i) => ({ ...i, status: e.status, output: e.output }) as UiItem,
          () => ({
            type: "tool",
            callId: e.callId,
            name: "tool",
            args: {},
            summary: "",
            status: e.status,
            output: e.output,
            background: placeholder,
            ...(e.parent ? { parent: e.parent } : {}),
          }),
        ),
      };
    }
    case "notice":
      return {
        ...state,
        items: [
          ...state.items,
          { type: "notice", level: e.level, text: e.text },
        ],
      };
    case "turn_end":
      return {
        echo: null,
        items: [
          ...state.items.map((i) =>
            i.type === "assistant" && i.streaming
              ? { ...i, streaming: false }
              : i,
          ),
          {
            type: "turn",
            stats: formatStats({
              prompt: e.promptTokens,
              completion: e.completionTokens,
              ms: e.ms,
            }),
            ms: e.ms,
          },
        ],
      };
    default:
      return state;
  }
}

const approvalLabels: Record<Approval, string> = {
  auto: "Auto-approve",
  "ask-writes": "Ask for writes",
  "ask-all": "Ask for everything",
};
/** Used when `cli_models` fails. */
const fallbackModels: Record<"claude" | "codex" | "agy", CliModel[]> = {
  claude: [
    { value: "", label: "Default", efforts: [] },
    { value: "opus", label: "Opus", efforts: [] },
    { value: "sonnet", label: "Sonnet", efforts: [] },
    { value: "haiku", label: "Haiku", efforts: [] },
  ],
  codex: [{ value: "", label: "Default", efforts: [] }],
  agy: [
    { value: "", label: "Default", efforts: [] },
    {
      value: "gemini-4-neon-medium",
      label: "Gemini 4 Neon (Medium)",
      efforts: [],
    },
    { value: "gemini-4-neon-high", label: "Gemini 4 Neon (High)", efforts: [] },
    {
      value: "claude-opus-5-5-high",
      label: "Claude Opus 5.5 (High)",
      efforts: [],
    },
  ],
};
/** One model list per CLI, shared by every tab (the backend caches too). */
const cliModelCache = new Map<
  "claude" | "codex" | "agy",
  Promise<CliModel[]>
>();
function loadCliModels(agent: "claude" | "codex" | "agy", refresh = false) {
  const cached = cliModelCache.get(agent);
  if (cached && !refresh) return cached;
  const next = cliModels({ agent, refresh }).catch(async () => {
    cliModelCache.delete(agent);
    if (agent === "claude") return fallbackModels.claude;
    // Codex: at least the plain model ids.
    try {
      const ids = await modelsList(agent);
      if (!ids.length) throw new Error("empty");
      return ids.map((value): CliModel => ({
        value,
        label: value ? value : "Default",
        efforts: [],
      }));
    } catch {
      return fallbackModels[agent];
    }
  });
  cliModelCache.set(agent, next);
  return next;
}
const REFRESH_MODELS = "__levity_refresh_models__";
const effortLabel = (effort: string) =>
  effort === "xhigh"
    ? "Extra high"
    : effort.charAt(0).toUpperCase() + effort.slice(1);
const elapsed = (ms: number) => {
  const s = Math.floor(ms / 1000);
  return s >= 60 ? `${Math.floor(s / 60)}m ${s % 60}s` : `${s}s`;
};

/** "Working…" plus an elapsed timer (from mount) and the latest status. */
function WorkingLine({ label, status }: { label: string; status: string }) {
  const [since] = useState(() => Date.now());
  const [now, setNow] = useState(since);
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, []);
  return (
    <div className="chat-working" role="status">
      <span className="shimmer">{label}</span>
      <span className="working-elapsed">
        {elapsed(Math.max(0, now - since))}
      </span>
      {status && (
        <span className="working-status" title={status}>
          {status}
        </span>
      )}
    </div>
  );
}
const claudeModes: [string, string][] = [
  ["manual", "Ask first"],
  ["acceptEdits", "Accept edits"],
  ["dontAsk", "Don't ask"],
  ["plan", "Plan mode"],
  ["auto", "Auto"],
  ["bypassPermissions", "Bypass permissions"],
];
const codexSandboxes: [string, string][] = [
  ["read-only", "Read only"],
  ["workspace-write", "Workspace write"],
  ["danger-full-access", "Full access"],
];

type Queued = {
  team?: Choice;
  id: number;
  text: string;
  images: ImageAttachment[];
};
type Command = {
  name: string;
  detail: string;
  /** Sent to the agent as plain text instead of run by Levity. */
  passThrough?: boolean;
};
const localCommands: Command[] = [
  { name: "clear", detail: "Start a new conversation in this tab" },
  { name: "compact", detail: "Summarize the conversation to free context" },
  { name: "model", detail: "Pick a model" },
  { name: "think", detail: "Toggle thinking" },
];
const claudeCommands: Command[] = [
  {
    name: "compact",
    detail: "Claude: compact the conversation",
    passThrough: true,
  },
  { name: "clear", detail: "Claude: clear its context", passThrough: true },
  {
    name: "review",
    detail: "Claude: review a pull request",
    passThrough: true,
  },
  { name: "init", detail: "Claude: write a CLAUDE.md", passThrough: true },
  { name: "model", detail: "Pick a model" },
];
const codexCommands: Command[] = [
  { name: "clear", detail: "Start a new conversation in this tab" },
  { name: "model", detail: "Pick a model" },
];
const agyCommands: Command[] = [
  { name: "clear", detail: "Start a new conversation in this tab" },
  {
    name: "compact",
    detail: "Antigravity: compact context",
    passThrough: true,
  },
  { name: "model", detail: "Pick a model" },
];
const commandsFor: Record<ChatAgent, Command[]> = {
  local: localCommands,
  claude: claudeCommands,
  codex: codexCommands,
  agy: agyCommands,
};

/** File-writing tool calls, by any agent. */
const writeTools =
  /^(edit|write|multiedit|edit_file|write_file|file_change|write_to_file|replace_file_content|multi_replace_file_content)$/i;
/** Workspace-relative paths this transcript wrote to successfully. */
export function touchedFiles(
  items: UiItem[],
  root?: string,
  writes?: Record<string, string[]>,
) {
  const out = new Set<string>();
  for (const item of items) {
    if (item.type !== "tool" || item.status !== "ok") continue;
    if (!writeTools.test(item.name)) continue;
    const a = (item.args ?? {}) as Record<string, unknown>;
    const raw = a.file_path ?? a.path ?? a.Path ?? a.TargetFile;
    if (typeof raw !== "string" || !raw) continue;
    let path = raw;
    if (root && path.startsWith(root + "/")) path = path.slice(root.length + 1);
    path = path.replace(/^\.\//, "");
    out.add(path);
    const replacement =
      a.new_string ??
      a.newString ??
      a.new_text ??
      a.ReplacementContent ??
      a.content;
    if (
      writes &&
      typeof replacement === "string" &&
      replacement.trim() &&
      replacement.length <= 100000
    ) {
      (writes[path] ??= []).push(replacement.replace(/\r\n/g, "\n"));
    }
  }
  return [...out].sort();
}

/** The @token or /command being typed at the caret, if any. */
function activeToken(text: string, caret: number) {
  const before = text.slice(0, caret);
  const mention = /(^|\s)@([^\s@]*)$/.exec(before);
  if (mention)
    return {
      kind: "mention" as const,
      query: mention[2],
      start: caret - mention[2].length - 1,
    };
  const line = before.slice(before.lastIndexOf("\n") + 1);
  const command = /^\/([\w-]*)$/.exec(line);
  if (command)
    return {
      kind: "command" as const,
      query: command[1],
      start: caret - command[1].length - 1,
    };
  return null;
}

/** A borderless select that reads as a toolbar chip. */
function ChipSelect({
  label,
  value,
  options,
  onChange,
  title,
  selectRef,
}: {
  label: string;
  value: string;
  options: ([string, string] | [string, string, string | undefined])[];
  onChange: (value: string) => void;
  title?: string;
  selectRef?: Ref<HTMLSelectElement>;
}) {
  const known = options.some(([v]) => v === value);
  const shown = options.find(([v]) => v === value)?.[1] ?? value;
  return (
    <span className="chip-select">
      <span className="chip-select-label" aria-hidden="true">
        {shown}
      </span>
      <select
        ref={selectRef}
        aria-label={label}
        title={title ?? label}
        value={value}
        onChange={(e) => onChange(e.target.value)}
      >
        {!known && <option value={value}>{value}</option>}
        {options.map(([v, text, hint]) => (
          <option key={v} value={v} title={hint}>
            {text}
          </option>
        ))}
      </select>
    </span>
  );
}

/** The latest `fn`, behind an identity that never changes. */
function useStable<A extends unknown[], R>(fn: (...args: A) => R) {
  const ref = useRef(fn);
  ref.current = fn;
  return useCallback((...args: A) => ref.current(...args), []);
}
/** Streamed text is applied at most this often (ms). */
const FLUSH_MS = 32;

// Restoring a workspace must not start every saved session. Once opened,
// keep the controller alive for approvals, queued messages and background work.
export function ChatPanel(props: ComponentProps<typeof LiveChat>) {
  const [opened, setOpened] = useState(props.visible || !props.resume);
  useLayoutEffect(() => {
    if (props.visible) setOpened(true);
  }, [props.visible]);
  return opened || props.visible ? <LiveChat {...props} /> : null;
}

const LiveChat = memo(function LiveChat({
  agent = "local",
  visible,
  folder,
  resume,
  draft,
  onDraft,
  onState,
  onTitle,
  onError,
  onHistory,
  onOpenSettings,
  onOpenTerminal,
  onMoveToProject,
  handleRef,
  tabTitle,
  onConversation,
  onTouched,
  onWrites,
  onHandoff,
  onTeam,
}: {
  /** Shown in desktop notifications. */
  tabTitle?: string;
  /** The saved conversation id of this tab (null after /clear). */
  onConversation?: (id: string | null) => void;
  /** Files this chat has written to, relative to the folder. */
  onTouched?: (paths: string[]) => void;
  onWrites?: (writes: Record<string, string[]>) => void;
  /** Helpers started, did something or finished; null once a new message begins. */
  onTeam?: (view: TeamView | null) => void;
  /** Forward a response or routed prompt to another agent tab in this project. */
  onHandoff?: (
    target: ChatAgent,
    prompt: string,
    mode: "insert" | "send",
  ) => void;
  agent?: ChatAgent;
  visible: boolean;
  folder: Folder | null;
  resume?: string;
  /** The unsent message to start with. */
  draft?: string;
  onDraft?: (text: string) => void;
  onState: (state: ChatState, note?: SessionNote) => void;
  onTitle?: (title: string) => void;
  onError: (error: string) => void;
  onHistory: () => void;
  onOpenSettings: () => void;
  onOpenTerminal?: () => void;
  onMoveToProject?: () => void;
  handleRef: Ref<ChatHandle>;
}) {
  const [model, dispatch] = useReducer(reduce, { items: [], echo: null });
  const [state, setState] = useState<ChatState>("idle");
  const [settings, setSettings] = useState<Settings | null>(null);
  const [config, setConfig] = useState<ChatConfig | null>(null);
  const [catalog, setCatalog] = useState<Catalog>({
    locals: null,
    localsError: "",
    others: {},
  });
  const runtime = useRuntime();
  const [modelsLoading, setModelsLoading] = useState(false);
  const [input, setInput] = useState(draft ?? "");
  useEffect(() => onDraft?.(input), [input, onDraft]);
  const [images, setImages] = useState<ImageAttachment[]>([]);
  const [dragging, setDragging] = useState(false);
  const [lightbox, setLightbox] = useState<ImageAttachment | null>(null);
  const [loadError, setLoadError] = useState("");
  const composerBox = useRef<HTMLFormElement>(null);
  const [atBottom, setAtBottom] = useState(true);
  const session = useRef<string | null>(null);
  const starting = useRef<Promise<string> | null>(null);
  const configRef = useRef<ChatConfig | null>(null);
  configRef.current = config;
  const stick = useRef(true);
  const scroller = useRef<HTMLDivElement>(null);
  const [historyFrom, setHistoryFrom] = useState<number | null>(null);
  const prepend = useRef<number | null>(null);
  const scrollTop = useRef(0);
  const composer = useRef<HTMLTextAreaElement>(null);
  const filePicker = useRef<HTMLInputElement>(null);
  const callbacks = useRef({
    onState,
    onTitle,
    onError,
    onConversation,
    onTeam,
    tabTitle,
  });
  callbacks.current = {
    onState,
    onTitle,
    onError,
    onConversation,
    onTeam,
    tabTitle,
  };
  const teamView = useRef<TeamView | null>(null);
  const [helping, setHelping] = useState(0);
  const [tasks, setTasks] = useState<AgentTask[]>([]);
  const [reveal, setReveal] = useState<{ callId: string; n: number } | null>(
    null,
  );
  /** Prompts handed over by the shell before this panel could send. */
  const early = useRef<string[]>([]);
  /** The permission mode to go back to after a plan. */
  const beforePlan = useRef("");
  const [queue, setQueue] = useState<Queued[]>([]);
  const queueId = useRef(0);
  const [context, setContext] = useState<{
    tokens: number;
    limit?: number;
  } | null>(null);
  const [caret, setCaret] = useState(0);
  const [menuClosed, setMenuClosed] = useState(false);
  const [menuIndex, setMenuIndex] = useState(0);
  const [files, setFiles] = useState<Entry[] | null>(null);
  const [editing, setEditing] = useState<number | null>(null);
  const [modelRequest, setModelRequest] = useState(0);
  const chipModel = useRef<HTMLSelectElement>(null);
  /** A short preview for notifications and the session list. */
  const answer = useRef("");
  const woke = useRef(false);
  /** Latest `status` event text of the running turn. */
  const [status, setStatus] = useState("");
  const [cliList, setCliList] = useState<CliModel[] | null>(null);
  const [cliLoading, setCliLoading] = useState(false);
  const [usage, setUsage] = useState<AgentUsage | null>(null);
  const [usageLoading, setUsageLoading] = useState(false);
  // The agent of a resumed conversation wins over the tab's.
  const kind: ChatAgent = config?.agent ?? agent;
  const isLocal = kind === "local";
  // A plain chat with a local model has no tools to ask anyone with.
  const canLead = !isLocal || config?.tools === true;
  const team = useTeam(canLead ? folder?.path : undefined, settings, kind);
  const kindRef = useRef<ChatAgent>(kind);
  kindRef.current = kind;

  const loadUsage = useCallback((target: ChatAgent, refresh = false) => {
    if (target === "local") return;
    setUsageLoading(true);
    void cliUsage({ agent: target, refresh })
      .then((u) => setUsage(u))
      .catch(() => {})
      .finally(() => setUsageLoading(false));
  }, []);

  useEffect(() => {
    if (kind === "local") {
      setUsage(null);
      return;
    }
    loadUsage(kind, false);
  }, [kind, loadUsage]);

  const notice = useCallback(
    (level: "info" | "error", text: string) =>
      dispatch({ type: "local_notice", level, text }),
    [],
  );

  // Settings + (optionally) resumed conversation.
  useEffect(() => {
    let alive = true;
    const load = async () => {
      const s = await settingsGet();
      if (!alive) return;
      setSettings(s);
      setConfig((current) => {
        if (current) {
          if (current.agent !== "local") return current;
          return s.providers.some((p) => p.id === current.provider)
            ? current
            : { ...current, provider: s.defaultProvider, model: "" };
        }
        return agent === "local"
          ? {
              provider: s.defaultProvider || s.providers[0]?.id || "",
              model: s.defaultModel,
              tools: Boolean(folder),
              approval: s.approval,
              agent,
              think: false,
            }
          : {
              provider: agent,
              model:
                agent === "claude"
                  ? (s.claudeDefaultModel ?? "")
                  : agent === "codex"
                    ? (s.codexDefaultModel ?? "")
                    : (s.agyDefaultModel ?? ""),
              tools: true,
              approval: s.approval,
              agent,
              think: false,
              effort: "",
              ...(agent === "claude"
                ? { permissionMode: s.claudePermissionMode }
                : agent === "agy"
                  ? {
                      permissionMode:
                        (s.agyAutoApprove ?? true) ? "auto" : "manual",
                    }
                  : { sandbox: s.codexSandbox }),
            };
      });
    };
    void (async () => {
      try {
        if (resume) {
          const conversation = await chatResume(resume);
          const loaded = normalizeConfig(conversation.config, agent);
          const id = conversation.id;
          if (!alive) {
            void chatClose(id).catch(() => {});
            return;
          }
          session.current = id;
          callbacks.current.onConversation?.(id);
          setConfig(loaded);
          dispatch({ type: "reset", items: conversation.items });
          callbacks.current.onTitle?.(conversation.title);
        }
        await load();
      } catch (e) {
        if (alive) setLoadError(String(e instanceof Error ? e.message : e));
      }
    })();
    const reload = () => void load().catch(() => {});
    const syncSettings = (event: StorageEvent) => {
      if (event.key === SETTINGS_SAVED) reload();
    };
    window.addEventListener("storage", syncSettings);
    window.addEventListener(SETTINGS_SAVED, reload);
    return () => {
      alive = false;
      window.removeEventListener("storage", syncSettings);
      window.removeEventListener(SETTINGS_SAVED, reload);
    };
  }, []);

  // Live events.
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    // Tokens arrive much faster than the screen refreshes: collect them, and
    // apply everything collected before any other event so order is kept.
    let deltas: Extract<ChatEvent, { type: "delta" | "thinking" }>[] = [];
    let timer: number | undefined;
    const flush = () => {
      window.clearTimeout(timer);
      timer = undefined;
      const ready = deltas;
      deltas = [];
      for (const event of ready) dispatch({ type: "event", event });
    };
    void onChatEvent(({ session: id, event }) => {
      if (id !== session.current) return;
      const view = followTeam(teamView.current, id, event);
      if (view !== teamView.current) {
        teamView.current = view;
        setHelping(helpersWorking(view));
        callbacks.current.onTeam?.(view);
      }
      if (event.type === "team") return;
      if (event.type === "title") {
        callbacks.current.onTitle?.(event.title);
        return;
      }
      if (event.type === "tasks") {
        setTasks(event.tasks);
        return;
      }
      if (event.type === "mode") {
        const current = configRef.current;
        if (current) {
          configRef.current = { ...current, permissionMode: event.mode };
          setConfig(configRef.current);
        }
        return;
      }
      if (event.type === "status") {
        setStatus(event.text);
        return;
      }
      if (event.type === "usage_limit") {
        setUsage(event.usage);
        return;
      }
      if (
        event.type === "delta" ||
        event.type === "thinking" ||
        event.type === "tool_call" ||
        event.type === "assistant_start" ||
        event.type === "turn_end"
      )
        setStatus("");
      if (event.type === "delta" || event.type === "thinking") {
        const last = deltas[deltas.length - 1];
        if (last?.type === event.type && last.id === event.id)
          deltas[deltas.length - 1] = { ...last, text: last.text + event.text };
        else deltas.push(event);
        timer ??= window.setTimeout(flush, FLUSH_MS);
      } else {
        flush();
        dispatch({ type: "event", event });
      }
      if (event.type === "state") setState(event.state);
      if (event.type === "assistant_start") answer.current = "";
      if (event.type === "wake") {
        answer.current = "";
        woke.current = true;
      }
      if (event.type === "delta" && answer.current.length < 512)
        answer.current = (answer.current + event.text).slice(0, 512);
      const away = () => !document.hasFocus();
      const title = () => callbacks.current.tabTitle || "Levity";
      if (event.type === "approval" && away())
        void notify(
          title(),
          (event.name === "AskUserQuestion"
            ? `Question: ${event.summary}`
            : event.name === "ExitPlanMode"
              ? "A plan is ready for review"
              : `Needs approval: ${toolLabel(event.name)}${event.summary ? ` ${event.summary}` : ""}`
          ).slice(0, 120),
        ).catch(() => {});
      if (event.type === "turn_end") {
        setState((s) => (s === "working" || s === "waiting" ? "idle" : s));
        if (event.contextTokens !== undefined)
          setContext({
            tokens: event.contextTokens,
            limit: event.contextLimit,
          });
        if (kindRef.current === "codex" || kindRef.current === "agy") {
          loadUsage(kindRef.current, true);
        }
        if (away()) {
          const text = answer.current.replace(/\s+/g, " ").trim();
          // The agent started by itself and has nothing to say.
          if (text || !woke.current)
            void notify(
              title(),
              text
                ? text.length > 80
                  ? `${text.slice(0, 79)}…`
                  : text
                : "Done",
            ).catch(() => {});
        }
        woke.current = false;
      }
    })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      window.clearTimeout(timer);
      unlisten?.();
    };
  }, []);

  // Idle, but agents still work: tabs and close dialogs must know.
  const agentsRunning = tasks.some((t) => t.status === "running");
  const shownState: ChatState =
    state === "idle" && agentsRunning ? "background" : state;

  // Close the session when the panel goes away; the conversation stays saved.
  useEffect(
    () => () => {
      if (session.current) void chatClose(session.current).catch(() => {});
    },
    [],
  );

  const provider = isLocal
    ? settings?.providers.find((p) => p.id === config?.provider)
    : undefined;
  const managed = provider?.kind === "managed";
  const providers = settings?.providers;
  const loadModels = useCallback(() => {
    if (!providers) return;
    if (!isLocal) return;
    setModelsLoading(true);
    const locals = localModels().then(
      (list) => ({ list, error: "" }),
      (e) => ({
        list: [] as Awaited<ReturnType<typeof localModels>>,
        error: String(e instanceof Error ? e.message : e),
      }),
    );
    const others = Promise.all(
      providers
        .filter((p) => p.kind !== "managed")
        .map((p) =>
          modelsList(p.id).then(
            (models) => [p.id, { models }] as const,
            (e) =>
              [
                p.id,
                {
                  models: [] as string[],
                  error: String(e instanceof Error ? e.message : e),
                },
              ] as const,
          ),
        ),
    );
    void Promise.all([locals, others]).then(([l, o]) => {
      setCatalog({
        locals: l.list,
        localsError: l.error,
        others: Object.fromEntries(o),
      });
      setModelsLoading(false);
    });
  }, [providers, isLocal, kind]);
  useEffect(() => loadModels(), [loadModels]);
  const loadCli = useCallback(
    (refresh = false) => {
      if (kind === "local") return;
      setCliLoading(true);
      void loadCliModels(kind, refresh).then((list) => {
        setCliList(list);
        setCliLoading(false);
      });
    },
    [kind],
  );
  useEffect(() => loadCli(), [loadCli]);
  const models = !isLocal
    ? []
    : managed
      ? (catalog.locals ?? []).map((m) => m.path)
      : (catalog.others[config?.provider ?? ""]?.models ?? []);
  const modelsError = !isLocal
    ? ""
    : managed
      ? catalog.localsError
      : (catalog.others[config?.provider ?? ""]?.error ?? "");
  const localModel = managed
    ? catalog.locals?.find((m) => m.path === config?.model)
    : undefined;
  const visionWarning =
    localModel && localModel.vision === false
      ? `${localModel.name} can't see images (no mmproj projector next to it). Pick a vision model to send images.`
      : undefined;

  const updateConfig = useCallback(
    (change: Partial<ChatConfig>) => {
      const current = configRef.current;
      if (!current) return;
      const next = { ...current, ...change };
      configRef.current = next;
      setConfig(next);
      if (session.current)
        void chatUpdate(session.current, next).catch((e) =>
          notice("error", String(e)),
        );
    },
    [notice],
  );
  const cliOptions = cliList ?? (kind === "local" ? [] : fallbackModels[kind]);
  const selectedCli = cliOptions.find((m) => m.value === (config?.model ?? ""));
  const efforts = selectedCli?.efforts ?? [];
  // Drop an effort the chosen model doesn't support (once the list is known).
  useEffect(() => {
    if (!cliList || !selectedCli || !config?.effort) return;
    if (!efforts.includes(config.effort)) updateConfig({ effort: "" });
  }, [cliList, config?.model, config?.effort]);
  // Pick a model when none is chosen yet. Selecting does not load anything.
  useEffect(() => {
    if (isLocal && config && !config.model && models.length)
      updateConfig({
        model:
          managed && runtime.model && models.includes(runtime.model)
            ? runtime.model
            : models[0],
      });
  }, [models, config?.model]);

  const saveSettings = async (change: Partial<Settings>) => {
    try {
      const next = { ...(await settingsGet()), ...change };
      await settingsSet(next);
      setSettings(next);
      window.dispatchEvent(new Event(SETTINGS_SAVED));
      return next;
    } catch (e) {
      notice("error", String(e instanceof Error ? e.message : e));
      return null;
    }
  };

  const savedCliDefault =
    kind === "claude"
      ? (settings?.claudeDefaultModel ?? "")
      : kind === "codex"
        ? (settings?.codexDefaultModel ?? "")
        : kind === "agy"
          ? (settings?.agyDefaultModel ?? "")
          : "";

  const setAsDefaultCliModel = async (modelValue: string) => {
    if (kind === "claude")
      await saveSettings({ claudeDefaultModel: modelValue });
    else if (kind === "codex")
      await saveSettings({ codexDefaultModel: modelValue });
    else if (kind === "agy")
      await saveSettings({ agyDefaultModel: modelValue });
  };

  const pickModel = async (target: Provider, model: string) => {
    updateConfig({ provider: target.id, model });
    if (target.kind === "managed")
      void runtimeLoad(model).catch((e) =>
        notice("error", String(e instanceof Error ? e.message : e)),
      );
    // Remember the choice so new tabs start with it.
    await saveSettings({ defaultProvider: target.id, defaultModel: model });
  };

  const ensureSession = async () => {
    if (session.current) return session.current;
    if (!starting.current)
      starting.current = chatStart(configRef.current!).then((id) => {
        session.current = id;
        callbacks.current.onConversation?.(id);
        return id;
      });
    try {
      return await starting.current;
    } finally {
      starting.current = null;
    }
  };

  const busy = state === "working" || state === "waiting";
  useEffect(() => {
    if (!busy) setStatus("");
  }, [busy]);
  const send = async (
    raw: string,
    attached: ImageAttachment[] = [],
    choice?: Choice,
  ) => {
    const text = raw.trim();
    const current = configRef.current;
    if ((!text && !attached.length) || !current) return;
    if (current.agent === "local" && !current.model) {
      notice(
        "error",
        modelsError
          ? "No model available. Start your model server first (see above)."
          : managed
            ? "No model found. Put a .gguf file in ~/models or add a folder in Settings."
            : "Pick a model first.",
      );
      return;
    }
    dispatch({
      type: "local_user",
      text,
      images: attached.length ? attached : undefined,
    });
    const plan = choice ?? team.take();
    stick.current = true;
    setHistoryFrom(null);
    setState("working");
    try {
      const id = await ensureSession();
      await chatSend(
        id,
        text,
        attached,
        folder?.path ?? "",
        plan && team.restrict(plan),
      );
    } catch (e) {
      const message = String(e instanceof Error ? e.message : e);
      if (/still working/i.test(message)) {
        // The agent woke up by itself a moment earlier: send it afterwards.
        dispatch({ type: "unsend", text });
        enqueueRef.current(text, attached, true, plan);
        return;
      }
      setState("error");
      notice("error", message);
    }
  };
  const sendRef = useRef(send);
  sendRef.current = send;
  const busyRef = useRef(busy);
  busyRef.current = busy;

  const focus = () => requestAnimationFrame(() => composer.current?.focus());
  useImperativeHandle(
    handleRef,
    () => ({
      insert: (text) => {
        setInput((prev) =>
          prev && !/\s$/.test(prev) ? `${prev} ${text}` : prev + text,
        );
        focus();
      },
      send: (text) => {
        if (!configRef.current) early.current.push(text);
        else if (busyRef.current) enqueueRef.current(text, []);
        else void sendRef.current(text);
      },
      focus,
    }),
    [],
  );

  const attach = async (files: File[]) => {
    if (!files.length) return;
    const results = await Promise.allSettled(files.map(toAttachment));
    const ok = results.flatMap((r) =>
      r.status === "fulfilled" ? [r.value] : [],
    );
    if (ok.length) setImages((prev) => [...prev, ...ok].slice(0, 12));
    for (const r of results)
      if (r.status === "rejected")
        notice(
          "error",
          String(r.reason instanceof Error ? r.reason.message : r.reason),
        );
    focus();
  };

  const stop = () => {
    if (session.current) void chatStop(session.current).catch(() => {});
  };
  // Prompts that arrived before the settings were loaded.
  const configured = config !== null;
  useEffect(() => {
    if (!configured || !early.current.length) return;
    const [first, ...rest] = early.current;
    early.current = [];
    void sendRef.current(first);
    rest.forEach((text) => enqueueRef.current(text, []));
  }, [configured]);

  const decide = useCallback((callId: string, decision: Decision) => {
    if (!session.current) return;
    dispatch({
      type: "local_tool",
      callId,
      status: decision.allow ? "running" : "denied",
    });
    void chatApprove(session.current, callId, decision).catch((e) =>
      notice("error", String(e)),
    );
  }, []);
  const stopTask = useCallback((id: string) => {
    if (!session.current) return;
    void chatStopTask(session.current, id).catch((e) =>
      notice("error", String(e instanceof Error ? e.message : e)),
    );
  }, []);
  /** Scroll to an agent's row, opening whatever hides it. */
  const showCall = useCallback(
    (callId: string) => {
      stick.current = false;
      const at = model.items.findIndex(
        (i) => i.type === "tool" && i.callId === callId,
      );
      if (at >= 0)
        setHistoryFrom((prev) =>
          Math.min(
            prev ?? pageStart(model.items),
            pageStart(model.items, at + 1),
          ),
        );
      setReveal((r) => ({ callId, n: (r?.n ?? 0) + 1 }));
    },
    [model.items],
  );
  useEffect(() => {
    if (!reveal) return;
    const row = scroller.current?.querySelector(
      `[data-call="${CSS.escape(reveal.callId)}"]`,
    );
    row?.scrollIntoView({ block: "center" });
  }, [reveal]);

  // Message queue: Enter while working queues; sent one by one when idle.
  const enqueue = (
    text: string,
    attached: ImageAttachment[],
    first = false,
    choice?: Choice,
  ) => {
    if (!text.trim() && !attached.length) return;
    const item = {
      id: ++queueId.current,
      text,
      images: attached,
      team: choice ?? team.take(),
    };
    setQueue((q) => (first ? [item, ...q] : [...q, item]));
  };
  const enqueueRef = useRef(enqueue);
  enqueueRef.current = enqueue;
  useEffect(() => {
    if (state !== "idle" || !queue.length) return;
    const [next, ...rest] = queue;
    setQueue(rest);
    void send(next.text, next.images, next.team);
  }, [state, queue]);

  /** Index of a UI item in the saved transcript (skips UI-only rows). */
  const savedIndex = (at: number) =>
    model.items.slice(0, at).filter((i) => i.type !== "turn" && !i.local)
      .length;
  const lastUser = (() => {
    for (let i = model.items.length - 1; i >= 0; i--)
      if (model.items[i].type === "user") return i;
    return -1;
  })();
  /** Drop the transcript from the user message at `at` on, then send. */
  const resend = async (
    at: number,
    text: string,
    attached: ImageAttachment[],
  ) => {
    const id = session.current;
    if (!id) return;
    try {
      await chatRewind(id, savedIndex(at));
    } catch (e) {
      notice("error", String(e instanceof Error ? e.message : e));
      return;
    }
    dispatch({ type: "truncate", at });
    await send(text, attached);
  };
  const canRewind = isLocal && !busy && Boolean(session.current);
  const startEdit = () => {
    const item = model.items[lastUser];
    if (item?.type !== "user") return;
    setEditing(lastUser);
    setInput(item.text);
    setImages(item.images ?? []);
    focus();
  };
  const retry = () => {
    const item = model.items[lastUser];
    if (item?.type !== "user") return;
    void resend(lastUser, item.text, item.images ?? []);
  };

  const compact = async () => {
    if (!session.current) {
      notice("info", "Nothing to compact yet.");
      return;
    }
    try {
      await chatCompact(session.current, folder?.path ?? "");
    } catch (e) {
      notice("error", String(e instanceof Error ? e.message : e));
    }
  };
  /** /clear: a fresh conversation in this tab. */
  const clearConversation = () => {
    if (busy) stop();
    if (session.current) void chatClose(session.current).catch(() => {});
    session.current = null;
    dispatch({ type: "reset", items: [] });
    setTasks([]);
    setReveal(null);
    setHistoryFrom(null);
    stick.current = true;
    setQueue([]);
    setContext(null);
    setEditing(null);
    setState("idle");
    callbacks.current.onConversation?.(null);
    callbacks.current.onTitle?.("");
  };
  const openModelPicker = () => {
    if (isLocal) {
      setModelRequest((n) => n + 1);
      return;
    }
    const select = chipModel.current as
      (HTMLSelectElement & { showPicker?: () => void }) | null;
    select?.focus();
    try {
      select?.showPicker?.();
    } catch {
      /* not supported here; focus is enough */
    }
  };

  // @-file, @-agent (at start of composer) and /command autocomplete.
  const token = menuClosed ? null : activeToken(input, caret);
  const mentionOpen = token?.kind === "mention" && Boolean(folder);
  const agentMentionOpen =
    token?.kind === "mention" && token.start === 0 && Boolean(onHandoff);
  useEffect(() => {
    if (!mentionOpen || !folder) {
      setFiles(null);
      return;
    }
    let alive = true;
    folderFiles(folder.path).then(
      (list) => alive && setFiles(list),
      () => alive && setFiles([]),
    );
    return () => {
      alive = false;
    };
  }, [mentionOpen, folder?.path]);
  const commands = commandsFor[kind];
  const menu: { title: string; empty: string; items: MenuItem[] } | null =
    !token
      ? null
      : token.kind === "mention"
        ? mentionOpen || agentMentionOpen
          ? (() => {
              const q = token.query.toLowerCase();
              const agentItems: MenuItem[] = agentMentionOpen
                ? AGENT_MENTIONS.filter(
                    (a) =>
                      a.agent !== kind &&
                      (a.handle.startsWith(q) ||
                        (a.agent === "agy" && "agy".startsWith(q))),
                  ).map((a) => ({
                    key: a.handle,
                    label: a.label,
                    detail: a.detail,
                    icon: <span className={`agent-dot ${a.agent}`} />,
                  }))
                : [];
              const fileItems: MenuItem[] = mentionOpen
                ? fuzzyFilter(files ?? [], token.query, (f) => f.path).map(
                    (f) => ({
                      key: f.path,
                      label: f.name,
                      detail: f.path.includes("/")
                        ? f.path.slice(0, f.path.lastIndexOf("/"))
                        : undefined,
                      icon: <FileIcon size={13} />,
                    }),
                  )
                : [];
              const combined = [...agentItems, ...fileItems];
              if (!mentionOpen && combined.length === 0) return null;
              return {
                title:
                  agentItems.length && !fileItems.length ? "Agents" : "Files",
                empty: files ? "No matching files" : "Loading files…",
                items: combined,
              };
            })()
          : null
        : (() => {
            const items = commands
              .filter((c) => c.name.startsWith(token.query.toLowerCase()))
              .map((c) => ({
                key: c.name,
                label: `/${c.name}`,
                detail: c.detail,
              }));
            return items.length
              ? { title: "Commands", empty: "", items }
              : null;
          })();
  const menuKey = token ? `${token.kind}:${token.query}` : "";
  useEffect(() => setMenuIndex(0), [menuKey]);
  const replaceToken = (text: string) => {
    if (!token) return;
    const next = input.slice(0, token.start) + text + input.slice(caret);
    const at = token.start + text.length;
    setInput(next);
    setCaret(at);
    requestAnimationFrame(() => {
      // A fast typist may have already continued past the completed token.
      if (composer.current?.value !== next) return;
      composer.current.focus();
      composer.current.setSelectionRange(at, at);
    });
  };
  const [voicePhase, setVoicePhase] = useState<Phase>("idle");
  const dictate = (text: string) => {
    setInput(text);
    setMenuClosed(true);
  };
  const pick = (item: MenuItem, complete = false) => {
    if (!token) return;
    if (token.kind === "mention") {
      replaceToken(`@${item.key} `);
      return;
    }
    const command = commands.find((c) => c.name === item.key);
    if (!command) return;
    if (complete) {
      replaceToken(`/${command.name} `);
      return;
    }
    if (command.passThrough) {
      const rest = (input.slice(0, token.start) + input.slice(caret)).trim();
      if (rest) {
        replaceToken(`/${command.name} `);
        return;
      }
      setInput("");
      if (busy) enqueue(`/${command.name}`, []);
      else void send(`/${command.name}`);
      return;
    }
    replaceToken("");
    if (command.name === "clear") clearConversation();
    if (command.name === "compact") void compact();
    if (command.name === "model") openModelPicker();
    if (command.name === "think" && config)
      updateConfig({ think: !config.think });
  };

  /** Composer submit: route `@agent <prompt>`, send, queue while working, or resend an edit. */
  const submit = (now = false) => {
    if (!canSend) return;
    const text = input;
    const attached = images;
    // While Claude waits for an answer, what the user types is the answer.
    if (asking && !now && !attached.length && text.trim()) {
      setInput("");
      const questions = questionsOf(asking);
      decide(
        asking.callId,
        isQuestion(asking) && questions.length === 1
          ? { allow: true, answers: { [questions[0].question]: text.trim() } }
          : { allow: false, message: `They replied: ${text.trim()}` },
      );
      return;
    }
    if (editing === null && attached.length === 0 && onHandoff) {
      const routed = parseAgentRoute(text, kind);
      if (routed) {
        setInput("");
        onHandoff(routed.target, routed.prompt, "send");
        return;
      }
    }
    setInput("");
    setImages([]);
    if (editing !== null && !busy) {
      const at = editing;
      setEditing(null);
      void resend(at, text, attached);
      return;
    }
    if (busy) {
      enqueue(text, attached, now);
      if (now) stop();
      return;
    }
    void send(text, attached);
  };

  // Tool calls, with an identity that only changes when one of them does (not
  // with every streamed word).
  const toolsRef = useRef<ToolItem[]>([]);
  const tools = useMemo(() => {
    const next = model.items.filter((i): i is ToolItem => i.type === "tool");
    const last = toolsRef.current;
    if (next.length !== last.length || next.some((t, i) => t !== last[i]))
      toolsRef.current = next;
    return toolsRef.current;
  }, [model.items]);
  // Files this chat wrote to, for the Changes panel.
  const { touched, writes } = useMemo(() => {
    const writes: Record<string, string[]> = Object.create(null);
    const touched = touchedFiles(tools, folder?.path, writes).join("\n");
    return { touched, writes };
  }, [tools, folder?.path]);
  useEffect(() => {
    onWrites?.(writes);
  }, [writes, onWrites]);
  const onTouchedRef = useRef(onTouched);
  onTouchedRef.current = onTouched;
  useEffect(() => {
    if (!resume || session.current)
      onTouchedRef.current?.(touched ? touched.split("\n") : []);
  }, [touched, resume, configured]);

  // What Claude waits for: a question or plan docks above the composer. So does
  // an approval inside a background agent, whose row may be far up the chat.
  const backgroundCalls = new Set(
    tasks.flatMap((t) => (t.background && t.callId ? [t.callId] : [])),
  );
  const pending = tools.filter((t) => t.status === "pending");
  const asking = pending.find((t) => isQuestion(t) || isPlan(t));
  const agentAsks = asking
    ? undefined
    : pending.find((t) => t.parent && backgroundCalls.has(t.parent));
  // For the session list: what it asks for, or the end of its answer.
  const wants = asking ?? pending[0];
  const wantsKind = !wants
    ? undefined
    : isPlan(wants)
      ? "plan"
      : isQuestion(wants)
        ? "question"
        : "approval";
  const wantsText = !wants
    ? ""
    : wantsKind === "approval"
      ? `${toolLabel(wants.name)} ${wants.summary}`.trim()
      : wants.summary;
  useEffect(() => {
    const said = answer.current.replace(/[*_`#>]/g, "").replace(/\s+/g, " ");
    callbacks.current.onState(
      shownState,
      shownState === "waiting"
        ? wantsKind && { kind: wantsKind, text: wantsText }
        : shownState === "idle" && said.trim()
          ? { kind: "answer", text: said.trim().slice(0, 160) }
          : undefined,
    );
  }, [shownState, wantsKind, wantsText]);
  const mode = config?.permissionMode ?? "";
  if (mode && mode !== "plan") beforePlan.current = mode;
  const modeAfterPlan = beforePlan.current || "auto";

  const editLast = useStable(startEdit);
  const retryLast = useStable(retry);
  const handoffMessage = useStable((target: ChatAgent, text: string) => {
    if (!onHandoff) return;
    onHandoff(target, handoff(agentNames[kind], text, touched || ""), "send");
  });

  // Auto-grow composer.
  useEffect(() => {
    const el = composer.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 260)}px`;
  }, [input]);
  useEffect(() => {
    if (visible) focus();
  }, [visible]);

  // Keep earlier pages while reading. Even a pending approval in an old
  // background task must be reachable, along with its parent tool.
  let start = Math.min(historyFrom ?? Infinity, pageStart(model.items));
  if (start && pending.length) {
    const requests = new Set(pending.map((t) => t.parent ?? t.callId));
    const at = model.items.findIndex(
      (i) =>
        i.type === "tool" && (i.status === "pending" || requests.has(i.callId)),
    );
    if (at >= 0 && at < start) start = pageStart(model.items, at + 1);
  }
  const earlier = () => {
    const el = scroller.current!;
    stick.current = false;
    prepend.current = el.scrollHeight - el.scrollTop;
    setHistoryFrom(pageStart(model.items, start));
  };
  // Leave the controller and composer mounted in hidden tabs. Restore the
  // reading position before paint when the transcript comes back.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el || !visible) return;
    if (prepend.current !== null) {
      el.scrollTop = el.scrollHeight - prepend.current;
      prepend.current = null;
    } else if (stick.current) {
      el.scrollTop = model.items.length ? el.scrollHeight : 0;
    } else el.scrollTop = scrollTop.current;
  }, [model.items, visible, busy, start]);
  const onScroll = () => {
    const el = scroller.current;
    if (!el || !visible) return;
    scrollTop.current = el.scrollTop;
    const near = el.scrollHeight - el.scrollTop - el.clientHeight < 60;
    if (!near && stick.current) setHistoryFrom(start);
    stick.current = near;
    setAtBottom(near);
  };

  const serverHint = (() => {
    if (!isLocal || modelsLoading) return null;
    if (managed) {
      if (catalog.locals === null || catalog.locals.length) return null;
      return (
        <>
          {catalog.localsError ? `${catalog.localsError} ` : ""}No models found
          in{" "}
          {settings?.modelDirs.map((d, i) => (
            <span key={d}>
              {i ? ", " : ""}
              <code>{d}</code>
            </span>
          ))}
          . Put a <code>.gguf</code> file in <code>~/models</code> or add a
          folder in{" "}
          <button type="button" className="link" onClick={onOpenSettings}>
            Settings
          </button>
          .
        </>
      );
    }
    if (!provider) return null;
    if (!modelsError && models.length) return null;
    if (modelsError) {
      return provider.kind === "ollama" ? (
        <>
          Can&apos;t reach Ollama at <code>{provider.baseUrl}</code>. Start it
          with <code>ollama serve</code>, then pull a model:{" "}
          <code>ollama pull qwen3-coder</code>.
        </>
      ) : (
        <>
          Can&apos;t reach {provider.name} at <code>{provider.baseUrl}</code>.
          Start the server and load a model, or check the base URL and API key
          in Settings.
        </>
      );
    }
    return provider.kind === "ollama" ? (
      <>
        No models installed. Run <code>ollama pull qwen3-coder</code>.
      </>
    ) : (
      <>The server returned no models. Load one in {provider.name}.</>
    );
  })();

  const title =
    kind === "claude"
      ? "Claude Code"
      : kind === "codex"
        ? "Codex"
        : kind === "agy"
          ? "Antigravity"
          : config?.tools === false
            ? "Local chat"
            : "Local agent";
  const empty = model.items.length === 0;
  const canSend =
    voicePhase === "idle" && Boolean(config) && (input.trim() || images.length);
  const working =
    state === "waiting"
      ? asking
        ? isPlan(asking)
          ? "Waiting for your decision on the plan"
          : "Waiting for your answer"
        : "Waiting for approval"
      : managed && runtime.state === "loading"
        ? "Loading model…"
        : "Working…";

  return (
    <div
      className={`chat-panel ${dragging ? "dragging" : ""}`}
      onKeyDown={(e) => {
        if (e.key === "Escape" && busy) {
          e.stopPropagation();
          stop();
        }
      }}
      onDragOver={(e) => {
        if (!Array.from(e.dataTransfer.types).includes("Files")) return;
        e.preventDefault();
        e.dataTransfer.dropEffect = "copy";
        if (!dragging) setDragging(true);
      }}
      onDragLeave={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null))
          setDragging(false);
      }}
      onDrop={(e) => {
        if (!Array.from(e.dataTransfer.types).includes("Files")) return;
        e.preventDefault();
        setDragging(false);
        void attach(imageFiles(e.dataTransfer));
      }}
    >
      <div className="chat-head">
        <span className="chat-head-title">
          <span className={`agent-dot ${kind}`} />
          <b>{title}</b>
          <span className="chat-head-folder">
            {folder ? folder.name : "No project"}
          </span>
        </span>
        <span className="chat-head-actions">
          {!folder && onMoveToProject && (
            <button
              className="head-button"
              title="Move this chat into a new or existing project folder"
              onClick={onMoveToProject}
            >
              <FolderInput size={13} />
              Move to project…
            </button>
          )}
          {!isLocal && folder && onOpenTerminal && (
            <button
              className="head-button"
              title={`Open the interactive ${title} CLI in a terminal tab`}
              onClick={onOpenTerminal}
            >
              <TerminalSquare size={13} />
              Open in terminal
            </button>
          )}
          <button
            className="head-button icon"
            title="Chat history"
            aria-label="Chat history"
            onClick={onHistory}
          >
            <History size={14} />
          </button>
        </span>
      </div>
      {loadError && <div className="chat-banner error">{loadError}</div>}
      {managed && runtime.state === "error" && (
        <div className="chat-banner error" role="alert">
          <TriangleAlert size={13} />
          <details>
            <summary>
              Model failed to load. {(runtime.error ?? "").split("\n")[0]}
            </summary>
            <pre>{runtime.error}</pre>
          </details>
        </div>
      )}
      {serverHint && !loadError && (
        <div className="chat-banner" role="status">
          <TriangleAlert size={13} />
          <span>{serverHint}</span>
        </div>
      )}
      <div className="chat-scroll" ref={scroller} onScroll={onScroll}>
        <div className="chat-column">
          {empty ? (
            <div className="chat-empty">
              <span className={`chat-empty-mark ${kind}`} />
              <h2>{title}</h2>
              <p>
                {kind === "claude"
                  ? `Runs the claude CLI on your subscription${folder ? ` in ${folder.name}` : ""}.`
                  : kind === "codex"
                    ? `Runs the codex CLI on your ChatGPT plan${folder ? ` in ${folder.name}` : ""}.`
                    : kind === "agy"
                      ? `Runs the Antigravity (agy) CLI${folder ? ` in ${folder.name}` : ""}.`
                      : config?.tools
                        ? folder
                          ? `Reads, edits and runs commands in ${folder.name}.`
                          : "No folder is open, so tools run in your home directory."
                        : "A plain conversation with your model. Tools are off."}
              </p>
              {folder &&
                (kind !== "local" || config?.tools) &&
                !input &&
                !busy && (
                  <div className="chat-starters">
                    {[
                      [
                        "Explore project",
                        "Explain the project structure and point me to the main entry points.",
                      ],
                      [
                        "Review changes",
                        "Review my uncommitted changes for bugs and missing tests. Do not edit files.",
                      ],
                      [
                        "Plan a feature",
                        "Help me plan a feature. Ask me first what it should do, then write the plan. Do not edit files yet.",
                      ],
                    ].map(([label, request]) => (
                      <button
                        key={label}
                        title={request}
                        onClick={() => {
                          void send(request);
                          focus();
                        }}
                      >
                        {label}
                      </button>
                    ))}
                  </div>
                )}
              <p className="muted">
                <kbd>@</kbd> Mention file · <kbd>/</kbd> Commands ·{" "}
                <kbd>Shift + Enter</kbd> New line
              </p>
            </div>
          ) : (
            visible && (
              <>
                {start > 0 && (
                  <button
                    className="head-button"
                    type="button"
                    onClick={earlier}
                  >
                    Show earlier messages
                  </button>
                )}
                <Transcript
                  start={start}
                  items={model.items}
                  busy={busy}
                  kind={kind}
                  root={folder?.path}
                  canRewind={canRewind}
                  lastUser={lastUser}
                  reveal={reveal}
                  onDecide={decide}
                  onImage={setLightbox}
                  onEdit={editLast}
                  onRetry={retryLast}
                  onHandoff={onHandoff ? handoffMessage : undefined}
                />
              </>
            )
          )}
          {visible && busy && !empty && (
            <WorkingLine label={working} status={status} />
          )}
        </div>
        {!atBottom && !empty && (
          <button
            className="jump-latest"
            onClick={() => {
              stick.current = true;
              setHistoryFrom(null);
              const el = scroller.current;
              if (el) el.scrollTop = el.scrollHeight;
              setAtBottom(true);
            }}
          >
            <ArrowDown size={12} />
            Latest
          </button>
        )}
      </div>
      <Activity
        tasks={tasks}
        quiet={Boolean(asking || agentAsks)}
        onStop={stopTask}
        onShow={showCall}
        onClear={() => setTasks([])}
      />
      {asking && isQuestion(asking) ? (
        <QuestionCard
          key={asking.callId}
          item={asking}
          visible={visible}
          onDecide={decide}
        />
      ) : asking ? (
        <PlanCard
          key={asking.callId}
          item={asking}
          visible={visible}
          nextMode={[
            modeAfterPlan,
            claudeModes.find(([v]) => v === modeAfterPlan)?.[1] ??
              modeAfterPlan,
          ]}
          onDecide={decide}
        />
      ) : agentAsks ? (
        <ApprovalCard
          key={agentAsks.callId}
          item={agentAsks}
          agent={
            tasks.find((t) => t.callId === agentAsks.parent)?.title ??
            "An agent"
          }
          root={folder?.path}
          onDecide={decide}
        />
      ) : null}
      {queue.length > 0 && (
        <div className="composer-queue" aria-label="Queued messages">
          <Clock size={11} className="composer-queue-icon" />
          {queue.map((q) => (
            <span className="queue-chip" key={q.id} title={q.text}>
              <span className="queue-chip-text">
                {q.text || `${q.images.length} image(s)`}
              </span>
              <button
                type="button"
                aria-label={`Remove queued message ${q.text}`}
                title="Remove from queue"
                onClick={() =>
                  setQueue((items) => items.filter((x) => x.id !== q.id))
                }
              >
                <X size={10} />
              </button>
            </span>
          ))}
          <span className="composer-queue-hint">
            sends when the agent is done
          </span>
        </div>
      )}
      <form
        ref={composerBox}
        className="composer"
        onSubmit={(e) => {
          e.preventDefault();
          submit();
        }}
      >
        {menu && (
          <ComposerMenu
            anchor={composerBox}
            title={menu.title}
            items={menu.items}
            index={Math.min(menuIndex, Math.max(0, menu.items.length - 1))}
            empty={menu.empty}
            onHover={setMenuIndex}
            onPick={(item) => pick(item)}
          />
        )}
        {editing !== null && (
          <div className="composer-editing">
            <Pencil size={11} />
            Editing your last message. Sending replaces it and what followed.
            <button
              type="button"
              className="link"
              onClick={() => {
                setEditing(null);
                setInput("");
                setImages([]);
              }}
            >
              Cancel
            </button>
          </div>
        )}
        {images.length > 0 && (
          <div className="composer-attachments">
            <Thumbs
              images={images}
              warn={visionWarning}
              onOpen={setLightbox}
              onRemove={(i) =>
                setImages((prev) => prev.filter((_, j) => j !== i))
              }
            />
            {visionWarning && (
              <span className="vision-warning">
                <TriangleAlert size={11} />
                This model may not see images
              </span>
            )}
          </div>
        )}
        <textarea
          ref={composer}
          readOnly={voicePhase === "writing"}
          aria-label="Message"
          rows={1}
          disabled={!config}
          placeholder={
            asking
              ? isPlan(asking)
                ? "Say what to change in the plan, or use the buttons above"
                : "Type an answer here, or choose above"
              : busy
                ? `Working… Enter queues, ${shortcut("⌘Enter")} stops and sends now`
                : kind === "claude"
                  ? "Ask Claude to build, fix or explain…"
                  : kind === "codex"
                    ? "Ask Codex to do something…"
                    : kind === "agy"
                      ? "Ask Antigravity to build, refactor or explain…"
                      : config?.tools
                        ? "Ask the agent to do something…"
                        : "Message your model…"
          }
          value={input}
          onChange={(e) => {
            setInput(e.target.value);
            setCaret(e.target.selectionStart ?? e.target.value.length);
            setMenuClosed(false);
          }}
          onSelect={(e) => setCaret(e.currentTarget.selectionStart ?? 0)}
          onPaste={(e) => {
            const files = imageFiles(e.clipboardData);
            if (files.length) {
              e.preventDefault();
              void attach(files);
            }
          }}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing) return;
            if (menu) {
              const count = menu.items.length;
              if (e.key === "ArrowDown" || e.key === "ArrowUp") {
                e.preventDefault();
                if (count)
                  setMenuIndex(
                    (i) =>
                      (Math.min(i, count - 1) +
                        (e.key === "ArrowDown" ? 1 : count - 1)) %
                      count,
                  );
                return;
              }
              if (e.key === "Escape") {
                e.preventDefault();
                e.stopPropagation();
                setMenuClosed(true);
                return;
              }
              if (
                count &&
                (e.key === "Tab" || (e.key === "Enter" && !e.shiftKey))
              ) {
                e.preventDefault();
                pick(
                  menu.items[Math.min(menuIndex, count - 1)],
                  e.key === "Tab",
                );
                return;
              }
            }
            if (e.key === "Escape" && editing !== null && !busy) {
              e.preventDefault();
              e.stopPropagation();
              setEditing(null);
              setInput("");
              setImages([]);
              return;
            }
            if (e.key === "Enter" && !e.shiftKey) {
              e.preventDefault();
              submit(busy && (e.metaKey || e.ctrlKey));
            }
          }}
        />
        <div className="composer-tools">
          <button
            type="button"
            className={`tool-button ${visionWarning ? "warn" : ""}`}
            aria-label="Attach images"
            title={visionWarning ?? "Attach images (or paste / drop them)"}
            onClick={() => filePicker.current?.click()}
          >
            <Paperclip size={14} />
          </button>
          <input
            ref={filePicker}
            type="file"
            accept="image/*"
            multiple
            hidden
            aria-label="Image files"
            onChange={(e) => {
              void attach(Array.from(e.target.files ?? []));
              e.target.value = "";
            }}
          />
          {settings && config && (
            <>
              {isLocal ? (
                <ModelPicker
                  openRequest={modelRequest}
                  providers={settings.providers}
                  provider={provider}
                  model={config.model}
                  catalog={catalog}
                  runtime={runtime}
                  loading={modelsLoading}
                  onPick={(p, m) => void pickModel(p, m)}
                  onRefresh={() => loadModels()}
                  onEject={() =>
                    void runtimeStop().catch((e) => notice("error", String(e)))
                  }
                />
              ) : (
                <>
                  <ChipSelect
                    selectRef={chipModel}
                    label={
                      kind === "claude"
                        ? "Claude model"
                        : kind === "agy"
                          ? "Antigravity model"
                          : "Codex model"
                    }
                    title={
                      kind === "claude"
                        ? "Claude model (switches right away, even mid-turn)"
                        : kind === "agy"
                          ? "Antigravity model (applies to the next turn)"
                          : "Codex model (applies to the next turn)"
                    }
                    value={config.model}
                    options={[
                      ...cliOptions.map(
                        (m): [string, string, string | undefined] => [
                          m.value,
                          m.label,
                          m.description,
                        ],
                      ),
                      [
                        REFRESH_MODELS,
                        cliLoading ? "Refreshing models…" : "Refresh models",
                      ],
                    ]}
                    onChange={(m) => {
                      if (m === REFRESH_MODELS) {
                        loadCli(true);
                        return;
                      }
                      const next = cliOptions.find((o) => o.value === m);
                      const effort = config.effort ?? "";
                      updateConfig({
                        model: m,
                        ...(effort && !next?.efforts.includes(effort)
                          ? { effort: "" }
                          : {}),
                      });
                    }}
                  />
                  <button
                    type="button"
                    className={`default-star ${config.model === savedCliDefault ? "is-default" : ""}`}
                    aria-label={
                      config.model === savedCliDefault
                        ? `Default model for ${agentNames[kind]}`
                        : `Set as default model for ${agentNames[kind]}`
                    }
                    title={
                      config.model === savedCliDefault
                        ? `Current default for new ${agentNames[kind]} tabs`
                        : `Set "${selectedCli?.label ?? (config.model || "CLI default")}" as default for new ${agentNames[kind]} tabs (otherwise one-off for this tab)`
                    }
                    onClick={() => void setAsDefaultCliModel(config.model)}
                  >
                    <Star
                      size={12}
                      fill={
                        config.model === savedCliDefault
                          ? "currentColor"
                          : "none"
                      }
                    />
                  </button>
                  {efforts.length > 0 && (
                    <ChipSelect
                      label="Effort"
                      title={
                        kind === "claude"
                          ? "Reasoning effort (restarts Claude with --resume at the next turn)"
                          : "Reasoning effort (applies to the next turn)"
                      }
                      value={config.effort ?? ""}
                      options={[
                        [
                          "",
                          selectedCli?.defaultEffort
                            ? `Default effort (${effortLabel(selectedCli.defaultEffort).toLowerCase()})`
                            : "Default effort",
                        ],
                        ...efforts.map((e): [string, string] => [
                          e,
                          `${effortLabel(e)} effort`,
                        ]),
                      ]}
                      onChange={(v) => updateConfig({ effort: v })}
                    />
                  )}
                </>
              )}
              {isLocal ? (
                <>
                  <div className="segmented" role="group" aria-label="Mode">
                    <button
                      type="button"
                      className={config.tools ? "on" : ""}
                      aria-pressed={config.tools}
                      title="Agent: the model can read, edit and run commands in the open folder"
                      onClick={() => updateConfig({ tools: true })}
                    >
                      Agent
                    </button>
                    <button
                      type="button"
                      className={!config.tools ? "on" : ""}
                      aria-pressed={!config.tools}
                      title="Chat: plain conversation, tools off"
                      onClick={() => updateConfig({ tools: false })}
                    >
                      Chat
                    </button>
                  </div>
                  {config.tools && (
                    <ChipSelect
                      label="Approval mode"
                      value={config.approval}
                      options={(Object.keys(approvalLabels) as Approval[]).map(
                        (a) => [a, approvalLabels[a]],
                      )}
                      onChange={(v) =>
                        updateConfig({ approval: v as Approval })
                      }
                    />
                  )}
                  <button
                    type="button"
                    className={`chip-toggle ${config.think ? "on" : ""}`}
                    aria-pressed={config.think}
                    title={
                      config.think
                        ? "Thinking on: the model reasons before answering"
                        : "Thinking off: faster answers"
                    }
                    onClick={() => updateConfig({ think: !config.think })}
                  >
                    <Brain size={13} />
                    Think
                  </button>
                </>
              ) : kind === "claude" ? (
                <ChipSelect
                  label="Permission mode"
                  title="Claude permission mode for this tab (switches right away, even mid-turn)"
                  value={config.permissionMode || settings.claudePermissionMode}
                  options={claudeModes}
                  onChange={(v) => updateConfig({ permissionMode: v })}
                />
              ) : kind === "agy" ? (
                <ChipSelect
                  label="Antigravity approval"
                  title="Antigravity tool approval mode for this tab"
                  value={
                    config.permissionMode ||
                    ((settings.agyAutoApprove ?? true) ? "auto" : "manual")
                  }
                  options={[
                    ["auto", "Auto-approve"],
                    ["manual", "CLI default"],
                  ]}
                  onChange={(v) => updateConfig({ permissionMode: v })}
                />
              ) : (
                <ChipSelect
                  label="Sandbox"
                  title="Codex sandbox for this tab (applies to the next turn)"
                  value={config.sandbox || settings.codexSandbox}
                  options={codexSandboxes}
                  onChange={(v) => updateConfig({ sandbox: v })}
                />
              )}
            </>
          )}
          {canLead && folder && (
            <Team
              team={team}
              name={agentNames[kind]}
              working={helping}
              save={saveSettings}
            />
          )}
          <span className="composer-spacer" />
          {!isLocal && (
            <UsageMeter
              agentName={agentNames[kind]}
              usage={usage}
              loading={usageLoading}
              onRefresh={() => loadUsage(kind, true)}
            />
          )}
          {context?.limit ? (
            <ContextMeter
              tokens={context.tokens}
              limit={context.limit}
              onCompact={kind === "codex" ? undefined : () => void compact()}
            />
          ) : null}
          <VoiceInput
            visible={visible}
            disabled={!config}
            composer={composer}
            onText={dictate}
            phase={voicePhase}
            setPhase={setVoicePhase}
          />
          {busy ? (
            <button
              type="button"
              className="stop"
              aria-label="Stop"
              title="Stop (Esc)"
              onClick={stop}
            >
              <Square size={11} fill="currentColor" />
            </button>
          ) : (
            <button
              type="submit"
              className="send"
              aria-label="Send"
              title="Send (Enter)"
              disabled={!canSend}
            >
              <ArrowUp size={15} />
            </button>
          )}
        </div>
      </form>
      {dragging && (
        <div className="drop-overlay">
          <Paperclip size={18} />
          Drop images to attach
        </div>
      )}
      {lightbox && (
        <Lightbox image={lightbox} onClose={() => setLightbox(null)} />
      )}
    </div>
  );
});
