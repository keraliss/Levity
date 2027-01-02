import { memo, useEffect, useRef, useState, type ReactNode } from "react";
import {
  ArrowRightLeft,
  BellRing,
  Brain,
  ChevronRight,
  Pencil,
  RotateCcw,
  X,
} from "lucide-react";
import {
  imageUrl,
  type Decision,
  type ChatAgent,
  type ChatItem,
  type ImageAttachment,
  type ToolStatus,
} from "../chatApi";
import { CopyButton, Markdown } from "./markdown";
import { Popover } from "../Popover";

export type ToolItem = Extract<ChatItem, { type: "tool" }>;
export type UiItem = (
  ChatItem | { type: "turn"; stats: string; ms?: number }
) & {
  streaming?: boolean;
  /** Only in the UI, not in the saved transcript (client-side notices). */
  local?: boolean;
  /** A background subagent reported "running in the background"; the real
   * result comes in a second tool_result. */
  background?: boolean;
};

const toolNames: Record<string, string> = {
  read_file: "Read",
  write_file: "Write",
  edit_file: "Edit",
  list_dir: "List",
  glob: "Glob",
  grep: "Grep",
  bash: "Bash",
  fetch_url: "Fetch",
  command_execution: "Bash",
  file_change: "Edit",
  web_search: "Search",
  ask_agent: "Ask agent",
  list_agents: "List agents",
  wait_agents: "Wait for helpers",
};

/** Human tool name: local snake_case tools and MCP names get tidied. */
export function toolLabel(name: string) {
  const tail = name.startsWith("mcp__")
    ? (name.split("__").pop() ?? name)
    : name.replace(/^levity\./, "");
  if (toolNames[tail]) return toolNames[tail];
  const words = tail.replace(/[_-]+/g, " ").trim();
  return words ? words[0].toUpperCase() + words.slice(1) : "Tool";
}

const record = (args: unknown): Record<string, unknown> =>
  args && typeof args === "object" && !Array.isArray(args)
    ? (args as Record<string, unknown>)
    : {};
const str = (a: Record<string, unknown>, ...keys: string[]) => {
  for (const k of keys) {
    const v = a[k];
    if (typeof v === "string" && v) return v;
    if (Array.isArray(v) && v.every((x) => typeof x === "string") && v.length)
      return v.join(" ");
  }
  return undefined;
};
const countLines = (text: string) => (text ? text.split("\n").length : 0);

/** Show workspace paths relative to the open folder. */
export function relative(path: string, root?: string) {
  if (root && path.startsWith(root + "/")) return path.slice(root.length + 1);
  return path;
}

type Edit = { oldText: string; newText: string };
function edits(name: string, args: unknown): Edit[] | null {
  const a = record(args);
  if (typeof a.old_string === "string" && typeof a.new_string === "string")
    return [{ oldText: a.old_string, newText: a.new_string }];
  if (Array.isArray(a.edits))
    return a.edits.map((e) => {
      const r = record(e);
      return {
        oldText: String(r.old_string ?? ""),
        newText: String(r.new_string ?? ""),
      };
    });
  if (/write/i.test(name) && typeof a.content === "string")
    return [{ oldText: "", newText: a.content }];
  return null;
}

export function toolSummary(item: ToolItem, root?: string) {
  const a = record(item.args);
  const path = str(a, "path", "file_path", "notebook_path");
  const target =
    (path && relative(path, root)) ??
    str(a, "command", "cmd") ??
    str(a, "pattern", "query", "url", "description", "prompt") ??
    item.summary;
  const changes = edits(item.name, item.args);
  if (!changes) return { target, added: 0, removed: 0 };
  let added = 0;
  let removed = 0;
  for (const e of changes) {
    const d = lineDiff(e.oldText, e.newText);
    added += d.filter((l) => l.kind === "add").length;
    removed += d.filter((l) => l.kind === "del").length;
  }
  return { target, added, removed };
}

