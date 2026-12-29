import { useEffect, useState } from "react";
import { cliUsage, onChatEvent, type AgentUsage } from "./chatApi";
import { formatResetTime } from "./chat/ComposerMenu";
import { call } from "./ipc";
import "./usage.css";

const agents = {
  claude: "Claude",
  codex: "Codex",
  agy: "Gemini",
  local: "Local",
};
type Turn = {
  session: string;
  project: string | null;
  agent: keyof typeof agents;
  model: string;
  ended: number;
  ms: number;
  input: number | null;
  cached: number | null;
  output: number | null;
  apiEstimate: number | null;
};
const projectName = (t: Turn) => t.project ?? "No folder";
const agentName = (t: Turn) => agents[t.agent];
const modelName = (t: Turn) => t.model || agentName(t) + " default";
const count = (n: number | null) => n?.toLocaleString() ?? "—";
function sum(
  rows: Turn[],
  ...keys: ("input" | "output" | "cached" | "apiEstimate" | "ms")[]
) {
  let total: number | null = null;
  for (const t of rows)
    for (const k of keys) if (t[k] != null) total = (total ?? 0) + t[k];
  return total;
}
const tokens = (rows: Turn[]) => sum(rows, "input", "output");
function duration(rows: Turn[]) {
  const s = Math.round((sum(rows, "ms") ?? 0) / 1000);
  return s >= 3600
    ? Math.floor(s / 3600) + "h " + Math.floor((s % 3600) / 60) + "m"
    : s >= 60
      ? Math.floor(s / 60) + "m " + (s % 60) + "s"
      : s + "s";
}
function dollars(rows: Turn[]) {
  const n = sum(rows, "apiEstimate");
  return n == null ? "—" : n > 0 && n < 0.01 ? "<$0.01" : "$" + n.toFixed(2);
}
function group(rows: Turn[], key: (t: Turn) => string) {
  const groups = new Map<string, Turn[]>();
  for (const row of rows) {
    const k = key(row);
    if (!groups.has(k)) groups.set(k, []);
    groups.get(k)!.push(row);
  }
  return [...groups];
}
const ranges = ["Today", "7 days", "30 days", "All"] as const;
function chart(rows: Turn[], range: (typeof ranges)[number]) {
  const now = new Date(),
    hourly = range === "Today",
    monthly = range === "All";
  const start = new Date(now);
  start.setHours(0, 0, 0, 0);
  if (monthly) {
    start.setDate(1);
    const first = new Date(rows.at(-1)?.ended ?? now.getTime());
    start.setFullYear(first.getFullYear(), first.getMonth());
  } else
    start.setDate(
      start.getDate() - (range === "7 days" ? 6 : range === "30 days" ? 29 : 0),
    );
  const filtered = rows.filter((t) => t.ended >= +start);
  const buckets = new Map<number, Turn[]>();
  const key = (d: Date) =>
    hourly
      ? d.getHours()
      : monthly
        ? d.getFullYear() * 12 + d.getMonth()
        : d.getMonth() * 32 + d.getDate();
  const labels = new Map<number, string>();
  for (
    const d = new Date(start);
    d <= now;
    monthly ? d.setMonth(d.getMonth() + 1) : d.setDate(d.getDate() + 1)
  ) {
    for (let h = 0; h < (hourly ? 24 : 1); h++) {
      const k = hourly ? h : key(d);
      buckets.set(k, []);
      labels.set(
        k,
        hourly
          ? h + ":00"
          : d.toLocaleDateString(
              undefined,
              monthly
                ? { month: "short", year: "numeric" }
                : { month: "short", day: "numeric" },
            ),
      );
    }
  }
  for (const t of filtered) buckets.get(key(new Date(t.ended)))?.push(t);
  return {
    filtered,
    bars: [...buckets].map(([k, items]) => ({
      label: labels.get(k),
      value: tokens(items),
      empty: !items.length,
    })),
  };
}

