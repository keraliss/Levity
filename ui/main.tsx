import { useZoom } from "./useZoom";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ComponentProps,
  type ReactNode,
  type RefCallback,
} from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  ArrowUpRight,
  Bot,
  Check,
  ChevronDown,
  ChevronRight,
  Circle,
  Contrast,
  Download,
  Files,
  Folder as FolderIcon,
  FolderOpen,
  GitBranch,
  GitMerge,
  Globe,
  History,
  Link2,
  Lock,
  MessageSquare,
  MessageSquarePlus,
  Minus,
  PanelBottom,
  PanelLeft,
  PanelRight,
  Plus,
  RefreshCw,
  Search,
  Sparkles,
  TerminalSquare,
  Undo2,
  UploadCloud,
  X,
} from "lucide-react";
import { TeamPanel } from "./TeamPanel";
import type { TeamView } from "./teamView";
import {
  PullRequests,
  usePullRequests,
  type PullRequest,
} from "./PullRequests";
import { call, desktop, type Entry, type Folder } from "./ipc";
import type { SessionStatus } from "./Terminal";
import { useConfirmation } from "./useConfirmation";
import { Popover } from "./Popover";
import { ChatPanel, type ChatHandle } from "./chat/ChatPanel";
import { HistoryModal } from "./chat/HistoryModal";
import { useUsage } from "./useUsage";
import { Usage } from "./Usage";
import { ModelSettings } from "./ModelSettings";
import { UpdateDialog, UpdateSettings, useUpdates } from "./Updates";
import { hasModifier, isMac, shortcut } from "./keys";
import {
  formatGb,
  ghStatus,
  gitAddRemote,
  gitBranches,
  gitCheckout,
  gitFileDiff,
  gitPublishGithub,
  gitMergeAbort,
  gitMergeFinish,
  gitMergeStart,
  gitMergeState,
  gitRemoteInfo,
  gitStageHunk,
  onFsChanged,
  openUrl,
  recentFolders,
  chatRename,
  chatStopTask,
  runtimeStop,
  useRuntime,
  workspaceStateGet,
  workspaceStateSet,
  windowCloseCancelled,
  windowSession,
  windowSessionSet,
  type ChatState,
  type ConversationSummary,
  type DiffHunk,
  type FileDiff,
  type GhStatus,
  type GitRemoteInfo,
  type MergeState,
  type RecentFolder,
} from "./chatApi";
import { ConflictView, Conflicts, resolvePrompt } from "./ConflictView";
import type { ConflictWork } from "./conflicts";
import { DiffView } from "./DiffView";
import { ImageView, isImage, isTextImage } from "./ImageView";
import type { Location as DefinitionLocation } from "./definitions";
import { FileIcon } from "./EditorNavigation";
import type { EditorMemory } from "./CodeEditor";
import {
  CommandPalette,
  QuickOpen,
  type PaletteAction,
} from "./CommandPalette";
import { SearchPanel } from "./SearchPanel";
import {
  folderFiles,
  forgetFiles,
  invalidateFiles,
  toLf,
  withEndings,
} from "./files";
import { sha256Hex } from "./sha256";
import { THEMES, applyTheme, loadTheme, type ThemeId } from "./themes";
import { diffContext, untrackedContext } from "./context";
import "./styles.css";
import "./themes.css";
import "./workspace.css";
import { projectColor } from "./projectColor";
import { RecentCommits } from "./RecentCommits";
import { SessionList } from "./SessionList";
import { groupOf, nextInfo, type SessionInfo } from "./sessions";

type Change = { path: string; x: string; y: string };
type Tab = {
  id: number;
  kind: "Claude" | "Codex" | "Antigravity" | "Local";
  /** Project folder path this tab belongs to (for multi-project tabs in one window). */
  projectPath?: string;
  /** Claude/Codex/Antigravity in the interactive CLI (PTY) instead of the native chat. */
  terminal?: boolean;
  started?: boolean;
  resume?: string;
  title?: string;
  /** The user named it before its first message. */
  renamed?: boolean;
  /** The request a button started it with. */
  job?: string;
  /** Saved conversation shown in this chat tab, for workspace restore. */
  conversation?: string;
  /** The unsent message it was restored with. */
  draft?: string;
};
/** What workspace_state_set stores per folder (opaque to the backend). */
type SavedWorkspace = {
  version: 1;
  tabs: {
    kind: Tab["kind"];
    terminal?: boolean;
    conversation?: string;
    touched?: string[];
    title?: string;
    renamed?: boolean;
    draft?: string;
  }[];
  active: number;
  viewers: {
    path: string;
    diff: boolean;
    staged?: boolean;
    /** Unsaved edits, and the version of the file they were made to. */
    draft?: string;
    baseSha256?: string;
  }[];
  activeViewer: number;
  /** How many shells were open. They start anew. */
  terminals?: number;
  activeTerminal?: number;
  expanded?: string[];
};
/** What window_session_set stores per window (opaque to the backend). */
type WindowUi = { commit?: string; focus?: boolean };
type Selection = {
  active: number;
  activeView: string | null;
  activeTerminal: number;
};
/** Directories whose listing changed on disk (from fs-changed). */
type FsChange = { n: number; dirs: string[] };
type Viewer = {
  key: string;
  path: string;
  projectPath?: string;
  /** Loaded text with LF line endings, which is what the editor works in. */
  text: string;
  /** The same text exactly as on disk, so a save keeps the file's line endings. */
  disk?: string;
  /** SHA-256 hex of the last loaded/saved disk text, for optimistic conflict checks on save. */
  baseSha256?: string;
  draft?: string;
  dirty?: boolean;
  diff: boolean;
  staged?: boolean;
  fileDiff?: FileDiff;
  error?: string;
  /** Changes when a picture has to be loaded again. */
  version?: number;
  /** Shows the text of a picture that is text (SVG). */
  asText?: boolean;
  /** Shows the conflict view of the file, with the choices made so far. */
  conflict?: boolean;
  work?: ConflictWork;
  jumpTo?: { line: number; column?: number; matchLength?: number; seq: number };
};
const CHAT_SPACE_PATH = "__levity_chat__";
const CHAT_SPACE: Folder = { name: "Chat", path: CHAT_SPACE_PATH };
const isChatSpace = (path?: string | null) => path === CHAT_SPACE_PATH;
const viewerKey = (
  projectPath: string | undefined,
  path: string,
  diff: boolean,
  staged = false,
) =>
  `${projectPath ?? ""}::${diff ? (staged ? "diff-staged" : "diff-unstaged") : "file"}::${path}`;
const conflictKey = (projectPath: string | undefined, path: string) =>
  `${projectPath ?? ""}::conflict::${path}`;
const agentOf = (kind: Tab["kind"]) =>
  kind === "Antigravity"
    ? "agy"
    : (kind.toLowerCase() as "claude" | "codex" | "local");
const kindOf = (agent?: string): Tab["kind"] =>
  agent === "claude"
    ? "Claude"
    : agent === "codex"
      ? "Codex"
      : agent === "agy"
        ? "Antigravity"
        : "Local";
// These take plain strings: chat panels may report states newer than ChatState.
const isWorkingState = (state?: string) =>
  state === "working" || state === "waiting";
/** The main turn is idle, but agents it started are still running. */
const isBackgroundState = (state?: string) => state === "background";
/** What closing these tabs would interrupt, worded for a confirmation. */
function runningWork(
  tabs: Tab[],
  chatStates: Record<number, string>,
  sessionStates: Record<number, SessionStatus>,
): { reason: string; them: "it" | "them" } | null {
  const chats = tabs.filter((t) => !t.terminal);
  const terminals = tabs.filter(
    (t) =>
      t.terminal && ["starting", "running"].includes(sessionStates[t.id] ?? ""),
  ).length;
  const background = chats.some((t) => isBackgroundState(chatStates[t.id]));
  const reasons = [
    chats.some((t) => isWorkingState(chatStates[t.id])) &&
      "an agent is still working",
    background && "background agents are still running",
    terminals === 1 && "an agent terminal is still running",
    terminals > 1 && `${terminals} agent terminals are still running`,
  ].filter((r): r is string => Boolean(r));
  if (!reasons.length) return null;
  const text = reasons.join(" and ");
  return {
    reason: text[0].toUpperCase() + text.slice(1),
    them: reasons.length > 1 || background || terminals > 1 ? "them" : "it",
  };
}
type ChatCallbacks = Pick<
  ComponentProps<typeof ChatPanel>,
  | "onConversation"
  | "onDraft"
  | "onWrites"
  | "onTouched"
  | "onTeam"
  | "onHandoff"
  | "onOpenTerminal"
  | "onHistory"
  | "onOpenSettings"
  | "onMoveToProject"
  | "onTitle"
  | "onState"
> & { handleRef: RefCallback<ChatHandle> };
/** Wrappers whose identity never changes but which always run the latest version. */
function useStableCallbacks<
  T extends Record<string, (...args: never[]) => unknown>,
>(latest: T): T {
  const ref = useRef(latest);
  ref.current = latest;
  const [stable] = useState(
    () =>
      Object.fromEntries(
        Object.keys(latest).map((key) => [
          key,
          (...args: never[]) => ref.current[key](...args),
        ]),
      ) as T,
  );
  return stable;
}
/** Where a hunk the user is looking at sits in a freshly loaded diff, or -1. */
function findHunk(shown: DiffHunk, fresh: DiffHunk[]) {
  const matches = fresh
    .map((hunk, index) => ({ hunk, index }))
    .filter(
      ({ hunk }) =>
        hunk.lines.length === shown.lines.length &&
        hunk.lines.every(
          (l, i) =>
            l.kind === shown.lines[i].kind && l.text === shown.lines[i].text,
        ),
    );
  const exact = matches.find(({ hunk }) => hunk.header === shown.header);
  // Edits elsewhere only move the hunk; two equal candidates are ambiguous.
  return (
    (exact ?? (matches.length === 1 ? matches[0] : undefined))?.index ?? -1
  );
}
type Layout = {
  files: boolean;
  changes: boolean;
  terminal: boolean;
  fileSide: "left" | "right";
  changeSide: "left" | "right";
  leftWidth: number;
  rightWidth: number;
  terminalHeight: number;
  /** Share of the left side that the sessions get, in percent. */
  sessions: number;
};
const defaults: Layout = {
  files: true,
  changes: true,
  terminal: true,
  fileSide: "left",
  changeSide: "right",
  leftWidth: 276,
  rightWidth: 290,
  terminalHeight: 230,
  sessions: 50,
};
function savedLayout(): Layout {
  try {
    return {
      ...defaults,
      ...JSON.parse(localStorage.getItem("levity.layout") || "{}"),
    };
  } catch {
    return defaults;
  }
}
function parseStatus(raw: string) {
  const parts = raw.split("\0");
  const header = parts.shift() || "";
  const changes: Change[] = [];
  for (let i = 0; i < parts.length; i++) {
    const p = parts[i];
    if (!p) continue;
    changes.push({ x: p[0], y: p[1], path: p.slice(3) });
    if (/[RC]/.test(p.slice(0, 2))) i++;
  }
  const aheadMatch = header.match(/ahead (\d+)/);
  const behindMatch = header.match(/behind (\d+)/);
  return {
    branch: header
      .replace(/^## /, "")
      .replace(/^No commits yet on /, "")
      .replace(/^Initial commit on /, "")
      .split("...")[0],
    ahead: aheadMatch ? Number(aheadMatch[1]) : 0,
    behind: behindMatch ? Number(behindMatch[1]) : 0,
    changes,
  };
}
function FileTree({
  path = "",
  projectPath,
  refresh,
  fsChange,
  expanded,
  onToggle,
  touchedBy,
  onOpen,
  onMention,
  onError,
}: {
  path?: string;
  projectPath?: string;
  refresh: number;
  fsChange: FsChange;
  /** Open folders at every level. */
  expanded: string[];
  onToggle: (path: string) => void;
  touchedBy?: (path: string) => Tab[];
  onOpen: (path: string) => void;
  onMention: (path: string) => void;
  onError: (e: string) => void;
}) {
  const [entries, setEntries] = useState<Entry[]>([]);
  const [version, setVersion] = useState(0);
  useEffect(() => {
    if (fsChange.dirs.includes(path)) setVersion((v) => v + 1);
  }, [fsChange]);
  useEffect(() => {
    let alive = true;
    call<Entry[]>("list_files", {
      path,
      ...(projectPath ? { projectPath } : {}),
    })
      .then((e) => {
        if (alive) setEntries(e);
      })
      .catch((e) => {
        if (alive) onError(String(e));
      });
    return () => {
      alive = false;
    };
  }, [path, projectPath, refresh, version]);
  return (
    <>
      {entries.map((entry) => (
        <div key={entry.path}>
          <div className="tree-line">
            <button
              className="tree-row"
              onClick={() =>
                entry.directory ? onToggle(entry.path) : onOpen(entry.path)
              }
            >
              {entry.directory ? (
                expanded.includes(entry.path) ? (
                  <ChevronDown size={12} />
                ) : (
                  <ChevronRight size={12} />
                )
              ) : (
                <span className="tree-indent" />
              )}
              <span>{entry.name}</span>
              {!entry.directory &&
                touchedBy &&
                (() => {
                  const agents = touchedBy(entry.path);
                  if (!agents.length) return null;
                  return (
                    <span
                      className="touch-marks"
                      title={`Edited by ${agents.map((a) => (a.title ? `${a.kind} (${a.title})` : a.kind)).join(", ")}`}
                    >
                      {agents.map((t) => (
                        <i
                          key={t.id}
                          className={`touch-dot ${agentOf(t.kind)}`}
                        />
                      ))}
                      {agents.length >= 2 && <em className="touch-warn">⚠</em>}
                    </span>
                  );
                })()}
            </button>
            <button
              className="tree-mention"
              title={`Mention ${entry.path} in chat`}
              aria-label={`Mention ${entry.path} in chat`}
              onClick={() => onMention(entry.path)}
            >
              @
            </button>
          </div>
          {entry.directory && expanded.includes(entry.path) && (
            <div className="tree-children">
              <FileTree
                path={entry.path}
                projectPath={projectPath}
                refresh={refresh}
                fsChange={fsChange}
                expanded={expanded}
                onToggle={onToggle}
                touchedBy={touchedBy}
                onOpen={onOpen}
                onMention={onMention}
                onError={onError}
              />
            </div>
          )}
        </div>
      ))}
    </>
  );
}
function RuntimeFooter({ onError }: { onError: (e: string) => void }) {
  const runtime = useRuntime();
  if (runtime.state === "stopped") return null;
  const name = (runtime.model ?? "")
    .split(/[\\/]/)
    .pop()
    ?.replace(/\.gguf$/i, "");
  const bytes =
    runtime.state === "ready"
      ? runtime.memoryBytes
      : runtime.state === "loading"
        ? runtime.modelBytes
        : undefined;
  const memory = bytes ? ` · ${formatGb(bytes)}` : "";
  const label =
    runtime.state === "loading"
      ? `Loading ${name ?? "model"}…${memory}`
      : runtime.state === "error"
        ? "Model error"
        : `${name}${memory}`;
  return (
    <button
      className={`runtime-chip ${runtime.state}`}
      aria-label="Unload local model"
      title={
        runtime.state === "error"
          ? (runtime.error ?? "Model error")
          : "Click to unload the local model"
      }
      onClick={() => void runtimeStop().catch((e) => onError(String(e)))}
    >
      <span className="local-dot" />
      {label}
    </button>
  );
}

/** Message box, amend toggle and commit button; typing re-renders only this. */
function CommitForm({
  draft,
  changes,
  staged,
  amend,
  busy,
  onAmend,
  onDraft,
  onCommit,
}: {
  /** Keeps the message while the panel is hidden or moved. */
  draft: { current: string };
  changes: number;
  staged: number;
  amend: boolean;
  busy: boolean;
  onAmend: (checked: boolean) => void;
  onDraft: () => void;
  onCommit: () => Promise<boolean>;
}) {
  const [message, setMessage] = useState(draft.current);
  const canSubmit = (changes > 0 || amend) && Boolean(message.trim()) && !busy;
  const submit = () => {
    if (!canSubmit) return;
    void onCommit().then((ok) => {
      if (ok) setMessage("");
    });
  };
  return (
    <>
      <textarea
        id="commit"
        placeholder="What changed?"
        value={message}
        onChange={(e) => {
          draft.current = e.target.value;
          setMessage(e.target.value);
          onDraft();
        }}
        onKeyDown={(e) => {
          if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
            e.preventDefault();
            submit();
          }
        }}
      />
      <label className="amend-check">
        <input
          type="checkbox"
          checked={amend}
          onChange={(e) => onAmend(e.target.checked)}
        />
        <span>Amend last commit</span>
      </label>
      <button
        className="commit"
        disabled={!canSubmit}
        title={
          !changes && !amend
            ? "No changes to commit"
            : !message.trim()
              ? "Write a commit message first"
              : amend
                ? "Amend the last commit with this message and staged changes"
                : staged
                  ? "Commit the staged changes"
                  : "Nothing is staged: stage and commit every change"
        }
        onClick={submit}
      >
        {busy
          ? "Working…"
          : amend
            ? "Amend commit"
            : staged || !changes
              ? "Commit changes"
              : "Commit all changes"}
        <kbd>{shortcut("⌘ ↵")}</kbd>
      </button>
    </>
  );
}

interface WindowInfo {
  label: string;
  name: string;
  path: string | null;
  focused: boolean;
}

// Chat-only windows need neither CodeMirror nor its language packages.
const Editor = lazy(() =>
  import("./CodeEditor").then((m) => ({ default: m.CodeEditor })),
);
function CodeEditor(props: ComponentProps<typeof Editor>) {
  return (
    <Suspense fallback={null}>
      <Editor {...props} />
    </Suspense>
  );
}

const Shell = lazy(() =>
  import("./Terminal").then((m) => ({ default: m.Terminal })),
);
function Terminal(props: ComponentProps<typeof Shell>) {
  // A hidden, unopened shell needs no PTY. Once started it must stay mounted.
  const [started, setStarted] = useState(
    props.visible || props.kind !== undefined,
  );
  useLayoutEffect(() => {
    if (props.visible) setStarted(true);
  }, [props.visible]);
  return started || props.visible ? (
    <Suspense fallback={null}>
      <Shell {...props} />
    </Suspense>
  ) : null;
}

