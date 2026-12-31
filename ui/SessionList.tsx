import { useEffect, useState } from "react";
import { Pencil } from "lucide-react";
import { RenameField } from "./RenameField";
import {
  elapsed,
  groupOf,
  sessionLine,
  type SessionGroup,
  type SessionInfo,
} from "./sessions";

export type SessionRow = {
  id: number;
  title: string;
  agent: "claude" | "codex" | "agy" | "local";
  agentName: string;
  project: string;
  terminal?: boolean;
  info?: SessionInfo;
  current: boolean;
};

/** The sessions of all open projects, the ones that wait for the user first. */
export function SessionList({
  rows,
  onOpen,
  onRename,
  onNew,
  onHistory,
  newHint,
}: {
  rows: SessionRow[];
  onOpen: (id: number) => void;
  onRename: (id: number, name: string) => void;
  onNew: () => void;
  onHistory: () => void;
  newHint: string;
}) {
  const group = (name: SessionGroup) =>
    rows.filter((r) => groupOf(r.info) === name);
  const asks = (r: SessionRow) => (r.info?.state === "waiting" ? 0 : 1);
  const needs = group("needs").sort((a, b) => asks(a) - asks(b));
  const working = group("working");
  const quiet = group("quiet");
  const [choice, setChoice] = useState<boolean | null>(null);
  const showQuiet = choice ?? !(needs.length || working.length);
  const [renaming, setRenaming] = useState<number | null>(null);
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (!working.length) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(timer);
  }, [working.length]);

  const list = (name: string, items: SessionRow[]) => (
    <ul aria-label={name}>
      {items.map((r) => {
        const waits = groupOf(r.info) === "needs";
        return (
          <li key={r.id}>
            {renaming === r.id && (
              <RenameField
                name={r.title}
                onDone={(name) => {
                  setRenaming(null);
                  if (name) onRename(r.id, name);
                }}
              />
            )}
            <button
              className={`session-link ${r.agent}`}
              aria-current={r.current}
              title={`${r.title}: ${r.agentName} in ${r.project}`}
              onClick={() => onOpen(r.id)}
            >
              <i
                className={`session-dot ${groupOf(r.info)}`}
                aria-hidden="true"
              />
              <b>{r.title}</b>
              <small>
                {groupOf(r.info) === "working" && r.info
                  ? elapsed(r.info.since, now)
                  : r.project}
              </small>
              {waits && r.info && (
                <span className="session-line">
                  <em>{r.agentName}</em> {sessionLine(r.info)}
                </span>
              )}
            </button>
            {!r.terminal && (
              <button
                className="session-rename"
                title="Rename"
                aria-label={`Rename ${r.title}`}
                onClick={() => setRenaming(r.id)}
              >
                <Pencil size={12} />
              </button>
            )}
          </li>
        );
      })}
    </ul>
  );

  return (
    <nav className="session-nav" aria-label="Project sessions">
      <div className="session-head">
        <h2>Sessions</h2>
        <button onClick={onHistory} title="Reopen an earlier session">
          Past
        </button>
        <button onClick={onNew} title={`New session (${newHint})`}>
          New
        </button>
      </div>
      <div className="session-scroll">
        {needs.length > 0 && (
          <>
            <h3>
              Needs you <span className="count">{needs.length}</span>
            </h3>
            {list("Needs you", needs)}
          </>
        )}
        {working.length > 0 && (
          <>
            <h3>
              Working <small>{working.length}</small>
            </h3>
            {list("Working", working)}
          </>
        )}
        {quiet.length > 0 && (
          <>
            <button
              className="session-quiet"
              aria-expanded={showQuiet}
              onClick={() => setChoice(!showQuiet)}
            >
              {quiet.length} quiet {quiet.length === 1 ? "session" : "sessions"}
            </button>
            {/* The one on screen shows also while the others are folded. */}
            {list("Quiet", showQuiet ? quiet : quiet.filter((r) => r.current))}
          </>
        )}
        {!rows.length && <p>No sessions yet.</p>}
      </div>
    </nav>
  );
}