type MiniLine = { kind: "add" | "del" | "context"; text: string };
/** Cheap line diff: common prefix/suffix as context, the middle as -/+. */
export function lineDiff(oldText: string, newText: string): MiniLine[] {
  const a = oldText ? oldText.split("\n") : [];
  const b = newText ? newText.split("\n") : [];
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let endA = a.length;
  let endB = b.length;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) {
    endA--;
    endB--;
  }
  const ctx = (lines: string[]) =>
    lines.map((text) => ({ kind: "context" as const, text }));
  return [
    ...ctx(a.slice(Math.max(0, start - 2), start)),
    ...a.slice(start, endA).map((text) => ({ kind: "del" as const, text })),
    ...b.slice(start, endB).map((text) => ({ kind: "add" as const, text })),
    ...ctx(a.slice(endA, endA + 2)),
  ];
}

function MiniDiff({ changes }: { changes: Edit[] }) {
  const limit = 200;
  const rows = changes.flatMap((e, i) => [
    ...(i ? [{ kind: "gap" as const, text: "" }] : []),
    ...lineDiff(e.oldText, e.newText),
  ]);
  return (
    <div className="mini-diff" role="figure" aria-label="Edit diff">
      {rows.slice(0, limit).map((l, i) =>
        l.kind === "gap" ? (
          <div className="mini-gap" key={i}>
            ⋯
          </div>
        ) : (
          <div className={`mini-${l.kind}`} key={i}>
            <span className="mini-sign">
              {l.kind === "add" ? "+" : l.kind === "del" ? "−" : " "}
            </span>
            <span>{l.text || " "}</span>
          </div>
        ),
      )}
      {rows.length > limit && (
        <div className="mini-gap">{rows.length - limit} more lines</div>
      )}
    </div>
  );
}

const statusLabel: Record<ToolStatus, string> = {
  pending: "Needs approval",
  running: "Running",
  ok: "Done",
  error: "Failed",
  denied: "Denied",
};

type Decide = (callId: string, decision: Decision) => void;

/** Task/Agent calls run a subagent; Levity shows them as a nested block. */
export const isSubagentCall = (item: ToolItem) =>
  /^(task|agent)$/i.test(item.name) || item.subagentText !== undefined;

export function SubagentRow({
  item,
  calls,
  root,
  reveal,
  onApprove,
}: {
  item: ToolItem & { background?: boolean };
  calls: ToolItem[];
  root?: string;
  /** Changes when the user asks to see this agent: open it. */
  reveal?: number;
  onApprove: Decide;
}) {
  const pending = calls.some((c) => c.status === "pending");
  const [open, setOpen] = useState(pending || Boolean(reveal));
  const [autoOpened, setAutoOpened] = useState(pending);
  if (pending && !autoOpened) {
    setAutoOpened(true);
    setOpen(true);
  }
  const [revealed, setRevealed] = useState(reveal);
  if (reveal !== revealed) {
    setRevealed(reveal);
    if (reveal) setOpen(true);
  }
  const a = record(item.args);
  const kind = str(a, "subagent_type");
  const description =
    str(a, "description") ?? item.summary.replace(/^[\w-]+:\s*/, "");
  const status: ToolStatus = pending
    ? "pending"
    : item.background ||
        (calls.some((c) => c.status === "running") && item.status !== "running")
      ? "running"
      : item.status;
  const text = item.subagentText?.trim() || "";
  const result = item.background ? "" : item.output?.trim() || "";
  return (
    <div
      className={`tool-row subagent ${open ? "open" : ""}`}
      data-call={item.callId}
    >
      <div className="tool-head">
        <button
          className="tool-toggle"
          aria-expanded={open}
          title={`${statusLabel[status]}: ${description}`}
          onClick={() => setOpen(!open)}
        >
          <span
            className={`tool-dot tool-${status}`}
            aria-label={statusLabel[status]}
          />
          <span className="tool-name">Agent</span>
          {kind && <span className="subagent-kind">{kind}</span>}
          <span className="tool-summary">{description}</span>
          <span className="subagent-meta">
            · {calls.length} tool {calls.length === 1 ? "call" : "calls"} ·{" "}
            {item.background && !pending
              ? "Running in background"
              : statusLabel[status]}
          </span>
          <ChevronRight size={12} className="tool-chevron" />
        </button>
      </div>
      {open && (
        <div className="subagent-body">
          {calls.length > 0 && (
            <div className="tool-group subagent-calls">
              {calls.map((c) => (
                <ToolRow
                  key={c.callId}
                  item={c}
                  root={root}
                  onApprove={onApprove}
                />
              ))}
            </div>
          )}
          {text ? (
            <div className="subagent-text">
              <Markdown text={text} />
            </div>
          ) : result ? (
            <div className="subagent-text">
              <Markdown text={result} />
            </div>
          ) : !calls.length ? (
            <div className="tool-wait">
              {item.status === "running" ? "Starting…" : "No activity"}
            </div>
          ) : null}
        </div>
      )}
    </div>
  );
}

