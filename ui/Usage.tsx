import { useState } from "react";
import type { useUsage } from "./useUsage";
import { isMac } from "./keys";
import { formatResetTime } from "./chat/ComposerMenu";
import { call } from "./ipc";
import "./usage.css";

import {
  agents,
  projectName,
  agentName,
  modelName,
  count,
  tokens,
  ranges,
  sum,
  duration,
  dollars,
  group,
  chart,
  usageCsv,
  change,
  currentWindows,
} from "./usageMetrics";
export function Usage({
  rows,
  error,
  warning,
  loaded,
  quota,
  refresh,
  limits,
  status,
  save,
}: ReturnType<typeof useUsage>) {
  const [result, message] = useState("");
  const [project, setProject] = useState("");
  const [range, setRange] = useState<(typeof ranges)[number]>("7 days");
  const { filtered, bars, previous, before, until } = chart(
    rows.filter((t) => !project || projectName(t) === project),
    range,
  );
  const peak = Math.max(0, ...bars.map((b) => b.value ?? 0));
  const scale = Math.max(peak, ...bars.map((b) => b.prior ?? 0), 1);
  const sessions = group(filtered, (t) => t.session);
  async function exportRows() {
    message("");
    try {
      if (await call<boolean>("export_usage", { csv: usageCsv(filtered) }))
        message("Exported " + filtered.length + " turns.");
    } catch (e) {
      message("Export failed. " + String(e));
    }
  }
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
        <button
          disabled={!!error || !filtered.length}
          title="Includes project paths and session IDs"
          onClick={exportRows}
        >
          Export CSV
        </button>
      </div>
      {result && <p role="status">{result}</p>}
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
          {range !== "All" && (
            <p className="usage-comparison">
              {previous.length ? (
                <>
                  Previous period · {before.toLocaleDateString()} –{" "}
                  {until.toLocaleString()} · {count(tokens(previous))} tokens (
                  {change(tokens(filtered), tokens(previous))} now) ·{" "}
                  {group(previous, (t) => t.session).length} sessions ·{" "}
                  {duration(previous)} · {dollars(previous)} API
                </>
              ) : (
                "No records for the previous period"
              )}
            </p>
          )}
          <div className="usage-bars">
            {bars.map(({ label, value, empty, prior }) => (
              <div
                key={label}
                title={
                  label +
                  " · " +
                  (empty ? "No turns" : count(value) + " tokens") +
                  (previous.length ? " · previous " + count(prior) : "")
                }
              >
                {previous.length > 0 && (
                  <span
                    className="usage-prior"
                    style={{ height: ((prior ?? 0) / scale) * 100 + "%" }}
                  />
                )}
                <span
                  style={{
                    height: ((value ?? 0) / scale) * 100 + "%",
                  }}
                />
              </div>
            ))}
          </div>
          <div className="usage-axis">
            <span>{bars[0]?.label}</span>
            {previous.length > 0 ? "Previous (grey) · Current" : "Tokens"} ·
            peak {count(tokens(filtered) == null ? null : peak)}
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
      <h4>Monthly budget &amp; alerts · all projects</h4>
      <form
        key={JSON.stringify(limits)}
        className="usage-controls"
        onSubmit={(e) => {
          e.preventDefault();
          const data = new FormData(e.currentTarget);
          save({
            quota: Number(data.get("quota")),
            budget: Number(data.get("budget")),
            menu: data.has("menu"),
          });
          message("Usage preferences saved.");
        }}
      >
        <label>
          API budget ($){" "}
          <input
            type="number"
            min="0"
            step="0.01"
            name="budget"
            defaultValue={limits.budget || ""}
            placeholder="Off"
          />
        </label>
        <label>
          Warn at quota % left{" "}
          <input
            type="number"
            min="0"
            max="100"
            name="quota"
            defaultValue={limits.quota || ""}
            placeholder="Off"
          />
        </label>
        {isMac && (
          <label>
            <input type="checkbox" name="menu" defaultChecked={limits.menu} />{" "}
            Menu bar
          </label>
        )}
        <button>Save alerts</button>
      </form>
      <p>{error ? "Estimate unavailable" : status.budget}</p>
      {!error && status.ratio != null && (
        <progress
          aria-label="Monthly API budget used"
          max={1}
          value={status.ratio}
        />
      )}
      <p>
        Desktop alerts run while Levity is open. Budget alerts fire at 80% and
        100% of your monthly budget. Only reported API estimates count. Blank or
        zero disables a limit.
        {isMac && " The menu bar shows the lowest remaining quota."}
      </p>
      {Object.values(status.alerts).map((a) => (
        <p key={a} role="alert">
          {a}
        </p>
      ))}
      {warning && <p role="alert">{warning}</p>}
      <h4>Account quotas · all projects</h4>
      <div className="usage-grid">
        {(["claude", "codex", "agy"] as const).map((a) => {
          const q = quota[a];
          const windows = currentWindows(q);
          return (
            <div key={a}>
              <h4>
                {agents[a]} {q?.plan}
              </h4>
              {windows.length
                ? windows.map((w, i) => (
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
