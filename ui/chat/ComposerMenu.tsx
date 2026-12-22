import { useEffect, useRef, useState, type ReactNode } from "react";
import { Gauge, RefreshCw } from "lucide-react";
import type { AgentUsage, QuotaWindow } from "../chatApi";

export type MenuItem = {
  key: string;
  label: string;
  detail?: string;
  icon?: ReactNode;
};

/** Autocomplete list above the composer (@-files and /commands). */
export function ComposerMenu({
  title,
  items,
  index,
  empty,
  onPick,
  onHover,
}: {
  title: string;
  items: MenuItem[];
  index: number;
  empty: string;
  onPick: (item: MenuItem) => void;
  onHover: (index: number) => void;
}) {
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => {
    list.current
      ?.querySelector<HTMLElement>(`[data-index="${index}"]`)
      ?.scrollIntoView({ block: "nearest" });
  }, [index]);
  return (
    <div className="composer-menu" role="listbox" aria-label={title}>
      <div className="composer-menu-title">{title}</div>
      <div className="composer-menu-list" ref={list}>
        {items.length ? (
          items.map((item, i) => (
            <button
              type="button"
              role="option"
              aria-selected={i === index}
              data-index={i}
              key={item.key}
              className={i === index ? "active" : ""}
              // Keep focus (and the caret) in the textarea.
              onMouseDown={(e) => e.preventDefault()}
              onMouseMove={() => i !== index && onHover(i)}
              onClick={() => onPick(item)}
            >
              {item.icon}
              <span className="composer-menu-label">{item.label}</span>
              {item.detail && (
                <span className="composer-menu-detail">{item.detail}</span>
              )}
            </button>
          ))
        ) : (
          <div className="composer-menu-empty">{empty}</div>
        )}
      </div>
    </div>
  );
}

const trim = (n: number) => n.toFixed(1).replace(/\.0$/, "");
export const formatTokens = (n: number) =>
  n >= 1_000_000
    ? `${trim(n / 1_000_000)}M`
    : n >= 1000
      ? `${trim(n / 1000)}k`
      : String(n);