export const ToolRow = memo(function ToolRow({
  item,
  root,
  onApprove,
}: {
  item: ToolItem;
  root?: string;
  onApprove: Decide;
}) {
  const [open, setOpen] = useState(item.status === "pending");
  const [autoOpened, setAutoOpened] = useState(item.status === "pending");
  if (item.status === "pending" && !autoOpened) {
    setAutoOpened(true);
    setOpen(true);
  }
  const { target, added, removed } = toolSummary(item, root);
  const changes = edits(item.name, item.args);
  const a = record(item.args);
  const command = str(a, "command", "cmd");
  const known =
    changes ||
    command ||
    str(a, "path", "file_path", "pattern", "url", "query");
  return (
    <div className={`tool-row ${open ? "open" : ""}`} data-call={item.callId}>
      <div className="tool-head">
        <button
          className="tool-toggle"
          aria-expanded={open}
          title={`${statusLabel[item.status]}: ${item.summary || target}`}
          onClick={() => setOpen(!open)}
        >
          <span
            className={`tool-dot tool-${item.status}`}
            aria-label={statusLabel[item.status]}
          />
          <span className="tool-name">{toolLabel(item.name)}</span>
          <span className="tool-summary">{target}</span>
          {(added > 0 || removed > 0) && (
            <span className="tool-counts">
              {added > 0 && <span className="plus">+{added}</span>}
              {removed > 0 && <span className="minus">−{removed}</span>}
            </span>
          )}
          <ChevronRight size={12} className="tool-chevron" />
        </button>
        {item.status === "pending" && (
          <span className="tool-actions">
            <button
              className="allow"
              onClick={() => onApprove(item.callId, { allow: true })}
            >
              Allow
            </button>
            {item.always && (
              <button
                className="always"
                title={`Allow ${item.always} until this chat is closed`}
                onClick={() =>
                  onApprove(item.callId, { allow: true, always: true })
                }
              >
                Always
              </button>
            )}
            <button
              className="deny"
              onClick={() => onApprove(item.callId, { allow: false })}
            >
              Deny
            </button>
          </span>
        )}
      </div>
      {open && (
        <div className="tool-body">
          {changes ? (
            <MiniDiff changes={changes} />
          ) : command ? (
            <pre className="tool-command">$ {command}</pre>
          ) : !known && item.args !== undefined ? (
            <pre className="tool-output">
              {JSON.stringify(item.args, null, 2)}
            </pre>
          ) : null}
          {item.output !== undefined &&
            !(changes && item.status === "ok" && item.output.length < 200) && (
              <pre
                className={`tool-output ${item.status === "error" ? "error" : ""}`}
              >
                {item.output || "(no output)"}
              </pre>
            )}
          {item.output === undefined && item.status === "running" && (
            <div className="tool-wait">Running…</div>
          )}
        </div>
      )}
    </div>
  );
});

/** Reasoning: open while it streams, folds away once the answer starts. */
export function Thinking({ text, live }: { text: string; live: boolean }) {
  // `undefined` follows the stream; a click pins the choice.
  const [pinned, setPinned] = useState<boolean | undefined>(undefined);
  const open = pinned ?? live;
  const began = useRef(Date.now());
  const [seconds, setSeconds] = useState<number | null>(null);
  useEffect(() => {
    if (live) began.current = Date.now();
    else if (seconds === null && began.current)
      setSeconds(Math.max(1, Math.round((Date.now() - began.current) / 1000)));
  }, [live]); // eslint-disable-line react-hooks/exhaustive-deps
  const label = live
    ? "Thinking"
    : seconds !== null
      ? `Thought for ${seconds}s`
      : "Thought";
  return (
    <div className={`thinking ${open ? "open" : ""} ${live ? "live" : ""}`}>
      <button onClick={() => setPinned(!open)} aria-expanded={open}>
        <Brain size={12} className="thinking-icon" />
        <span className={live ? "shimmer" : ""}>{label}</span>
        <ChevronRight size={12} className="tool-chevron" />
      </button>
      {open && <div className="thinking-text">{text}</div>}
    </div>
  );
}

