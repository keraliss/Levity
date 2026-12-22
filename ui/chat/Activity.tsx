import { useEffect, useState } from "react";
import { Bot, ChevronRight, Square, TerminalSquare, X } from "lucide-react";
import type { AgentTask } from "../chatApi";

const compact = (n: number) =>
  n >= 1_000_000
    ? `${(n / 1_000_000).toFixed(1)}M`
    : n >= 1000
      ? `${(n / 1000).toFixed(1)}k`
      : String(n);
export const duration = (ms: number) => {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s >= 3600)
    return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
  return s >= 60 ? `${Math.floor(s / 60)}m ${s % 60}s` : `${s}s`;
};
const statusText: Record<AgentTask["status"], string> = {
  running: "Running",
  completed: "Done",
  failed: "Failed",
  stopped: "Stopped",
};
const dot: Record<AgentTask["status"], string> = {
  running: "running",
  completed: "ok",
  failed: "error",
  stopped: "denied",
};

/** Every subagent and background command of this chat: what it is doing, for
 * how long, and a way to stop it. Stays up between turns. */
export function Activity({
  tasks,
  quiet,
  onStop,
  onShow,
  onClear,
}: {
  tasks: AgentTask[];
  /** Something else needs the user's attention: fold up. */
  quiet: boolean;
  onStop: (id: string) => void;
  onShow: (callId: string) => void;
  /** Hide the finished ones. */
  onClear: () => void;
}) {
  const running = tasks.filter((t) => t.status === "running");
  const [pinned, setPinned] = useState<boolean | undefined>(undefined);
  const [stopping, setStopping] = useState<ReadonlySet<string>>(new Set());
  const [now, setNow] = useState(() => Date.now());
  const active = running.length > 0;
  useEffect(() => {
    if (!active) return;
    setNow(Date.now());
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [active]);
  if (!tasks.length) return null;
  const open = !quiet && (pinned ?? active);
  const done = tasks.length - running.length;
  const agents = tasks.every((t) => t.kind === "agent");
  const noun = (n: number) =>
    `${n} ${agents ? "agent" : "task"}${n === 1 ? "" : "s"}`;
  const stop = (id: string) => {
    setStopping((s) => new Set(s).add(id));
    onStop(id);
  };
  return (
    <section className="activity" aria-label="Agents">
      <div className="activity-head">
        <button
          type="button"
          className="activity-toggle"
          aria-expanded={open}
          onClick={() => setPinned(!open)}
        >
          <ChevronRight size={12} className="tool-chevron" />
          <span className={`tool-dot tool-${active ? "running" : "ok"}`} />
          <span role="status">
            {active
              ? `${noun(running.length)} running${done ? ` · ${done} done` : ""}`
              : `${noun(done)} finished`}
          </span>
        </button>
        {running.length > 1 && (
          <button
            type="button"
            className="activity-action"
            onClick={() => running.forEach((t) => stop(t.id))}
          >
            Stop all
          </button>
        )}
        {!active && (
          <button
            type="button"
            className="activity-action"
            aria-label="Clear finished agents"
            title="Clear"
            onClick={onClear}
          >
            <X size={12} />
          </button>
        )}
      </div>
      {open && (
        <ul className="activity-list">
          {tasks.map((t) => {
            const busy = t.status === "running";
            const facts = [
              t.toolUses
                ? `${t.toolUses} tool ${t.toolUses === 1 ? "call" : "calls"}`
                : "",
              t.tokens ? `${compact(t.tokens)} tokens` : "",
              duration((t.endedAt ?? now) - t.startedAt),
            ].filter(Boolean);
            return (
              <li key={t.id} className={busy ? "" : "finished"}>
                <button
                  type="button"
                  className="activity-row"
                  title={t.callId ? "Show in the chat" : t.title}
                  disabled={!t.callId}
                  onClick={() => t.callId && onShow(t.callId)}
                >
                  <span
                    className={`tool-dot tool-${dot[t.status]}`}
                    aria-label={statusText[t.status]}
                  />
                  {t.kind === "agent" ? (
                    <Bot size={13} />
                  ) : (
                    <TerminalSquare size={13} />
                  )}
                  <span className="activity-title">{t.title}</span>
                  {t.agentType && (
                    <span className="subagent-kind">{t.agentType}</span>
                  )}
                  <span className="activity-now">
                    {stopping.has(t.id) && busy
                      ? "Stopping…"
                      : busy
                        ? (t.activity ?? "Starting…")
                        : statusText[t.status]}
                  </span>
                  <span className="activity-facts">{facts.join(" · ")}</span>
                </button>
                {busy && (
                  <button
                    type="button"
                    className="activity-stop"
                    aria-label={`Stop ${t.title}`}
                    title="Stop this one"
                    disabled={stopping.has(t.id)}
                    onClick={() => stop(t.id)}
                  >
                    <Square size={9} fill="currentColor" />
                  </button>
                )}
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}