/** Ring showing how full the model's context window is. */
export function ContextMeter({
  tokens,
  limit,
  onCompact,
}: {
  tokens: number;
  limit: number;
  onCompact?: () => void;
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    if (!open) return;
    const away = (e: MouseEvent) => {
      if (!root.current?.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", away);
    return () => document.removeEventListener("mousedown", away);
  }, [open]);
  const ratio = Math.max(0, Math.min(1, tokens / limit));
  const r = 6;
  const circumference = 2 * Math.PI * r;
  const label = `${formatTokens(tokens)} / ${formatTokens(limit)} tokens`;
  const level = ratio > 0.9 ? "full" : ratio > 0.75 ? "amber" : "";
  return (
    <span className="context-meter-wrap" ref={root}>
      <button
        type="button"
        className={`context-meter ${level}`}
        title={label}
        aria-label={`Context ${Math.round(ratio * 100)}%: ${label}`}
        onClick={() => setOpen(!open)}
      >
        <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true">
          <circle className="context-track" cx="8" cy="8" r={r} />
          <circle
            className="context-fill"
            cx="8"
            cy="8"
            r={r}
            strokeDasharray={`${circumference * ratio} ${circumference}`}
            transform="rotate(-90 8 8)"
          />
        </svg>
        <span className="context-percent">{Math.round(ratio * 100)}%</span>
      </button>
      {open && (
        <div className="context-pop" role="dialog" aria-label="Context usage">
          <div className="context-pop-line">
            <b>{Math.round(ratio * 100)}%</b> of the context window used
          </div>
          <div className="context-pop-sub">{label}</div>
          {onCompact && (
            <button
              type="button"
              className="context-compact"
              onClick={() => {
                setOpen(false);
                onCompact();
              }}
            >
              Compact conversation
            </button>
          )}
        </div>
      )}
    </span>
  );
}

/** Formats an `epoch:<secs>` or ISO-8601 reset timestamp into a short local label. */
export function formatResetTime(raw?: string): string {
  if (!raw) return "";
  let date: Date | null = null;
  if (raw.startsWith("epoch:")) {
    const secs = Number(raw.slice(6));
    if (Number.isFinite(secs) && secs > 0) date = new Date(secs * 1000);
  } else {
    const parsed = Date.parse(raw);
    if (!Number.isNaN(parsed)) date = new Date(parsed);
  }
  if (!date) return raw;
  const now = new Date();
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  const time = date.toLocaleTimeString([], {
    hour: "2-digit",
    minute: "2-digit",
  });
  if (sameDay) return time;
  const day = date.toLocaleDateString([], { weekday: "short" });
  return `${day} ${time}`;
}

function windowLevel(w: QuotaWindow): "" | "amber" | "full" {
  if (w.status === "rejected" || w.usedPercent >= 90) return "full";
  if (w.status === "allowed_warning" || w.usedPercent >= 75) return "amber";
  return "";
}

/** Subscription / account quota meter with expandable breakdown popover. */
export function UsageMeter({
  agentName,
  usage,
  loading,
  onRefresh,
}: {
  agentName: string;
  usage: AgentUsage | null;
  loading: boolean;
  onRefresh: () => void;
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    if (!open) return;
    const away = (e: MouseEvent) => {
      if (!root.current?.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", away);
    return () => document.removeEventListener("mousedown", away);
  }, [open]);

  const windows = usage?.windows ?? [];
  const primary = windows.reduce<QuotaWindow | null>(
    (best, w) => (!best || w.usedPercent > best.usedPercent ? w : best),
    null,
  );
  const level = primary ? windowLevel(primary) : "";
  const shortLabel = primary
    ? primary.label.length > 10
      ? `${Math.round(primary.usedPercent)}%`
      : `${primary.label} ${Math.round(primary.usedPercent)}%`
    : "Limits";
  const tooltip = primary
    ? `${agentName} usage: ${windows
        .map((w) => {
          const reset = formatResetTime(w.resetsAt);
          return `${w.label} ${Math.round(w.usedPercent)}%${reset ? ` (resets ${reset})` : ""}`;
        })
        .join(" · ")}`
    : usage?.note || `${agentName} usage limits`;

  return (
    <span className="context-meter-wrap" ref={root}>
      <button
        type="button"
        className={`usage-meter ${level}`}
        title={tooltip}
        aria-label={`${agentName} usage limits${primary ? `: ${shortLabel}` : ""}`}
        aria-expanded={open}
        onClick={() => setOpen(!open)}
      >
        <Gauge size={12} />
        <span className="usage-percent">{shortLabel}</span>
      </button>
      {open && (
        <div
          className="context-pop usage-pop"
          role="dialog"
          aria-label={`${agentName} usage limits`}
        >
          <div className="usage-pop-head">
            <b>{agentName} usage</b>
            {usage?.plan && <span className="usage-plan">{usage.plan}</span>}
          </div>
          {windows.length > 0 ? (
            <div className="usage-list">
              {windows.map((w) => {
                const pct = Math.max(
                  0,
                  Math.min(100, Math.round(w.usedPercent)),
                );
                const reset = formatResetTime(w.resetsAt);
                const wLevel = windowLevel(w);
                return (
                  <div className="usage-row" key={w.label}>
                    <div className="usage-row-top">
                      <span className="usage-row-label" title={w.label}>
                        {w.label}
                      </span>
                      <span className={`usage-row-pct ${wLevel}`}>
                        {pct}% used
                      </span>
                    </div>
                    <div className="usage-bar">
                      <div
                        className={`usage-bar-fill ${wLevel}`}
                        style={{ width: `${pct}%` }}
                      />
                    </div>
                    {reset && (
                      <div className="usage-row-reset">Resets {reset}</div>
                    )}
                  </div>
                );
              })}
            </div>
          ) : (
            <div className="context-pop-sub">
              {loading
                ? "Checking usage limits…"
                : usage?.note || "No usage limit data available yet."}
            </div>
          )}
          <button
            type="button"
            className="context-compact usage-refresh"
            disabled={loading}
            onClick={onRefresh}
          >
            <RefreshCw size={11} className={loading ? "spin" : ""} />
            {loading ? "Refreshing…" : "Refresh usage"}
          </button>
        </div>
      )}
    </span>
  );
}