/** Narration and tool calls of a turn, as one timeline. Collapses to a
 * summary line once the turn is done. */
export function Work({
  children,
  steps,
  running,
  ms,
  force,
  note,
}: {
  children: ReactNode;
  steps: number;
  running: boolean;
  ms?: number;
  /** Something needs the user (an approval): keep open. */
  force?: boolean;
  /** Shown next to the summary, e.g. agents still running. */
  note?: string;
}) {
  const [pinned, setPinned] = useState<boolean | undefined>(undefined);
  const open = force || (pinned ?? running);
  const time =
    ms === undefined
      ? ""
      : ms >= 60_000
        ? `${Math.floor(ms / 60_000)}m ${Math.round((ms % 60_000) / 1000)}s`
        : `${Math.max(1, Math.round(ms / 1000))}s`;
  const summary = `${running ? "Working" : "Worked"}${time && !running ? ` for ${time}` : ""} · ${steps} step${steps === 1 ? "" : "s"}`;
  return (
    <div className={`work ${open ? "open" : ""} ${running ? "running" : ""}`}>
      <button
        className="work-head"
        onClick={() => setPinned(!open)}
        aria-expanded={open}
      >
        <ChevronRight size={12} className="tool-chevron" />
        <span>{summary}</span>
        {note && !running && <span className="work-note">{note}</span>}
      </button>
      {open && <div className="work-body">{children}</div>}
    </div>
  );
}

export function Lightbox({
  image,
  onClose,
}: {
  image: ImageAttachment;
  onClose: () => void;
}) {
  useEffect(() => {
    // Capture phase, so Escape closes the image instead of stopping the turn.
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.stopPropagation();
      onClose();
    };
    window.addEventListener("keydown", key, true);
    return () => window.removeEventListener("keydown", key, true);
  }, [onClose]);
  return (
    <div
      className="lightbox"
      role="dialog"
      aria-label={image.name ?? "Image"}
      onClick={onClose}
    >
      <img src={imageUrl(image)} alt={image.name ?? "Attached image"} />
      <button className="lightbox-close" aria-label="Close image">
        <X size={16} />
      </button>
    </div>
  );
}

// Keep only the fixed-size buttons outside the viewport. Even a small
// <img> can keep a full-resolution screenshot decoded in WebKit.
function Thumbnail({ image, alt }: { image: ImageAttachment; alt: string }) {
  const ref = useRef<HTMLImageElement>(null);
  const [near, setNear] = useState(typeof IntersectionObserver === "undefined");
  useEffect(() => {
    if (typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(
      (entries) => setNear(entries[entries.length - 1].isIntersecting),
      { rootMargin: "300px" },
    );
    observer.observe(ref.current!);
    return () => observer.disconnect();
  }, []);
  return (
    <img
      ref={ref}
      src={near ? imageUrl(image) : undefined}
      decoding="async"
      alt={alt}
    />
  );
}

export function Thumbs({
  images,
  onOpen,
  onRemove,
  warn,
}: {
  images: ImageAttachment[];
  onOpen?: (image: ImageAttachment) => void;
  onRemove?: (index: number) => void;
  warn?: string;
}) {
  return (
    <div className="thumbs">
      {images.map((image, i) => (
        <div className={`thumb ${warn ? "warn" : ""}`} key={i}>
          <button
            type="button"
            className="thumb-image"
            title={warn ?? image.name ?? "Image"}
            aria-label={`Open ${image.name ?? `image ${i + 1}`}`}
            onClick={() => onOpen?.(image)}
          >
            <Thumbnail image={image} alt={image.name ?? `Image ${i + 1}`} />
          </button>
          {onRemove && (
            <button
              type="button"
              className="thumb-remove"
              aria-label={`Remove ${image.name ?? `image ${i + 1}`}`}
              onClick={() => onRemove(i)}
            >
              <X size={10} />
            </button>
          )}
        </div>
      ))}
    </div>
  );
}

const HANDOFF_TARGETS: { id: ChatAgent; label: string }[] = [
  { id: "agy", label: "Antigravity" },
  { id: "claude", label: "Claude Code" },
  { id: "codex", label: "Codex" },
  { id: "local", label: "Local agent" },
];

function HandoffMenu({
  currentAgent,
  onSelect,
  onOpenChange,
}: {
  currentAgent?: ChatAgent;
  onSelect: (target: ChatAgent) => void;
  onOpenChange: (open: boolean) => void;
}) {
  const [open, setOpen] = useState(false);
  const wrapRef = useRef<HTMLDivElement>(null);

  const toggle = (next: boolean) => {
    setOpen(next);
    onOpenChange(next);
  };

  const targets = HANDOFF_TARGETS.filter((t) => t.id !== currentAgent);
  return (
    <div className="handoff-wrap" ref={wrapRef}>
      <button
        type="button"
        className="handoff-button"
        title="Another agent continues from here"
        aria-label="Continue with another agent"
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => toggle(!open)}
      >
        <ArrowRightLeft size={12} />
        Continue with…
      </button>
      {open && (
        <Popover
          anchor={wrapRef}
          onClose={() => toggle(false)}
          className="handoff-menu"
          role="menu"
          aria-label="Continue with another agent"
        >
          {targets.map((t) => (
            <button
              key={t.id}
              type="button"
              role="menuitem"
              onClick={() => {
                toggle(false);
                onSelect(t.id);
              }}
            >
              <span className={`agent-dot ${t.id}`} />
              {t.label}
            </button>
          ))}
        </Popover>
      )}
    </div>
  );
}

