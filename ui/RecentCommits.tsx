import { useEffect, useState } from "react";
import { openUrl } from "./chatApi";
import { historyUrl } from "./historyUrl";
import { call } from "./ipc";

type Commit = { id: string; subject: string; author: string; time: number };

function when(seconds: number) {
  const date = new Date(seconds * 1000);
  const hours = (Date.now() - date.getTime()) / 3_600_000;
  if (hours < 1) return `${Math.max(1, Math.floor(hours * 60))} min`;
  if (hours < 24) return `${Math.floor(hours)} h`;
  return date.toLocaleDateString(
    undefined,
    hours < 24 * 6 ? { weekday: "short" } : { day: "numeric", month: "short" },
  );
}

const SHOWN = 5;

/** The latest commits of the branch, in the free room below the changes. */
export function RecentCommits({
  projectPath,
  remote,
  version,
  onError,
}: {
  projectPath: string;
  /** Address of the remote repository. */
  remote?: string;
  /** Changes when the commits may have changed. */
  version: string;
  onError: (error: string) => void;
}) {
  const [all, setAll] = useState(false);
  useEffect(() => setAll(false), [projectPath]);
  const [commits, setCommits] = useState<Commit[]>([]);
  useEffect(() => {
    let alive = true;
    call<Commit[]>("git_log", { projectPath })
      .then((list) => alive && setCommits(Array.isArray(list) ? list : []))
      .catch(() => alive && setCommits([]));
    return () => {
      alive = false;
    };
  }, [projectPath, version]);
  if (!commits.length) return null;
  const history = historyUrl(remote);
  return (
    <section className="recent-commits" aria-label="Recent commits">
      <h3>Recent commits</h3>
      <ul>
        {(all ? commits : commits.slice(0, SHOWN)).map((c) => (
          <li key={c.id} title={`${c.subject}\n${c.id} by ${c.author}`}>
            <span>{c.subject}</span>
            <small>{when(c.time)}</small>
          </li>
        ))}
      </ul>
      {commits.length > SHOWN && (
        <div>
          <button aria-expanded={all} onClick={() => setAll(!all)}>
            {all ? "Show fewer" : "Show more"}
          </button>
          {all && history && (
            <button
              title={history}
              onClick={() =>
                void openUrl(history).catch((e) => onError(String(e)))
              }
            >
              Full history on GitHub
            </button>
          )}
        </div>
      )}
    </section>
  );
}