export function Usage() {
  const [rows, setRows] = useState<Turn[]>([]);
  const [error, setError] = useState("");
  const [loaded, setLoaded] = useState(false);
  const [project, setProject] = useState("");
  const [range, setRange] = useState<(typeof ranges)[number]>("7 days");
  const [quota, setQuota] = useState<Record<string, AgentUsage | null>>({});
  const [revision, refresh] = useState({ manual: false });
  useEffect(() => {
    let live = true;
    call<Turn[]>("usage_history").then(
      (data) => {
        if (live) {
          setRows(data.sort((a, b) => b.ended - a.ended));
          setLoaded(true);
          setError("");
        }
      },
      (e) => {
        if (live) setError(String(e));
      },
    );
    for (const agent of ["claude", "codex", "agy"] as const) {
      cliUsage({ agent, refresh: revision.manual })
        .catch(() => null)
        .then((result) => {
          if (live) setQuota((prev) => ({ ...prev, [agent]: result }));
        });
    }
    return () => {
      live = false;
    };
  }, [revision]);
  useEffect(() => {
    const stop = onChatEvent(({ event }) => {
      if (event.type === "turn_end") refresh({ manual: false });
    });
    return () => {
      void stop.then((fn) => fn());
    };
  }, []);
  const { filtered, bars } = chart(
    rows.filter((t) => !project || projectName(t) === project),
    range,
  );
  const peak = Math.max(0, ...bars.map((b) => b.value ?? 0));
  const sessions = group(filtered, (t) => t.session);
  return (
    <div className="usage">
      <div className="usage-controls">
        <select
          aria-label="Usage project"
          value={project}
          onChange={(e) => setProject(e.target.value)}
        >
          <option value="">All projects</option>
          {group(rows, projectName).map(([p]) => (
            <option key={p}>{p}</option>
          ))}
        </select>
        {ranges.map((r) => (
          <button
            key={r}
            aria-pressed={range === r}
            onClick={() => setRange(r)}
          >
            {r}
          </button>
        ))}
        <button onClick={() => refresh({ manual: true })}>Refresh</button>
      </div>
      {error ? (
        <p role="alert">Could not read usage history. {error}</p>
      ) : !loaded ? (
        <p>Loading history…</p>
      ) : !filtered.length ? (
        <p>
          No turns recorded for this selection. History starts with your first
          finished turn after this update.
        </p>
      ) : (
        <>
          <div className="usage-grid">
            {Object.entries({
              "Reported tokens": count(tokens(filtered)),
              Sessions: sessions.length,
              "Turn time": duration(filtered),
              "API estimate": dollars(filtered),
            }).map(([label, value]) => (
              <div key={label}>
                {label}
                <strong>{value}</strong>
              </div>
            ))}
          </div>
          <p>
            {count(sum(filtered, "input"))} input ·{" "}
            {count(sum(filtered, "cached"))} cache reads within input ·{" "}
            {count(sum(filtered, "output"))} output
          </p>
          <div className="usage-bars">
            {bars.map(({ label, value, empty }) => (
              <div
                key={label}
                title={
                  label +
                  " · " +
                  (empty ? "No turns" : count(value) + " tokens")
                }
              >
                <span
                  style={{
                    height: ((value ?? 0) / Math.max(peak, 1)) * 100 + "%",
                  }}
                />
              </div>
            ))}
          </div>
          <div className="usage-axis">
            <span>{bars[0]?.label}</span>Tokens · peak{" "}
            {count(tokens(filtered) == null ? null : peak)}
            <span>{bars.at(-1)?.label}</span>
          </div>
          <div className="usage-grid">
            {(
              [
                ["Agent", agentName],
                ["Model", modelName],
                ["Project", projectName],
              ] as const
            ).map(([title, key]) => (
              <div key={title}>
                <h4>{title} · tokens</h4>
                {group(filtered, key)
                  .sort((a, b) => (tokens(b[1]) ?? -1) - (tokens(a[1]) ?? -1))
                  .map(([name, list]) => (
                    <div className="usage-line" key={name}>
                      <span title={name}>{name}</span>
                      {count(tokens(list))}
                    </div>
                  ))}
              </div>
            ))}
          </div>
          <p>
            Totals include reported values only. API estimates use Claude’s
            reported cost for explicit API key sessions. Subscription and
            unknown billing are excluded. A dash means unavailable.
          </p>
        </>
      )}
      <h4>Account quotas · all projects</h4>
      <div className="usage-grid">
        {(["claude", "codex", "agy"] as const).map((a) => {
          const q = quota[a];
          return (
            <div key={a}>
              <h4>
                {agents[a]} {q?.plan}
              </h4>
              {q?.windows.length
                ? q.windows.map((w, i) => (
                    <p key={i}>
                      {w.label} · {Math.max(0, 100 - w.usedPercent).toFixed(1)}%
                      left
                      {w.resetsAt && " · resets " + formatResetTime(w.resetsAt)}
                    </p>
                  ))
                : q === undefined
                  ? "Loading…"
                  : q?.note || "Unavailable"}
              {q?.windows.length ? (
                <small>As of {new Date(q.updatedAt).toLocaleString()}</small>
              ) : null}
            </div>
          );
        })}
      </div>
      {!error && sessions.length > 0 && (
        <>
          <h4>Sessions · time includes approval waits</h4>
          <table>
            <thead>
              <tr>
                {[
                  "Last turn",
                  "Project",
                  "Agent / model",
                  "Turns",
                  "Time",
                  "Tokens",
                  "API est.",
                ].map((h) => (
                  <th key={h}>{h}</th>
                ))}
              </tr>
            </thead>
            <tbody>
              {sessions.map(([id, list]) => (
                <tr key={id}>
                  <td title={id}>{new Date(list[0].ended).toLocaleString()}</td>
                  <td>
                    {group(list, projectName)
                      .map(([p]) => p)
                      .join(", ")}
                  </td>
                  <td>
                    {group(list, (t) => agentName(t) + " / " + modelName(t))
                      .map(([m]) => m)
                      .join(", ")}
                  </td>
                  <td>{list.length}</td>
                  <td>{duration(list)}</td>
                  <td>{count(tokens(list))}</td>
                  <td>{dollars(list)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </>
      )}
    </div>
  );
}