export const Message = memo(function Message({
  item,
  root,
  currentAgent,
  onApprove,
  onImage,
  onEdit,
  onRetry,
  onHandoff,
  progress,
}: {
  item: UiItem;
  root?: string;
  currentAgent?: ChatAgent;
  onApprove: Decide;
  onImage: (image: ImageAttachment) => void;
  /** Edit this (last) user message. */
  onEdit?: () => void;
  /** Re-run the last turn. */
  onRetry?: () => void;
  /** Forward this assistant response to another agent tab in the same project. */
  onHandoff?: (target: ChatAgent, text: string) => void;
  /** Narration between tool calls, as opposed to the answer. */
  progress?: boolean;
}): ReactNode {
  const [handoffOpen, setHandoffOpen] = useState(false);
  if (item.type === "user")
    return (
      <div className="msg-user">
        <div className="bubble">
          {item.images?.length ? (
            <Thumbs images={item.images} onOpen={onImage} />
          ) : null}
          {item.text && <div className="bubble-text">{item.text}</div>}
        </div>
        {onEdit && (
          <div className="msg-actions user-actions">
            <button
              className="copy-button"
              title="Edit message"
              aria-label="Edit message"
              onClick={onEdit}
            >
              <Pencil size={12} />
              Edit
            </button>
          </div>
        )}
      </div>
    );
  if (item.type === "tool")
    return <ToolRow item={item} root={root} onApprove={onApprove} />;
  if (item.type === "turn")
    return <div className="turn-footer chat-stats">{item.stats}</div>;
  if (item.type === "notice" && item.wake)
    return (
      <div className="msg-wake">
        <BellRing size={12} />
        <span>{item.text}</span>
      </div>
    );
  if (item.type === "notice")
    return (
      <div className={`msg-notice ${item.level}`}>
        <span className="notice-dot" />
        <span>{item.text}</span>
      </div>
    );
  const live = Boolean(item.streaming);
  return (
    <div className={`msg-assistant ${progress ? "progress" : "final"}`}>
      {item.thinking ? (
        <Thinking text={item.thinking} live={live && !item.text} />
      ) : null}
      {item.text ? (
        <div className={live ? "streaming" : ""}>
          <Markdown text={item.text} />
        </div>
      ) : null}
      {!live && !progress && (item.text || onRetry) && (
        <div className={`msg-actions${handoffOpen ? " menu-open" : ""}`}>
          {item.text && <CopyButton text={item.text} label="Copy" />}
          {item.text && onHandoff && (
            <HandoffMenu
              currentAgent={currentAgent}
              onOpenChange={setHandoffOpen}
              onSelect={(target) => onHandoff(target, item.text)}
            />
          )}
          {onRetry && (
            <button
              className="copy-button"
              title="Retry"
              aria-label="Retry"
              onClick={onRetry}
            >
              <RotateCcw size={12} />
              Retry
            </button>
          )}
        </div>
      )}
    </div>
  );
});