function App() {
  const { confirm, dialog } = useConfirmation();
  const confirmRef = useRef(confirm);
  confirmRef.current = confirm;
  const [sessionStates, setSessionStates] = useState<
    Record<number, SessionStatus>
  >({});
  const [activeWorkspace, setActiveWorkspace] = useState<Folder | null>(null);
  const inChatSpace = isChatSpace(activeWorkspace?.path);
  /** Real project folder when a project tab is active; null in welcome or standalone Chat. */
  const folder = inChatSpace ? null : activeWorkspace;
  /** Multiple open projects (and optional standalone Chat) in this window. */
  const [projects, setProjects] = useState<Folder[]>([]);
  const [terminalProjects, setTerminalProjects] = useState<
    Record<number, string>
  >({});
  const projectSelection = useRef(new Map<string, Selection>());
  /** Open folders in the file tree, per project. */
  const [expandedDirs, setExpandedDirs] = useState<Record<string, string[]>>(
    {},
  );
  const toggleDir = (dir: string) => {
    if (!folder) return;
    const p = folder.path;
    setExpandedDirs((all) => {
      const open = all[p] ?? [];
      return {
        ...all,
        [p]: open.includes(dir)
          ? open.filter((d) => d !== dir)
          : [...open, dir],
      };
    });
  };
  const [layout, setLayout] = useState(savedLayout);
  const terminalPanel = useRef<HTMLElement>(null);
  const terminalShown = useRef(layout.terminal);
  useLayoutEffect(() => {
    // Explicitly revealing the panel requests focus, even while xterm is loading.
    if (layout.terminal && !terminalShown.current)
      terminalPanel.current?.focus();
    terminalShown.current = layout.terminal;
  }, [layout.terminal]);
  const [tabs, setTabs] = useState<Tab[]>([{ id: 1, kind: "Claude" }]);
  const [active, setActive] = useState(1);
  const nextTab = useRef(2);
  const [menu, setMenu] = useState(false);
  const [settings, setSettings] = useState(false);
  const [palette, setPalette] = useState(false);
  const [theme, setTheme] = useState<ThemeId>(loadTheme);
  const [themeMenu, setThemeMenu] = useState(false);
  useEffect(() => {
    applyTheme(theme);
  }, [theme]);
  // On the root, because the theme colors are worked out there.
  useLayoutEffect(() => {
    if (!folder) return;
    for (const [name, value] of Object.entries(projectColor(folder.path)))
      document.documentElement.style.setProperty(name, String(value));
  }, [folder?.path]);
  const [searchQuery, setSearchQuery] = useState("");
  const [searchFocus, setSearchFocus] = useState(0);
  const searchingFiles = !!folder && searchFocus !== 0;
  useEffect(() => {
    setSearchFocus(0);
    setSearchQuery("");
  }, [folder?.path]);
  const searchShortcut = shortcut("⌘ ⇧ F");
  const [activityOpen, setActivityOpen] = useState(false);
  const [amendByProject, setAmendByProject] = useState<Record<string, boolean>>(
    {},
  );
  const amendCommit = folder ? Boolean(amendByProject[folder.path]) : false;
  const setAmendCommit = (checked: boolean) => {
    if (!folder) return;
    const p = folder.path;
    setAmendByProject((m) => ({ ...m, [p]: checked }));
  };
  const [aheadBehind, setAheadBehind] = useState({ ahead: 0, behind: 0 });
  const [newRepoModal, setNewRepoModal] = useState(false);
  const [newRepoName, setNewRepoName] = useState("");
  const [newRepoParent, setNewRepoParent] = useState("~/projects");
  const [newRepoGit, setNewRepoGit] = useState(true);
  const [newRepoReadme, setNewRepoReadme] = useState(true);
  const [creatingRepo, setCreatingRepo] = useState(false);
  const [moveChatId, setMoveChatId] = useState<number | null>(null);
  const [newRepoMoveTabId, setNewRepoMoveTabId] = useState<number | null>(null);
  const [settingsTab, setSettingsTab] = useState<"layout" | "models" | "usage">(
    "layout",
  );
  const openUsage = useCallback(() => {
    setSettingsTab("usage");
    setSettings(true);
  }, []);
  const usage = useUsage(settings && settingsTab === "usage", openUsage);
  const [history, setHistory] = useState(false);
  const [chatStates, setChatStates] = useState<Record<number, ChatState>>({});
  const [sessionInfo, setSessionInfo] = useState<Record<number, SessionInfo>>(
    {},
  );
  const [teams, setTeams] = useState<Record<number, TeamView | null>>({});
  const chatHandles = useRef(new Map<number, ChatHandle>());
  const chatCallbacks = useRef(new Map<number, ChatCallbacks>());
  const pendingChat = useRef(
    new Map<number, { text: string; mode: "insert" | "send" | "focus" }>(),
  );
  const [error, setError] = useState("");
  const [refresh, setRefresh] = useState(0);
  const [branch, setBranch] = useState("");
  const [branchMenu, setBranchMenu] = useState(false);
  const [reviewMenu, setReviewMenu] = useState(false);
  const reviewPicker = useRef<HTMLDivElement>(null);
  const [branches, setBranches] = useState<string[]>([]);
  const [newBranchName, setNewBranchName] = useState("");
  const [changes, setChanges] = useState<Change[]>([]);
  const [gitError, setGitError] = useState("");
  const [remoteInfo, setRemoteInfo] = useState<GitRemoteInfo | null>(null);
  const [publishModal, setPublishModal] = useState(false);
  const [publishTab, setPublishTab] = useState<"github" | "remote">("github");
  const [ghInfo, setGhInfo] = useState<GhStatus | null>(null);
  const [ghChecking, setGhChecking] = useState(false);
  const [repoName, setRepoName] = useState("");
  const [repoDesc, setRepoDesc] = useState("");
  const [repoVisibility, setRepoVisibility] = useState<"private" | "public">(
    "public",
  );
  const [remoteName, setRemoteName] = useState("origin");
  const [remoteUrl, setRemoteUrl] = useState("");
  const [pushAfterLink, setPushAfterLink] = useState(true);
  const [publishBusy, setPublishBusy] = useState(false);
  const [publishError, setPublishError] = useState("");
  const [publishNotice, setPublishNotice] = useState<{
    text: string;
    url?: string;
  } | null>(null);
  const commitDraft = useRef("");
  /** Bumped to start over with an empty commit message. */
  const [commitForm, setCommitForm] = useState(0);
  const [busy, setBusy] = useState(false);
  const [viewers, setViewers] = useState<Viewer[]>([]);
  const historyByProject = useRef(new Map<string, DefinitionLocation[]>());
  const editorMemory = useRef(new Map<string, EditorMemory>());
  const [focusMode, setFocusMode] = useState(false);
  const projectStrip = useRef<HTMLDivElement>(null);
  useEffect(() => {
    projectStrip.current?.querySelector(".selected")?.scrollIntoView({
      block: "nearest",
      inline: "nearest",
    });
  }, [activeWorkspace?.path, projects.length]);
  const tabStrip = useRef<HTMLDivElement>(null);
  /** The chat on screen, if any. */
  const watched = useRef(0);
  const [activeView, setActiveView] = useState<string | null>(null);
  const projectTabs = tabs.filter((t) =>
    activeWorkspace
      ? t.projectPath === activeWorkspace.path ||
        (!t.projectPath && !inChatSpace)
      : !t.projectPath,
  );
  const projectViewers = inChatSpace
    ? []
    : viewers.filter((v) => !v.projectPath || v.projectPath === folder?.path);
  const viewer = projectViewers.find((item) => item.key === activeView) ?? null;
  const onScreen = viewer ? 0 : active;
  useEffect(() => {
    watched.current = onScreen;
    // A finished session counts as seen once it is in front of the user.
    const see = () =>
      setSessionInfo((all) =>
        all[onScreen]?.unseen
          ? { ...all, [onScreen]: { ...all[onScreen], unseen: false } }
          : all,
      );
    if (document.hasFocus()) see();
    window.addEventListener("focus", see);
    return () => window.removeEventListener("focus", see);
  }, [onScreen]);
  useEffect(() => {
    tabStrip.current
      ?.querySelector(".selected")
      ?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [
    activeView,
    active,
    folder?.path,
    projectViewers.length,
    projectTabs.length,
    focusMode,
  ]);
  const setViewer = (value: Viewer | null) => {
    if (!value) {
      setActiveView(null);
      return;
    }
    setViewers((items) => [
      ...items.filter((item) => item.key !== value.key),
      value,
    ]);
    setActiveView(value.key);
  };
  const closeViewer = (key: string, force = false) => {
    const target = viewers.find((item) => item.key === key);
    if (!force && target?.dirty) {
      void confirm(
        "Unsaved changes",
        `"${target.path}" has unsaved edits. Close without saving?`,
        "Discard changes",
      ).then((ok) => {
        if (ok) closeViewer(key, true);
      });
      return;
    }
    editorMemory.current.delete(key);
    setViewers((items) => items.filter((item) => item.key !== key));
    if (activeView === key) setActiveView(null);
  };
  const [terminals, setTerminals] = useState<number[]>([1]);
  const projectTerminals = terminals.filter(
    (id) => !terminalProjects[id] || terminalProjects[id] === folder?.path,
  );
  const [activeTerminal, setActiveTerminal] = useState(1);
  const nextTerminal = useRef(2);
  const [quick, setQuick] = useState(false);
  const [allFiles, setAllFiles] = useState<Entry[]>([]);
  const [fsChange, setFsChange] = useState<FsChange>({ n: 0, dirs: [] });
  const [recents, setRecents] = useState<RecentFolder[]>([]);
  const [folderMenu, setFolderMenu] = useState(false);
  const [windows, setWindows] = useState<WindowInfo[]>([]);
  const updates = useUpdates();
  const updateShown = Boolean(updates.found);
  useEffect(() => {
    if (updateShown) loadWindows();
  }, [updateShown]);
  const activeWorkspaceRef = useRef(activeWorkspace);
  activeWorkspaceRef.current = activeWorkspace;
  const folderRef = useRef(folder);
  folderRef.current = folder;
  const projectsRef = useRef(projects);
  projectsRef.current = projects;
  const activeRef = useRef(active);
  activeRef.current = active;
  const activeViewRef = useRef(activeView);
  activeViewRef.current = activeView;
  const chatStatesRef = useRef(chatStates);
  chatStatesRef.current = chatStates;
  const sessionStatesRef = useRef(sessionStates);
  sessionStatesRef.current = sessionStates;
  const tabsRef = useRef(tabs);
  tabsRef.current = tabs;
  const viewersRef = useRef(viewers);
  viewersRef.current = viewers;
  const shells = { terminals, terminalProjects, activeTerminal };
  const shellsRef = useRef(shells);
  shellsRef.current = shells;
  const expandedRef = useRef(expandedDirs);
  expandedRef.current = expandedDirs;
  const focusModeRef = useRef(focusMode);
  focusModeRef.current = focusMode;
  /** Unsent messages per chat tab. A ref, so that typing renders only the chat. */
  const chatDrafts = useRef(new Map<number, string>());
  /** Latest async request generation per viewer key (to reject superseded reads). */
  const viewerReqGen = useRef(new Map<string, number>());
  const jumpSeq = useRef(1);
  /** Monotonic generation for git_status + git_remote_info responses. */
  const gitStatusGen = useRef(0);
  /** Files each chat tab wrote to (workspace-relative). */
  const [writes, setWrites] = useState<
    Record<number, Record<string, string[]>>
  >({});
  const [touched, setTouched] = useState<Record<number, string[]>>({});
  const touchedRef = useRef(touched);
  touchedRef.current = touched;
  /** Projects whose saved workspace has been restored; saving waits per project. */
  const restoredProjects = useRef(new Set<string>());
  /** The same for the window: its projects, commit message and focus mode. */
  const windowRestored = useRef(false);
  /** What was last written, per project and for the window (""). */
  const lastSaved = useRef(new Map<string, string>());
  const buildSavedWorkspace = useCallback(
    (
      projectPath: string,
      sel?: { active: number; activeView: string | null },
      keepEdits = true,
    ): SavedWorkspace => {
      const pTabs = tabsRef.current.filter(
        (t) => !t.projectPath || t.projectPath === projectPath,
      );
      const pViewers = viewersRef.current.filter(
        (v) => !v.conflict && (!v.projectPath || v.projectPath === projectPath),
      );
      const effActive =
        sel?.active ??
        (folderRef.current?.path === projectPath
          ? activeRef.current
          : (projectSelection.current.get(projectPath)?.active ?? 0));
      const effView =
        sel !== undefined
          ? sel.activeView
          : folderRef.current?.path === projectPath
            ? activeViewRef.current
            : (projectSelection.current.get(projectPath)?.activeView ?? null);
      const shells = shellsRef.current;
      const pTerminals = shells.terminals.filter(
        (id) => shells.terminalProjects[id] === projectPath,
      );
      return {
        version: 1,
        tabs: pTabs.map((t) => ({
          kind: t.kind,
          ...(t.terminal ? { terminal: true } : {}),
          ...(t.conversation && !t.terminal
            ? {
                conversation: t.conversation,
                touched: touchedRef.current[t.id],
              }
            : {}),
          ...(t.title ? { title: t.title } : {}),
          ...(t.renamed ? { renamed: true } : {}),
          ...(chatDrafts.current.get(t.id)
            ? { draft: chatDrafts.current.get(t.id) }
            : {}),
        })),
        active: Math.max(
          0,
          pTabs.findIndex((t) => t.id === effActive),
        ),
        viewers: pViewers.map((v) => ({
          path: v.path,
          diff: v.diff,
          ...(v.diff ? { staged: Boolean(v.staged) } : {}),
          ...(keepEdits && v.dirty && v.draft !== undefined
            ? { draft: v.draft, baseSha256: v.baseSha256 }
            : {}),
        })),
        activeViewer: pViewers.findIndex((v) => v.key === effView),
        terminals: pTerminals.length,
        activeTerminal: pTerminals.indexOf(
          folderRef.current?.path === projectPath
            ? shells.activeTerminal
            : (projectSelection.current.get(projectPath)?.activeTerminal ?? 0),
        ),
        expanded: expandedRef.current[projectPath] ?? [],
      };
    },
    [],
  );
  /** Runs `save` unless `value` is what was written last. */
  const saveChanged = useCallback(
    async (key: string, value: unknown, save: () => Promise<unknown>) => {
      const json = JSON.stringify(value);
      if (lastSaved.current.get(key) === json) return;
      lastSaved.current.set(key, json);
      await save().catch(() => lastSaved.current.delete(key));
    },
    [],
  );
  const flushWorkspaceState = useCallback(
    async (
      projectPath: string,
      sel?: { active: number; activeView: string | null },
      keepEdits = true,
    ) => {
      if (!desktop || !restoredProjects.current.has(projectPath)) return;
      const state = buildSavedWorkspace(projectPath, sel, keepEdits);
      await saveChanged(projectPath, state, () =>
        workspaceStateSet(projectPath, state),
      );
    },
    [buildSavedWorkspace, saveChanged],
  );
  const saveTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  /** Writes down everything a restart brings back. */
  const saveAll = useCallback(async () => {
    clearTimeout(saveTimer.current);
    if (!desktop) return;
    const open = projectsRef.current.map((p) => p.path);
    const ui: WindowUi = {
      commit: commitDraft.current,
      focus: focusModeRef.current,
    };
    await Promise.all([
      ...open.map((path) => flushWorkspaceState(path)),
      windowRestored.current &&
        saveChanged("", [open, folderRef.current?.path, ui], () =>
          windowSessionSet(open, ui),
        ),
    ]);
  }, [flushWorkspaceState, saveChanged]);
  const saveSoon = useCallback(() => {
    clearTimeout(saveTimer.current);
    saveTimer.current = setTimeout(() => void saveAll(), 400);
  }, [saveAll]);
  // Background projects too: their agents go on, and get titles and conversations.
  useEffect(saveSoon, [
    saveSoon,
    projects,
    folder,
    tabs,
    active,
    viewers,
    activeView,
    touched,
    terminals,
    activeTerminal,
    expandedDirs,
    focusMode,
    commitForm,
  ]);
  useEffect(() => {
    if (!projectTabs.some((t) => t.id === active))
      setActive(projectTabs[0]?.id ?? 0);
  }, [tabs, active, activeWorkspace]);
  const report = useCallback((e: string) => setError(e), []);
  const zoom = useZoom();
  const loadRecents = () =>
    void recentFolders()
      .then((list) => setRecents(Array.isArray(list) ? list : []))
      .catch(() => {});
  useEffect(() => {
    if (!desktop) return;
    void Promise.all([
      call<Folder | null>("workspace"),
      windowSession().catch(() => null),
    ])
      .then(([f, session]) => {
        const ui = (session?.ui ?? {}) as WindowUi;
        if (ui.commit) {
          commitDraft.current = ui.commit;
          setCommitForm((n) => n + 1);
        }
        setFocusMode(Boolean(ui.focus));
        windowRestored.current = true;
        if (session?.missing.length)
          report(
            `Could not reopen ${session.missing.join(", ")}: the folder was moved or is not available.`,
          );
        if (!f) return;
        const open = session?.projects.some((p) => p.path === f.path)
          ? session.projects
          : [f];
        // Each project starts with one tab and one shell, like when it is opened.
        const first = open.map((p) => ({
          p,
          tab: p.path === f.path ? 1 : nextTab.current++,
          shell: p.path === f.path ? 1 : nextTerminal.current++,
        }));
        // Rendered at once: restoring looks at what is open.
        flushSync(() => {
          setActiveWorkspace(f);
          setProjects(open);
          setTabs(
            first.map(({ p, tab }) => ({
              id: tab,
              kind: "Claude",
              projectPath: p.path,
            })),
          );
          setTerminals(first.map(({ shell }) => shell));
          setTerminalProjects(
            Object.fromEntries(first.map(({ p, shell }) => [shell, p.path])),
          );
        });
        for (const { p, tab, shell } of first)
          void restoreWorkspace(p, {
            replace: false,
            placeholderTabId: tab,
            shell,
          });
      })
      .catch(report);
    loadRecents();
  }, []);
  useEffect(
    () => localStorage.setItem("levity.layout", JSON.stringify(layout)),
    [layout],
  );
  /** The unfinished merge or rebase of the project at `path`. */
  const [merge, setMerge] = useState<{
    path: string;
    state: MergeState;
  } | null>(null);
  const mergeState = merge && merge.path === folder?.path ? merge.state : null;
  /** Counts the status runs, so an open conflict looks at its file again. */
  const [statusRun, setStatusRun] = useState(0);
  /** Projects with a status run in flight; true when it must run once more. */
  const statusRuns = useRef(new Map<string, boolean>());
  const loadStatus = useCallback(() => {
    const targetPath = folder?.path;
    setStatusRun((n) => n + 1);
    if (!targetPath) {
      setMerge(null);
      gitStatusGen.current++;
      setBranch("");
      setAheadBehind({ ahead: 0, behind: 0 });
      setChanges([]);
      setGitError("");
      setRemoteInfo(null);
      return;
    }
    const runs = statusRuns.current;
    if (runs.has(targetPath)) {
      runs.set(targetPath, true);
      return;
    }
    const run = async () => {
      runs.set(targetPath, false);
      const reqGen = ++gitStatusGen.current;
      const current = () =>
        gitStatusGen.current === reqGen &&
        folderRef.current?.path === targetPath;
      try {
        const s = parseStatus(
          await call<string>("git_status", { projectPath: targetPath }),
        );
        if (current()) {
          setBranch(s.branch);
          setAheadBehind({ ahead: s.ahead, behind: s.behind });
          setChanges(s.changes);
          setGitError("");
          const state = await gitMergeState(targetPath).catch(() => null);
          if (current()) setMerge(state && { path: targetPath, state });
          const info = await gitRemoteInfo(targetPath).catch(() => null);
          if (current()) setRemoteInfo(info);
        }
      } catch (e) {
        if (current()) {
          setGitError(String(e));
          setBranch("");
          setAheadBehind({ ahead: 0, behind: 0 });
          setChanges([]);
          setRemoteInfo(null);
          setMerge(null);
        }
      }
      const again = runs.get(targetPath);
      runs.delete(targetPath);
      if (again && folderRef.current?.path === targetPath) void run();
    };
    void run();
  }, [folder]);
  useEffect(() => setPublishNotice(null), [folder]);
  // Every refresh (and folder change) reloads the status exactly once.
  useEffect(loadStatus, [loadStatus, refresh]);
  const pullRequests = usePullRequests(desktop ? folder?.path : undefined);
  const [changesTab, setChangesTab] = useState<"changes" | "prs">("changes");
  /** Whether agents may open pull requests in the project at `path`. */
  const [autoPr, setAutoPr] = useState<{ path: string; on: boolean } | null>(
    null,
  );
  useEffect(() => {
    const path = folder?.path;
    if (!path || !desktop) return;
    let current = true;
    call<boolean>("auto_pr_get", { projectPath: path })
      .then((on) => current && setAutoPr({ path, on }))
      .catch(() => current && setAutoPr(null));
    return () => {
      current = false;
    };
  }, [folder?.path, refresh]);
  useEffect(() => {
    if (!folder) return;
    // The file watcher does the real work; this is a slow fallback.
    const poll = () => {
      if (!document.hidden) setRefresh((value) => value + 1);
    };
    const timer = setInterval(poll, 15000);
    document.addEventListener("visibilitychange", poll);
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", poll);
    };
  }, [folder]);
  /** Bring open diffs up to date in place, without selecting or reordering them. */
  const reloadDiffs = useCallback(
    (projectPath: string, touched: (path: string) => boolean) => {
      for (const v of viewersRef.current) {
        if (!v.diff || v.projectPath !== projectPath || !touched(v.path))
          continue;
        const reqId = (viewerReqGen.current.get(v.key) ?? 0) + 1;
        viewerReqGen.current.set(v.key, reqId);
        const update = (next: (item: Viewer) => Viewer) => {
          if (viewerReqGen.current.get(v.key) !== reqId) return;
          setViewers((items) =>
            items.map((item) => (item.key === v.key ? next(item) : item)),
          );
        };
        gitFileDiff(v.path, Boolean(v.staged), projectPath).then(
          (fileDiff) =>
            update((item) =>
              !item.error &&
              JSON.stringify(item.fileDiff) === JSON.stringify(fileDiff)
                ? item
                : { ...item, fileDiff, error: undefined },
            ),
          (e) =>
            update((item) =>
              item.fileDiff
                ? item
                : {
                    ...item,
                    error: String(e instanceof Error ? e.message : e),
                  },
            ),
        );
      }
    },
    [],
  );
  useEffect(() => {
    if (!folder || !desktop) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const watchProject = folder.path;
    const changedPaths = new Set<string>();
    let gitChanged = false;
    void onFsChanged(({ paths, git }) => {
      if (git) gitChanged = true;
      if (paths.length) {
        const dirs = new Set<string>();
        for (const raw of paths) {
          const path = raw.replace(/^\.\//, "").replace(/\/+$/, "");
          const cut = path.lastIndexOf("/");
          dirs.add(cut < 0 ? "" : path.slice(0, cut));
          dirs.add(path);
        }
        invalidateFiles(watchProject);
        setFsChange((c) => ({ n: c.n + 1, dirs: [...dirs] }));
        // Auto-reload clean open file buffers for this project when agents/terminals edit them on disk.
        const touchedSet = new Set(
          paths.map((r) => r.replace(/^\.\//, "").replace(/\/+$/, "")),
        );
        touchedSet.forEach((path) => changedPaths.add(path));
        for (const v of viewersRef.current) {
          if (
            isImage(v.path) &&
            v.projectPath === watchProject &&
            touchedSet.has(v.path)
          ) {
            const version = Date.now();
            setViewers((items) =>
              items.map((item) =>
                item.key === v.key ? { ...item, version } : item,
              ),
            );
            if (!isTextImage(v.path)) continue;
          }
          if (
            !v.diff &&
            !v.conflict &&
            !v.dirty &&
            v.projectPath === watchProject &&
            touchedSet.has(v.path)
          ) {
            const reqId = (viewerReqGen.current.get(v.key) ?? 0) + 1;
            viewerReqGen.current.set(v.key, reqId);
            void call<string>("read_file", {
              path: v.path,
              projectPath: watchProject,
            })
              .then((fresh) => {
                if (viewerReqGen.current.get(v.key) !== reqId) return;
                const freshSha = sha256Hex(fresh);
                const text = toLf(fresh);
                setViewers((items) =>
                  items.map((item) =>
                    item.key === v.key &&
                    item.projectPath === watchProject &&
                    !item.dirty
                      ? {
                          ...item,
                          text,
                          disk: fresh,
                          baseSha256: freshSha,
                          error: undefined,
                        }
                      : item,
                  ),
                );
              })
              .catch(() => {});
          }
        }
      }
      clearTimeout(timer);
      timer = setTimeout(() => {
        loadStatus();
        const touched = new Set(changedPaths);
        // The index or HEAD moved: any diff may differ now.
        const all = gitChanged;
        changedPaths.clear();
        gitChanged = false;
        reloadDiffs(watchProject, (path) => all || touched.has(path));
      }, 120);
    })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      clearTimeout(timer);
      unlisten?.();
    };
  }, [folder, loadStatus, reloadDiffs]);
  const loadWindows = () =>
    void call<WindowInfo[]>("windows_list")
      .then((list) => setWindows(Array.isArray(list) ? list : []))
      .catch(() => {});
  const newWindow = async (path?: string) => {
    setFolderMenu(false);
    try {
      await call<string>("window_open", path ? { path } : {});
    } catch (e) {
      report(String(e));
    }
  };
  const focusWindow = async (label: string) => {
    setFolderMenu(false);
    try {
      await call<null>("window_focus", { label });
    } catch (e) {
      report(String(e));
    }
  };
  const openFolderInNewWindow = async () => {
    setFolderMenu(false);
    try {
      const path = await call<string | null>("pick_folder");
      if (path) await call<string>("window_open", { path });
    } catch (e) {
      report(String(e));
    }
  };
  /** ~/Levity Scratch: here when this window has no folder, else in a new window. */
  const openScratch = async () => {
    setFolderMenu(false);
    try {
      const path = await call<string>("scratch_folder");
      if (folder) await call<string>("window_open", { path });
      else await openPath(path);
    } catch (e) {
      report(String(e));
    }
  };
  // Closing a window asks first when an agent is mid-turn, then closes its chats.
  useEffect(() => {
    if (!desktop) return;
    let unlisten: (() => void) | undefined;
    let disposed = false;
    try {
      void getCurrentWindow()
        .onCloseRequested(async (event) => {
          const working = runningWork(
            tabsRef.current,
            chatStatesRef.current,
            sessionStatesRef.current,
          );
          // Edits come back with the window; choices in a conflict do not.
          const hasDirty = viewersRef.current.some(
            (v) => v.dirty && v.conflict,
          );
          if (
            (working || hasDirty) &&
            !(await confirmRef.current(
              "Close window?",
              working && hasDirty
                ? `${working.reason}, and you have unsaved choices in a merge conflict. Close the window anyway?`
                : working
                  ? `${working.reason} in this window. Stop ${working.them} and close the window? Conversations stay in history.`
                  : "You have unsaved choices in a merge conflict. Close without saving them?",
              "Close window",
            ))
          ) {
            event.preventDefault();
            void windowCloseCancelled().catch(() => {});
            return;
          }
          await saveAll();
          // Nothing may save the emptied window.
          restoredProjects.current.clear();
          windowRestored.current = false;
          // Unmounting the chat panels closes their sessions.
          setTabs([]);
          await new Promise((resolve) => setTimeout(resolve, 50));
        })
        .then((fn) => {
          if (disposed) fn();
          else unlisten = fn;
        })
        .catch(() => {});
    } catch {
      // No window API (browser preview).
    }
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);
  const openNewRepoModal = (moveTabId: number | null = null) => {
    setFolderMenu(false);
    setMoveChatId(null);
    setNewRepoMoveTabId(moveTabId);
    if (folder?.path) {
      const cut = folder.path.lastIndexOf("/");
      if (cut > 0) setNewRepoParent(folder.path.slice(0, cut));
    }
    setNewRepoName("");
    setNewRepoGit(true);
    setNewRepoReadme(true);
    setNewRepoModal(true);
  };
  const submitNewRepo = async () => {
    if (!newRepoName.trim() || creatingRepo) return;
    setCreatingRepo(true);
    try {
      const createdPath = await call<string>("create_project", {
        parent: newRepoParent,
        name: newRepoName.trim(),
        gitInit: newRepoGit,
        readme: newRepoReadme,
      });
      const moveId = newRepoMoveTabId;
      setNewRepoModal(false);
      setNewRepoMoveTabId(null);
      if (moveId !== null) await moveChatToProject(moveId, createdPath);
      else await openProjectTab(createdPath);
    } catch (e) {
      report(String(e));
    } finally {
      setCreatingRepo(false);
    }
  };
  const openFolder = async () => {
    setFolderMenu(false);
    try {
      const path = await call<string | null>("pick_folder");
      if (!path) return;
      await openPath(path);
    } catch (e) {
      report(String(e));
    }
  };
  /** Drop everything kept per tab. Every way of closing a tab goes through here. */
  const forgetTab = (id: number) => {
    const without = <T,>(all: Record<number, T>) => {
      if (!(id in all)) return all;
      const next = { ...all };
      delete next[id];
      return next;
    };
    setWrites(without);
    setTouched(without);
    setSessionStates(without);
    setChatStates(without);
    setSessionInfo(without);
    setTeams(without);
    chatHandles.current.delete(id);
    pendingChat.current.delete(id);
    chatCallbacks.current.delete(id);
    chatDrafts.current.delete(id);
  };
  const openPath = async (path: string) => {
    setFolderMenu(false);
    try {
      const dirtyFiles = viewersRef.current.filter((v) => v.dirty);
      if (folder || dirtyFiles.length > 0) {
        const dirtySummary = dirtyFiles
          .slice(0, 3)
          .map((v) => `"${v.path}"`)
          .join(", ");
        const extraCount =
          dirtyFiles.length > 3 ? ` and ${dirtyFiles.length - 3} more` : "";
        const body =
          dirtyFiles.length > 0
            ? `You have unsaved edits in ${dirtySummary}${extraCount}. Switching projects will discard those unsaved edits and stop running agents and terminals.`
            : "Running agents and terminals in this project will be stopped.";
        if (
          !(await confirm(
            "Switch project?",
            body,
            dirtyFiles.length > 0 ? "Discard & switch" : "Switch project",
          ))
        )
          return;
      }
      clearTimeout(saveTimer.current);
      for (const p of projects)
        void flushWorkspaceState(p.path, undefined, false);
      const f = await call<Folder | null>("open_path", { path });
      if (f) {
        forgetFiles();
        restoredProjects.current.clear();
        viewerReqGen.current.clear();
        projectSelection.current.clear();
        gitStatusGen.current++;
        setActiveWorkspace(f);
        setProjects([f]);
        historyByProject.current.clear();
        editorMemory.current.clear();
        setViewers([]);
        setActiveView(null);
        setAmendByProject({});
        commitDraft.current = "";
        setCommitForm((n) => n + 1);
        setBranch("");
        setAheadBehind({ ahead: 0, behind: 0 });
        setChanges([]);
        setGitError("");
        setRemoteInfo(null);
        const firstTab = nextTab.current++;
        setActive(firstTab);
        tabsRef.current.forEach((t) => forgetTab(t.id));
        setTabs([{ id: firstTab, kind: "Claude", projectPath: f.path }]);
        const firstTerm = nextTerminal.current++;
        setTerminals([firstTerm]);
        setTerminalProjects({ [firstTerm]: f.path });
        setActiveTerminal(firstTerm);
        setAllFiles([]);
        setRefresh((v) => v + 1);
        loadRecents();
        void restoreWorkspace(f, { replace: true, shell: firstTerm });
      }
    } catch (e) {
      report(String(e));
    }
  };
  /** Switch to an already-open project (or standalone Chat) tab in this window. */
  const switchProjectTab = async (target: Folder) => {
    if (target.path === activeWorkspaceRef.current?.path) return;
    const prev = activeWorkspaceRef.current;
    if (prev) {
      projectSelection.current.set(prev.path, {
        active: activeRef.current,
        activeView: activeViewRef.current,
        activeTerminal,
      });
      if (!isChatSpace(prev.path)) {
        void flushWorkspaceState(prev.path, {
          active: activeRef.current,
          activeView: activeViewRef.current,
        });
      }
    }
    try {
      gitStatusGen.current++;
      if (!isChatSpace(target.path)) {
        await call<Folder | null>("open_path", {
          path: target.path,
          keepTerminals: true,
        });
      }
      setActiveWorkspace(target);
      setBranch("");
      setAheadBehind({ ahead: 0, behind: 0 });
      setChanges([]);
      setGitError("");
      setRemoteInfo(null);
      const saved = projectSelection.current.get(target.path);
      const targetTabs = tabsRef.current.filter(
        (t) => t.projectPath === target.path,
      );
      const targetTerms = terminals.filter(
        (id) => terminalProjects[id] === target.path,
      );
      setActive(saved?.active ?? targetTabs[0]?.id ?? 0);
      setActiveView(
        isChatSpace(target.path) ? null : (saved?.activeView ?? null),
      );
      setActiveTerminal(
        targetTerms.find((id) => id === saved?.activeTerminal) ??
          targetTerms[0] ??
          0,
      );
      setAllFiles([]);
      setRefresh((v) => v + 1);
    } catch (e) {
      report(String(e));
    }
  };
  /** Open or focus a standalone Chat workspace (not connected to any project). */
  const openChatSpace = (kind: Tab["kind"] = "Claude") => {
    setFolderMenu(false);
    const existing = projectsRef.current.find((p) => isChatSpace(p.path));
    if (existing) {
      if (activeWorkspaceRef.current?.path === CHAT_SPACE_PATH) {
        addTab(kind, { projectPath: CHAT_SPACE_PATH });
        return;
      }
      void switchProjectTab(existing);
      return;
    }
    const prev = activeWorkspaceRef.current;
    if (prev) {
      projectSelection.current.set(prev.path, {
        active: activeRef.current,
        activeView: activeViewRef.current,
        activeTerminal,
      });
      if (!isChatSpace(prev.path)) {
        flushWorkspaceState(prev.path, {
          active: activeRef.current,
          activeView: activeViewRef.current,
        });
      }
    }
    gitStatusGen.current++;
    setProjects((list) =>
      list.some((p) => isChatSpace(p.path)) ? list : [...list, CHAT_SPACE],
    );
    setActiveWorkspace(CHAT_SPACE);
    setActiveView(null);
    setBranch("");
    setAheadBehind({ ahead: 0, behind: 0 });
    setChanges([]);
    setGitError("");
    setRemoteInfo(null);
    const newTabId = nextTab.current++;
    setTabs((list) => [
      ...(prev ? list : list.filter((t) => t.projectPath || t.conversation)),
      { id: newTabId, kind, projectPath: CHAT_SPACE_PATH },
    ]);
    setActive(newTabId);
  };
  /** Move a standalone chat tab into an existing or newly created project folder. */
  const moveChatToProject = async (tabId: number, targetPath: string) => {
    setMoveChatId(null);
    try {
      const existing = projectsRef.current.find((p) => p.path === targetPath);
      let targetFolder: Folder;
      if (existing) {
        targetFolder = existing;
        await call<Folder | null>("open_path", {
          path: targetFolder.path,
          keepTerminals: true,
        });
      } else {
        const f = await call<Folder | null>("open_path", {
          path: targetPath,
          keepTerminals: true,
        });
        if (!f) return;
        targetFolder = f;
        setProjects((list) =>
          list.some((p) => p.path === f.path) ? list : [...list, f],
        );
        const newTermId = nextTerminal.current++;
        setTerminals((list) => [...list, newTermId]);
        setTerminalProjects((m) => ({ ...m, [newTermId]: f.path }));
        setActiveTerminal(newTermId);
        void restoreWorkspace(f, {
          replace: false,
          keepTabId: tabId,
          shell: newTermId,
        });
      }
      const remainingChatTabs = tabsRef.current.filter(
        (t) => t.id !== tabId && isChatSpace(t.projectPath),
      );
      setTabs((list) =>
        list.map((t) =>
          t.id === tabId ? { ...t, projectPath: targetFolder.path } : t,
        ),
      );
      if (remainingChatTabs.length === 0) {
        setProjects((list) => list.filter((p) => !isChatSpace(p.path)));
        projectSelection.current.delete(CHAT_SPACE_PATH);
      }
      gitStatusGen.current++;
      setActiveWorkspace(targetFolder);
      setActive(tabId);
      setActiveView(null);
      setBranch("");
      setAheadBehind({ ahead: 0, behind: 0 });
      setChanges([]);
      setGitError("");
      setRemoteInfo(null);
      setAllFiles([]);
      setRefresh((v) => v + 1);
      loadRecents();
    } catch (e) {
      report(String(e));
    }
  };
  /** Open another project as a new tab in this same window (without stopping current projects). */
  const openProjectTab = async (path?: string) => {
    setFolderMenu(false);
    try {
      const targetPath = path ?? (await call<string | null>("pick_folder"));
      if (!targetPath) return;
      const existing = projects.find((p) => p.path === targetPath);
      if (existing) {
        await switchProjectTab(existing);
        return;
      }
      if (!activeWorkspace) {
        await openPath(targetPath);
        return;
      }
      projectSelection.current.set(activeWorkspace.path, {
        active,
        activeView,
        activeTerminal,
      });
      if (!isChatSpace(activeWorkspace.path)) {
        void flushWorkspaceState(activeWorkspace.path, { active, activeView });
      }
      gitStatusGen.current++;
      const f = await call<Folder | null>("open_path", {
        path: targetPath,
        keepTerminals: true,
      });
      if (!f) return;
      setProjects((list) =>
        list.some((p) => p.path === f.path) ? list : [...list, f],
      );
      setActiveWorkspace(f);
      setBranch("");
      setAheadBehind({ ahead: 0, behind: 0 });
      setChanges([]);
      setGitError("");
      setRemoteInfo(null);
      const newTabId = nextTab.current++;
      setTabs((list) => [
        ...list,
        { id: newTabId, kind: "Claude", projectPath: f.path },
      ]);
      setActive(newTabId);
      setActiveView(null);
      const newTermId = nextTerminal.current++;
      setTerminals((list) => [...list, newTermId]);
      setTerminalProjects((m) => ({ ...m, [newTermId]: f.path }));
      setActiveTerminal(newTermId);
      setAllFiles([]);
      setRefresh((v) => v + 1);
      loadRecents();
      void restoreWorkspace(f, {
        replace: false,
        placeholderTabId: newTabId,
        shell: newTermId,
      });
    } catch (e) {
      report(String(e));
    }
  };
  /** Close one project tab in this window, confirming if an agent is mid-turn or buffers are dirty. */
  const closeProjectTab = async (path: string) => {
    const pTabs = tabsRef.current.filter((t) => t.projectPath === path);
    const working = runningWork(
      pTabs,
      chatStatesRef.current,
      sessionStatesRef.current,
    );
    const dirtyFiles = viewersRef.current.filter(
      (v) => v.projectPath === path && v.dirty,
    );
    if (working || dirtyFiles.length > 0) {
      const dirtySummary = dirtyFiles
        .slice(0, 3)
        .map((v) => `"${v.path}"`)
        .join(", ");
      const extraCount =
        dirtyFiles.length > 3 ? ` and ${dirtyFiles.length - 3} more` : "";
      const body =
        working && dirtyFiles.length > 0
          ? `${working.reason}, and you have unsaved edits in ${dirtySummary}${extraCount}. Stop ${working.them}, discard unsaved edits, and close this project tab?`
          : dirtyFiles.length > 0
            ? `You have unsaved edits in ${dirtySummary}${extraCount}. Close this project tab without saving?`
            : `${working?.reason} in this project. Stop ${working?.them} and close the tab?`;
      if (
        !(await confirm(
          "Close project tab?",
          body,
          dirtyFiles.length > 0 ? "Discard & close" : "Close project",
        ))
      )
        return;
    }
    if (!isChatSpace(path)) {
      void flushWorkspaceState(path, undefined, false);
      restoredProjects.current.delete(path);
      void call("close_project_path", { path }).catch(() => {});
    }
    const remaining = projects.filter((p) => p.path !== path);
    const pTermIds = new Set(
      terminals.filter((id) => terminalProjects[id] === path),
    );
    setProjects(remaining);
    tabsRef.current
      .filter((t) => t.projectPath === path)
      .forEach((t) => forgetTab(t.id));
    setTabs((list) => list.filter((t) => t.projectPath !== path));
    forgetFiles(path);
    historyByProject.current.delete(path);
    for (const v of viewers)
      if (v.projectPath === path) editorMemory.current.delete(v.key);
    setViewers((list) => list.filter((v) => v.projectPath !== path));
    setAmendByProject((m) => {
      const next = { ...m };
      delete next[path];
      return next;
    });
    setTerminals((list) => list.filter((id) => !pTermIds.has(id)));
    setTerminalProjects((m) => {
      const next = { ...m };
      for (const id of pTermIds) delete next[id];
      return next;
    });
    projectSelection.current.delete(path);
    if (activeWorkspace?.path === path) {
      const nextProj = remaining[remaining.length - 1] ?? null;
      if (nextProj) {
        await switchProjectTab(nextProj);
      } else {
        gitStatusGen.current++;
        setActiveWorkspace(null);
        setActive(0);
        setActiveView(null);
        setActiveTerminal(0);
      }
    }
  };
  /** Reopen the tabs and viewers saved for this folder. */
  const restoreWorkspace = async (
    f: Folder,
    /** `shell` is the one the project was opened with. */
    opts: {
      replace: boolean;
      placeholderTabId?: number;
      keepTabId?: number;
      shell: number;
    },
  ) => {
    restoredProjects.current.delete(f.path);
    const select = (change: Partial<Selection>) =>
      projectSelection.current.set(f.path, {
        active: 0,
        activeView: null,
        activeTerminal: 0,
        ...projectSelection.current.get(f.path),
        ...change,
      });
    try {
      const saved = (await workspaceStateGet(f.path)) as SavedWorkspace | null;
      if (
        projectsRef.current.length > 0 &&
        !projectsRef.current.some((p) => p.path === f.path)
      ) {
        return;
      }
      if (saved && Array.isArray(saved.tabs) && saved.tabs.length) {
        const kinds: Tab["kind"][] = [
          "Claude",
          "Codex",
          "Antigravity",
          "Local",
        ];
        const validTabs = saved.tabs.filter((t) => kinds.includes(t.kind));
        const restored: Tab[] = validTabs.map((t) => ({
          id: nextTab.current++,
          kind: t.kind,
          projectPath: f.path,
          // Terminal CLIs are not respawned until asked to.
          terminal: t.terminal || undefined,
          started: false,
          resume: t.terminal ? undefined : t.conversation,
          conversation: t.terminal ? undefined : t.conversation,
          title: t.title,
          renamed: t.renamed,
          draft: t.draft,
        }));
        if (restored.length) {
          const restoredActive =
            opts.keepTabId ?? (restored[saved.active] ?? restored[0]).id;
          tabsRef.current
            .filter(
              (t) =>
                (opts.replace || t.projectPath === f.path) &&
                t.id !== opts.keepTabId,
            )
            .forEach((t) => forgetTab(t.id));
          for (const t of restored)
            if (t.draft) chatDrafts.current.set(t.id, t.draft);
          // Show file badges even before background conversations are opened.
          const badges: Record<number, string[]> = {};
          validTabs.forEach((t, i) => {
            if (Array.isArray(t.touched)) badges[restored[i].id] = t.touched;
          });
          setTouched((all) => ({ ...all, ...badges }));
          if (opts.replace) {
            setTabs(restored);
          } else {
            setTabs((list) => [
              ...list.filter(
                (t) =>
                  t.id === opts.keepTabId ||
                  (t.id !== opts.placeholderTabId && t.projectPath !== f.path),
              ),
              ...restored,
            ]);
          }
          if (folderRef.current?.path === f.path) {
            setActive(restoredActive);
          } else {
            select({ active: restoredActive });
          }
        }
      }
      if (Array.isArray(saved?.expanded)) {
        const expanded = saved.expanded;
        setExpandedDirs((all) => ({ ...all, [f.path]: expanded }));
      }
      if (typeof saved?.terminals === "number") {
        const ids = Array.from({ length: saved.terminals }, (_, i) =>
          i ? nextTerminal.current++ : opts.shell,
        );
        setTerminals((list) => [
          ...list.filter((id) => id !== opts.shell),
          ...ids,
        ]);
        setTerminalProjects((m) => ({
          ...m,
          ...Object.fromEntries(ids.map((id) => [id, f.path])),
        }));
        const shown = ids[saved.activeTerminal ?? 0] ?? ids[0] ?? 0;
        if (folderRef.current?.path === f.path) setActiveTerminal(shown);
        else select({ activeTerminal: shown });
      }
      const views = Array.isArray(saved?.viewers) ? saved.viewers : [];
      for (const v of views)
        if (v.diff) await openDiff(v.path, Boolean(v.staged), f.path);
        else {
          await openFile(v.path, { projectPath: f.path });
          const { draft, baseSha256 } = v;
          if (draft === undefined) continue;
          const key = viewerKey(f.path, v.path, false);
          // The old base makes a save ask when the file has changed since, or is gone.
          setViewers((items) =>
            items.map((item) =>
              item.key === key && draft !== item.text
                ? { ...item, draft, dirty: true, baseSha256, error: undefined }
                : item,
            ),
          );
        }
      if (views.length) {
        const target = views[saved!.activeViewer];
        const targetKey = target
          ? viewerKey(
              f.path,
              target.path,
              Boolean(target.diff),
              Boolean(target.staged),
            )
          : null;
        if (folderRef.current?.path === f.path) {
          setActiveView(targetKey);
        } else {
          select({ activeView: targetKey });
        }
      }
    } catch {
      /* nothing saved, or the backend can't restore: start fresh */
    }
    restoredProjects.current.add(f.path);
    saveSoon();
  };
  const closeAgent = async (id: number) => {
    // Refs, not this render's values: shortcuts can fire before a re-render.
    const tab = tabsRef.current.find((t) => t.id === id);
    if (!tab) return;
    const working =
      !tab.terminal && runningWork([tab], chatStatesRef.current, {});
    if (
      working &&
      !(await confirm(
        `Close ${tab.kind} chat?`,
        `${
          isBackgroundState(chatStatesRef.current[id])
            ? working.reason
            : "The agent is still working"
        }. Stop ${working.them} and close this tab? The conversation stays in history.`,
        "Close tab",
      ))
    )
      return;
    if (
      tab.terminal &&
      tab.started &&
      !(await confirm(
        "Close agent session?",
        `Stop this ${tab.kind} process and close its tab?`,
        "Close session",
      ))
    )
      return;
    setTabs((items) => items.filter((item) => item.id !== id));
    forgetTab(id);
    if (isChatSpace(tab.projectPath)) {
      const remainingChatTabs = tabsRef.current.filter(
        (item) => item.id !== id && isChatSpace(item.projectPath),
      );
      if (remainingChatTabs.length === 0) {
        const remaining = projectsRef.current.filter(
          (p) => !isChatSpace(p.path),
        );
        setProjects(remaining);
        projectSelection.current.delete(CHAT_SPACE_PATH);
        if (isChatSpace(activeWorkspaceRef.current?.path)) {
          const nextProj = remaining[remaining.length - 1] ?? null;
          if (nextProj) void switchProjectTab(nextProj);
          else {
            setActiveWorkspace(null);
            setActive(0);
            setActiveView(null);
          }
        }
      }
    }
  };
  const newTerminal = () => {
    const id = nextTerminal.current++;
    setTerminals((t) => [...t, id]);
    if (folder) setTerminalProjects((m) => ({ ...m, [id]: folder.path }));
    setActiveTerminal(id);
  };
  const closeTerminal = async (id: number) => {
    if (
      folder &&
      !(await confirm(
        "Close terminal?",
        "Any command running in this terminal will be stopped.",
        "Close terminal",
      ))
    )
      return;
    setTerminals((items) => items.filter((item) => item !== id));
    setTerminalProjects((m) => {
      const next = { ...m };
      delete next[id];
      return next;
    });
    const next = projectTerminals.find((item) => item !== id) ?? 0;
    setActiveTerminal((current) => (current === id ? next : current));
  };
  const startAgent = () => {
    if (!folder) {
      void openFolder();
      return;
    }
    setTabs((items) =>
      items.map((tab) => (tab.id === active ? { ...tab, started: true } : tab)),
    );
  };
  const historyKey = viewer?.projectPath ?? folder?.path ?? "";
  const definitionHistory = historyByProject.current.get(historyKey) ?? [];
  const goToLocation = (target: DefinitionLocation) =>
    void openFile(target.path, { ...target, projectPath: historyKey });
  const openFile = async (
    path: string,
    opts?: {
      line?: number;
      column?: number;
      matchLength?: number;
      projectPath?: string;
      forceReload?: boolean;
    },
  ) => {
    // Folders are expanded in the tree, never opened as files.
    if (!path || path.endsWith("/")) return;
    setQuick(false);
    const targetProject = opts?.projectPath ?? folderRef.current?.path;
    const key = viewerKey(targetProject, path, false);
    const jump =
      opts?.line && opts.line > 0
        ? {
            line: opts.line,
            column: opts.column,
            matchLength: opts.matchLength,
            seq: jumpSeq.current++,
          }
        : undefined;

    if (!opts?.forceReload) {
      const existing = viewersRef.current.find((v) => v.key === key);
      if (existing?.dirty || (existing && jump && !existing.error)) {
        if (jump) {
          setViewers((items) =>
            items.map((item) =>
              item.key === key ? { ...item, jumpTo: jump, asText: true } : item,
            ),
          );
        }
        if (folderRef.current?.path === targetProject) setActiveView(key);
        return;
      }
    }

    const reqId = (viewerReqGen.current.get(key) ?? 0) + 1;
    viewerReqGen.current.set(key, reqId);
    const applyResult = (next: Viewer) => {
      if (viewerReqGen.current.get(key) !== reqId) return;
      if (
        targetProject &&
        projectsRef.current.length > 0 &&
        !projectsRef.current.some((p) => p.path === targetProject)
      ) {
        return;
      }
      setViewers((items) => {
        const prev = items.find((item) => item.key === key);
        if (prev?.dirty && !opts?.forceReload) {
          return jump
            ? items.map((item) =>
                item.key === key ? { ...item, jumpTo: jump } : item,
              )
            : items;
        }
        return [...items.filter((item) => item.key !== key), next];
      });
      if (folderRef.current?.path === targetProject) {
        setActiveView(key);
      }
    };
    if (isImage(path) && !isTextImage(path)) {
      applyResult({
        key,
        path,
        projectPath: targetProject,
        text: "",
        diff: false,
        version: Date.now(),
      });
      return;
    }
    try {
      const text = await call<string>("read_file", {
        path,
        ...(targetProject ? { projectPath: targetProject } : {}),
      });
      applyResult({
        key,
        path,
        projectPath: targetProject,
        text: toLf(text),
        disk: text,
        baseSha256: sha256Hex(text),
        diff: false,
        jumpTo: jump,
        version: Date.now(),
        asText: Boolean(jump),
      });
    } catch (e) {
      applyResult({
        key,
        path,
        projectPath: targetProject,
        text: "",
        diff: false,
        error: String(e instanceof Error ? e.message : e),
      });
    }
  };
  const showAsText = (key: string, asText: boolean) =>
    setViewers((items) =>
      items.map((item) => (item.key === key ? { ...item, asText } : item)),
    );
  const openDiff = async (
    path: string,
    staged: boolean,
    projectPath?: string,
  ) => {
    const targetProject = projectPath ?? folderRef.current?.path;
    const key = viewerKey(targetProject, path, true, staged);
    const base: Viewer = {
      key,
      path,
      projectPath: targetProject,
      text: "",
      diff: true,
      staged,
    };
    const reqId = (viewerReqGen.current.get(key) ?? 0) + 1;
    viewerReqGen.current.set(key, reqId);
    setViewers((items) => {
      const existing = items.find((item) => item.key === key);
      return [...items.filter((item) => item.key !== key), existing ?? base];
    });
    if (folderRef.current?.path === targetProject) {
      setActiveView(key);
    }
    try {
      const fileDiff = await gitFileDiff(path, staged, targetProject);
      if (viewerReqGen.current.get(key) !== reqId) return;
      setViewers((items) =>
        items.map((item) => (item.key === key ? { ...base, fileDiff } : item)),
      );
    } catch (e) {
      if (viewerReqGen.current.get(key) !== reqId) return;
      const error = String(e instanceof Error ? e.message : e);
      setViewers((items) =>
        items.map((item) => (item.key === key ? { ...base, error } : item)),
      );
    }
  };
  const openConflict = (path: string, projectPath?: string) => {
    const targetProject = projectPath ?? folderRef.current?.path;
    const key = conflictKey(targetProject, path);
    setViewers((items) =>
      items.some((item) => item.key === key)
        ? items
        : [
            ...items,
            {
              key,
              path,
              projectPath: targetProject,
              text: "",
              diff: false,
              conflict: true,
            },
          ],
    );
    setActiveView(key);
  };
  /** Merges `name`, or without it the new commits on the remote. */
  const startMerge = async (name?: string) => {
    if (!folder) return;
    const ok = await confirm(
      name ? `Merge ${name}?` : "Merge the new commits?",
      name
        ? `This brings the commits of "${name}" into "${branch}". If both changed the same lines, you choose what to keep.`
        : `"${branch}" and its remote branch both have new commits, so pulling needs a merge. If both changed the same lines, you choose what to keep.`,
      "Merge",
    );
    if (!ok) return;
    setBranchMenu(false);
    setBusy(true);
    try {
      const { conflicts, message } = await gitMergeStart(name, folder.path);
      setPublishNotice(conflicts ? null : { text: message });
    } catch (e) {
      report(String(e));
    } finally {
      setBusy(false);
      setRefresh((v) => v + 1);
    }
  };
  /** Commits the merge, or goes back to how it was before. */
  const endMerge = async (finish: boolean) => {
    if (busy || !folder || !mergeState) return;
    const path = folder.path;
    if (
      !finish &&
      !(await confirm(
        `Cancel the ${mergeState.kind}?`,
        "Everything goes back to how it was before. What you resolved so far is lost.",
        `Cancel ${mergeState.kind}`,
      ))
    )
      return;
    setBusy(true);
    try {
      const text = await (finish ? gitMergeFinish : gitMergeAbort)(path);
      setPublishNotice({ text });
      setViewers((items) =>
        items.filter((item) => !item.conflict || item.projectPath !== path),
      );
    } catch (e) {
      report(String(e));
    } finally {
      setBusy(false);
      setRefresh((v) => v + 1);
    }
  };
  const askToResolve = (paths: string[], projectPath?: string) => {
    if (mergeState)
      toChat(resolvePrompt(mergeState, paths), "send", undefined, projectPath);
  };
  const openPublishModal = async (defaultTab?: "github" | "remote") => {
    if (!folder) return;
    setPublishError("");
    const sanitized =
      folder.name
        .trim()
        .replace(/[^A-Za-z0-9._-]+/g, "-")
        .replace(/^-+|-+$/g, "") || "repo";
    setRepoName(sanitized);
    setRepoDesc("");
    setRepoVisibility("public");
    const existingOrigin = remoteInfo?.remotes.find((r) => r.name === "origin");
    setRemoteName("origin");
    setRemoteUrl(existingOrigin?.url ?? "");
    setPushAfterLink(remoteInfo?.hasCommits ?? true);
    setPublishTab(defaultTab ?? (existingOrigin ? "remote" : "github"));
    setPublishModal(true);
    setGhChecking(true);
    try {
      const status = await ghStatus();
      setGhInfo(status);
    } catch {
      setGhInfo({ installed: false, authenticated: false });
    } finally {
      setGhChecking(false);
    }
  };
  const refreshGhStatus = async () => {
    setGhChecking(true);
    try {
      setGhInfo(await ghStatus());
    } catch {
      setGhInfo({ installed: false, authenticated: false });
    } finally {
      setGhChecking(false);
    }
  };
  const submitPublishGithub = async () => {
    if (publishBusy || !repoName.trim()) return;
    setPublishBusy(true);
    setPublishError("");
    try {
      const url = await gitPublishGithub({
        name: repoName.trim(),
        visibility: repoVisibility,
        description: repoDesc.trim() || undefined,
        push: remoteInfo?.hasCommits ?? false,
      });
      setPublishModal(false);
      setPublishNotice({
        text: remoteInfo?.hasCommits
          ? "Repository created on GitHub and pushed."
          : "Repository created on GitHub. Make a commit to push.",
        url: url.startsWith("http") ? url : undefined,
      });
      setRefresh((v) => v + 1);
    } catch (e) {
      setPublishError(String(e));
    } finally {
      setPublishBusy(false);
    }
  };
  const submitAddRemote = async () => {
    if (publishBusy || !remoteUrl.trim()) return;
    setPublishBusy(true);
    setPublishError("");
    try {
      const url = await gitAddRemote({
        name: remoteName.trim() || "origin",
        url: remoteUrl.trim(),
        push: pushAfterLink && (remoteInfo?.hasCommits ?? false),
      });
      setPublishModal(false);
      setPublishNotice({
        text:
          pushAfterLink && remoteInfo?.hasCommits
            ? `Remote "${remoteName.trim() || "origin"}" linked and pushed.`
            : `Remote "${remoteName.trim() || "origin"}" configured.`,
        url: url.startsWith("http") ? url : undefined,
      });
      setRefresh((v) => v + 1);
    } catch (e) {
      setPublishError(String(e));
    } finally {
      setPublishBusy(false);
    }
  };
  const toggleAutoPr = async () => {
    const path = folderRef.current?.path;
    if (!path || autoPr?.path !== path) return;
    try {
      const on = await call<boolean>("auto_pr_set", {
        projectPath: path,
        on: !autoPr.on,
      });
      setAutoPr({ path, on });
    } catch (e) {
      report(String(e));
    }
  };
  const action = async (act: string, path?: string): Promise<boolean> => {
    if (busy) return false;
    if (act === "push" && remoteInfo && remoteInfo.remotes.length === 0) {
      void openPublishModal();
      return false;
    }
    const targetProject = folderRef.current?.path;
    setBusy(true);
    try {
      await call("git_action", {
        action: act,
        path,
        message: commitDraft.current,
        ...(targetProject ? { projectPath: targetProject } : {}),
      });
      if (act === "commit" || act === "amend") {
        commitDraft.current = "";
        saveSoon();
        if (targetProject) {
          setAmendByProject((m) => ({ ...m, [targetProject]: false }));
        }
      }
      setRefresh((v) => v + 1);
      return true;
    } catch (e) {
      const message = String(e);
      // Both sides have new commits: git pulls that only with a merge.
      if (act === "pull" && /fast-forward|diverg/i.test(message))
        void startMerge();
      else report(message);
      return false;
    } finally {
      setBusy(false);
    }
  };
  const addTab = (kind: Tab["kind"], extra: Partial<Tab> = {}) => {
    const id = nextTab.current++;
    const projectPath = extra.projectPath ?? activeWorkspace?.path;
    setTabs((t) => [
      ...t,
      {
        id,
        kind,
        projectPath,
        ...extra,
        started: Boolean(extra.terminal && folder && desktop),
      },
    ]);
    setActive(id);
    setMenu(false);
    setViewer(null);
    return id;
  };
  /** Tabs that show the native chat UI. */
  const isChatTab = (t: Tab) =>
    !t.terminal &&
    (t.kind === "Local" || Boolean((t.projectPath || folder) && desktop));
  /** Route text to the active (or newest) chat tab in the target project, or a specific agent kind. */
  const toChat = (
    text: string,
    mode: "insert" | "send" | "focus",
    preferredKind?: Tab["kind"],
    targetProjectPath?: string,
  ) => {
    const targetProject = targetProjectPath ?? folderRef.current?.path;
    const scopedTabs = tabs.filter(
      (t) =>
        !targetProject || !t.projectPath || t.projectPath === targetProject,
    );
    const target = preferredKind
      ? (scopedTabs.find(
          (t) => t.id === active && isChatTab(t) && t.kind === preferredKind,
        ) ??
        [...scopedTabs]
          .reverse()
          .find((t) => isChatTab(t) && t.kind === preferredKind))
      : (scopedTabs.find((t) => t.id === active && isChatTab(t)) ??
        [...scopedTabs].reverse().find(isChatTab));
    let id: number;
    if (target) {
      id = target.id;
      setActive(id);
      setActiveView(null);
    } else
      id = addTab(
        preferredKind ?? "Local",
        targetProject ? { projectPath: targetProject } : {},
      );
    const handle = chatHandles.current.get(id);
    if (handle) {
      if (mode === "insert") handle.insert(text);
      else if (mode === "send") handle.send(text);
      else handle.focus();
    } else pendingChat.current.set(id, { text, mode });
  };
  const changeTab = (id: number, change: Partial<Tab>) =>
    setTabs((items) =>
      items.map((t) => (t.id === id ? { ...t, ...change } : t)),
    );
  const renameChat = (id: number, title: string) => {
    const { conversation } = tabs.find((t) => t.id === id) ?? {};
    changeTab(id, { title, renamed: !conversation });
    if (conversation)
      chatRename(conversation, title).catch((e) => report(String(e)));
  };
  /** Gives an agent a job of its own: a fresh session, or the unused one on screen. */
  const startSession = (text: string) => {
    const same = projectTabs.find(
      (t) => t.job === text && isWorkingState(chatStates[t.id]),
    );
    if (same) {
      setActive(same.id);
      setActiveView(null);
      return;
    }
    const tab = projectTabs.find((t) => t.id === active);
    if (tab && isChatTab(tab) && !tab.title && !tab.conversation) {
      changeTab(tab.id, { job: text });
      return toChat(text, "send");
    }
    pendingChat.current.set(addTab(tab?.kind ?? "Claude", { job: text }), {
      text,
      mode: "send",
    });
  };
  const registerChat = (id: number, handle: ChatHandle | null) => {
    if (!handle) {
      chatHandles.current.delete(id);
      return;
    }
    chatHandles.current.set(id, handle);
    const pending = pendingChat.current.get(id);
    if (pending) {
      pendingChat.current.delete(id);
      if (pending.mode === "insert") handle.insert(pending.text);
      else if (pending.mode === "send") handle.send(pending.text);
      else handle.focus();
    }
  };
  const stable = useStableCallbacks({ toChat, addTab, registerChat, report });
  /** One set of ChatPanel callbacks per tab, so a memoised panel can skip renders. */
  const callbacksFor = (id: number, kind: Tab["kind"]) => {
    const known = chatCallbacks.current.get(id);
    if (known) return known;
    const isOpen = () => tabsRef.current.some((t) => t.id === id);
    const updateTab = (change: (tab: Tab) => Tab) =>
      setTabs((items) => items.map((t) => (t.id === id ? change(t) : t)));
    const created: ChatCallbacks = {
      onDraft: (text) => {
        if (text === (chatDrafts.current.get(id) ?? "")) return;
        chatDrafts.current.set(id, text);
        saveSoon();
      },
      onConversation: (conversation) => {
        const tab = tabsRef.current.find((t) => t.id === id);
        if (conversation && tab?.renamed && tab.title)
          chatRename(conversation, tab.title).catch((e) =>
            stable.report(String(e)),
          );
        updateTab((t) =>
          conversation
            ? { ...t, conversation }
            : {
                ...t,
                conversation: undefined,
                resume: undefined,
                title: undefined,
                renamed: undefined,
                job: undefined,
              },
        );
      },
      onWrites: (data) => {
        if (isOpen()) setWrites((prev) => ({ ...prev, [id]: data }));
      },
      onTeam: (view) => {
        if (isOpen()) setTeams((all) => ({ ...all, [id]: view }));
      },
      onTouched: (paths) => {
        if (isOpen())
          setTouched((all) =>
            (all[id] ?? []).join("\n") === paths.join("\n")
              ? all
              : { ...all, [id]: paths },
          );
      },
      onHandoff: (target, prompt, mode) =>
        stable.toChat(
          prompt,
          mode,
          kindOf(target),
          tabsRef.current.find((t) => t.id === id)?.projectPath,
        ),
      onOpenTerminal:
        kind === "Local"
          ? undefined
          : () => void stable.addTab(kind, { terminal: true }),
      onHistory: () => setHistory(true),
      onOpenSettings: () => {
        setSettingsTab("models");
        setSettings(true);
      },
      onMoveToProject: () => setMoveChatId(id),
      onTitle: (title) =>
        updateTab((t) => ({ ...t, title: title || undefined })),
      onState: (state, note) => {
        if (!isOpen()) return;
        setChatStates((states) =>
          states[id] === state ? states : { ...states, [id]: state },
        );
        const watching = watched.current === id && document.hasFocus();
        const now = Date.now();
        setSessionInfo((all) => ({
          ...all,
          [id]: nextInfo(all[id], state, note, watching, now),
        }));
      },
      handleRef: (handle) => {
        stable.registerChat(id, handle);
        return () => stable.registerChat(id, null);
      },
    };
    chatCallbacks.current.set(id, created);
    return created;
  };
  const reopenChat = (conversation: ConversationSummary) => {
    setHistory(false);
    const existing = tabs.find(
      (t) => t.resume === conversation.id || t.conversation === conversation.id,
    );
    if (existing) {
      setActive(existing.id);
      setActiveView(null);
      return;
    }
    addTab(kindOf(conversation.agent), {
      resume: conversation.id,
      title: conversation.title || undefined,
    });
  };
  const openSearch = (initial?: string) => {
    setFocusMode(false);
    setQuick(false);
    if (initial !== undefined) setSearchQuery(initial);
    setLayout((l) => ({ ...l, files: true }));
    setSearchFocus((n) => n + 1);
  };
  const openQuick = () => {
    if (!folder) {
      void openFolder();
      return;
    }
    setQuick(true);
  };
  useEffect(() => {
    if (!quick || !folder) {
      setAllFiles([]);
      return;
    }
    let alive = true;
    folderFiles(folder.path).then(
      (files) => alive && setAllFiles(files),
      (e) => alive && report(String(e)),
    );
    return () => {
      alive = false;
    };
  }, [quick, folder?.path]);
  const { onShortcut } = useStableCallbacks({
    onShortcut: (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;
      if (hasModifier(e) && e.shiftKey && e.key.toLowerCase() === "m") {
        e.preventDefault();
        setFocusMode((v) => !v);
        return;
      }
      if (e.key === "Escape") {
        if (focusMode && !settings && !quick && !palette && !menu) {
          setFocusMode(false);
          return;
        }
        const inEditor =
          e.target instanceof Element &&
          Boolean(e.target.closest(".cm-editor"));
        if (viewer && !inEditor && !quick) closeViewer(viewer.key);
        setQuick(false);
        setSettings(false);
        setHistory(false);
        setMenu(false);
        setActivityOpen(false);
        setMoveChatId(null);
        if (!publishBusy) setPublishModal(false);
      }
      if (!hasModifier(e)) return;
      const key = e.key.toLowerCase();
      if (key === "c" && e.shiftKey) {
        e.preventDefault();
        document.getElementById("commit")?.focus();
      }
      if (key === "f" && e.shiftKey) {
        e.preventDefault();
        if (folder) openSearch();
        return;
      }
      if (key === "a" && e.shiftKey) {
        e.preventDefault();
        setActivityOpen((v) => !v);
        return;
      }

      if (key === "n" && e.shiftKey) {
        e.preventDefault();
        void newWindow();
        return;
      }
      if (key === "l" || (key === "n" && !e.shiftKey)) {
        e.preventDefault();
        if (key === "n") addTab("Local");
        else toChat("", "focus");
      }
      if (key === "k") {
        e.preventDefault();
        setPalette((v) => !v);
        return;
      }
      if (["b", "j", "p", "t", "w"].includes(key)) {
        e.preventDefault();
        if (key === "b")
          setLayout((l) => ({
            ...l,
            [e.shiftKey ? "changes" : "files"]:
              !l[e.shiftKey ? "changes" : "files"],
          }));
        if (key === "j") setLayout((l) => ({ ...l, terminal: !l.terminal }));
        if (key === "t") {
          if (e.shiftKey) setMenu(true);
          else newSession();
        }
        if (key === "p") void openQuick();
        if (key === "w") {
          if (viewer) closeViewer(viewer.key);
          else void closeAgent(active);
        }
      }
      if (/^[1-9]$/.test(e.key)) {
        const tab = projectTabs[Number(e.key) - 1];
        if (tab) {
          setActive(tab.id);
          setActiveView(null);
        }
      }
    },
  });
  useEffect(() => {
    window.addEventListener("keydown", onShortcut);
    return () => window.removeEventListener("keydown", onShortcut);
  }, [onShortcut]);
  const drag = (
    e: React.PointerEvent,
    which: "leftWidth" | "rightWidth" | "terminalHeight" | "sessions",
  ) => {
    e.preventDefault();
    const start = e.clientX;
    const y = e.clientY;
    const original = layout[which];
    const room = e.currentTarget.parentElement?.clientHeight || 1;
    const move = (event: PointerEvent) => {
      if (which === "sessions") {
        const share = original + ((event.clientY - y) / room) * 100;
        setLayout((l) => ({
          ...l,
          sessions: Math.max(15, Math.min(80, share)),
        }));
        return;
      }
      const delta =
        which === "terminalHeight"
          ? y - event.clientY
          : which === "rightWidth"
            ? start - event.clientX
            : event.clientX - start;
      setLayout((l) => ({
        ...l,
        [which]: Math.max(
          which === "terminalHeight" ? 120 : 180,
          Math.min(which === "terminalHeight" ? 500 : 420, original + delta),
        ),
      }));
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  };
  // For the diff on screen; stable, so DiffView only renders when its data changes.
  const diffActions = useStableCallbacks({
    onStage: () => {
      if (!viewer) return;
      const { key, path, projectPath } = viewer;
      const staged = Boolean(viewer.staged);
      void action(staged ? "unstage" : "stage", path).then((ok) => {
        if (!ok) return;
        closeViewer(key);
        void openDiff(path, !staged, projectPath);
      });
    },
    onStageHunk: (hunkIndex: number) => {
      const shown = viewer?.fileDiff?.hunks[hunkIndex];
      if (!viewer || !shown) return;
      const { path, projectPath } = viewer;
      const staged = Boolean(viewer.staged);
      setBusy(true);
      void (async () => {
        // The backend only takes an index into the diff as it is right now.
        const fresh = await gitFileDiff(path, staged, projectPath);
        const index = findHunk(shown, fresh.hunks);
        if (index >= 0) {
          await gitStageHunk(path, index, staged, projectPath);
          setRefresh((v) => v + 1);
        } else
          report(
            `"${path}" changed since this diff was loaded, so nothing was ${staged ? "unstaged" : "staged"}. The diff is up to date now: check the hunk and try again.`,
          );
        await openDiff(path, staged, projectPath);
      })()
        .catch((e) => report(String(e)))
        .finally(() => setBusy(false));
    },
    onReview: (text: string) => {
      if (viewer)
        toChat(
          `Please review this diff for \`${viewer.path}\`. Point out bugs, risky changes and anything unclear.\n\n\`\`\`diff\n${diffContext(text)}\n\`\`\``,
          "send",
          undefined,
          viewer.projectPath,
        );
    },
    onRefresh: () => {
      if (viewer)
        void openDiff(viewer.path, Boolean(viewer.staged), viewer.projectPath);
    },
    onEditor: () => {
      if (viewer)
        void call("open_in_editor", {
          path: viewer.path,
          ...(viewer.projectPath ? { projectPath: viewer.projectPath } : {}),
        }).catch((e) => report(String(e)));
    },
    onClose: () => {
      if (viewer) closeViewer(viewer.key);
    },
  });
  /** What restarting for an update would interrupt. */
  const updateWarnings = () => {
    const working = runningWork(tabs, chatStates, sessionStates);
    return [
      working && `${working.reason}. Updating stops ${working.them}.`,
      viewers.some((v) => v.dirty && v.conflict) &&
        "You have unsaved choices in a merge conflict, which would be lost.",
      windows.length > 1 &&
        "Other Levity windows restart too, which stops their agents.",
    ].filter((text): text is string => Boolean(text));
  };
  /** "Claude 2", or the conversation title. */
  const tabLabel = (tab: Tab) =>
    tab.title ??
    `${tab.kind} ${
      tabs.slice(0, tabs.indexOf(tab) + 1).filter((t) => t.kind === tab.kind)
        .length
    }`;
  const openSession = async (id: number) => {
    const project = projects.find(
      (p) => p.path === tabs.find((t) => t.id === id)?.projectPath,
    );
    if (project && project.path !== activeWorkspace?.path)
      await switchProjectTab(project);
    setActive(id);
    setActiveView(null);
  };
  const newSession = () =>
    addTab(tabs.find((t) => t.id === active)?.kind ?? "Claude");
  const touchedBy = (path: string) =>
    projectTabs.filter((t) => touched[t.id]?.includes(path));
  const touchedAll = new Set(projectTabs.flatMap((t) => touched[t.id] ?? []));
  const shared = [...touchedAll].filter((p) => touchedBy(p).length >= 2);
  const conflicted = new Set(mergeState?.conflicts.map((c) => c.path));
  const settled = changes.filter((c) => !conflicted.has(c.path));
  const staged = settled.filter((c) => c.x !== " " && c.x !== "?");
  const unstaged = settled.filter((c) => c.y !== " " || c.x === "?");
  const filesPanel = (
    <section className="panel files-panel">
      {folder && (
        <>
          <div
            className="session-pane"
            style={{ flexBasis: `${layout.sessions}%` }}
          >
            <SessionList
              rows={tabs.map((t) => ({
                id: t.id,
                title: tabLabel(t),
                agent: agentOf(t.kind),
                agentName: t.kind,
                project:
                  projects.find((p) => p.path === t.projectPath)?.name ??
                  folder.name,
                terminal: t.terminal,
                info: sessionInfo[t.id],
                current: onScreen === t.id,
              }))}
              onOpen={(id) => void openSession(id)}
              onRename={renameChat}
              onNew={newSession}
              onHistory={() => setHistory(true)}
              newHint={shortcut("⌘T")}
            />
          </div>
          <div
            className="resize horizontal"
            onPointerDown={(e) => drag(e, "sessions")}
            onDoubleClick={() => setLayout((l) => ({ ...l, sessions: 50 }))}
          />
        </>
      )}
      <div className="panel-heading">
        <div role="tablist" aria-label="Project explorer">
          <button
            role="tab"
            aria-label="Files"
            aria-selected={!searchingFiles}
            onClick={() => setSearchFocus(0)}
          >
            Files
          </button>
          {folder && (
            <button
              role="tab"
              aria-label="Search"
              aria-selected={searchingFiles}
              title={`Search in files (${searchShortcut})`}
              onClick={() => openSearch()}
            >
              Search
            </button>
          )}
        </div>
        <div>
          {!searchingFiles && (
            <button
              title="Refresh files"
              onClick={() => setRefresh((v) => v + 1)}
            >
              <RefreshCw size={13} />
            </button>
          )}
        </div>
      </div>
      {folder && (
        <SearchPanel
          key={folder.path}
          query={searchQuery}
          setQuery={setSearchQuery}
          focus={searchFocus}
          projectPath={folder.path}
          onClose={() => setSearchFocus(0)}
          onOpenFile={(p, line, proj, column, matchLength) =>
            void openFile(p, { line, column, matchLength, projectPath: proj })
          }
          onAddToChat={(text, proj) => toChat(text, "insert", undefined, proj)}
        />
      )}
      <div className="file-browser" hidden={searchingFiles}>
        {" "}
        {folder ? (
          <>
            <div className="folder-label">{folder.name}</div>
            <div className="tree">
              <FileTree
                key={folder.path}
                projectPath={folder.path}
                refresh={refresh}
                fsChange={fsChange}
                expanded={expandedDirs[folder.path] ?? []}
                onToggle={toggleDir}
                touchedBy={touchedBy}
                onOpen={openFile}
                onMention={(path) => toChat(`@${path}`, "insert")}
                onError={report}
              />
            </div>
            <button className="quick-open" onClick={() => void openQuick()}>
              Quick open <kbd>{shortcut("⌘ P")}</kbd>
            </button>
          </>
        ) : (
          <div className="panel-empty">
            <FolderOpen size={24} />
            <p>Your project lives here.</p>
            <button className="secondary" onClick={() => void openFolder()}>
              Open a folder
            </button>
          </div>
        )}
      </div>
    </section>
  );
  const openBranchMenu = async () => {
    if (branchMenu) {
      setBranchMenu(false);
      return;
    }
    setBranchMenu(true);
    try {
      const list = await gitBranches(folder?.path);
      setBranches(list.branches);
    } catch (e) {
      report(String(e));
    }
  };
  const switchBranch = async (name: string, create = false) => {
    if (!name.trim() || busy) return;
    setBusy(true);
    try {
      await gitCheckout(name.trim(), create, folder?.path);
      setBranchMenu(false);
      setNewBranchName("");
      setRefresh((v) => v + 1);
    } catch (e) {
      report(String(e));
    } finally {
      setBusy(false);
    }
  };
  const draftCommitMessage = async () => {
    if (!changes.length) return;
    try {
      const useStaged = staged.length > 0;
      const diff = await call<string>("git_diff", {
        path: "",
        projectPath: folder?.path,
        staged: useStaged,
      });
      if (folderRef.current?.path !== folder?.path) return;
      const snippet = diffContext(diff, 9000);
      toChat(
        `Draft a concise, clear git commit message (subject line ≤ 72 chars + optional short bullet body) for these ${useStaged ? "staged" : "working tree"} changes. Reply with ONLY the commit message:\n\n\`\`\`diff\n${snippet || "(untracked/binary changes)"}\n\`\`\``,
        "send",
      );
    } catch (e) {
      report(String(e));
    }
  };
  const reviewChangesWith = async (kind?: Tab["kind"]) => {
    setReviewMenu(false);
    if (!changes.length) return;
    try {
      const useStaged = staged.length > 0;
      const diff = await call<string>("git_diff", {
        path: "",
        projectPath: folder?.path,
        staged: useStaged,
      });
      const untracked = changes.filter((c) => c.x === "?").map((c) => c.path);
      const untrackedNote = untrackedContext(untracked);
      if (folderRef.current?.path !== folder?.path) return;
      const snippet = diffContext(diff);
      toChat(
        `Please review these ${useStaged ? "staged" : "working tree"} changes thoroughly. Flag any bugs, edge cases, regressions, security issues, or unclear logic — and suggest concrete fixes.\n\n\`\`\`diff\n${snippet || "(no tracked diff)"}\n\`\`\`${untrackedNote}`,
        "send",
        kind,
      );
    } catch (e) {
      report(String(e));
    }
  };
  const changeRows = (items: Change[], isStaged: boolean) =>
    items.map((c) => (
      <div className="change-row" key={c.path}>
        <button onClick={() => void openDiff(c.path, isStaged)}>
          <span title={c.path}>
            {c.path.split("/").pop()}{" "}
            <small>{c.path.split("/").slice(0, -1).join("/")}</small>
          </span>
          {(() => {
            const agents = touchedBy(c.path);
            if (!agents.length) return null;
            const names = agents
              .map((t) => (t.title ? `${t.kind} (${t.title})` : tabLabel(t)))
              .join(", ");
            return (
              <span
                className="touch-marks"
                title={
                  agents.length >= 2
                    ? `Edited by ${agents.length} agents: ${names}`
                    : `Edited by ${names}`
                }
                aria-label={`Edited by ${names}`}
              >
                {agents.map((t) => (
                  <i key={t.id} className={`touch-dot ${agentOf(t.kind)}`} />
                ))}
                {agents.length >= 2 && <em className="touch-warn">⚠</em>}
              </span>
            );
          })()}
          <b className={c.x === "?" ? "added" : ""}>
            {c.x === "?" ? "U" : isStaged ? c.x : c.y}
          </b>
        </button>
        {!isStaged && (
          <button
            className="discard-btn"
            disabled={busy}
            title={`Discard changes to ${c.path}`}
            aria-label={`Discard changes to ${c.path}`}
            onClick={async () => {
              const ok = await confirm(
                "Discard changes?",
                `Revert all unstaged changes in "${c.path}"? This cannot be undone.`,
                "Discard",
              );
              if (ok) void action("discard", c.path);
            }}
          >
            <Undo2 size={13} />
          </button>
        )}
        <button
          disabled={busy}
          title={isStaged ? "Unstage file" : "Stage file"}
          onClick={() => void action(isStaged ? "unstage" : "stage", c.path)}
        >
          {isStaged ? <Minus size={14} /> : <Plus size={14} />}
        </button>
      </div>
    ));
  const mergePullRequest = async (pr: PullRequest, ignoreChecks: boolean) => {
    if (!folder) return;
    try {
      const text = await call<string>("pr_merge", {
        projectPath: folder.path,
        number: pr.number,
        ignoreChecks,
      });
      setPublishNotice({
        text: text.replace(pr.url, `#${pr.number}`),
        url: pr.url,
      });
    } catch (e) {
      report(String(e));
    } finally {
      pullRequests.reload();
      setRefresh((v) => v + 1);
    }
  };
  const autoPrSwitch = branch && autoPr?.path === folder?.path && (
    <button
      type="button"
      role="switch"
      className="auto-pr"
      aria-checked={autoPr?.on ?? false}
      title={
        autoPr?.on
          ? "Agents open a pull request when they finish substantial work in this project. Click to turn off."
          : "Agents leave their work uncommitted in this project. Click to let them open pull requests."
      }
      onClick={() => void toggleAutoPr()}
    >
      Agents open pull requests
      <span className="switch" aria-hidden="true" />
    </button>
  );
  const hasRemote = !gitError && !!folder && !!remoteInfo?.remotes.length;
  const showPrs = hasRemote && changesTab === "prs";
  const notice = publishNotice && (
    <div className="publish-notice" role="status">
      <span>{publishNotice.text}</span>
      <div className="publish-notice-actions">
        {publishNotice.url && (
          <button
            onClick={() =>
              void openUrl(publishNotice.url!).catch((e) => report(String(e)))
            }
          >
            Open
          </button>
        )}
        <button
          title="Dismiss"
          aria-label="Dismiss notice"
          onClick={() => setPublishNotice(null)}
        >
          <X size={12} />
        </button>
      </div>
    </div>
  );
  const changesPanel = (
    <section className="panel changes-panel">
      <div className="panel-heading">
        <div className="changes-head-actions">
          {branch && (
            <div className="branch-picker">
              <button
                className="branch-btn"
                title={`Switch branch (${branch})`}
                onClick={() => void openBranchMenu()}
              >
                <GitBranch size={12} />
                <span>{branch}</span>
                <ChevronDown size={11} />
              </button>
              {branchMenu && (
                <>
                  <div
                    className="menu-scrim"
                    onClick={() => setBranchMenu(false)}
                  />
                  <div className="dropdown branch-dropdown">
                    <div className="branch-create">
                      <input
                        placeholder="New branch…"
                        value={newBranchName}
                        onChange={(e) => setNewBranchName(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter")
                            void switchBranch(newBranchName, true);
                          if (e.key === "Escape") setBranchMenu(false);
                        }}
                      />
                      <button
                        title="Create branch"
                        disabled={!newBranchName.trim() || busy}
                        onClick={() => void switchBranch(newBranchName, true)}
                      >
                        <Plus size={12} />
                      </button>
                    </div>
                    <div className="dropdown-sep" />
                    {branches.length === 0 ? (
                      <div className="branch-empty">
                        On <b>{branch}</b> (make a first commit to create
                        branches)
                      </div>
                    ) : (
                      branches.map((b) => (
                        <div className="branch-row" key={b}>
                          <button
                            className={b === branch ? "current" : ""}
                            onClick={() => void switchBranch(b)}
                          >
                            <GitBranch size={12} />
                            <span>{b}</span>
                            {b === branch && <Check size={12} />}
                          </button>
                          {b !== branch && !mergeState && (
                            <button
                              className="branch-merge"
                              title={`Merge ${b} into ${branch}`}
                              aria-label={`Merge ${b} into ${branch}`}
                              disabled={busy}
                              onClick={() => void startMerge(b)}
                            >
                              <GitMerge size={12} />
                            </button>
                          )}
                        </div>
                      ))
                    )}
                  </div>
                </>
              )}
            </div>
          )}
          <button
            title={showPrs ? "Refresh pull requests" : "Refresh changes"}
            onClick={showPrs ? pullRequests.reload : loadStatus}
          >
            <RefreshCw
              size={13}
              className={showPrs && pullRequests.loading ? "spin" : undefined}
            />
          </button>
        </div>
      </div>
      <TeamPanel
        teams={projectTabs.flatMap((t) => {
          const view = teams[t.id];
          return view
            ? {
                id: t.id,
                title: tabLabel(t),
                agent: agentOf(t.kind),
                state: chatStates[t.id] ?? "idle",
                active: t.id === active && !activeView,
                view,
              }
            : [];
        })}
        onShow={(id) => {
          setActive(id);
          setActiveView(null);
        }}
        onStop={(session, helper) =>
          chatStopTask(session, helper).catch((error) => {
            report(String(error));
            throw error;
          })
        }
        onClear={(id) => setTeams((all) => ({ ...all, [id]: null }))}
      />
      {hasRemote && (
        <div className="changes-tabs" role="tablist" aria-label="Git">
          <button
            role="tab"
            aria-selected={!showPrs}
            onClick={() => setChangesTab("changes")}
          >
            Changes
            {changes.length > 0 && <small>{changes.length}</small>}
          </button>
          <button
            role="tab"
            aria-selected={showPrs}
            onClick={() => setChangesTab("prs")}
          >
            Pull requests
            {!!pullRequests.data?.prs.length && (
              <small>{pullRequests.data.prs.length}</small>
            )}
          </button>
        </div>
      )}
      {showPrs && (
        <div className="changes-scroll">
          {notice}
          <PullRequests
            key={folder?.path}
            list={pullRequests}
            branch={branch}
            busy={busy}
            confirm={confirm}
            onAsk={startSession}
            onSwitch={(name) => void switchBranch(name)}
            onMerge={mergePullRequest}
            onError={report}
          />
        </div>
      )}
      <div className="changes-scroll" hidden={showPrs}>
        {gitError ? (
          gitError.toLowerCase().includes("not a git repository") ? (
            <div className="init-repo">
              <p>This folder is not a git repository.</p>
              <button
                className="secondary"
                disabled={busy}
                onClick={() => void action("init")}
              >
                Initialize repository
              </button>
              <button
                className="secondary publish-inline-btn"
                disabled={busy}
                onClick={() => void openPublishModal("github")}
              >
                <UploadCloud size={13} />
                Initialize &amp; publish…
              </button>
            </div>
          ) : (
            <div className="panel-message">{gitError}</div>
          )
        ) : folder ? (
          <>
            {!showPrs && notice}
            {shared.length > 0 && (
              <div className="overlap-banner" role="status">
                <div className="overlap-title">
                  ⚠ {shared.length}{" "}
                  {shared.length === 1 ? "file edited" : "files edited"} by
                  multiple agents
                </div>
                <div className="overlap-files">
                  {shared.map((p) => (
                    <button
                      key={p}
                      className="overlap-chip"
                      title={`Inspect diff for ${p}`}
                      onClick={() => void openDiff(p, false)}
                    >
                      {p.split("/").pop()}
                    </button>
                  ))}
                </div>
              </div>
            )}
            {mergeState && (
              <Conflicts
                state={mergeState}
                busy={busy}
                onOpen={openConflict}
                onAsk={() =>
                  askToResolve(mergeState.conflicts.map((c) => c.path))
                }
                onFinish={() => void endMerge(true)}
                onAbort={() => void endMerge(false)}
              />
            )}
            <div className="section-label">
              <ChevronDown size={12} />
              Staged <small>{staged.length}</small>
              {staged.length > 0 && (
                <button
                  className="section-action"
                  disabled={busy}
                  title="Unstage all files"
                  onClick={() => void action("unstage-all")}
                >
                  Unstage all
                </button>
              )}
            </div>
            {changeRows(staged, true)}
            {!staged.length && (
              <p className="section-empty">No staged changes</p>
            )}
            <div className="section-label">
              <ChevronDown size={12} />
              Changed <small>{unstaged.length}</small>
              {unstaged.length > 0 && (
                <button
                  className="section-action"
                  disabled={busy}
                  title="Stage all changes"
                  onClick={() => void action("stage-all")}
                >
                  Stage all
                </button>
              )}
            </div>
            {changeRows(unstaged, false)}
            {!unstaged.length && !mergeState && (
              <div className="clean">
                <p>All caught up</p>
                <span>
                  {remoteInfo && remoteInfo.remotes.length === 0
                    ? "Your working tree is clean, but no remote repository is configured yet."
                    : "Your working tree is clean."}
                </span>
                {remoteInfo && remoteInfo.remotes.length === 0 && (
                  <button
                    className="secondary publish-clean-btn"
                    disabled={busy}
                    onClick={() => void openPublishModal()}
                  >
                    <UploadCloud size={13} />
                    Publish repository…
                  </button>
                )}
              </div>
            )}
          </>
        ) : (
          <div className="panel-empty">
            <p>Open a folder to see changes.</p>
          </div>
        )}
      </div>
      {folder && !gitError && !showPrs && (
        <RecentCommits
          projectPath={folder.path}
          remote={
            (
              remoteInfo?.remotes.find((r) => r.name === "origin") ??
              remoteInfo?.remotes[0]
            )?.url
          }
          onError={report}
          version={`${refresh} ${branch} ${changes.length} ${aheadBehind.ahead} ${aheadBehind.behind}`}
        />
      )}
      {showPrs && <div className="pr-footer">{autoPrSwitch}</div>}
      <div className="commit-box" hidden={showPrs}>
        <div className="commit-label-row">
          <label htmlFor="commit">Commit message</label>
          <div className="commit-ai-actions">
            <div className="review-picker" ref={reviewPicker}>
              <button
                type="button"
                className="draft-ai-btn review-ai-btn"
                aria-expanded={reviewMenu}
                disabled={!changes.length || busy}
                title="Ask Antigravity (Gemini), Claude, or Codex to review your changes"
                onClick={() => setReviewMenu((v) => !v)}
              >
                Review
                <ChevronDown size={10} />
              </button>
              {reviewMenu && (
                <Popover
                  anchor={reviewPicker}
                  onClose={() => setReviewMenu(false)}
                  className="dropdown review-dropdown"
                >
                  <button onClick={() => void reviewChangesWith("Antigravity")}>
                    <span className="agent-dot agy" />
                    Antigravity (Gemini)
                  </button>
                  <button onClick={() => void reviewChangesWith("Claude")}>
                    <span className="agent-dot claude" />
                    Claude Code
                  </button>
                  <button onClick={() => void reviewChangesWith("Codex")}>
                    <span className="agent-dot codex" />
                    Codex
                  </button>
                  <button onClick={() => void reviewChangesWith("Local")}>
                    <span className="agent-dot local" />
                    Local agent
                  </button>
                </Popover>
              )}
            </div>
            <button
              type="button"
              className="draft-ai-btn"
              disabled={!changes.length || busy}
              title="Ask active agent to draft a commit message from current changes"
              onClick={() => void draftCommitMessage()}
            >
              Draft
            </button>
          </div>
        </div>
        <CommitForm
          key={commitForm}
          draft={commitDraft}
          changes={changes.length}
          staged={staged.length}
          amend={amendCommit}
          busy={busy}
          onAmend={setAmendCommit}
          onDraft={saveSoon}
          onCommit={() => action(amendCommit ? "amend" : "commit")}
        />
        {branch && remoteInfo && remoteInfo.remotes.length === 0 ? (
          <div className="sync-actions">
            <button
              className="publish-repo-btn"
              disabled={busy}
              title="Create a new GitHub repository or link an existing remote URL"
              onClick={() => void openPublishModal()}
            >
              <UploadCloud size={13} />
              Publish repository…
            </button>
          </div>
        ) : (
          <div className="sync-actions">
            <button
              disabled={!branch || busy}
              onClick={() => void action("pull")}
            >
              Pull{aheadBehind.behind > 0 ? ` ↓${aheadBehind.behind}` : ""}
            </button>
            <button
              disabled={!branch || busy}
              title={
                remoteInfo && !remoteInfo.hasUpstream && branch
                  ? `Publish branch "${branch}" and set upstream`
                  : "Push commits to remote"
              }
              onClick={() => void action("push")}
            >
              {remoteInfo && !remoteInfo.hasUpstream && branch
                ? "Publish branch"
                : `Push${aheadBehind.ahead > 0 ? ` ↑${aheadBehind.ahead}` : ""}`}
            </button>
          </div>
        )}
        {autoPrSwitch}
      </div>
    </section>
  );
  const sidebar = (side: "left" | "right") => {
    if (inChatSpace) return null;
    const panels = [
      layout.files && (searchingFiles ? "left" : layout.fileSide) === side
        ? filesPanel
        : null,
      layout.changes && layout.changeSide === side ? changesPanel : null,
    ].filter(Boolean);
    return panels.length ? (
      <>
        <aside
          style={{
            order: side === "right" ? 1 : 0,
            width: layout[side === "left" ? "leftWidth" : "rightWidth"],
          }}
        >
          {panels.map((p, i) => (
            <div className="sidebar-panel" key={i}>
              {p}
            </div>
          ))}
        </aside>
        <div
          className="resize vertical"
          onPointerDown={(e) =>
            drag(e, side === "left" ? "leftWidth" : "rightWidth")
          }
        />
      </>
    ) : null;
  };
  const panelToggle = (
    key: "files" | "terminal" | "changes",
    label: string,
    icon: ReactNode,
    keys = "",
  ) => (
    <button
      title={`${layout[key] ? "Hide" : "Show"} ${label}${keys && ` (${shortcut(keys)})`}`}
      aria-label={`${layout[key] ? "Hide" : "Show"} ${label}`}
      aria-pressed={layout[key]}
      onClick={() => setLayout((l) => ({ ...l, [key]: !l[key] }))}
    >
      {icon}
    </button>
  );
  return (
    <div className={isMac && desktop ? "app mac" : "app"}>
      <header className="topbar" data-tauri-drag-region>
        {projects.length > 0 && (
          <div
            ref={projectStrip}
            className="project-tabs"
            role="tablist"
            aria-label="Open projects"
          >
            {projects.map((p) => {
              const isChat = isChatSpace(p.path);
              const isCurrent = p.path === activeWorkspace?.path;
              const infos = tabs
                .filter((t) => t.projectPath === p.path)
                .map((t) => sessionInfo[t.id]);
              const needs = infos.filter((i) => groupOf(i) === "needs").length;
              const working = infos.filter((i) => groupOf(i) === "working");
              const calm = working.every((i) => i?.state === "background");
              return (
                <div
                  key={p.path}
                  className={`project-tab ${isCurrent ? "selected" : ""}`}
                  style={projectColor(p.path)}
                >
                  <button
                    role="tab"
                    aria-selected={isCurrent}
                    title={isChat ? "Chat (no project)" : p.path}
                    onClick={() => void switchProjectTab(p)}
                  >
                    <i className="project-mark" aria-hidden="true">
                      {isChat ? (
                        <MessageSquare size={12} />
                      ) : (
                        p.name[0]?.toUpperCase()
                      )}
                    </i>
                    <span>{p.name}</span>
                    {needs > 0 ? (
                      <small
                        className="count"
                        title={`${needs} waiting for you`}
                      >
                        {needs}
                      </small>
                    ) : (
                      working.length > 0 && (
                        <small
                          className={`project-working-dot ${calm ? "state-background" : ""}`}
                          title={calm ? "Working in the background" : "Working"}
                        />
                      )
                    )}
                  </button>
                  {(projects.length > 1 || isChat) && (
                    <button
                      className="project-tab-close"
                      title={`Close ${p.name}`}
                      aria-label={`Close ${p.name}`}
                      onClick={() => void closeProjectTab(p.path)}
                    >
                      <X size={11} />
                    </button>
                  )}
                </div>
              );
            })}
          </div>
        )}
        {projects.length > 0 && (
          <button
            className="project-tab-add"
            title="Open another project in a new tab"
            aria-label="Open another project in a new tab"
            onClick={() => void openProjectTab()}
          >
            <Plus size={15} />
          </button>
        )}
        <button
          className="project-tab-add"
          title="New chat (without a project)"
          aria-label="New chat"
          onClick={() => openChatSpace()}
        >
          <MessageSquarePlus size={14} />
        </button>
        <div className="workspace-menu">
          <button
            className="workspace-button"
            aria-label={activeWorkspace ? "Projects and windows" : undefined}
            title="Projects and windows"
            aria-expanded={folderMenu}
            onClick={() => {
              if (!folderMenu) {
                loadRecents();
                loadWindows();
              }
              setFolderMenu(!folderMenu);
            }}
          >
            {!activeWorkspace && "Open a project"}
            <ChevronDown size={13} />
          </button>
          {folderMenu && (
            <>
              <div
                className="menu-scrim"
                onClick={() => setFolderMenu(false)}
              />
              <div className="dropdown folder-dropdown" role="menu">
                {windows.length > 0 && (
                  <>
                    <div className="dropdown-label">WINDOWS</div>
                    {windows.map((w) => {
                      const current = w.path
                        ? w.path === folder?.path
                        : !folder && w.focused;
                      return (
                        <button
                          role="menuitemradio"
                          aria-checked={current}
                          key={w.label}
                          title={w.path ?? "No folder"}
                          onClick={() =>
                            current
                              ? setFolderMenu(false)
                              : void focusWindow(w.label)
                          }
                        >
                          {current ? (
                            <Check size={13} />
                          ) : (
                            <FolderIcon size={13} />
                          )}
                          <span className="recent-name">
                            {w.name || "No project"}
                          </span>
                          <span className="recent-path">{w.path ?? ""}</span>
                        </button>
                      );
                    })}
                    <div className="dropdown-sep" />
                  </>
                )}
                <button role="menuitem" onClick={() => openChatSpace()}>
                  <MessageSquarePlus size={13} />
                  New chat
                </button>
                <div className="dropdown-sep" />
                <button role="menuitem" onClick={() => void openFolder()}>
                  <FolderOpen size={13} />
                  Open folder…
                </button>
                <button role="menuitem" onClick={() => void openProjectTab()}>
                  <Plus size={13} />
                  Open project in new tab…
                </button>
                <button role="menuitem" onClick={() => openNewRepoModal()}>
                  <GitBranch size={13} />
                  New project / repo…
                </button>
                <button role="menuitem" onClick={() => void newWindow()}>
                  <Plus size={13} />
                  New window
                  <span className="recent-path">{shortcut("⌘⇧N")}</span>
                </button>
                <button
                  role="menuitem"
                  onClick={() => void openFolderInNewWindow()}
                >
                  <FolderOpen size={13} />
                  Open folder in new window…
                </button>
                <button role="menuitem" onClick={() => void openScratch()}>
                  <Sparkles size={13} />
                  Scratch space
                </button>
                {recents.some((r) => r.path !== folder?.path) && (
                  <>
                    <div className="dropdown-sep" />
                    <div className="dropdown-label">
                      RECENT · {shortcut("⌘")}-click for a new window
                    </div>
                    {recents
                      .filter((r) => r.path !== folder?.path)
                      .map((r) => (
                        <button
                          role="menuitem"
                          key={r.path}
                          title={r.path}
                          onClick={(e) =>
                            (isMac ? e.metaKey : e.ctrlKey)
                              ? void newWindow(r.path)
                              : void openPath(r.path)
                          }
                        >
                          <FolderIcon size={13} />
                          <span className="recent-name">{r.name}</span>
                          <span className="recent-path">{r.path}</span>
                        </button>
                      ))}
                  </>
                )}
              </div>
            </>
          )}
        </div>
        <div className="topbar-right">
          {updates.news && (
            <button
              className="update-button"
              title={`Levity ${updates.news.version} is out. See what is new.`}
              onClick={updates.show}
            >
              <Download size={13} />
              Update
            </button>
          )}
          <button onClick={openUsage}>Usage</button>
          <button
            title={`Settings, all commands: ${shortcut("⌘K")}`}
            onClick={() => {
              setSettingsTab("layout");
              setSettings((s) => !s);
            }}
          >
            Settings
          </button>
          {!inChatSpace && (
            <span className="panel-toggles">
              {panelToggle("files", "Files", <PanelLeft size={15} />)}
              {panelToggle(
                "terminal",
                "terminal",
                <PanelBottom size={15} />,
                "⌘J",
              )}
              {panelToggle("changes", "Changes", <PanelRight size={15} />)}
            </span>
          )}
          <div className="theme-picker">
            <button
              className="theme-trigger"
              title="Switch color theme"
              aria-label="Switch color theme"
              onClick={() => setThemeMenu((v) => !v)}
            >
              <Contrast size={15} />
            </button>
            {themeMenu && (
              <>
                <div
                  className="menu-scrim"
                  onClick={() => setThemeMenu(false)}
                />
                <div className="dropdown theme-dropdown" role="menu">
                  <div className="dropdown-label">COLOR THEME</div>
                  {THEMES.map((t) => (
                    <button
                      key={t.id}
                      role="menuitem"
                      className={`theme-option ${theme === t.id ? "active" : ""}`}
                      onClick={() => {
                        setTheme(t.id);
                        setThemeMenu(false);
                      }}
                    >
                      <span className="theme-dots">
                        {t.swatches.map((color, idx) => (
                          <i key={idx} style={{ background: color }} />
                        ))}
                      </span>
                      <span className="theme-option-text">
                        <b>{t.name}</b>
                        <small>{t.tagline}</small>
                      </span>
                      {theme === t.id && <Check size={13} />}
                    </button>
                  ))}
                </div>
              </>
            )}
          </div>
        </div>
      </header>
      <div className={focusMode ? "workspace focus-mode" : "workspace"}>
        {sidebar("left")}
        <main className="center">
          <div className="agent-tabs" ref={tabStrip}>
            {projectTabs.map((tab) => (
              <div
                className={`agent-tab ${active === tab.id && !viewer ? "selected" : ""}`}
                key={tab.id}
              >
                <button
                  onClick={() => {
                    setActive(tab.id);
                    setViewer(null);
                  }}
                >
                  <span
                    className={`agent-dot ${agentOf(tab.kind)} ${
                      !tab.terminal && chatStates[tab.id] !== "idle"
                        ? `state-${chatStates[tab.id] ?? "idle"}`
                        : ""
                    } ${groupOf(sessionInfo[tab.id])}`}
                    {...(tab.title && { role: "img", "aria-label": tab.kind })}
                  />
                  {tab.terminal && (
                    <TerminalSquare
                      size={11}
                      className="tab-terminal-icon"
                      aria-label="terminal"
                    />
                  )}
                  <span title={tabLabel(tab)}>{tabLabel(tab)}</span>
                </button>
                <button
                  title="Close agent tab"
                  onClick={() => void closeAgent(tab.id)}
                >
                  <X size={11} />
                </button>
              </div>
            ))}
            {projectViewers.map((item) => (
              <div
                className={`agent-tab document-tab ${viewer?.key === item.key ? "selected" : ""}`}
                key={item.key}
              >
                <button
                  title={item.path}
                  onClick={() => setActiveView(item.key)}
                >
                  {item.conflict ? (
                    <GitMerge size={12} />
                  ) : item.diff ? (
                    <GitBranch size={12} />
                  ) : (
                    <FileIcon path={item.path} size={12} />
                  )}
                  <span>
                    {item.path.split("/").pop()}
                    {item.diff ? " · diff" : item.conflict ? " · conflict" : ""}
                    {item.dirty ? " •" : ""}
                  </span>
                </button>
                <button
                  title={`Close ${item.path}`}
                  onClick={() => closeViewer(item.key)}
                >
                  <X size={11} />
                </button>
              </div>
            ))}
            <div className="new-agent">
              <button title="New agent" onClick={() => setMenu(!menu)}>
                <Plus size={16} />
              </button>
              {menu && (
                <div className="dropdown">
                  <button onClick={() => addTab("Claude")}>
                    <span className="agent-dot claude" />
                    New Claude
                  </button>
                  <button onClick={() => addTab("Codex")}>
                    <span className="agent-dot codex" />
                    New Codex
                  </button>
                  <button onClick={() => addTab("Antigravity")}>
                    <span className="agent-dot agy" />
                    New Antigravity
                  </button>
                  <button onClick={() => addTab("Local")}>
                    <span className="agent-dot local" />
                    New Local<kbd>{shortcut("⌘ N")}</kbd>
                  </button>
                  <div className="dropdown-sep" />
                  {!inChatSpace && (
                    <>
                      <button
                        onClick={() => addTab("Claude", { terminal: true })}
                      >
                        <TerminalSquare size={13} />
                        Claude in terminal
                      </button>
                      <button
                        onClick={() => addTab("Codex", { terminal: true })}
                      >
                        <TerminalSquare size={13} />
                        Codex in terminal
                      </button>
                      <button
                        onClick={() =>
                          addTab("Antigravity", { terminal: true })
                        }
                      >
                        <TerminalSquare size={13} />
                        Antigravity in terminal
                      </button>
                    </>
                  )}
                  <button
                    onClick={() => {
                      setMenu(false);
                      setHistory(true);
                    }}
                  >
                    <History size={13} />
                    Reopen chat…
                  </button>
                </div>
              )}
            </div>
          </div>
          <div className="chat-area">
            {folder &&
              desktop &&
              tabs
                .filter(
                  (tab) => tab.terminal && tab.started && tab.kind !== "Local",
                )
                .map((tab) => {
                  const tabFolder =
                    projects.find((p) => p.path === tab.projectPath) ?? folder;
                  const tabVisible =
                    tab.id === active &&
                    !viewer &&
                    (!tab.projectPath || tab.projectPath === folder.path);
                  return (
                    <div
                      className="agent-live"
                      key={`${tabFolder.path}-${tab.id}`}
                      style={{
                        display: tabVisible ? "flex" : "none",
                      }}
                    >
                      <div className="chat-toolbar">
                        <span>
                          <span className={`agent-dot ${agentOf(tab.kind)}`} />
                          {tab.kind === "Claude"
                            ? "Claude Code"
                            : tab.kind === "Antigravity"
                              ? "Antigravity"
                              : "Codex"}{" "}
                          · {sessionStates[tab.id] || "starting"}
                        </span>
                        <span>Interactive CLI · {tabFolder.name}</span>
                      </div>
                      <Terminal
                        kind={agentOf(tab.kind) as "claude" | "codex" | "agy"}
                        cwd={tabFolder.path}
                        visible={tabVisible}
                        onError={report}
                        onStatus={(status) =>
                          setSessionStates((states) =>
                            states[tab.id] === status
                              ? states
                              : { ...states, [tab.id]: status },
                          )
                        }
                      />
                    </div>
                  );
                })}

            {tabs.filter(isChatTab).map((tab) => {
              const tabFolder = isChatSpace(tab.projectPath)
                ? null
                : (projects.find((p) => p.path === tab.projectPath) ?? folder);
              const tabVisible =
                tab.id === active &&
                !viewer &&
                (activeWorkspace
                  ? tab.projectPath === activeWorkspace.path ||
                    (!tab.projectPath && !inChatSpace)
                  : !tab.projectPath);
              return (
                <div
                  className="local-live"
                  key={tab.id}
                  style={{
                    display: tabVisible ? "flex" : "none",
                  }}
                >
                  <ChatPanel
                    agent={agentOf(tab.kind)}
                    tabTitle={tabLabel(tab)}
                    visible={tabVisible}
                    folder={tabFolder}
                    resume={tab.resume}
                    draft={tab.draft}
                    onError={report}
                    {...callbacksFor(tab.id, tab.kind)}
                  />
                </div>
              );
            })}

            {viewer?.diff ? (
              <DiffView
                key={viewer.key}
                path={viewer.path}
                projectPath={viewer.projectPath}
                version={viewer.version}
                staged={Boolean(viewer.staged)}
                diff={viewer.fileDiff}
                error={viewer.error}
                busy={busy}
                {...diffActions}
              />
            ) : viewer?.conflict ? (
              <ConflictView
                key={viewer.key}
                path={viewer.path}
                projectPath={viewer.projectPath}
                state={mergeState}
                version={statusRun}
                work={viewer.work}
                onWork={(work) =>
                  setViewers((items) =>
                    items.map((item) =>
                      item.key === viewer.key
                        ? { ...item, work, dirty: Boolean(work) }
                        : item,
                    ),
                  )
                }
                onAsk={() => askToResolve([viewer.path], viewer.projectPath)}
                onSource={() =>
                  void openFile(viewer.path, {
                    projectPath: viewer.projectPath,
                  })
                }
                onEditor={diffActions.onEditor}
                onResolved={() => {
                  const next = mergeState?.conflicts.find(
                    (c) => c.path !== viewer.path,
                  );
                  closeViewer(viewer.key, true);
                  if (next) openConflict(next.path, viewer.projectPath);
                  setRefresh((v) => v + 1);
                }}
                onClose={diffActions.onClose}
              />
            ) : viewer &&
              isImage(viewer.path) &&
              !viewer.asText &&
              !viewer.dirty ? (
              <ImageView
                key={viewer.key}
                path={viewer.path}
                projectPath={viewer.projectPath}
                version={viewer.version}
                onSource={
                  isTextImage(viewer.path)
                    ? () => showAsText(viewer.key, true)
                    : undefined
                }
                onRefresh={() =>
                  void openFile(viewer.path, {
                    projectPath: viewer.projectPath,
                    forceReload: true,
                  })
                }
                onEditor={diffActions.onEditor}
                onClose={diffActions.onClose}
              />
            ) : viewer ? (
              <CodeEditor
                key={viewer.key}
                path={viewer.path}
                projectPath={viewer.projectPath}
                memory={editorMemory.current}
                memoryKey={viewer.key}
                onPicture={
                  isImage(viewer.path) && !viewer.dirty
                    ? () => showAsText(viewer.key, false)
                    : undefined
                }
                navigation={{
                  drafts: () =>
                    new Map(
                      projectViewers
                        .filter(
                          (v) => !v.diff && !v.conflict && !v.error && v.dirty,
                        )
                        .map((v) => [v.path, v.draft ?? v.text]),
                    ),
                  jump: (origin, target) => {
                    if (
                      origin.path !== target.path ||
                      origin.line !== target.line ||
                      origin.column !== target.column
                    ) {
                      historyByProject.current.set(historyKey, [
                        ...definitionHistory.slice(-99),
                        origin,
                      ]);
                    }
                    goToLocation(target);
                  },
                  back: definitionHistory.length
                    ? () => {
                        const prev = definitionHistory.at(-1)!;
                        historyByProject.current.set(
                          historyKey,
                          definitionHistory.slice(0, -1),
                        );
                        goToLocation(prev);
                      }
                    : undefined,
                }}
                gitVersion={refresh}
                newFile={changes.some(
                  (c) => c.path === viewer.path && (c.x === "?" || c.x === "A"),
                )}
                agents={touchedBy(viewer.path).map(tabLabel)}
                snippets={touchedBy(viewer.path).flatMap(
                  (t) => writes[t.id]?.[viewer.path] ?? [],
                )}
                onOpen={(path) =>
                  void openFile(path, { projectPath: viewer.projectPath })
                }
                text={viewer.draft ?? viewer.text}
                error={viewer.error}
                dirty={Boolean(viewer.dirty)}
                jumpTo={viewer.jumpTo}
                onChange={(next) =>
                  setViewers((items) =>
                    items.map((item) =>
                      item.key === viewer.key
                        ? { ...item, draft: next, dirty: next !== item.text }
                        : item,
                    ),
                  )
                }
                onSave={async (content) => {
                  const targetKey = viewer.key;
                  const targetPath = viewer.path;
                  const targetProject = viewer.projectPath;
                  const baseSha = viewer.baseSha256;
                  const disk = withEndings(content, viewer.disk ?? "");
                  const commitSuccess = () => {
                    const nextSha = sha256Hex(disk);
                    setViewers((items) =>
                      items.map((item) => {
                        if (item.key !== targetKey) return item;
                        const stillMatches =
                          item.draft === undefined || item.draft === content;
                        return {
                          ...item,
                          text: content,
                          disk,
                          baseSha256: nextSha,
                          draft: stillMatches ? undefined : item.draft,
                          dirty: !stillMatches,
                        };
                      }),
                    );
                    setRefresh((v) => v + 1);
                  };
                  try {
                    await call("write_file", {
                      path: targetPath,
                      content: disk,
                      ...(targetProject ? { projectPath: targetProject } : {}),
                      ...(baseSha !== undefined
                        ? { expectedSha256: baseSha }
                        : {}),
                    });
                    commitSuccess();
                    return true;
                  } catch (e) {
                    const msg = String(e instanceof Error ? e.message : e);
                    if (msg.includes("CONFLICT:")) {
                      const overwrite = await confirm(
                        "File changed on disk",
                        `"${targetPath}" was modified on disk since you opened it. Overwrite it with your buffer?`,
                        "Overwrite file",
                      );
                      if (!overwrite) return false;
                      try {
                        await call("write_file", {
                          path: targetPath,
                          content: disk,
                          ...(targetProject
                            ? { projectPath: targetProject }
                            : {}),
                        });
                        commitSuccess();
                        return true;
                      } catch (e2) {
                        report(String(e2));
                        throw e2;
                      }
                    }
                    report(msg);
                    throw e;
                  }
                }}
                onAsk={(text, mode) =>
                  toChat(text, mode, undefined, viewer.projectPath)
                }
                onRefresh={async () => {
                  const targetKey = viewer.key;
                  const targetPath = viewer.path;
                  const targetProject = viewer.projectPath;
                  if (
                    viewer.dirty &&
                    !(await confirm(
                      "Discard unsaved edits?",
                      `"${targetPath}" has unsaved edits. Reload it from disk and lose them?`,
                      "Discard & reload",
                    ))
                  )
                    return;
                  setViewers((items) =>
                    items.map((item) =>
                      item.key === targetKey
                        ? { ...item, draft: undefined, dirty: false }
                        : item,
                    ),
                  );
                  void openFile(targetPath, {
                    projectPath: targetProject,
                    forceReload: true,
                  });
                }}
                onEditor={() =>
                  void call("open_in_editor", {
                    path: viewer.path,
                    ...(viewer.projectPath
                      ? { projectPath: viewer.projectPath }
                      : {}),
                  }).catch((e) => report(String(e)))
                }
                onClose={() => closeViewer(viewer.key)}
              />
            ) : (() => {
                const current = tabs.find((tab) => tab.id === active);
                if (!current) return false;
                return current.terminal
                  ? Boolean(folder && desktop && current.started)
                  : isChatTab(current);
              })() ? null : (
              <>
                <div className="chat-toolbar">
                  <span>
                    <Circle size={10} />
                    Ready to start
                  </span>
                  <span>
                    {tabs.find((t) => t.id === active)?.kind ||
                      "No agent selected"}
                  </span>
                </div>
                <div className="welcome">
                  <header className="launch-heading">
                    <div className="eyebrow">LEVITY WORKSPACE</div>
                    <h1>Room to build.</h1>
                    <svg viewBox="0 0 180 80" aria-hidden="true">
                      {Array.from({ length: 10 }, (_, i) => (
                        <path
                          key={i}
                          d="M0 50 Q45 50 70 22 T126 24 T180 10"
                          transform={`translate(0 ${i * 3})`}
                          opacity={1 - i * 0.09}
                        />
                      ))}
                    </svg>
                  </header>
                  <div className="welcome-actions">
                    <button onClick={() => void openFolder()}>
                      <FolderOpen size={17} />
                      <span>
                        <b>{folder ? "Switch project" : "Open your project"}</b>
                        <small>
                          {folder
                            ? folder.path
                            : "Work directly in your local folder"}
                        </small>
                      </span>
                      <ArrowUpRight size={15} />
                    </button>
                    {!folder && (
                      <>
                        <button onClick={() => openChatSpace()}>
                          <MessageSquarePlus size={17} />
                          <span>
                            <b>New chat</b>
                            <small>
                              Chat without a project, move to one later
                            </small>
                          </span>
                          <ArrowUpRight size={15} />
                        </button>
                        <button onClick={() => openNewRepoModal()}>
                          <GitBranch size={17} />
                          <span>
                            <b>New project / repo</b>
                            <small>
                              Create a folder and initialize a git repository
                            </small>
                          </span>
                          <ArrowUpRight size={15} />
                        </button>
                        <button onClick={() => void openScratch()}>
                          <Sparkles size={17} />
                          <span>
                            <b>Scratch space</b>
                            <small>Chat and research without a project</small>
                          </span>
                          <ArrowUpRight size={15} />
                        </button>
                      </>
                    )}
                    <button onClick={() => addTab("Local")}>
                      <Bot size={17} />
                      <span>
                        <b>Chat with a local model</b>
                        <small>Ollama, LM Studio, llama.cpp or any API</small>
                      </span>
                      <ArrowUpRight size={15} />
                    </button>
                    <button
                      onClick={() => {
                        setLayout((l) => ({ ...l, terminal: true }));
                        if (!folder) void openFolder();
                      }}
                    >
                      <TerminalSquare size={17} />
                      <span>
                        <b>Start with the terminal</b>
                        <small>Your shell, right where you need it</small>
                      </span>
                      <ArrowUpRight size={15} />
                    </button>
                  </div>
                  {recents.some((r) => r.path !== folder?.path) && (
                    <div className="welcome-recents">
                      <div className="eyebrow">RECENT PROJECTS</div>
                      <div className="welcome-recent-list">
                        {recents
                          .filter((r) => r.path !== folder?.path)
                          .slice(0, 6)
                          .map((r) => (
                            <button
                              key={r.path}
                              title={`Open ${r.path}`}
                              onClick={() => void openPath(r.path)}
                            >
                              <FolderIcon size={12} />
                              {r.name}
                            </button>
                          ))}
                      </div>
                    </div>
                  )}
                </div>
                <div className="agent-launch" hidden={!folder}>
                  <button
                    className="commit"
                    disabled={!tabs.length}
                    onClick={startAgent}
                  >
                    <TerminalSquare size={15} />
                    {folder
                      ? `Start ${
                          tabs.find((tab) => tab.id === active)?.kind ===
                          "Codex"
                            ? "Codex"
                            : tabs.find((tab) => tab.id === active)?.kind ===
                                "Antigravity"
                              ? "Antigravity"
                              : "Claude Code"
                        } in terminal`
                      : "Choose project to start"}
                  </button>
                  <p>
                    Files open in their own tabs. Agent sessions stay open when
                    you switch tabs.
                  </p>
                </div>
              </>
            )}
          </div>
          {
            <div
              style={{
                display: layout.terminal && !inChatSpace ? "contents" : "none",
              }}
            >
              <div
                className="resize horizontal"
                onPointerDown={(e) => drag(e, "terminalHeight")}
              />
              <section
                className="terminal-panel"
                ref={terminalPanel}
                tabIndex={-1}
                style={{ height: layout.terminalHeight }}
              >
                <div className="terminal-tabs">
                  {projectTerminals.map((id, i) => (
                    <div
                      className={`terminal-tab ${id === activeTerminal ? "selected" : ""}`}
                      key={id}
                    >
                      <button onClick={() => setActiveTerminal(id)}>
                        {isMac ? "zsh" : "Shell"} {i + 1}
                      </button>
                      <button
                        title="Close terminal"
                        onClick={() => void closeTerminal(id)}
                      >
                        <X size={11} />
                      </button>
                    </div>
                  ))}
                  <button title="New terminal" onClick={newTerminal}>
                    <Plus size={14} />
                  </button>
                </div>
                <div className="terminal-body">
                  {projectTerminals.length === 0 ? (
                    <div className="terminal-placeholder">
                      <button className="secondary" onClick={newTerminal}>
                        New terminal
                      </button>
                      <span>No terminal sessions open.</span>
                    </div>
                  ) : (
                    !(folder && desktop) && (
                      <div className="terminal-placeholder">
                        <span>~</span> Open a local folder to start your shell.
                        <span className="block-cursor" />
                      </div>
                    )
                  )}
                  {/* All projects' terminals stay mounted: unmounting one kills its shell. */}
                  {folder &&
                    desktop &&
                    terminals.map((id) => {
                      const termPath = terminalProjects[id] ?? folder.path;
                      const termVisible =
                        id === activeTerminal &&
                        termPath === folder.path &&
                        layout.terminal;
                      return (
                        <div
                          className="terminal-instance"
                          key={`${termPath}-${id}`}
                          style={{
                            display:
                              id === activeTerminal && termPath === folder.path
                                ? "block"
                                : "none",
                          }}
                        >
                          <Terminal
                            cwd={termPath}
                            onError={report}
                            visible={termVisible}
                          />
                        </div>
                      );
                    })}
                </div>
              </section>
            </div>
          }
        </main>
        {sidebar("right")}
      </div>
      <footer>
        <span>
          <GitBranch size={12} />
          {branch || "No repository"}
        </span>
        <span className="footer-divider" />
        <span className="footer-workspace">
          {inChatSpace ? "Chat (no project)" : folder?.path || "No folder open"}
        </span>
        <div className="status-right">
          {touchedAll.size > 0 && (
            <span
              className={`touch-status ${shared.length ? "warn" : ""}`}
              title={
                shared.length
                  ? `Edited by more than one agent: ${shared.join(", ")}`
                  : "Files written by agents in this window"
              }
            >
              {touchedAll.size} {touchedAll.size === 1 ? "file" : "files"}{" "}
              touched by agents
              {shared.length > 0 && ` · ⚠ ${shared.length} shared`}
            </span>
          )}
          <RuntimeFooter onError={report} />
          {(() => {
            const chats = tabs.filter((tab) => !tab.terminal);
            const waitingCount = chats.filter(
              (tab) => chatStates[tab.id] === "waiting",
            ).length;
            const workingCount =
              chats.filter((tab) => isWorkingState(chatStates[tab.id])).length -
              waitingCount;
            const backgroundCount = chats.filter((tab) =>
              isBackgroundState(chatStates[tab.id]),
            ).length;
            const totalOpen =
              chats.length +
              Object.values(sessionStates).filter(
                (status) => status === "running",
              ).length;
            return (
              <button
                type="button"
                className="footer-agents"
                title={`View all active agents across projects (${shortcut("⌘⇧A")})`}
                onClick={() => setActivityOpen((v) => !v)}
              >
                <span
                  className={`local-dot ${workingCount > 0 ? "working" : backgroundCount > 0 ? "state-background" : ""}`}
                />
                {workingCount > 0 && (
                  <strong className="working-count">
                    {workingCount} working ·{" "}
                  </strong>
                )}
                {waitingCount > 0 && <span>{waitingCount} waiting · </span>}
                {backgroundCount > 0 && (
                  <span className="background-count">
                    {backgroundCount} in background ·{" "}
                  </span>
                )}
                {totalOpen} agent {totalOpen === 1 ? "session" : "sessions"}{" "}
                open
              </button>
            );
          })()}
        </div>
      </footer>
      {dialog}
      {activityOpen && (
        <div className="modal-backdrop" onClick={() => setActivityOpen(false)}>
          <section
            className="modal activity-modal"
            role="dialog"
            aria-label="Agent activity overview"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="modal-title">
              Agent activity across projects
              <button
                title="Close overview"
                onClick={() => setActivityOpen(false)}
              >
                <X size={16} />
              </button>
            </div>
            <div className="activity-list">
              {tabs.map((t) => {
                const proj = projects.find((p) => p.path === t.projectPath);
                const st = t.terminal
                  ? sessionStates[t.id] || "idle"
                  : chatStates[t.id] || "idle";
                const files = touched[t.id] ?? [];
                return (
                  <button
                    key={t.id}
                    className="activity-row"
                    onClick={() => {
                      setActivityOpen(false);
                      if (proj && proj.path !== folder?.path) {
                        void switchProjectTab(proj).then(() => {
                          setActive(t.id);
                          setActiveView(null);
                        });
                      } else {
                        setActive(t.id);
                        setActiveView(null);
                      }
                    }}
                  >
                    <span
                      className={`agent-dot ${agentOf(t.kind)} ${isWorkingState(st) || isBackgroundState(st) ? `state-${st}` : ""}`}
                    />
                    <span className="activity-info">
                      <b>{tabLabel(t)}</b>
                      <small>
                        {proj?.name || folder?.name || "Workspace"}
                        {files.length > 0
                          ? ` · ${files.length} file${files.length === 1 ? "" : "s"} edited`
                          : ""}
                      </small>
                    </span>
                    <span className={`activity-badge ${st}`}>{st}</span>
                  </button>
                );
              })}
            </div>
          </section>
        </div>
      )}
      {moveChatId !== null && (
        <div className="modal-backdrop" onClick={() => setMoveChatId(null)}>
          <section
            className="modal new-repo-modal move-chat-modal"
            role="dialog"
            aria-label="Move chat to project"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="modal-title">
              Move chat to project
              <button title="Close" onClick={() => setMoveChatId(null)}>
                <X size={16} />
              </button>
            </div>
            <div className="new-repo-body">
              <p className="move-chat-hint">
                Keep this conversation and continue working inside a project
                folder.
              </p>
              <div className="move-chat-actions">
                <button
                  type="button"
                  className="secondary"
                  onClick={() => openNewRepoModal(moveChatId)}
                >
                  <GitBranch size={14} />
                  Create new project…
                </button>
                <button
                  type="button"
                  className="secondary"
                  onClick={async () => {
                    const id = moveChatId;
                    setMoveChatId(null);
                    try {
                      const picked = await call<string | null>("pick_folder");
                      if (picked) await moveChatToProject(id, picked);
                    } catch (e) {
                      report(String(e));
                    }
                  }}
                >
                  <FolderOpen size={14} />
                  Choose existing folder…
                </button>
              </div>
              {projects.some((p) => !isChatSpace(p.path)) && (
                <div className="move-chat-list">
                  <div className="dropdown-label">OPEN PROJECTS</div>
                  {projects
                    .filter((p) => !isChatSpace(p.path))
                    .map((p) => (
                      <button
                        type="button"
                        key={p.path}
                        className="move-chat-project"
                        title={p.path}
                        onClick={() =>
                          void moveChatToProject(moveChatId, p.path)
                        }
                      >
                        <FolderIcon size={13} />
                        <span className="recent-name">{p.name}</span>
                        <span className="recent-path">{p.path}</span>
                      </button>
                    ))}
                </div>
              )}
            </div>
          </section>
        </div>
      )}
      {newRepoModal && (
        <div
          className="modal-backdrop"
          onClick={() => {
            setNewRepoModal(false);
            setNewRepoMoveTabId(null);
          }}
        >
          <section
            className="modal new-repo-modal"
            role="dialog"
            aria-label="New project / repository"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="modal-title">
              {newRepoMoveTabId !== null
                ? "Create project & move chat"
                : "New project / repository"}
              <button
                title="Close"
                onClick={() => {
                  setNewRepoModal(false);
                  setNewRepoMoveTabId(null);
                }}
              >
                <X size={16} />
              </button>
            </div>
            <div className="new-repo-body">
              <label>
                <span>Project name</span>
                <input
                  autoFocus
                  placeholder="my-new-app"
                  value={newRepoName}
                  onChange={(e) => setNewRepoName(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") void submitNewRepo();
                    if (e.key === "Escape") setNewRepoModal(false);
                  }}
                />
              </label>
              <label>
                <span>Location</span>
                <div className="new-repo-path-row">
                  <input
                    value={newRepoParent}
                    onChange={(e) => setNewRepoParent(e.target.value)}
                  />
                  <button
                    type="button"
                    className="secondary"
                    onClick={async () => {
                      const picked = await call<string | null>("pick_folder");
                      if (picked) setNewRepoParent(picked);
                    }}
                  >
                    Browse…
                  </button>
                </div>
              </label>
              <label className="new-repo-check">
                <input
                  type="checkbox"
                  checked={newRepoGit}
                  onChange={(e) => setNewRepoGit(e.target.checked)}
                />
                <span>Initialize git repository (git init)</span>
              </label>
              <label className="new-repo-check">
                <input
                  type="checkbox"
                  checked={newRepoReadme}
                  onChange={(e) => setNewRepoReadme(e.target.checked)}
                />
                <span>Create README.md</span>
              </label>
              <div className="new-repo-actions">
                <button
                  type="button"
                  className="secondary"
                  onClick={() => {
                    setNewRepoModal(false);
                    setNewRepoMoveTabId(null);
                  }}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  className="commit"
                  disabled={!newRepoName.trim() || creatingRepo}
                  onClick={() => void submitNewRepo()}
                >
                  <GitBranch size={14} />
                  {creatingRepo
                    ? "Creating…"
                    : newRepoMoveTabId !== null
                      ? "Create & Move"
                      : "Create & Open"}
                </button>
              </div>
            </div>
          </section>
        </div>
      )}
      {palette && (
        <CommandPalette
          onClose={() => setPalette(false)}
          actions={
            [
              {
                id: "new-claude",
                category: "Agent",
                label: "New Claude Code tab",
                run: () => addTab("Claude"),
              },
              {
                id: "new-codex",
                category: "Agent",
                label: "New Codex tab",
                run: () => addTab("Codex"),
              },
              {
                id: "new-agy",
                category: "Agent",
                label: "New Antigravity tab",
                run: () => addTab("Antigravity"),
              },
              {
                id: "new-local",
                category: "Agent",
                label: "New Local agent tab",
                shortcut: shortcut("⌘ N"),
                run: () => addTab("Local"),
              },
              {
                id: "term-agy",
                category: "Agent",
                label: "Open Antigravity in terminal",
                run: () => addTab("Antigravity", { terminal: true }),
              },
              {
                id: "term-claude",
                category: "Agent",
                label: "Open Claude Code in terminal",
                run: () => addTab("Claude", { terminal: true }),
              },
              {
                id: "term-codex",
                category: "Agent",
                label: "Open Codex in terminal",
                run: () => addTab("Codex", { terminal: true }),
              },
              {
                id: "history",
                category: "Agent",
                label: "Reopen chat history…",
                run: () => setHistory(true),
              },
              {
                id: "search-files",
                category: "Editor",
                label: "Search in files…",
                shortcut: searchShortcut,
                run: () => {
                  if (folder) openSearch();
                },
              },
              {
                id: "focus-mode",
                category: "View",
                label: focusMode ? "Leave focus mode" : "Focus mode",
                shortcut: shortcut("⌘⇧M"),
                run: () => setFocusMode((v) => !v),
              },
              {
                id: "agent-overview",
                category: "Agent",
                label: "Agent activity overview",
                shortcut: shortcut("⌘ ⇧ A"),
                run: () => setActivityOpen(true),
              },
              {
                id: "quick-open",
                category: "Editor",
                label: "Quick open file…",
                shortcut: shortcut("⌘ P"),
                run: () => void openQuick(),
              },
              {
                id: "new-project-repo",
                category: "Workspace",
                label: "New project / initialize git repo…",
                run: openNewRepoModal,
              },
              {
                id: "git-init-here",
                category: "Git",
                label: "Initialize git repository in current folder",
                run: () => void action("init"),
              },
              {
                id: "new-chat-space",
                category: "Workspace",
                label: "New chat (without a project)",
                run: () => openChatSpace(),
              },
              {
                id: "open-project-tab",
                category: "Workspace",
                label: "Open project in new tab…",
                run: () => void openProjectTab(),
              },
              {
                id: "open-folder",
                category: "Workspace",
                label: "Open folder…",
                run: () => void openFolder(),
              },
              {
                id: "new-window",
                category: "Workspace",
                label: "New window",
                shortcut: shortcut("⌘ ⇧ N"),
                run: () => void newWindow(),
              },
              {
                id: "scratch",
                category: "Workspace",
                label: "Open Scratch space",
                run: () => void openScratch(),
              },
              {
                id: "git-stage-all",
                category: "Git",
                label: "Stage all changes",
                run: () => void action("stage-all"),
              },
              {
                id: "git-unstage-all",
                category: "Git",
                label: "Unstage all changes",
                run: () => void action("unstage-all"),
              },
              {
                id: "git-review-agy",
                category: "Git",
                label: "Review changes with Antigravity (Gemini)",
                run: () => void reviewChangesWith("Antigravity"),
              },
              {
                id: "git-review-claude",
                category: "Git",
                label: "Review changes with Claude Code",
                run: () => void reviewChangesWith("Claude"),
              },
              {
                id: "git-review-codex",
                category: "Git",
                label: "Review changes with Codex",
                run: () => void reviewChangesWith("Codex"),
              },
              {
                id: "git-draft",
                category: "Git",
                label: "Draft commit message with AI",
                run: () => void draftCommitMessage(),
              },
              {
                id: "git-refresh",
                category: "Git",
                label: "Refresh git status",
                run: () => loadStatus(),
              },
              {
                id: "git-init",
                category: "Git",
                label: "Initialize git repository",
                run: () => void action("init"),
              },
              {
                id: "git-publish",
                category: "Git",
                label: "Publish repository / Configure remote…",
                run: () => void openPublishModal(),
              },
              {
                id: "git-pull",
                category: "Git",
                label: "Git pull (fast-forward)",
                run: () => void action("pull"),
              },
              {
                id: "git-push",
                category: "Git",
                label: "Git push",
                run: () => void action("push"),
              },
              {
                id: "zoom-in",
                category: "View",
                label: "Make text larger",
                shortcut: shortcut("⌘ +"),
                run: () => zoom("in"),
              },
              {
                id: "zoom-out",
                category: "View",
                label: "Make text smaller",
                shortcut: shortcut("⌘ -"),
                run: () => zoom("out"),
              },
              {
                id: "zoom-reset",
                category: "View",
                label: "Reset text size",
                shortcut: shortcut("⌘ 0"),
                run: () => zoom("reset"),
              },
              {
                id: "toggle-files",
                category: "View",
                label: "Toggle Files panel",
                shortcut: shortcut("⌘ B"),
                run: () => setLayout((l) => ({ ...l, files: !l.files })),
              },
              {
                id: "toggle-changes",
                category: "View",
                label: "Toggle Changes panel",
                shortcut: shortcut("⌘ ⇧ B"),
                run: () => setLayout((l) => ({ ...l, changes: !l.changes })),
              },
              {
                id: "toggle-terminal",
                category: "View",
                label: "Toggle Terminal panel",
                shortcut: shortcut("⌘ J"),
                run: () => setLayout((l) => ({ ...l, terminal: !l.terminal })),
              },
              ...THEMES.map((t): PaletteAction => ({
                id: `theme-${t.id}`,
                category: "View",
                label: `Theme: ${t.name}`,
                run: () => setTheme(t.id),
              })),
              {
                id: "check-updates",
                category: "View",
                label: "Check for updates",
                run: () => {
                  setSettingsTab("layout");
                  setSettings(true);
                  void updates.check();
                },
              },
              {
                id: "open-settings",
                category: "View",
                label: "Open Settings (Models & Layout)",
                run: () => {
                  setSettingsTab("models");
                  setSettings(true);
                },
              },
            ] satisfies PaletteAction[]
          }
        />
      )}
      {error && (
        <div className="error-banner" role="alert">
          <div>
            <b>Something needs attention</b>
            <pre>{error}</pre>
          </div>
          <button title="Dismiss error" onClick={() => setError("")}>
            <X size={15} />
          </button>
        </div>
      )}
      {settings && (
        <div className="modal-backdrop" onClick={() => setSettings(false)}>
          <section
            className={`modal ${settingsTab === "usage" ? "modal-wide usage-modal" : settingsTab === "models" ? "modal-wide" : ""}`}
            onClick={(e) => e.stopPropagation()}
          >
            <div className="modal-title">
              {settingsTab === "usage"
                ? "AI usage"
                : "Make room for your workflow"}
              <button
                title={
                  settingsTab === "usage"
                    ? "Close usage"
                    : "Close layout settings"
                }
                onClick={() => setSettings(false)}
              >
                <X size={16} />
              </button>
            </div>
            {settingsTab !== "usage" && (
              <div className="modal-tabs" role="tablist">
                <button
                  role="tab"
                  aria-selected={settingsTab === "layout"}
                  className={settingsTab === "layout" ? "on" : ""}
                  onClick={() => setSettingsTab("layout")}
                >
                  Layout
                </button>
                <button
                  role="tab"
                  aria-selected={settingsTab === "models"}
                  className={settingsTab === "models" ? "on" : ""}
                  onClick={() => setSettingsTab("models")}
                >
                  Models &amp; agents
                </button>
                <button role="tab" aria-selected={false} onClick={openUsage}>
                  Usage
                </button>
              </div>
            )}
            {settingsTab === "usage" ? (
              <Usage {...usage} />
            ) : settingsTab === "models" ? (
              <ModelSettings onError={report} project={folder?.path} />
            ) : (
              <>
                <p>Panel layout is remembered on this device.</p>
                {(["files", "changes"] as const).map((key) => (
                  <div className="setting-row" key={key}>
                    <label>
                      <input
                        type="checkbox"
                        checked={layout[key]}
                        onChange={(e) =>
                          setLayout((l) => ({ ...l, [key]: e.target.checked }))
                        }
                      />
                      {key === "files" ? "Files" : "Changes"}
                    </label>
                    <select
                      aria-label={`${key} panel side`}
                      value={
                        key === "files" ? layout.fileSide : layout.changeSide
                      }
                      onChange={(e) =>
                        setLayout((l) => ({
                          ...l,
                          [key === "files" ? "fileSide" : "changeSide"]:
                            e.target.value,
                        }))
                      }
                    >
                      <option value="left">Dock left</option>
                      <option value="right">Dock right</option>
                    </select>
                  </div>
                ))}
                <div className="setting-row">
                  <label>
                    <input
                      type="checkbox"
                      checked={layout.terminal}
                      onChange={(e) =>
                        setLayout((l) => ({ ...l, terminal: e.target.checked }))
                      }
                    />
                    Terminal
                  </label>
                  <kbd>{shortcut("⌘ J")}</kbd>
                </div>
                <UpdateSettings updates={updates} />
              </>
            )}
          </section>
        </div>
      )}
      {updates.found && (
        <UpdateDialog
          update={updates.found}
          warnings={updateWarnings()}
          onBefore={() => void saveAll()}
          onSkip={updates.skip}
          onClose={updates.close}
        />
      )}
      {history && (
        <HistoryModal
          onClose={() => setHistory(false)}
          onOpen={reopenChat}
          onError={report}
          confirm={confirm}
        />
      )}
      {publishModal && (
        <div
          className="modal-backdrop"
          onClick={() => {
            if (!publishBusy) setPublishModal(false);
          }}
        >
          <section
            className="modal publish-modal"
            role="dialog"
            aria-label="Publish repository"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="modal-title">
              Publish repository
              <button
                title="Close"
                aria-label="Close publish dialog"
                disabled={publishBusy}
                onClick={() => setPublishModal(false)}
              >
                <X size={16} />
              </button>
            </div>
            <div className="modal-tabs" role="tablist">
              <button
                role="tab"
                aria-selected={publishTab === "github"}
                className={publishTab === "github" ? "on" : ""}
                onClick={() => {
                  setPublishError("");
                  setPublishTab("github");
                }}
              >
                <UploadCloud size={13} />
                Create on GitHub
              </button>
              <button
                role="tab"
                aria-selected={publishTab === "remote"}
                className={publishTab === "remote" ? "on" : ""}
                onClick={() => {
                  setPublishError("");
                  setPublishTab("remote");
                }}
              >
                <Link2 size={13} />
                Link remote URL
              </button>
            </div>

            {publishTab === "github" ? (
              <form
                className="publish-form"
                onSubmit={(e) => {
                  e.preventDefault();
                  void submitPublishGithub();
                }}
              >
                <div className="publish-gh-status">
                  {ghChecking ? (
                    <span className="muted">Checking GitHub CLI…</span>
                  ) : ghInfo?.authenticated ? (
                    <span className="gh-ok">
                      <span className="local-dot" />
                      Signed in to GitHub
                      {ghInfo.user ? (
                        <>
                          {" "}
                          as <b>{ghInfo.user}</b>
                        </>
                      ) : null}
                    </span>
                  ) : ghInfo?.installed ? (
                    <span className="gh-warn">
                      GitHub CLI is installed but not signed in. Run{" "}
                      <code>gh auth login</code> in the terminal, or switch to
                      Link remote URL.
                    </span>
                  ) : (
                    <span className="gh-warn">
                      GitHub CLI (<code>gh</code>) not found. Install it with{" "}
                      <code>brew install gh</code> and run{" "}
                      <code>gh auth login</code>, or switch to Link remote URL.
                    </span>
                  )}
                  {!ghChecking && !ghInfo?.authenticated && (
                    <button
                      type="button"
                      className="publish-recheck"
                      onClick={() => void refreshGhStatus()}
                    >
                      Recheck
                    </button>
                  )}
                </div>

                {remoteInfo?.remotes.some((r) => r.name === "origin") && (
                  <div className="publish-hint">
                    Remote <code>origin</code> is already configured. Switch to{" "}
                    <b>Link remote URL</b> to inspect or update it.
                  </div>
                )}

                <label className="publish-field">
                  <span>Repository name</span>
                  <input
                    autoFocus
                    value={repoName}
                    onChange={(e) => setRepoName(e.target.value)}
                    placeholder="my-project"
                    disabled={publishBusy}
                  />
                </label>

                <label className="publish-field">
                  <span>Description (optional)</span>
                  <input
                    value={repoDesc}
                    onChange={(e) => setRepoDesc(e.target.value)}
                    placeholder="What this project does"
                    disabled={publishBusy}
                  />
                </label>

                <div className="publish-field">
                  <span>Visibility</span>
                  <div className="publish-visibility" role="radiogroup">
                    <button
                      type="button"
                      role="radio"
                      aria-checked={repoVisibility === "public"}
                      className={repoVisibility === "public" ? "on" : ""}
                      disabled={publishBusy}
                      onClick={() => setRepoVisibility("public")}
                    >
                      <Globe size={13} />
                      Public
                    </button>
                    <button
                      type="button"
                      role="radio"
                      aria-checked={repoVisibility === "private"}
                      className={repoVisibility === "private" ? "on" : ""}
                      disabled={publishBusy}
                      onClick={() => setRepoVisibility("private")}
                    >
                      <Lock size={13} />
                      Private
                    </button>
                  </div>
                </div>

                <p className="publish-note">
                  {remoteInfo?.hasCommits
                    ? `Creates a ${repoVisibility} GitHub repo, sets origin, and pushes ${branch || "your branch"}.`
                    : `Creates a ${repoVisibility} GitHub repo and sets origin. Make your first commit to push.`}
                </p>

                {publishError && (
                  <div className="publish-error" role="alert">
                    {publishError}
                  </div>
                )}

                <div className="dialog-actions">
                  <button
                    type="button"
                    className="secondary"
                    disabled={publishBusy}
                    onClick={() => setPublishModal(false)}
                  >
                    Cancel
                  </button>
                  <button
                    type="submit"
                    className="commit"
                    disabled={
                      publishBusy ||
                      !repoName.trim() ||
                      !ghInfo?.authenticated ||
                      Boolean(
                        remoteInfo?.remotes.some((r) => r.name === "origin"),
                      )
                    }
                  >
                    <UploadCloud size={14} />
                    {publishBusy
                      ? "Publishing…"
                      : remoteInfo?.hasCommits
                        ? "Create & push"
                        : "Create repository"}
                  </button>
                </div>
              </form>
            ) : (
              <form
                className="publish-form"
                onSubmit={(e) => {
                  e.preventDefault();
                  void submitAddRemote();
                }}
              >
                <label className="publish-field">
                  <span>Remote name</span>
                  <input
                    value={remoteName}
                    onChange={(e) => setRemoteName(e.target.value)}
                    placeholder="origin"
                    disabled={publishBusy}
                  />
                </label>

                <label className="publish-field">
                  <span>Remote URL</span>
                  <input
                    autoFocus
                    value={remoteUrl}
                    onChange={(e) => setRemoteUrl(e.target.value)}
                    placeholder="https://github.com/user/repo.git or git@github.com:user/repo.git"
                    disabled={publishBusy}
                  />
                </label>

                <label className="publish-checkbox">
                  <input
                    type="checkbox"
                    checked={pushAfterLink && Boolean(remoteInfo?.hasCommits)}
                    disabled={publishBusy || !remoteInfo?.hasCommits}
                    onChange={(e) => setPushAfterLink(e.target.checked)}
                  />
                  <span>
                    {remoteInfo?.hasCommits
                      ? `Push ${branch || "current branch"} and set upstream`
                      : "Make a commit first to push"}
                  </span>
                </label>

                {publishError && (
                  <div className="publish-error" role="alert">
                    {publishError}
                  </div>
                )}

                <div className="dialog-actions">
                  <button
                    type="button"
                    className="secondary"
                    disabled={publishBusy}
                    onClick={() => setPublishModal(false)}
                  >
                    Cancel
                  </button>
                  <button
                    type="submit"
                    className="commit"
                    disabled={publishBusy || !remoteUrl.trim()}
                  >
                    <Link2 size={14} />
                    {publishBusy
                      ? "Saving…"
                      : pushAfterLink && remoteInfo?.hasCommits
                        ? "Add remote & push"
                        : "Save remote"}
                  </button>
                </div>
              </form>
            )}
          </section>
        </div>
      )}
      {quick && (
        <QuickOpen
          files={allFiles}
          searchShortcut={searchShortcut}
          onOpen={(path) => void openFile(path)}
          onSearch={openSearch}
          onClose={() => setQuick(false)}
        />
      )}
    </div>
  );
}
createRoot(document.getElementById("root")!).render(<App />);
